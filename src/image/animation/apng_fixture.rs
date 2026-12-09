//! 测试内生成 APNG 夹具：合成动画 + 畸形样本，仓库不提交任何二进制。
//!
//! ## 为什么这里用 `png` crate 写，而不像 WebP 那样引一条 Python 生成路径
//!
//! `tests/fixtures/make_webp.py` 存在的理由是"要复现真实 libwebp 写出的位流"——那部分字节
//! （VP8 编码结果）本仓库自己造不出来，也不该造。APNG 不一样：它的位流就是 zlib + 块结构，
//! 本仓库依赖的 `png` crate 自己就能确定性地写出来（`set_animated` / `set_sep_def_img` /
//! `set_frame_*` / `set_blend_op` / `set_dispose_op`），再引一条外部生成路径只会造出第二个真相源。
//! 因此这里全部测试内生成，`tests/fixtures/` 里不会多出一个 `.apng`。
//!
//! 确定性由两件事钉住：同一份代码跑两次逐字节相同（`apng_tests::apng_fixtures_are_deterministic`），
//! 以及每条夹具的字节数与 SHA-256 都进 `apng_tests::GENERATED` 表。`png` crate 换了压缩实现
//! 会让表变红，而不是让探针悄悄读到旧内容——探针用的文件名本身就带内容摘要。
//!
//! 像素用一个字符一格的网格描述，`raw()` 是**直通 alpha** 的源像素（PNG 存的就是直通值）；
//! 期望画布在 `apng_tests::oracle()` 里另给一张**预乘 PBGRA** 的手写表，不从合成器反推。

use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 一帧：子帧矩形（像素）、子帧自己的字符网格、fcTL 的分数延迟与两个 op。
#[derive(Clone)]
pub(crate) struct Frame {
    pub rect: [u32; 4],
    pub grid: &'static [&'static str],
    pub num: u16,
    pub den: u16,
    pub blend: u8,
    pub dispose: u8,
}

/// 一条动画。`separate_default` 决定 IDAT 是第 0 帧（false，规范 Table 3）还是
/// 不入动画序列的默认图（true，Table 4）。
pub(crate) struct Animation {
    pub size: [u32; 2],
    pub plays: u32,
    pub separate_default: bool,
    /// true = 颜色类型 2（RGB，无 alpha 通道），用来验 bKGD 与"无 alpha 的帧"。
    pub rgb: bool,
    /// 颜色类型 0（灰度，无 alpha），用来验 `convert_into` 的 samples==2 分支（经 EXPAND+ALPHA）。
    pub grayscale: bool,
    /// 颜色类型 3（索引色 + PLTE/tRNS），用来验 `convert_into` 的 samples==4 分支与
    /// `logical_background` 的 indexed 分支。
    pub indexed: bool,
    /// 位深 16 源（STRIP_16 降到 8-bit），用来验 16-bit → 8-bit 的降位路径。
    pub depth16: bool,
    /// 索引色夹具的调色板（RGB 三元组平铺，长度 3 的倍数）。
    pub palette: Option<Vec<u8>>,
    /// 索引色夹具的 tRNS 透明表（每个索引一个字节）。
    pub trns: Option<Vec<u8>>,
    pub bkgd: Option<[u8; 3]>,
    pub frames: Vec<Frame>,
}

/// 直通 RGBA 源像素。`R/G/B/Y` 与 GIF、WebP 那两套夹具同色，`h` 是半透明绿，`k` 是全透明。
pub(crate) fn raw(letter: char) -> [u8; 4] {
    match letter {
        'R' => [255, 0, 0, 255],
        'G' => [0, 255, 0, 255],
        'B' => [0, 0, 255, 255],
        'Y' => [255, 255, 0, 255],
        'h' => [0, 255, 0, 128],
        'k' => [0, 0, 0, 0],
        other => panic!("夹具网格里出现未知字符 {other}"),
    }
}

impl Frame {
    /// 子帧像素：网格按行列**平铺**到子帧尺寸。于是 `&["R"]` 就是一块纯色子帧（内存探针要的就是
    /// 这个），`&["RG","GB"]` 在更大的子帧上重复同一个 2×2 花纹，语义夹具则恰好一格一像素。
    /// `rgb` 为 true 时按颜色类型 2 只写 R/G/B 三个通道。
    fn bytes(&self, size: [u32; 2], anim: &Animation) -> Vec<u8> {
        // 灰度：每个像素 1 字节灰度值（R/G/B/Y 取其红分量，h→128 的灰，k→0）。
        if anim.grayscale {
            let mut out = Vec::with_capacity((size[0] * size[1]) as usize);
            for row in 0..size[1] {
                let line = self.grid[(row as usize) % self.grid.len()];
                for column in 0..size[0] {
                    let letter = line.chars().nth((column as usize) % line.len()).unwrap();
                    let gray = match letter {
                        'R' => 255,
                        'G' => 100,
                        'B' => 50,
                        'Y' => 200,
                        'h' => 100,
                        'k' => 0,
                        other => panic!("夹具网格里出现未知字符 {other}"),
                    };
                    out.push(gray);
                }
            }
            return out;
        }
        // 索引色：每个像素 1 字节调色板索引。R=0、G=1、B=2、Y=3、h=4、k=5（k 指向 tRNS 透明索引）。
        if anim.indexed {
            let mut out = Vec::with_capacity((size[0] * size[1]) as usize);
            for row in 0..size[1] {
                let line = self.grid[(row as usize) % self.grid.len()];
                for column in 0..size[0] {
                    let letter = line.chars().nth((column as usize) % line.len()).unwrap();
                    let index = match letter {
                        'R' => 0,
                        'G' => 1,
                        'B' => 2,
                        'Y' => 3,
                        'h' => 4,
                        'k' => 5,
                        other => panic!("夹具网格里出现未知字符 {other}"),
                    };
                    out.push(index);
                }
            }
            return out;
        }
        let stride = if anim.rgb { 3 } else { 4 };
        let mut out = Vec::with_capacity((size[0] * size[1]) as usize * stride);
        for row in 0..size[1] {
            let line = self.grid[(row as usize) % self.grid.len()];
            for column in 0..size[0] {
                let letter = line.chars().nth((column as usize) % line.len()).unwrap();
                let pixel = raw(letter);
                for channel in &pixel[..stride] {
                    // 16-bit 源：每个通道写 hi/lo 两份相同值（8-bit 值 → 16-bit 恒等映射），
                    // 于是 STRIP_16 降位后仍是原值，断言可精确写出。
                    if anim.depth16 {
                        out.push(*channel);
                    }
                    out.push(*channel);
                }
            }
        }
        out
    }
}

/// 用 `png` crate 写出合法 APNG。
fn encode(anim: &Animation) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, anim.size[0], anim.size[1]);
        let color = if anim.grayscale {
            png::ColorType::Grayscale
        } else if anim.indexed {
            png::ColorType::Indexed
        } else if anim.rgb {
            png::ColorType::Rgb
        } else {
            png::ColorType::Rgba
        };
        encoder.set_color(color);
        encoder.set_depth(if anim.depth16 {
            png::BitDepth::Sixteen
        } else {
            png::BitDepth::Eight
        });
        if let Some(palette) = &anim.palette {
            encoder.set_palette(palette.clone());
        }
        if let Some(trns) = &anim.trns {
            encoder.set_trns(trns.clone());
        }
        ensure!(!anim.frames.is_empty(), "APNG 夹具至少要有默认图");
        ensure!(
            anim.frames[0].rect == [0, 0, anim.size[0], anim.size[1]],
            "APNG 夹具第 0 帧必须铺满画布（它就是 IDAT 里的默认图）"
        );
        // Table 4 的 acTL 只数 fcTL 控制的帧，默认图那帧在 acTL 之外。
        let declared = anim.frames.len() - usize::from(anim.separate_default);
        encoder
            .set_animated(u32::try_from(declared)?, anim.plays)
            .context("APNG 夹具：set_animated 失败")?;
        encoder
            .set_sep_def_img(anim.separate_default)
            .context("APNG 夹具：set_sep_def_img 失败")?;
        // 让 crate 自己核对帧序列，夹具写错顺序时当场失败而不是留给解码期。
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header()?;
        if let Some([red, green, blue]) = anim.bkgd {
            // bKGD 的载荷随颜色类型变：灰度是 2 字节 16-bit 样本，索引是 1 字节调色板索引，
            // 真彩是 6 字节 16-bit RGB。夹具只给 8-bit 值，换算成对应宽度的恒等样本。
            let payload: Vec<u8> = if anim.grayscale {
                vec![red, red]
            } else if anim.indexed {
                // 索引 bKGD 指向调色板里的第 red 项（夹具约定 red 同时当索引用）。
                vec![red.min(5)]
            } else {
                vec![red, red, green, green, blue, blue]
            };
            writer
                .write_chunk(png::chunk::bKGD, &payload)
                .context("APNG 夹具：写 bKGD 失败")?;
        }
        for (index, frame) in anim.frames.iter().enumerate() {
            let default_only = anim.separate_default && index == 0;
            // 三步设定矩形：`set_frame_position` 用**当前**宽度校验、`set_frame_dimension`
            // 用**当前**偏移校验，所以必须先把偏移归零、再设尺寸、最后设偏移，
            // 否则上一帧的宽度会把这一帧的偏移判成越界。
            writer
                .set_frame_position(0, 0)
                .context("APNG 夹具：复位帧偏移失败")?;
            writer
                .set_frame_dimension(frame.rect[2], frame.rect[3])
                .context("APNG 夹具：设置帧尺寸失败")?;
            writer
                .set_frame_position(frame.rect[0], frame.rect[1])
                .context("APNG 夹具：设置帧偏移失败")?;
            if !default_only {
                writer
                    .set_frame_delay(frame.num, frame.den)
                    .context("APNG 夹具：设置帧延迟失败")?;
                writer
                    .set_blend_op(if frame.blend == 1 {
                        png::BlendOp::Over
                    } else {
                        png::BlendOp::Source
                    })
                    .context("APNG 夹具：设置 blend_op 失败")?;
                writer
                    .set_dispose_op(match frame.dispose {
                        1 => png::DisposeOp::Background,
                        2 => png::DisposeOp::Previous,
                        _ => png::DisposeOp::None,
                    })
                    .context("APNG 夹具：设置 dispose_op 失败")?;
            }
            writer
                .write_image_data(&frame.bytes([frame.rect[2], frame.rect[3]], anim))
                .with_context(|| format!("APNG 夹具：写第 {index} 帧失败"))?;
        }
        writer.finish()?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 块级工具：畸形夹具靠拆块、改载荷、重算 CRC 造出来，不靠"祈祷某个编码器会写错"。
// ---------------------------------------------------------------------------

type Chunk = ([u8; 4], Vec<u8>);

/// 拆出签名之后的块列表（不校验 CRC——这些字节本来就是我们自己写的）。
fn split(bytes: &[u8]) -> Result<Vec<Chunk>> {
    ensure!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "APNG 夹具手术要求合法签名"
    );
    let mut parts = Vec::new();
    let mut at = 8usize;
    while at + 8 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let kind = [bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]];
        let end = at + 8 + length;
        ensure!(end <= bytes.len(), "APNG 夹具块越出文件");
        parts.push((kind, bytes[at + 8..end].to_vec()));
        at = end + 4;
    }
    Ok(parts)
}

/// 重新拼成文件：每块补上 crc32fast 算出的 CRC。
fn join(parts: &[Chunk]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, payload) in parts {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let mut digest = crc32fast::Hasher::new();
        digest.update(kind);
        digest.update(payload);
        out.extend_from_slice(&digest.finalize().to_be_bytes());
    }
    out
}

fn index_of(parts: &[Chunk], kind: &[u8; 4], nth: usize) -> Result<usize> {
    let mut seen = 0usize;
    for (at, (this, _)) in parts.iter().enumerate() {
        if this == kind {
            if seen == nth {
                return Ok(at);
            }
            seen += 1;
        }
    }
    anyhow::bail!(
        "APNG 夹具里找不到第 {nth} 个 {} 块",
        String::from_utf8_lossy(kind)
    )
}

/// 改 acTL 的某个 4 字节字段（0 = num_frames，1 = num_plays）。
fn patch_actl(bytes: &[u8], field: usize, value: u32) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"acTL", 0)?;
    parts[at].1[field * 4..field * 4 + 4].copy_from_slice(&value.to_be_bytes());
    Ok(join(&parts))
}

/// 把 acTL 整块搬到第一块 IDAT 之后（规范要求它必须先于图像数据）。
fn move_actl_after_idat(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let actl = index_of(&parts, b"acTL", 0)?;
    let chunk = parts.remove(actl);
    let idat = index_of(&parts, b"IDAT", 0)?;
    parts.insert(idat + 1, chunk);
    Ok(join(&parts))
}

/// 给第 `nth` 个 fcTL 的序列号加 `delta`，制造跳号。
fn bump_fctl_sequence(bytes: &[u8], nth: usize, delta: u32) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"fcTL", nth)?;
    let current = u32::from_be_bytes([
        parts[at].1[0],
        parts[at].1[1],
        parts[at].1[2],
        parts[at].1[3],
    ]);
    parts[at].1[..4].copy_from_slice(&current.wrapping_add(delta).to_be_bytes());
    Ok(join(&parts))
}

/// 把第 `nth` 个 fcTL 的宽度改成 `width`（用来造越出画布的帧矩形）。
fn widen_fctl(bytes: &[u8], nth: usize, width: u32) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"fcTL", nth)?;
    parts[at].1[4..8].copy_from_slice(&width.to_be_bytes());
    Ok(join(&parts))
}

/// 把一个帧的 fdAT 序列拆成两段并在中间插一块 tEXt：规范允许这种排布，
/// `png` crate 不允许（模块注释与 `apng_tests` 里那条用例说明了本仓库站哪边）。
/// 拆**最后一个**帧的数据，于是后面的块序号都不用动。
fn split_last_fdat_with_text(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = parts
        .iter()
        .rposition(|(kind, _)| kind == b"fdAT")
        .context("APNG 夹具里没有 fdAT 块可拆")?;
    let (_, payload) = parts.remove(at);
    ensure!(payload.len() >= 6, "APNG 夹具的 fdAT 太短，拆不出两段");
    let sequence = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let middle = payload.len() / 2;
    let mut second = (sequence + 1).to_be_bytes().to_vec();
    second.extend_from_slice(&payload[middle..]);
    let mut text = b"pixstride".to_vec();
    text.push(0);
    text.extend_from_slice(b"between-fdat");
    // 顺序：fdAT(原序号, 前半) → tEXt → fdAT(原序号+1, 后半)。zlib 流跨块继续，是合法排布；
    // 拆的是最后一帧，所以后面的块一个都不用重编号。
    parts.insert(at, (*b"fdAT", second));
    parts.insert(at, (*b"tEXt", text));
    parts.insert(at, (*b"fdAT", payload));
    Ok(join(&parts))
}

/// 在第 1 个 fcTL 之后、它的 fdAT 之前插一块 tEXt：地图记的另一种"ancillary 块打断帧序列"排布。
pub(crate) fn text_after_fctl(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"fcTL", 1)?;
    let mut text = b"pixstride".to_vec();
    text.push(0);
    text.extend_from_slice(b"after-fctl");
    parts.insert(at + 1, (*b"tEXt", text));
    Ok(join(&parts))
}

/// 把 IHDR 的 interlace 字节置 1（造一张隔行 APNG；本模块在预检就拒绝它）。
fn make_interlaced(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"IHDR", 0)?;
    parts[at].1[12] = 1;
    Ok(join(&parts))
}

/// 删掉第 `nth` 个 fcTL 以及紧跟它的那块 fdAT：acTL 还说有 N 帧，实际只剩 N-1 个 fcTL。
/// 这样造出来的是"帧数与实际 fcTL 数不符"，而不是"fdAT 前缺 fcTL"——后者另有判据。
fn drop_fctl(bytes: &[u8], nth: usize) -> Result<Vec<u8>> {
    let mut parts = split(bytes)?;
    let at = index_of(&parts, b"fcTL", nth)?;
    parts.remove(at);
    if parts.get(at).is_some_and(|(kind, _)| kind == b"fdAT") {
        parts.remove(at);
    }
    Ok(join(&parts))
}

// ---------------------------------------------------------------------------
// 夹具登记表
// ---------------------------------------------------------------------------

fn frames(list: &'static [Frame]) -> Vec<Frame> {
    list.to_vec()
}

/// 全部夹具名：15 条语义样本 + 3 条内存探针样本 + 9 条畸形样本 + 2 条 tEXt 排布样本。
/// `apng_tests::GENERATED` 必须与这个名字集合互为全集，由
/// `apng_tests::apng_generated_table_covers_every_fixture` 钉住——漏钉一条就是红灯，
/// 不等后来的人恰好去比清单和生成器。
pub(crate) const NAMES: [&str; 30] = [
    "idat-frame0",
    "separate-default",
    "dispose-previous",
    "first-previous",
    "single-frame",
    "loop-0",
    "loop-1",
    "loop-2",
    "loop-70000",
    "delays",
    "blend-alpha",
    "opaque-background",
    "grayscale-frames",
    "indexed-frames",
    "depth16-frames",
    "large-rectangles",
    "medium",
    "medium-previous",
    "large",
    "bad-actl-after-idat",
    "bad-frames-mismatch",
    "bad-seq-gap",
    "bad-rect-oob",
    "bad-num-frames-zero",
    "bad-num-frames-huge",
    "bad-num-plays-huge",
    "interlaced",
    "text-between-fdat",
    "text-after-fctl",
    "dropped-fctl",
];

const IDAT_FRAME0: [Frame; 3] = [
    Frame {
        rect: [0, 0, 4, 3],
        grid: &["RRRR", "RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [1, 0, 2, 2],
        grid: &["GG", "GG"],
        num: 20,
        den: 0,
        blend: 0,
        dispose: 1,
    },
    Frame {
        rect: [0, 1, 3, 2],
        grid: &["BBB", "BYB"],
        num: 15,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 把夹具自己的**声明式**帧表按名字取出来（矩形、两个 op、子帧网格）。
///
/// 这是给参考合成器用例（`apng_tests::apng_reference_compositor_matches_the_pipeline`）用的：
/// 它只搬运已有的 const 表，不复制任何数据，因此不存在第二个真相源；
/// 参考实现与生产实现共享「夹具长什么样」，但**不共享「怎么合成」**——那正是被交叉核对的那一层。
/// 画布尺寸与 bKGD 不在这里给：参考实现自己从文件的 IHDR/bKGD 块读，连元数据也不依赖生产解析。
pub(crate) fn frames_of(name: &str) -> Option<&'static [Frame]> {
    Some(match name {
        "idat-frame0" => &IDAT_FRAME0,
        "separate-default" => &SEPARATE_DEFAULT,
        "dispose-previous" => &DISPOSE_PREVIOUS,
        "first-previous" => &FIRST_PREVIOUS,
        "blend-alpha" => &BLEND_ALPHA,
        "single-frame" => &SINGLE_FRAME,
        _ => return None,
    })
}

/// 返回 named 夹具的字节。畸形样本在这里做块级手术，合法样本走 `encode`。
pub(crate) fn bytes(name: &str) -> Result<Vec<u8>> {
    let anim = match name {
        "idat-frame0" => Animation {
            size: [4, 3],
            plays: 0,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&IDAT_FRAME0),
        },
        "separate-default" => Animation {
            size: [4, 3],
            plays: 2,
            separate_default: true,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&SEPARATE_DEFAULT),
        },
        "dispose-previous" => Animation {
            size: [4, 2],
            plays: 0,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&DISPOSE_PREVIOUS),
        },
        // Table 4：第 0 项是 IDAT 默认图，另外两项才由 fcTL 控制，所以 acTL 说有 2 帧。
        "first-previous" => Animation {
            size: [4, 2],
            plays: 1,
            separate_default: true,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&FIRST_PREVIOUS),
        },
        "single-frame" => Animation {
            size: [2, 2],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&SINGLE_FRAME),
        },
        "loop-0" | "loop-1" | "loop-2" | "loop-70000" => Animation {
            size: [4, 3],
            plays: match name {
                "loop-0" => 0,
                "loop-1" => 1,
                "loop-2" => 2,
                _ => 70_000,
            },
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&IDAT_FRAME0),
        },
        "delays" => Animation {
            size: [2, 2],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&DELAYS),
        },
        "blend-alpha" => Animation {
            size: [4, 2],
            plays: 0,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&BLEND_ALPHA),
        },
        "opaque-background" => Animation {
            size: [4, 2],
            plays: 0,
            separate_default: false,
            rgb: true,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: Some([10, 20, 30]),
            frames: frames(&OPAQUE_BACKGROUND),
        },
        "grayscale-frames" => Animation {
            size: [2, 2],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: true,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: Some([128, 128, 128]),
            frames: frames(&GRAYSCALE_FRAMES),
        },
        "indexed-frames" => Animation {
            size: [2, 2],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: true,
            depth16: false,
            // 索引色调色板（P6 审阅 F8 把口径写死）：6 项 RGB 三元组
            // [0]=R [1]=G [2]=B [3]=Y [4]=G [5]=黑。注意索引域的透明度**只来自 tRNS**，
            // 调色板条目本身没有 alpha 通道——第 4 项在这里就是不透明绿（RGB 夹具里
            // 那个 `h` 的"半透明绿"语义到索引夹具改成了"绿 + 第 5 项才是透明"）；
            // tRNS 给 [255,255,255,255,255,0]，只有索引 5（黑）透明。
            palette: Some(vec![
                255, 0, 0, // 0: R
                0, 255, 0, // 1: G
                0, 0, 255, // 2: B
                255, 255, 0, // 3: Y
                0, 255, 0, // 4: G（索引域无 alpha；半透明只由 tRNS 表达）
                0, 0, 0, // 5: 黑（tRNS=0 → 全透明，logical_background 走这条）
            ]),
            trns: Some(vec![255, 255, 255, 255, 255, 0]),
            // bKGD 在颜色类型 3 下的载荷是**调色板索引**（1 字节），不是 RGB：这里给
            // [0,0,0] 表示索引 0（R）。写出侧把 `red` 分量当索引用（见 bKGD 载荷分支的
            // `red.min(5)`），断言侧 logical_background 期望 [255,0,0,255] 即索引 0 的颜色。
            bkgd: Some([0, 0, 0]),
            frames: frames(&INDEXED_FRAMES),
        },
        "depth16-frames" => Animation {
            size: [2, 2],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: true,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&DEPTH16_FRAMES),
        },
        "large-rectangles" => Animation {
            size: [256, 128],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: frames(&LARGE_RECTANGLES),
        },
        "medium" | "medium-previous" => Animation {
            size: [512, 256],
            plays: 0,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: repeated([512, 256], 64, name == "medium-previous"),
        },
        "large" => Animation {
            size: [2048, 1024],
            plays: 1,
            separate_default: false,
            rgb: false,
            grayscale: false,
            indexed: false,
            depth16: false,
            palette: None,
            trns: None,
            bkgd: None,
            frames: repeated([2048, 1024], 4, false),
        },
        // 畸形样本：从合法夹具出发做手术。
        "bad-actl-after-idat" => return move_actl_after_idat(&bytes("idat-frame0")?),
        "bad-frames-mismatch" => return patch_actl(&bytes("idat-frame0")?, 0, 4),
        "bad-seq-gap" => return bump_fctl_sequence(&bytes("idat-frame0")?, 1, 1),
        "bad-rect-oob" => return widen_fctl(&bytes("idat-frame0")?, 1, 60_000),
        "bad-num-frames-zero" => return patch_actl(&bytes("idat-frame0")?, 0, 0),
        "bad-num-frames-huge" => return patch_actl(&bytes("idat-frame0")?, 0, 0x8000_0000),
        "bad-num-plays-huge" => return patch_actl(&bytes("idat-frame0")?, 1, 0x8000_0000),
        "interlaced" => return make_interlaced(&bytes("idat-frame0")?),
        "text-between-fdat" => return split_last_fdat_with_text(&bytes("idat-frame0")?),
        "text-after-fctl" => return text_after_fctl(&bytes("idat-frame0")?),
        "dropped-fctl" => return drop_fctl(&bytes("idat-frame0")?, 2),
        other => anyhow::bail!("未知的 APNG 夹具名：{other}"),
    };
    encode(&anim)
}

const SEPARATE_DEFAULT: [Frame; 3] = [
    Frame {
        rect: [0, 0, 4, 3],
        grid: &["YYYY", "YYYY", "YYYY"],
        num: 0,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 4, 3],
        grid: &["RRRR", "RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [2, 1, 2, 2],
        grid: &["GG", "GG"],
        num: 20,
        den: 0,
        blend: 0,
        dispose: 1,
    },
];

/// 三种 dispose_op × 两种 blend_op 的代表组合。(2,1) 那一格由第 3 帧补上：OVER 叠合之后
/// 回退到"该帧绘制之前"的快照，底下的红与蓝必须原样回来，不能被混合结果污染。
const DISPOSE_PREVIOUS: [Frame; 4] = [
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [1, 0, 2, 2],
        grid: &["GG", "GG"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 2,
    },
    Frame {
        rect: [0, 1, 3, 1],
        grid: &["BBB"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 0,
    },
    Frame {
        rect: [1, 0, 2, 2],
        grid: &["hh", "hh"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 2,
    },
];

/// 首个 fcTL 就写 DISPOSE_OP_PREVIOUS：按 BACKGROUND 处理，也就是清成全透明黑。
/// 排布用 Table 4（IDAT 不入动画序列）：默认图那帧不受 fcTL 控制，所以"该帧绘制之前"的快照
/// 根本不存在。若实现错成"回退到默认图"，第 2 帧会显示成黄色而不是透明，断言就能区分。
const FIRST_PREVIOUS: [Frame; 3] = [
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["YYYY", "YYYY"],
        num: 0,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 2,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["GG", "GG"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

const SINGLE_FRAME: [Frame; 1] = [Frame {
    rect: [0, 0, 2, 2],
    grid: &["RB", "GR"],
    num: 7,
    den: 0,
    blend: 0,
    dispose: 0,
}];

/// 四档延迟：den=0（num 即百分秒）、num=0、正常分数 1/3 秒、溢出。
const DELAYS: [Frame; 4] = [
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["RR", "RR"],
        num: 25,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["GG", "GG"],
        num: 0,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["BB", "BB"],
        num: 1,
        den: 3,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["YY", "YY"],
        num: 65_535,
        den: 1,
        blend: 0,
        dispose: 0,
    },
];

/// blend_op 两态各一帧：第 1 帧 OVER（alpha 128 的绿叠在红上，全透明的部分留着底下的红），
/// 第 2 帧 SOURCE（同一个位置写全透明像素，连底下的内容一起擦掉）。
const BLEND_ALPHA: [Frame; 3] = [
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["hhkk", "hhkk"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["kRRR", "kRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 颜色类型 2（RGB，没有 alpha 通道）+ bKGD：验三件事——不带 alpha 的帧也能进 PBGRA 契约、
/// bKGD 只作为 `logical_background` 记录、不透明背景上的 OVER 与 SOURCE 结果相同。
const OPAQUE_BACKGROUND: [Frame; 3] = [
    Frame {
        rect: [0, 0, 4, 2],
        grid: &["RRRR", "RRRR"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["GG", "GG"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 1,
    },
    Frame {
        rect: [2, 0, 2, 2],
        grid: &["BB", "BB"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 颜色类型 0（灰度）+ bKGD：验 `convert_into` 的 samples==2 分支（EXPAND 后灰度+alpha，alpha 恒 255）
/// 与 `logical_background` 的 gray 分支。每个字符映射到固定灰度值（R=255、G=100、B=50、Y=200），
/// bKGD 给灰度 128，所以 `logical_background` 应得 [128,128,128,255]。
/// 注意灰度源没有 alpha 通道，也没有透明概念：这里刻意不用 `k`，因为"灰度 0"解码出来是
/// 不透明黑 [0,0,0,255] 而不是透明黑——透明语义由索引色的 tRNS 夹具覆盖。
const GRAYSCALE_FRAMES: [Frame; 3] = [
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["RR", "GG"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["BB", "BB"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["YY", "YY"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 颜色类型 3（索引色 + PLTE/tRNS）：验 `convert_into` 的 samples==4 分支（EXPAND 后 RGBA）
/// 与 `logical_background` 的 indexed 分支（bKGD 是 1 字节调色板索引）。
/// 调色板 [R, G, B, Y, 半透明绿, 透明黑]；tRNS 只给索引 5 一个 0（其余默认不透明）。
const INDEXED_FRAMES: [Frame; 3] = [
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["RR", "GG"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["BB", "YY"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["kk", "kk"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 16-bit 源（颜色类型 6，位深 16）：验 STRIP_16 降 8-bit 路径。每个通道写 hi/lo 两份相同值，
/// 降位后仍是原值，断言可精确写出（含半透明绿 h=alpha 128）。
/// 三帧都用 SOURCE（blend=0）覆盖，避免 OVER 混合的手算：期望值直接是直通像素的预乘。
const DEPTH16_FRAMES: [Frame; 3] = [
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["RR", "GG"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["hh", "BB"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 2, 2],
        grid: &["kk", "kk"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 大画布 GPU 回读样本（256×128）：局部矩形刷新 + 半透明 OVER 混合 + PREVIOUS 处置。
/// 第 0 帧整幅红；第 1 帧左上 128×64 叠半透明绿（OVER，dispose=PREVIOUS）；
/// 第 2 帧右上 128×64 放蓝（SOURCE），此时左上已由 PREVIOUS 恢复到红。
const LARGE_RECTANGLES: [Frame; 3] = [
    Frame {
        rect: [0, 0, 256, 128],
        grid: &["R"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
    Frame {
        rect: [0, 0, 128, 64],
        grid: &["h"],
        num: 10,
        den: 0,
        blend: 1,
        dispose: 2,
    },
    Frame {
        rect: [128, 0, 128, 64],
        grid: &["B"],
        num: 10,
        den: 0,
        blend: 0,
        dispose: 0,
    },
];

/// 内存探针用的纯色网格：整块子帧铺一个字符，`Frame::bytes` 负责平铺到子帧尺寸。
const SOLID: [&[&str]; 3] = [&["R"], &["G"], &["B"]];

/// 内存探针用的重复帧：`previous` 为 true 时每隔一帧写 DISPOSE_OP_PREVIOUS。
fn repeated(size: [u32; 2], count: usize, previous: bool) -> Vec<Frame> {
    (0..count)
        .map(|index| Frame {
            rect: [0, 0, size[0], size[1]],
            grid: SOLID[index % 3],
            num: 4,
            den: 0,
            blend: 0,
            dispose: if previous && index % 2 == 1 {
                2
            } else {
                (index % 2) as u8
            },
        })
        .collect()
}

/// 落盘一份夹具并返回路径（探针用；单元测试直接读 `bytes()`）。
///
/// 文件名带内容摘要：换了生成代码就等于换了文件，探针不可能读到上一版留下的旧内容，
/// 也不需要任何"覆盖别人正在解码的文件"的动作——这与 `fixture::case_file` 用 tmp+rename
/// 抢占位解决的是同一个问题，摘要名把它变成不可能事件。
pub(crate) fn case_file(name: &str) -> Result<PathBuf> {
    let data = bytes(name)?;
    let root = case_dir()?;
    let path = root.join(format!("{name}-{}.apng", digest(&data)));
    if path.is_file() {
        return Ok(path);
    }
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = root.join(format!(
        "{name}-{}.apng.tmp-{}-{serial}",
        digest(&data),
        std::process::id()
    ));
    let mut wrote = std::fs::File::create(&temp).context("创建 APNG 夹具临时文件失败")?;
    let result = wrote.write_all(&data).and_then(|()| wrote.sync_all());
    drop(wrote);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(error).context("写入 APNG 夹具临时文件失败");
    }
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(&temp);
        ensure!(path.is_file(), "APNG 夹具占位失败：{error}");
    }
    Ok(path)
}

fn digest(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 夹具目录：`$PIXSTRIDE_TEST_ROOT/animation-fixtures/apng-<生成代码摘要>/`。
/// 标签取自本文件自身，生成逻辑改一个字就换到新目录，旧目录原地不动。
pub(crate) fn case_dir() -> Result<PathBuf> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in include_str!("apng_fixture.rs").as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let root = PathBuf::from(
        std::env::var_os("PIXSTRIDE_TEST_ROOT").context("设置仓库外 PIXSTRIDE_TEST_ROOT")?,
    )
    .join("animation-fixtures")
    .join(format!("apng-{hash:016x}"));
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

/// 写一份夹具到任意目录并返回它的路径（单元测试用临时目录，不占探针的共享目录）。
pub(crate) fn write(path: &Path, name: &str) -> Result<PathBuf> {
    let data = bytes(name)?;
    std::fs::write(path, &data)?;
    Ok(path.to_path_buf())
}
