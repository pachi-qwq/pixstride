//! WebP / ICO / TIFF 与"系统缺组件"路径的确定性回归测试。
//!
//! 夹具全部在测试里逐字节生成（ICO、TIFF），或使用仓库内已声明来源的合成 WebP（tests/fixtures，
//! 144 B 与 288 B，Pillow 12.3.0 生成，内容为本项目原创）。不读取任何用户图片，也不打印绝对路径。

use super::orientation_tests::decode;
use super::{ComMta, is_supported_path};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::{fs, io::Write};

/// 每个用例自己的临时目录，落在 PIXSTRIDE_TEST_ROOT 下，退出即删。
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        // 命名与独占创建交给全仓共用的 `scratch_root`：裸墙钟在 100ns 粒度下会让
        // 同 tick 起跑的两条用例拿到同一个目录（`create_dir_all` 不报错，直接共享），
        // 一方清理打到另一方的夹具。pid+tick+seq+独占创建的纪律见 `large::stream`。
        Ok(Self(crate::large::stream::tests::scratch_root(&format!(
            "pixstride-formats-{tag}"
        ))))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png_blob(size: u32, seed: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            pixels.extend_from_slice(&[
                ((x * 9 + seed) & 0xff) as u8,
                ((y * 7 + seed) & 0xff) as u8,
                (((x ^ y) * 5 + seed) & 0xff) as u8,
                255,
            ]);
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .expect("PNG 头写入失败")
        .write_image_data(&pixels)
        .expect("PNG 像素写入失败");
    encoded
}

/// 写出含两种尺寸的 ICO：小尺寸放在目录前面，用来证明主帧选择不是简单取第 0 帧。
fn write_ico(path: &Path, small: u32, large: u32) -> Result<()> {
    let entries = [(small, png_blob(small, 11)), (large, png_blob(large, 200))];
    let mut file = fs::File::create(path)?;
    file.write_all(&0u16.to_le_bytes())?; // 保留
    file.write_all(&1u16.to_le_bytes())?; // 类型 1 = 图标
    file.write_all(&(entries.len() as u16).to_le_bytes())?;
    let directory_size = 6 + 16 * entries.len();
    let mut offset = directory_size as u32;
    for (size, blob) in &entries {
        // 256 在目录里写作 0，这是 ICO 的既有约定，不是本测试的自由发挥。
        let dimension = if *size >= 256 { 0u8 } else { *size as u8 };
        file.write_all(&[dimension, dimension, 0, 0])?;
        file.write_all(&1u16.to_le_bytes())?; // 平面数
        file.write_all(&32u16.to_le_bytes())?; // 位深
        file.write_all(&(blob.len() as u32).to_le_bytes())?;
        file.write_all(&offset.to_le_bytes())?;
        offset += blob.len() as u32;
    }
    for (_, blob) in &entries {
        file.write_all(blob)?;
    }
    Ok(())
}

fn tiff_short(value: u16) -> [u8; 2] {
    value.to_le_bytes()
}

fn tiff_long(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

/// 每页的种子按页码偏移，两页内容必然不同，"取第 0 页"这条断言才有区分度。
fn tiff_seed(page: usize) -> u32 {
    20 + page as u32 * 61
}

/// 写入端与断言端共用同一份像素公式。抄两遍公式迟早各自漂移，那时测试就不再是判据。
fn tiff_pixel(x: u32, y: u32, seed: u32) -> [u8; 3] {
    let red = (x * 11 + y * 3 + seed) & 0xff;
    let green = (x + y * 17 + seed) & 0xff;
    let blue = ((x * 5) ^ (y * 7) ^ seed) & 0xff;
    [red as u8, green as u8, blue as u8]
}

/// 手写小端无压缩 RGB TIFF。`pages` 传多组尺寸逐页串联 IFD，用于验证多页取首页；
/// `write_pixels` 为 false 时只写头部与 IFD、不落像素，用来构造"声明尺寸超限"这一类
/// 必须在分配前被预算挡住的用例——否则会先把上 GB 数据写进磁盘，测试自己就成了压力源。
fn write_tiff(path: &Path, sizes: &[(u32, u32)], write_pixels: bool) -> Result<()> {
    write_oriented_tiff(path, sizes, write_pixels, 1)
}

pub(crate) fn write_oriented_tiff(
    path: &Path,
    sizes: &[(u32, u32)],
    write_pixels: bool,
    code: u16,
) -> Result<()> {
    const IFD_BYTES: u32 = 2 + 12 * 11 + 4;
    let mut file = fs::File::create(path)?;
    file.write_all(b"II")?;
    file.write_all(&tiff_short(42))?;
    file.write_all(&tiff_long(8))?; // 首页 IFD 紧跟头部

    let mut cursor: u32 = 8;
    for (page, (width, height)) in sizes.iter().enumerate() {
        let samples_at = cursor + IFD_BYTES;
        let data_at = samples_at + 6;
        let data_len = width * height * 3;
        let payload = if write_pixels { data_len } else { 0 };
        let next_ifd = if page + 1 < sizes.len() {
            data_at + payload
        } else {
            0
        };

        file.write_all(&tiff_short(11))?;
        // 标签必须按编号升序，这是 TIFF 规范的要求；StripOffsets 是 273，284 是 PlanarConfiguration。
        let entries: [(u16, u16, u32, u32); 11] = [
            (256, 4, 1, *width),     // ImageWidth
            (257, 4, 1, *height),    // ImageLength
            (258, 3, 3, samples_at), // BitsPerSample，3 个 SHORT 放在外部
            (259, 3, 1, 1),          // Compression = 无压缩
            (262, 3, 1, 2),          // PhotometricInterpretation = RGB
            (273, 4, 1, data_at),    // StripOffsets
            (274, 3, 1, u32::from(code)),
            (277, 3, 1, 3),        // SamplesPerPixel
            (278, 4, 1, *height),  // RowsPerStrip
            (279, 4, 1, data_len), // StripByteCounts
            (284, 3, 1, 1),        // PlanarConfiguration = 交叠
        ];
        for (tag, field_type, count, value) in entries {
            file.write_all(&tiff_short(tag))?;
            file.write_all(&tiff_short(field_type))?;
            file.write_all(&tiff_long(count))?;
            file.write_all(&tiff_long(value))?;
        }
        file.write_all(&tiff_long(next_ifd))?;
        file.write_all(&tiff_short(8))?;
        file.write_all(&tiff_short(8))?;
        file.write_all(&tiff_short(8))?;

        if !write_pixels {
            break;
        }
        // 每页像素按页码偏移，保证两页内容不同，"取第 0 页"这条断言才有区分度。
        let seed = tiff_seed(page);
        for y in 0..*height {
            for x in 0..*width {
                file.write_all(&tiff_pixel(x, y, seed))?;
            }
        }
        cursor = next_ifd;
    }
    Ok(())
}

#[test]
fn new_format_extensions_are_browsable() {
    for extension in [
        "webp", "WEBP", "apng", "APNG", "ico", "ICO", "cur", "tif", "TIFF", "tiff", "avif", "heic",
        "heif", "cr2", "DNG", "JxL", "qoi", "tga", "svg",
    ] {
        let path = PathBuf::from(format!("image.{extension}"));
        assert!(is_supported_path(&path), "{extension} 应可浏览");
    }
    // 旧契约与"看得见但不能解码"的边界都要钉住：文本仍然拒绝。
    for extension in ["jpg", "jpeg", "png", "bmp", "gif"] {
        assert!(is_supported_path(&PathBuf::from(format!("a.{extension}"))));
    }
    for extension in ["txt", "exe", "cr2.exe", "pdf", "psd"] {
        assert!(
            !is_supported_path(&PathBuf::from(format!("a.{extension}"))),
            "{extension} 不应进入图片目录"
        );
    }
}

#[test]
fn ico_decodes_the_largest_frame_not_the_first() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("ico")?;
    let path = scratch.path("multi.ico");
    // 16 在前、64 在后：若仍取第 0 帧，宽度会是 16，这条断言就能失败。
    write_ico(&path, 16, 64)?;
    let image = decode(&path)?;
    assert_eq!(
        image.width, 64,
        "ICO 应取面积最大的帧，实际 {}",
        image.width
    );
    assert_eq!(image.height, 64);
    assert_eq!(image.pixels.len(), (64 * 64 * 4) as usize);
    // 图标不透明区域必须是满 Alpha，预乘后仍为 255，避免半透明误判成棋盘可透区。
    assert_eq!(image.pixels[3], 255);
    Ok(())
}

#[test]
fn tiff_single_page_pixels_survive_the_bgra_contract() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("tiff1")?;
    let path = scratch.path("one.tif");
    write_tiff(&path, &[(5, 4)], true)?;
    let image = decode(&path)?;
    assert_eq!((image.width, image.height), (5, 4));
    assert_eq!(image.stride, 5 * 4);
    // 生成公式的第一像素 RGB = (seed, seed, seed)，seed = 20；输出契约是 BGRA 预乘。
    assert_eq!(
        &image.pixels[..4],
        &[20, 20, 20, 255],
        "TIFF 首像素与写入不符"
    );
    // 行末像素应落在正确的行偏移上，stride 或行序错了会在这里露出来。
    let (x, y) = (4u32, 3u32);
    let index = (y * image.stride + x * 4) as usize;
    let [expect_r, expect_g, expect_b] = tiff_pixel(x, y, tiff_seed(0));
    assert_eq!(
        &image.pixels[index..index + 3],
        &[expect_b, expect_g, expect_r],
        "TIFF 右下角像素错位"
    );
    Ok(())
}

#[test]
fn multipage_tiff_uses_the_first_page() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("tifftwo")?;
    let path = scratch.path("two.tif");
    // 第 0 页比第 1 页小，若实现改成"取最大页"，这条就会红。
    write_tiff(&path, &[(4, 3), (9, 2)], true)?;
    let image = decode(&path)?;
    assert_eq!(
        (image.width, image.height),
        (4, 3),
        "多页 TIFF 应取首页，实际 {:?}",
        (image.width, image.height)
    );
    Ok(())
}

#[test]
fn webp_fixtures_decode_and_keep_transparency() -> Result<()> {
    let _com = ComMta::initialize()?;
    let lossy = PathBuf::from("tests/fixtures/formats-webp-lossy-32.webp");
    let lossless = PathBuf::from("tests/fixtures/formats-webp-lossless-alpha-16.webp");
    assert!(lossy.exists(), "缺少合成 WebP 夹具");
    assert!(lossless.exists(), "缺少合成 WebP 透明夹具");

    let opaque = decode(&lossy)?;
    assert_eq!((opaque.width, opaque.height), (32, 32));
    assert_eq!(
        opaque.pixels.iter().skip(3).step_by(4).copied().min(),
        Some(255),
        "有损 WebP 应全程不透明"
    );

    let alpha = decode(&lossless)?;
    assert_eq!((alpha.width, alpha.height), (16, 16));
    let transparent = alpha
        .pixels
        .iter()
        .skip(3)
        .step_by(4)
        .filter(|value| **value == 0)
        .count();
    assert!(
        transparent > 0,
        "无损 WebP 的透明条没有落到 alpha 0，棋盘透区语义无法验证"
    );
    // 预乘契约：alpha 0 的像素三通道必须也是 0，否则混合会把底色算进去。
    for chunk in alpha.pixels.as_chunks::<4>().0 {
        if chunk[3] == 0 {
            assert_eq!(&chunk[..3], &[0, 0, 0], "预乘 Alpha 不一致");
        }
    }
    Ok(())
}

/// 内置 WebP 解码必须在**分配之前**拒绝超预算的图，且拒绝类型可辨（`BudgetRejection`），
/// 而不是先把整幅位图撑出来再报错。这条也是变异判据：绕过 `checked_layout` 它就红。
///
/// 拒绝走一个小 helper 而不是 `expect_err`：变异体解码成功时，`expect_err` 会把整幅
/// `DecodedImage`（32×32×4 = 4096 字节加 Debug 嵌套）打进失败输出，把真正要说的那句话
/// 淹掉。这里只报尺寸与阶段名。
#[test]
fn builtin_webp_budget_rejection_happens_before_allocation() -> Result<()> {
    let _com = ComMta::initialize()?;
    let lossy = PathBuf::from("tests/fixtures/formats-webp-lossy-32.webp");
    let identity = super::SourceIdentity::read(&lossy)?;

    // 只报可读摘要的拒绝断言。
    let reject = |budget: super::ImageBudget, label: &str| {
        let stages = std::cell::RefCell::new(Vec::new());
        let result = super::decode_wic(
            &lossy,
            &identity,
            budget,
            |metric, _| stages.borrow_mut().push(metric),
            || true,
        );
        let stages = stages.into_inner();
        match result {
            Err(error) => {
                assert!(
                    error.is::<super::BudgetRejection>(),
                    "{label}：应是 BudgetRejection，实际 {error:#}"
                );
                (format!("{error:#}"), stages)
            }
            Ok(image) => panic!(
                "{label}：必须被拒，却解码成功 {}×{} stride={} pixels={} 字节，阶段 {stages:?}",
                image.width,
                image.height,
                image.stride,
                image.pixels.len()
            ),
        }
    };

    // 两条拒绝路径（边长、解码字节数）共用同一个内置函数，所以结构判据要在两边都成立；
    // 只在一边断言的话，"另一条路径提前分配了像素"这类缺陷测不出来。
    let cases = [
        (
            super::ImageBudget {
                max_dimension: 16,
                ..super::ImageBudget::default()
            },
            "max_dimension=16",
            "超过单张纹理边长上限",
        ),
        (
            super::ImageBudget {
                max_decoded_bytes: 4,
                ..super::ImageBudget::default()
            },
            "max_decoded_bytes=4",
            "超过当前单图 CPU 预算",
        ),
    ];
    for (budget, label, needle) in cases {
        let (text, stages) = reject(budget, label);
        assert!(
            text.contains(needle),
            "{label}：文案应点名「{needle}」，实际 {text}"
        );

        // 拒绝必须发生在像素分配之前：阶段里不许出现分配/取像素。
        assert!(
            !stages.iter().any(|metric| matches!(
                metric,
                crate::diagnostics::Metric::PixelAllocation
                    | crate::diagnostics::Metric::WicCopyPixels
            )),
            "{label}：拒绝前不该发生像素分配，实际阶段 {stages:?}"
        );

        // 总耗时恰好一条：外层 decode_wic_reserved 已经计了 ImageDecodeTotal，内置函数再计
        // 一次会让同一次解码留下两个"总耗时"样本（这个重复正是变异检验当场暴露出来的）。
        let totals = stages
            .iter()
            .filter(|metric| matches!(metric, crate::diagnostics::Metric::ImageDecodeTotal))
            .count();
        assert_eq!(
            totals, 1,
            "{label}：一次解码应恰好记一条 ImageDecodeTotal，实际 {totals} 条，阶段 {stages:?}"
        );
    }
    Ok(())
}

/// P6 收尾审阅 F1：`.webp` 拦截点必须认容器 magic 而不是只认扩展名。顶着 `.webp` 的 PNG
/// 字节流按 development.md 的政策"按内容解码"，走 WIC 内容嗅探路径解出来；修复前它被
/// 内置解码直接拒签，让本来能看的图退化成报错——这条就是钉住那个回退。
#[test]
fn mislabeled_webp_falls_back_to_content_sniffing() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("liar")?;
    // 最小合法 PNG：69 字节、1×1 不透明红，三段 CRC 由 zlib.crc32 现算——本机与 CI 的
    // WIC 都自带 PNG 解码器（无扩展依赖），回落必然可解。
    let png: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xF7, 0x03, 0x41, 0x43, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let liar = scratch.path("liar.webp");
    fs::write(&liar, &png)?;
    let decoded = decode(&liar).expect("错名 PNG 必须按内容解出来，而不是被 .webp 拦截点拒签");
    assert_eq!(
        (decoded.width, decoded.height),
        (1, 1),
        "解出的必须是那张 1×1"
    );
    // 回落成立的反证：真 RIFF/WEBP 容器仍走内置路径（无 WIC 对象），由
    // all_ten_webp_fixtures_decode_without_touching_wic 钉住；这里只验"错名不再误杀"。
    Ok(())
}

#[test]
fn undecodable_or_missing_codec_files_report_readable_chinese() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("bad")?;
    // 扩展名可浏览但内容不是任何 WIC 认识的容器：必须报错而不是 panic，也不能猜是缺组件。
    let fake_avif = scratch.path("broken.avif");
    fs::write(&fake_avif, b"not a real avif file at all")?;
    let error = decode(&fake_avif).expect_err("损坏的 AVIF 必须解码失败");
    let text = format!("{error:#}");
    assert!(text.contains("HRESULT"), "错误信息应保留原始码：{text}");
    assert!(
        text.chars()
            .any(|ch| ch as u32 >= 0x4e00 && ch as u32 <= 0x9fff),
        "错误信息应含中文说明：{text}"
    );

    // 空文件与只有一半的 WebP 同样只能失败，不能返回半张图。
    let empty = scratch.path("empty.webp");
    fs::write(&empty, b"")?;
    assert!(decode(&empty).is_err(), "空文件不应解码成功");
    let truncated = scratch.path("trunc.webp");
    fs::write(&truncated, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
    assert!(decode(&truncated).is_err(), "截断 WebP 不应解码成功");
    Ok(())
}

#[test]
fn declared_oversize_tiff_is_rejected_without_allocating() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("huge")?;
    let path = scratch.path("huge.tif");
    // 只声明超大尺寸、不写像素：预算必须在分配前挡住，不能先分配 2.3 GB。
    write_tiff(&path, &[(20000, 20000)], false)?;
    let error = decode(&path).expect_err("超过 16384 边长的 TIFF 必须被拒");
    let text = format!("{error:#}");
    assert!(
        text.contains("预算") || text.contains("尺寸") || text.contains("HRESULT"),
        "超大 TIFF 的提示应能指向原因：{text}"
    );
    Ok(())
}

/// 同 tick 起跑的用例各得独占目录：32 线程栅栏同刻放行调 `Scratch::new`，路径两两不同。
/// 判据先于修复演示过——本用例配旧裸墙钟公式（`create_dir_all`）会撞出共享目录（变异记录见提交说明）。
#[test]
fn scratch_dirs_are_exclusive_under_one_clock_tick() {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN scratch_dirs_are_exclusive_under_one_clock_tick\n",
    );
    const THREADS: usize = 32;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                Scratch::new("race").map(|scratch| scratch.0.clone())
            })
        })
        .collect();
    let paths: Vec<PathBuf> = handles
        .into_iter()
        .map(|h| h.join().unwrap().unwrap())
        .collect();
    let distinct: std::collections::HashSet<&PathBuf> = paths.iter().collect();
    assert_eq!(
        distinct.len(),
        paths.len(),
        "{} 个同刻申请的 Scratch 里出现共享目录",
        paths.len()
    );
}

// ---------------------------------------------------------------------------------------
// AVIF / HEIC：容器身份、系统 WIC 在场时的真实图案、缺组件时的文案形状（2026-12-19 goal4 T1）
// ---------------------------------------------------------------------------------------

/// 两份合成夹具（64x48，各不到 0.5 KB，由 `tests/fixtures/make_avif_heic.py` 产出并声明原创）。
const AVIF_FIXTURE: &str = "tests/fixtures/formats-avif-64x48.avif";
const HEIC_FIXTURE: &str = "tests/fixtures/formats-heic-64x48.heic";

/// 在字节串里找一个作为**盒类型**出现的四字符，返回盒类型字段的起始偏移。
///
/// 判据不只是"这四个字节出现过"：`mdat`/`idat` 之后是压缩位流，四字符可能在里面偶然成形。
/// 所以要求前 4 字节能当作盒长度解释（>= 8 且不越过文件尾），才认定这是一次类型字段命中。
fn box_offset(bytes: &[u8], fourcc: &[u8; 4]) -> Option<usize> {
    (4..bytes.len().saturating_sub(4)).find(|&index| {
        if &bytes[index..index + 4] != fourcc {
            return false;
        }
        let size = u32::from_be_bytes([
            bytes[index - 4],
            bytes[index - 3],
            bytes[index - 2],
            bytes[index - 1],
        ]) as usize;
        size >= 8 && index + size <= bytes.len()
    })
}

/// 容器身份：不碰任何解码器就能核对的那一半。
///
/// 这条钉的是"仓库里的确是 AVIF 与 HEVC 编码的 HEIC"，而不是"本机解得开"——后者随系统组件
/// 变化，归到 `avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`。
#[test]
fn avif_and_heic_fixtures_declare_their_own_containers() {
    struct Case {
        file: &'static str,
        major: &'static [u8; 4],
        codec: &'static [u8; 4],
        foreign: &'static [u8; 4],
    }
    let cases = [
        Case {
            file: AVIF_FIXTURE,
            major: b"avif",
            codec: b"av01",
            foreign: b"hvcC",
        },
        Case {
            file: HEIC_FIXTURE,
            major: b"heic",
            codec: b"hvcC",
            foreign: b"av01",
        },
    ];
    for case in cases {
        let bytes = match fs::read(case.file) {
            Ok(bytes) => bytes,
            Err(error) => panic!(
                "{} 夹具读不出来（先跑 tests/fixtures/make_avif_heic.py --write）：{error}",
                case.file
            ),
        };
        assert!(bytes.len() > 28, "{} 过小：{} 字节", case.file, bytes.len());
        assert_eq!(&bytes[4..8], b"ftyp", "{} 开头不是 ftyp 盒", case.file);
        let ftyp_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        assert!(
            ftyp_size >= 16 && ftyp_size <= bytes.len(),
            "{} 的 ftyp 长度 {} 不合理",
            case.file,
            ftyp_size
        );
        // ftyp 布局：size(4) 'ftyp'(4) major(4) minor_version(4) compatible_brands*。
        // 那 4 字节 minor_version 通常是全 0，把它当品牌读会整体错一位——生成脚本侧初版就错过，
        // 于是"改品牌应红"的自测也跟着瞎，所以这里连偏移一起写死并另测。
        assert_eq!(
            &bytes[8..12],
            case.major,
            "{} 的 major brand 不是 {}",
            case.file,
            String::from_utf8_lossy(case.major)
        );
        let compatible: Vec<[u8; 4]> = (16..ftyp_size)
            .step_by(4)
            .map(|index| {
                [
                    bytes[index],
                    bytes[index + 1],
                    bytes[index + 2],
                    bytes[index + 3],
                ]
            })
            .collect();
        assert!(
            compatible.iter().any(|brand| brand == case.major),
            "{} 的 compatible brands {compatible:?} 里没有 {}",
            case.file,
            String::from_utf8_lossy(case.major)
        );
        let header_end = box_offset(&bytes, b"idat")
            .or_else(|| box_offset(&bytes, b"mdat"))
            .unwrap_or(bytes.len());
        assert!(header_end > 8, "{} 的头部区间为空", case.file);
        assert!(
            bytes[..header_end]
                .windows(4)
                .any(|word| word == case.codec),
            "{} 的属性区缺编码配置盒 {}",
            case.file,
            String::from_utf8_lossy(case.codec)
        );
        assert!(
            !bytes[..header_end]
                .windows(4)
                .any(|word| word == case.foreign),
            "{} 的属性区同时出现另一条编码路径 {}",
            case.file,
            String::from_utf8_lossy(case.foreign)
        );
        // HEVC 按编码块取整：ispe 可以报比可见区大的高度，但那必须有 clean aperture 兜着。
        let ispe_index =
            box_offset(&bytes, b"ispe").unwrap_or_else(|| panic!("{} 没有 ispe 盒", case.file));
        assert_eq!(
            u32::from_be_bytes([
                bytes[ispe_index - 4],
                bytes[ispe_index - 3],
                bytes[ispe_index - 2],
                bytes[ispe_index - 1]
            ]),
            20,
            "{} 的 ispe 盒长应为 20（size+type+version/flags+两维）",
            case.file
        );
        let coded_height = u32::from_be_bytes([
            bytes[ispe_index + 12],
            bytes[ispe_index + 13],
            bytes[ispe_index + 14],
            bytes[ispe_index + 15],
        ]);
        if coded_height != 48 {
            assert_eq!(
                case.file, HEIC_FIXTURE,
                "{} 的 ispe 高度 {coded_height} 既不等于可见高度，也不是 HEVC 取整的场景",
                case.file
            );
            assert!(
                box_offset(&bytes, b"clap").is_some(),
                "{HEIC_FIXTURE} 的编码面高度 {coded_height} 与可见高度 48 不同，却没有 clap 盒解释裁剪"
            );
        }
    }
}

/// 按 BGRA 求一个矩形区间的通道均值。有损解码不许逐字节比，但可以比区域关系。
fn channel_mean(
    image: &super::DecodedImage,
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
    channel: usize,
) -> f64 {
    let mut total = 0u64;
    let mut count = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let offset = (y * image.stride) as usize + (x as usize) * 4 + channel;
            total += u64::from(image.pixels[offset]);
            count += 1;
        }
    }
    total as f64 / count as f64
}

/// 走产品自己的解码入口：要么交出那张认得出的图，要么把缺的组件点名，两者之外的形状都算回归。
///
/// 三个通道各管一件事，一类错只会红在一处：
/// * R 管左右（x < 32 亮、否则暗）——被水平镜像就会红；
/// * G 管上下（y < 24 亮、否则暗）——被垂直翻转就会红；
/// * B 管沿 x 递增的渐变——被换轴（转置）就会红，纵向读不出单调性。
///
/// 失败分支同样有牙：必须落在 `wic_open_hint` 认得的两个类别里（缺组件的两个码，或组件初始化
/// 失败那一个码）、带原始 HRESULT、含中文。若有人把 AVIF/HEIC 从 `is_supported_path` 摘掉，文案会变成"不支持的图片扩展名"，
/// 这条当场红——分发一改文档就说谎，正是本轮要防的形状。
#[test]
fn avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec() -> Result<()> {
    let _com = ComMta::initialize()?;
    let mut decoded = Vec::new();
    let mut degraded = Vec::new();
    for file in [AVIF_FIXTURE, HEIC_FIXTURE] {
        let path = Path::new(file);
        assert!(
            is_supported_path(path),
            "{file} 应当仍可浏览（is_supported_path 里把扩展名摘掉了？）"
        );
        match decode(path) {
            Ok(image) => {
                assert_eq!(
                    (image.width, image.height),
                    (64, 48),
                    "{file} 解出的尺寸不对"
                );
                assert_eq!(image.stride, 64 * 4, "{file} 的 stride 不是紧凑 BGRA");
                assert_eq!(
                    image.pixels.len(),
                    (image.stride * image.height) as usize,
                    "{file} 的缓冲长度与 stride*height 不符"
                );
                // 缓冲是 BGRA（`GUID_WICPixelFormat32bppPBGRA`）：字节序 B=0、G=1、R=2、A=3。
                // 夹具公式里 R 管左右、G 管上下、B 管横向渐变，所以取字节序的 2/1/0。
                let left_r = channel_mean(&image, 0, 32, 0, 48, 2);
                let right_r = channel_mean(&image, 32, 64, 0, 48, 2);
                let top_g = channel_mean(&image, 0, 64, 0, 24, 1);
                let bottom_g = channel_mean(&image, 0, 64, 24, 48, 1);
                let left_b = channel_mean(&image, 0, 8, 0, 48, 0);
                let right_b = channel_mean(&image, 56, 64, 0, 48, 0);
                assert!(
                    left_r > 200.0,
                    "{file} 左半 R 均值应接近 255，实际 {left_r:.1}"
                );
                assert!(
                    right_r < 110.0,
                    "{file} 右半 R 均值应接近 20，实际 {right_r:.1}（左右换过、镜像失效或通道序错？）"
                );
                assert!(
                    top_g > 200.0,
                    "{file} 上半 G 均值应接近 255，实际 {top_g:.1}"
                );
                assert!(
                    bottom_g < 110.0,
                    "{file} 下半 G 均值应接近 40，实际 {bottom_g:.1}（上下被翻过？）"
                );
                assert!(
                    left_b < 80.0,
                    "{file} 左端 B 应接近 0，实际 {left_b:.1}（横向渐变方向反了？）"
                );
                assert!(
                    right_b > 160.0,
                    "{file} 右端 B 应接近 252，实际 {right_b:.1}（被转置的话这里读不出单调性）"
                );
                for y in 0..image.height {
                    for x in 0..image.width {
                        let offset = (y * image.stride) as usize + (x as usize) * 4 + 3;
                        assert_eq!(
                            image.pixels[offset], 255,
                            "{file} 在 ({x},{y}) 的 alpha 不该被改动"
                        );
                    }
                }
                decoded.push(file);
            }
            Err(error) => {
                // 失败只接受两种**被实测到**的形状，第三种一律算回归：
                // ① 系统根本没有认领该容器的组件：`WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50`
                //    或 `REGDB_E_CLASSNOTREG 0x80040154`，`wic_open_hint` 把这两个码归到
                //    "系统缺少解码该图片格式的组件"，文案会点名要装的组件。
                // ② 组件位子在但起不来：`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B`。
                //    GitHub CI 的 windows-latest 镜像（没装 HEIF/AVIF 商店包）实测就是这个码——
                //    `image::tests` 记的 WebP 缺组件也是同一个码。`wic_open_hint` 给它单独一句
                //    "解码组件未能启动"（并给安装或重装的行动），不并进①那一类：按 SDK 语义这个
                //    码是初始化失败，装了组件起不来也回它，本机装了组件走不到那条分支，
                //    没有证据把原因锁死成"没装"。见该函数注释。
                // 两种都必须带原始 HRESULT、都有中文、都不能是分发层的"不支持的图片扩展名"。
                let text = format!("{error:#}");
                let names_component = text.contains("系统缺少解码该图片格式的组件")
                    || text.contains("Missing system codec");
                let init_failure = text.contains("0x88982F8B");
                assert!(
                    names_component || init_failure,
                    "{file} 的失败应落在\"缺组件\"或\"组件初始化失败\"这两种已实测形状之一，实际文案：{text}"
                );
                assert!(
                    text.contains("HRESULT"),
                    "缺组件的文案必须保留原始 HRESULT：{text}"
                );
                assert!(
                    !text.contains("不支持的图片扩展名"),
                    "{file} 不该在扩展名分发处就被挡掉：{text}"
                );
                assert!(
                    text.chars()
                        .any(|ch| (0x4e00..=0x9fff).contains(&(ch as u32))),
                    "失败文案要含中文说明：{text}"
                );
                println!(
                    "DEGRADED {file} 形状={}",
                    if init_failure && !names_component {
                        "COMPONENTINITIALIZEFAILURE 0x88982F8B"
                    } else {
                        "COMPONENTNOTFOUND-class"
                    }
                );
                degraded.push(file);
            }
        }
    }
    println!(
        "WIC-OUTCOME decoded={} degraded={}",
        decoded.join(","),
        degraded.join(",")
    );
    Ok(())
}

/// 把 `windows_core::GUID` 写成标准的 `{8-4-4-4-12}` 文本，便于与 SDK 头文件对字。
fn guid_text(guid: &windows::core::GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

/// 读 WIC 的两趟式宽字符串属性（`GetFriendlyName` / `GetVersion` 那一类）。
///
/// 不用"先传空切片问长度"那一趟：实测 2026-12-19 本机该组件在第一趟既不写长度也不给可判定的
/// 错误码（`needed` 保持 0），于是友好名被读成 None——那会被误报成"这个组件没有名字"。
/// 改成给定容量逐档放大（256/1024/4096 字符），只在 `Ok` 且真写出字符时收结果。
fn wic_wide_property(
    read: impl Fn(&mut [u16], *mut u32) -> windows::core::Result<()>,
) -> Option<String> {
    for capacity in [256u32, 1024, 4096] {
        let mut buffer = vec![0u16; capacity as usize];
        let mut written = 0u32;
        if read(&mut buffer, &mut written).is_ok() && written > 0 {
            let take = (written as usize).min(buffer.len());
            return Some(
                String::from_utf16_lossy(&buffer[..take])
                    .trim_end_matches('\u{0}')
                    .to_string(),
            );
        }
    }
    None
}

/// T1 取证探针，2026-12-19 起是门禁的第 24 步（`probe-avif-heic-wic-codec`）。
///
/// 回答"这台机器上 AVIF/HEIC 到底是谁在解、解成什么"：逐样本打印
/// `CreateDecoderFromFilename` 的原始结果、容器 GUID、解码器 CLSID 与厂商 GUID、友好名与版本、
/// 帧数、首帧尺寸与原生像素 GUID。样本可用 `PIXSTRIDE_WIC_SAMPLES` 追加（分号分隔路径），
/// 默认只跑仓库里那两份夹具，打印只用相对名，不落绝对路径。
///
/// 纳进门禁后它不再允许空转，所以两条形状都被钉住：
/// - **解得开**：必须同时交出解码器身份（CLSID + 非空友好名）与首帧几何，且仓库夹具的首帧
///   必须是可见尺寸 `64x48`（编码面是 64x64，靠 `clap` 裁）。
/// - **缺组件**：失败码必须落在 `wic_open_failure_shape` 认账的三种之内，第四种当场报错。
///   GitHub 的 `windows-latest` 没装 HEIF/AVIF 商店包，CI 上走的就是这一条，因此这一步
///   在 CI 上不假红；那张表本身由默认用例 `avif_heic_failure_codes_map_to_recorded_shapes`
///   守着，CI 每轮都跑。
///
/// 门禁核对的打印字段：`WIC-CODEC-PROBE samples=2`、两条 `SAMPLE formats-*-64x48.* open=`。
///
/// 复跑：
/// `cargo test --locked --release -- --exact --nocapture image::formats_tests::release_avif_heic_wic_codec_probe`
#[test]
#[ignore = "取证探针：读数随系统 WIC 组件变化；门禁只认两种已实测形状"]
fn release_avif_heic_wic_codec_probe() -> Result<()> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnLoad;
    use windows::core::PCWSTR;

    let _com = ComMta::initialize()?;
    let factory = super::wic_factory()?;
    let mut samples: Vec<String> = vec![AVIF_FIXTURE.to_string(), HEIC_FIXTURE.to_string()];
    if let Ok(extra) = std::env::var("PIXSTRIDE_WIC_SAMPLES") {
        samples.extend(
            extra
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string),
        );
    }
    let mut decoded = 0usize;
    let mut missing = 0usize;
    for sample in &samples {
        let path = Path::new(sample);
        let label = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?");
        // 身份与几何的硬判据只管仓库自己那两份夹具（尺寸是确定的）。`PIXSTRIDE_WIC_SAMPLES`
        // 追加的私人样本仍然走同一张失败码表，但它的期望几何不由本仓库声称。
        let repo_fixture = matches!(label, "formats-avif-64x48.avif" | "formats-heic-64x48.heic");
        let mut identity = false;
        let mut geometry = false;
        let wide = super::wide_nul(path);
        // SAFETY: wide 以 NUL 结尾且在调用期间有效；factory 由当前 MTA 线程持有。
        let opened = unsafe {
            factory.CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
        };
        let decoder = match opened {
            Ok(decoder) => decoder,
            Err(error) => {
                let code = error.code().0 as u32;
                // 失败只接受三种已认账的形状（见 `wic_open_failure_shape` 的表），第四种当场报错。
                // 这条分支在 GitHub 的 `windows-latest` 上必然被走到——镜像没装 HEIF/AVIF 商店包。
                let Some(shape) = wic_open_failure_shape(code) else {
                    panic!(
                        "样本 {label} 打开失败于未认账的 HRESULT 0x{code:08X}。已认账的三种是 \
                         component-not-found / class-not-registered / component-initialize-failure；\
                         出现第四个码要先补这张表并给出处，不能当成\u{201c}这台机器没装组件\u{201d}放过去"
                    );
                };
                println!("SAMPLE {label} open=FAILED HRESULT 0x{code:08X} shape={shape}");
                missing += 1;
                continue;
            }
        };
        // SAFETY: decoder 有效，以下全是只读查询。
        let container = unsafe { decoder.GetContainerFormat() };
        let frames = unsafe { decoder.GetFrameCount() };
        let info = unsafe { decoder.GetDecoderInfo() };
        println!(
            "SAMPLE {label} open=OK container={} frames={}",
            container
                .map(|value| guid_text(&value))
                .unwrap_or_else(|_| "?".to_string()),
            frames.unwrap_or(0),
        );
        if let Ok(info) = info {
            let clsid = unsafe { info.GetCLSID() };
            // 先记下成不成功：下面的 `map` 会把 `clsid` 消费掉。
            let clsid_result = clsid.is_ok();
            let vendor = unsafe { info.GetVendorGUID() };
            let friendly =
                wic_wide_property(|buffer, actual| unsafe { info.GetFriendlyName(buffer, actual) });
            let version =
                wic_wide_property(|buffer, actual| unsafe { info.GetVersion(buffer, actual) });
            println!(
                "  CLSID={} vendor={}",
                clsid
                    .map(|value| guid_text(&value))
                    .unwrap_or("?".to_string()),
                vendor
                    .map(|value| guid_text(&value))
                    .unwrap_or("?".to_string()),
            );
            println!("  friendly={friendly:?} version={version:?}");
            if repo_fixture {
                assert!(
                    clsid_result && friendly.as_deref().is_some_and(|name| !name.is_empty()),
                    "样本 {label} 解得开却没交出解码器身份（CLSID 或友好名为空），\
                     取证读数不完整，这条步就退化成\u{201c}能开就算\u{201d}"
                );
                identity = true;
            }
        }
        assert!(
            !repo_fixture || identity,
            "样本 {label} 拿到了 decoder 却没走进解码器信息分支（GetDecoderInfo 失败），\
             等于这条步没记到任何解码器身份"
        );
        if let Ok(frame) = unsafe { decoder.GetFrame(0) } {
            let mut width = 0u32;
            let mut height = 0u32;
            // SAFETY: frame 在本块内有效，两个输出槽是 u32。
            let sized = unsafe { frame.GetSize(&mut width, &mut height) };
            let pixel_format = unsafe { frame.GetPixelFormat() };
            if sized.is_ok() {
                println!(
                    "  frame0 = {width}x{height} pixelformat={}",
                    pixel_format
                        .map(|value| guid_text(&value))
                        .unwrap_or("?".to_string())
                );
                if repo_fixture {
                    // 夹具的可见区是靠 ISOBMFF 的 `clap` 从 64x64 的 HEVC 编码面裁出来的，
                    // 本机实测 WIC 交回 64x48。读出 64x64 就说明这一步拿的是编码面而不是可见面，
                    // 那正是产品侧要处理、而本探针要盯住的区别。
                    assert_eq!(
                        (width, height),
                        (64, 48),
                        "样本 {label} 的首帧几何是 {width}x{height}，不是夹具声称的 64x48"
                    );
                    geometry = true;
                }
            }
        }
        assert!(
            !repo_fixture || geometry,
            "样本 {label} 解得开但没交出首帧几何（GetFrame(0) 或 GetSize 失败），\
             这条取证步没有可比对象"
        );
        decoded += 1;
    }
    assert_eq!(
        decoded + missing,
        samples.len(),
        "每个样本必须落到\u{201c}解得开\u{201d}或\u{201c}按认账码缺组件\u{201d}两格之一，不得静默丢弃"
    );
    println!(
        "WIC-CODEC-PROBE samples={} decoded={} missing_codec={}",
        samples.len(),
        decoded,
        missing
    );
    Ok(())
}

/// `CreateDecoderFromFilename` 的失败码 → 已认账的形状名；表外一律返回 `None`（= 回归）。
///
/// 写成纯函数的理由有两条，都与把它纳进门禁有关：
/// 1. GitHub 的 `windows-latest` 镜像不装 HEIF/AVIF 商店包，探针在那边**必然**走失败分支。
///    分支若直接 `continue`，这一步就退化成空转；若一概报错，CI 就假红。只认账实测过的码，
///    第三种形状才算回归——这与 `avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`
///    在默认套件里用的口径一致，但那张表只认**产品文案**，这里认的是**裸码**。
/// 2. 表本身要能在 CI 上被跑到。下面 `avif_heic_failure_codes_map_to_recorded_shapes` 就是干这件事的。
///
/// 三个码的出处：`0x88982F50` `WINCODEC_ERR_COMPONENTNOTFOUND`、
/// `0x80040154` `REGDB_E_CLASSNOTREG`、`0x88982F8B`
/// `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`（SDK `winerror.h`；CI 实测回第三个码，
/// 台账 goal4 T1 与 `image::wic_open_hint` 都记过）。
///
/// 认账的是**WIC 交出哪个码**，不是「这台机器装没装组件」。本机实测：把一段垃圾字节命名成
/// `bogus.avif` 交给同一个 `CreateDecoderFromFilename`，回的也是 `0x88982F50`——容器识别不出来
/// 时 WIC 给的是同一个码（证据 `run-bogus-sample.txt`，`SAMPLE bogus.avif open=FAILED
/// HRESULT 0x88982F50 shape=component-not-found`）。所以这张表只能用来把「已见过的失败形状」
/// 与「没见过的失败形状」分开，不能反过来用失败码断言安装状态。
fn wic_open_failure_shape(code: u32) -> Option<&'static str> {
    match code {
        0x8898_2F50 => Some("component-not-found"),
        0x8004_0154 => Some("class-not-registered"),
        0x8898_2F8B => Some("component-initialize-failure"),
        _ => None,
    }
}

/// 失败码表的默认用例：这条在 CI 上每次都跑，是那张认账表唯一的常规守卫。
/// 反面对照（表外的码必须回 `None`）与正面同样重要——把任何失败都认成"缺组件"，
/// 纳管进门禁的那一步就永远不会红。
#[test]
fn avif_heic_failure_codes_map_to_recorded_shapes() {
    assert_eq!(
        wic_open_failure_shape(0x8898_2F50),
        Some("component-not-found")
    );
    assert_eq!(
        wic_open_failure_shape(0x8004_0154),
        Some("class-not-registered")
    );
    assert_eq!(
        wic_open_failure_shape(0x8898_2F8B),
        Some("component-initialize-failure")
    );
    // 表外：E_UNEXPECTED、成功码、以及 WIC 族里没被认账的邻居码。
    assert_eq!(wic_open_failure_shape(0x8000_4005), None);
    assert_eq!(wic_open_failure_shape(0x0000_0000), None);
    assert_eq!(wic_open_failure_shape(0x8898_2F61), None);
    assert_eq!(wic_open_failure_shape(0x887A_0005), None);
}

#[test]
fn tiff_large_directory_keeps_decodable_wic_pixels() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("tiff-many-tags")?;
    let path = scratch.path("many.tif");
    write_tiff(&path, &[(5, 4)], true)?;
    let mut bytes = fs::read(&path)?;
    // 将目录复制到像素之后并补齐私有标签，原有外部数据偏移仍然有效。
    let offset = u32::try_from(bytes.len())?;
    bytes[4..8].copy_from_slice(&offset.to_le_bytes());
    bytes.extend(513u16.to_le_bytes());
    bytes.extend_from_within(10..10 + 11 * 12);
    for tag in 40000u16..40502 {
        bytes.extend(tag.to_le_bytes());
        bytes.extend(3u16.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
    }
    bytes.extend(0u32.to_le_bytes());
    fs::write(&path, bytes)?;
    assert!(crate::large::stream::inspect(&path).is_err());
    let image = decode(&path)?;
    assert_eq!((image.width, image.height), (5, 4));
    assert_eq!(&image.pixels[4..8], &[17, 21, 31, 255]);
    Ok(())
}

/// 生成 BigTIFF，行数据按条带或 16×16 瓦片排列，边缘瓦片也写满。
pub(crate) fn write_bigtiff(
    path: &Path,
    width: u32,
    height: u32,
    big_endian: bool,
    tiled: bool,
    deflate: bool,
) -> Result<()> {
    use flate2::{Compression, write::ZlibEncoder};
    let number = |v: u64, n: usize| {
        if big_endian {
            v.to_be_bytes()[8 - n..].to_vec()
        } else {
            v.to_le_bytes()[..n].to_vec()
        }
    };
    let mut bytes = if big_endian {
        b"MM".to_vec()
    } else {
        b"II".to_vec()
    };
    bytes.extend(number(43, 2));
    bytes.extend(number(8, 2));
    bytes.extend([0; 2]);
    bytes.extend(number(16, 8));
    let (cw, ch) = if tiled { (16, 16) } else { (width, 3) };
    let mut chunks = Vec::new();
    for j in 0..height.div_ceil(ch) {
        for i in 0..width.div_ceil(cw) {
            let mut raw = Vec::new();
            for y in j * ch..(j + 1) * ch {
                if y >= height && !tiled {
                    break;
                }
                for x in i * cw..(i + 1) * cw {
                    raw.extend(tiff_pixel(x, y, 20));
                }
            }
            if deflate {
                let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
                encoder.write_all(&raw)?;
                raw = encoder.finish()?;
            }
            chunks.push(raw);
        }
    }
    let count = chunks.len() as u64;
    let tags = if tiled { 11 } else { 10 };
    let table_end = 16 + 8 + tags * 20 + 8;
    let mut offset = table_end + if count > 1 { count * 16 } else { 0 };
    let mut offsets = Vec::new();
    for chunk in &chunks {
        offsets.push(offset);
        offset += chunk.len() as u64;
    }
    let starts = if count == 1 { offsets[0] } else { table_end };
    let lengths = if count == 1 {
        chunks[0].len() as u64
    } else {
        table_end + count * 8
    };
    let mut entries = vec![
        (256, 4, 1, width as u64),
        (257, 4, 1, height as u64),
        (258, 3, 3, 8),
        (259, 3, 1, if deflate { 8 } else { 1 }),
        (262, 3, 1, 2),
        (274, 3, 1, 6),
        (277, 3, 1, 3),
    ];
    if tiled {
        entries.extend([
            (322, 4, 1, 16),
            (323, 4, 1, 16),
            (324, 16, count, starts),
            (325, 16, count, lengths),
        ]);
    } else {
        entries.extend([
            (273, 16, count, starts),
            (278, 4, 1, ch as u64),
            (279, 16, count, lengths),
        ]);
    }
    entries.sort_unstable();
    bytes.extend(number(tags, 8));
    for (tag, kind, n, value) in entries {
        bytes.extend(number(tag, 2));
        bytes.extend(number(kind, 2));
        bytes.extend(number(n, 8));
        let mut data = match kind {
            3 => number(value, 2).repeat(n as usize),
            4 => number(value, 4),
            _ => number(value, 8),
        };
        data.resize(8, 0);
        bytes.extend(data);
    }
    bytes.extend([0; 8]);
    if count > 1 {
        for offset in offsets {
            bytes.extend(number(offset, 8));
        }
        for chunk in &chunks {
            bytes.extend(number(chunk.len() as u64, 8));
        }
    }
    for chunk in chunks {
        bytes.extend(chunk);
    }
    fs::write(path, bytes)?;
    Ok(())
}

#[test]
fn bigtiff_pixels_match_for_both_byte_orders_strips_and_tiles() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("big-tiff")?;
    let path = scratch.path("big.tiff");
    for big_endian in [false, true] {
        for tiled in [false, true] {
            for deflate in [false, true] {
                write_bigtiff(&path, 21, 17, big_endian, tiled, deflate)?;
                let image = decode(&path)?;
                assert_eq!((image.width, image.height), (17, 21));
                for y in 0..17 {
                    for x in 0..21 {
                        let [r, g, b] = tiff_pixel(x, y, 20);
                        let at = ((x * 17 + 16 - y) * 4) as usize;
                        assert_eq!(&image.pixels[at..at + 4], &[b, g, r, 255]);
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn bigtiff_rejects_truncation_and_out_of_range_long8_offsets() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("big-tiff-invalid")?;
    let path = scratch.path("bad.tif");
    write_bigtiff(&path, 4, 2, false, false, false)?;
    let mut bytes = fs::read(&path)?;
    fs::write(&path, &bytes[..bytes.len() - 1])?;
    assert!(decode(&path).is_err());
    bytes[24 + 5 * 20 + 12..24 + 6 * 20].copy_from_slice(&u64::MAX.to_le_bytes());
    fs::write(&path, bytes)?;
    assert!(decode(&path).is_err());
    Ok(())
}

#[test]
fn qoi_browses_rgb_and_rgba_with_exact_pixels() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN qoi_browses_rgb_and_rgba_with_exact_pixels\n",
    );
    let scratch = Scratch::new("qoi")?;
    let rgb = scratch.path("1.qoi");
    let rgba = scratch.path("2.QOI");
    fs::write(&rgb, qoi::encode_to_vec([231, 122, 18, 30, 53, 171], 2, 1)?)?;
    fs::write(
        &rgba,
        qoi::encode_to_vec([201, 91, 37, 128, 30, 53, 171, 0], 1, 2)?,
    )?;
    let directory = super::navigation::ImageDirectory::scan(&scratch.0, &rgb)?;
    assert_eq!(directory.files, [rgb.clone(), rgba.clone()]);

    let image = decode(&directory.files[directory.selected])?;
    assert_eq!((image.width, image.height, image.stride), (2, 1, 8));
    assert_eq!(image.pixels, [18, 122, 231, 255, 171, 53, 30, 255]);
    let image = decode(&rgba)?;
    assert_eq!((image.width, image.height, image.stride), (1, 2, 4));
    assert_eq!(image.pixels, [19, 46, 101, 128, 0, 0, 0, 0]);
    Ok(())
}

#[test]
fn qoi_rejects_truncated_corrupt_and_oversized_data() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN qoi_rejects_truncated_corrupt_and_oversized_data\n",
    );
    let scratch = Scratch::new("qoi-invalid")?;
    let path = scratch.path("invalid.qoi");
    let complete = qoi::encode_to_vec([80, 30, 60, 128], 1, 1)?;
    for end in 4..complete.len() {
        fs::write(&path, &complete[..end])?;
        let _ = writeln!(std::io::stderr(), "TRACE qoi decode {end}");
        assert!(decode(&path).is_err(), "意外接受了 {end} 字节的 QOI");
    }

    let mut corrupt = complete.clone();
    corrupt[12] = 5;
    fs::write(&path, &corrupt)?;
    assert!(decode(&path).is_err());

    let mut oversized = complete;
    oversized[4..8].copy_from_slice(&32_768u32.to_be_bytes());
    fs::write(&path, &oversized)?;
    let identity = super::SourceIdentity::read(&path)?;
    let error = super::decode_wic_reserved(
        &path,
        &identity,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
        &mut |_| panic!("QOI 尺寸检查必须在像素分配前运行"),
    )
    .expect_err("QOI 超限尺寸");
    assert!(matches!(
        error.downcast_ref::<super::BudgetRejection>(),
        Some(super::BudgetRejection::Dimension { .. })
    ));
    Ok(())
}

fn tga_header(kind: u8, width: u16, height: u16, depth: u8, descriptor: u8) -> Vec<u8> {
    let mut bytes = vec![0; 18];
    bytes[2] = kind;
    bytes[12..14].copy_from_slice(&width.to_le_bytes());
    bytes[14..16].copy_from_slice(&height.to_le_bytes());
    bytes[16..18].copy_from_slice(&[depth, descriptor]);
    bytes
}

#[test]
fn tga_browses_original_rle_gray_and_palette_pixels() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN tga_browses_original_rle_gray_and_palette_pixels\n",
    );
    let scratch = Scratch::new("tga")?;
    let path = scratch.path("image.TGA");
    for descriptor in [0, 16, 32, 48] {
        let source = [
            [5, 7, 9, 255],
            [11, 13, 15, 255],
            [17, 19, 21, 255],
            [23, 25, 27, 255],
        ];
        let mut file = tga_header(2, 2, 2, 24, descriptor);
        for i in 0..4 {
            let index = i
                ^ (if descriptor & 32 == 0 { 2 } else { 0 })
                ^ (if descriptor & 16 != 0 { 1 } else { 0 });
            file.extend_from_slice(&source[index][..3]);
        }
        fs::write(&path, file)?;
        let directory = super::navigation::ImageDirectory::scan(&scratch.0, &path)?;
        let image = decode(&directory.files[directory.selected])?;
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(image.pixels, source.concat());
    }

    let mut rle = tga_header(10, 3, 1, 32, 40);
    rle.extend_from_slice(&[0x81, 200, 120, 40, 128, 0x00, 10, 20, 30, 255]);
    fs::write(&path, rle)?;
    assert_eq!(
        decode(&path)?.pixels,
        [100, 60, 20, 128, 100, 60, 20, 128, 10, 20, 30, 255]
    );

    let mut gray = tga_header(3, 2, 1, 16, 40);
    gray.extend_from_slice(&[200, 128, 60, 255]);
    fs::write(&path, gray)?;
    assert_eq!(decode(&path)?.pixels, [100, 100, 100, 128, 60, 60, 60, 255]);

    let mut palette = tga_header(1, 2, 1, 8, 32);
    palette[1..8].copy_from_slice(&[1, 1, 4, 0, 2, 0, 16]);
    palette.extend_from_slice(&[0x00, 0x7c, 0x1f, 0x00, 5, 4]);
    fs::write(&path, palette)?;
    assert_eq!(decode(&path)?.pixels, [255, 0, 0, 255, 0, 0, 255, 255]);
    Ok(())
}

#[test]
fn tga_rejects_truncation_bad_packets_and_oversized_dimensions() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN tga_rejects_truncation_bad_packets_and_oversized_dimensions\n",
    );
    let _com = std::env::var_os("PIXSTRIDE_DIAG_OWN_MTA")
        .map(|_| ComMta::initialize())
        .transpose()?;
    let scratch = Scratch::new("tga-invalid")?;
    let path = scratch.path("invalid.tga");
    let mut complete = tga_header(10, 2, 1, 24, 32);
    complete.extend_from_slice(&[0x81, 100, 60, 20]);
    for end in 0..complete.len() {
        fs::write(&path, &complete[..end])?;
        let _ = writeln!(std::io::stderr(), "ENTER tga {end}");
        assert!(decode(&path).is_err());
        let cached = super::WIC_FACTORY.with(|slot| slot.borrow().is_some());
        let _ = writeln!(std::io::stderr(), "LEAVE tga {end} cached={cached}");
    }
    complete[18] = 0x82;
    fs::write(&path, &complete)?;
    assert!(decode(&path).is_err());
    fs::write(&path, tga_header(2, u16::MAX, 1, 24, 32))?;
    let error = decode(&path).expect_err("TGA 超限尺寸");
    assert!(error.downcast_ref::<super::BudgetRejection>().is_some());
    let _ = writeln!(std::io::stderr(), "DONE tga assertions");
    Ok(())
}

#[test]
fn svg_browses_and_rasterizes_exact_premultiplied_pixels() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN svg_browses_and_rasterizes_exact_premultiplied_pixels\n",
    );
    let scratch = Scratch::new("svg")?;
    let path = scratch.path("image.SVG");
    fs::write(
        &path,
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="3" height="2" viewBox="0 0 6 4">
      <rect width="2" height="4" fill="#c86432"/>
      <g opacity=".5"><rect x="2" width="2" height="4" fill="#2864c8"/></g>
    </svg>"##,
    )?;
    let directory = super::navigation::ImageDirectory::scan(&scratch.0, &path)?;
    let image = decode(&directory.files[directory.selected])?;
    assert_eq!((image.width, image.height, image.stride), (3, 2, 12));
    assert_eq!(
        image.pixels,
        [50, 100, 200, 255, 100, 50, 20, 128, 0, 0, 0, 0].repeat(2)
    );
    Ok(())
}

#[test]
fn svg_rejects_external_content_and_excess_complexity() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN svg_rejects_external_content_and_excess_complexity\n",
    );
    let scratch = Scratch::new("svg-invalid")?;
    let path = scratch.path("invalid.svg");
    for invalid in [
        "<svg",
        "<svg width='1' height='1'><script>run()</script></svg>",
        "<svg width='1' height='1' onload='run()'/>",
        "<svg width='1' height='1'><image href='file:///missing.png'/></svg>",
        "<svg width='1' height='1'><image href='data:image/png;base64,AAAA'/></svg>",
        "<svg width='1' height='1'><rect width='1' height='1' fill='url(https://example.invalid/a)'/></svg>",
        "<!DOCTYPE svg SYSTEM 'file:///missing.dtd'><svg width='1' height='1'/>",
        "<?xml-stylesheet href='https://example.invalid/a'?><svg width='1' height='1'/>",
        "<svg width='8192' height='2'/>",
        "<svg width='4096' height='4096'/>",
        "<svg width='1' height='1'><svg width='1' height='1'/></svg>",
        "<svg width='1' height='1'><line x2='1' stroke-dasharray='.000001 .000001'/></svg>",
        "<svg width='1' height='1'><g opacity='.5'><rect width='8192' height='8192'/></g></svg>",
    ] {
        fs::write(&path, invalid)?;
        assert!(decode(&path).is_err(), "意外接受了 {invalid}");
    }
    for excess in [
        format!("<svg>{}</svg>", "<g/>".repeat(2048)),
        format!("<svg>{}{}</svg>", "<g>".repeat(20), "</g>".repeat(20)),
        format!("<svg><!--{}--></svg>", " ".repeat(256 * 1024)),
    ] {
        fs::write(&path, excess)?;
        assert!(decode(&path).is_err());
    }
    Ok(())
}

#[test]
fn svg_declaration_passes_and_renamed_raster_falls_back() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN svg_declaration_passes_and_renamed_raster_falls_back\n",
    );
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("svg-routing")?;
    // Inkscape 等标准导出首行带 XML 声明，必须可浏览。
    let declared = scratch.path("declared.svg");
    fs::write(
        &declared,
        br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="3" height="2" viewBox="0 0 6 4">
  <rect width="2" height="4" fill="#c86432"/>
</svg>"##,
    )?;
    let image = decode(&declared)?;
    assert_eq!((image.width, image.height), (3, 2));
    // 声明之外的处理指令仍旧拒绝。
    let stylesheet = scratch.path("stylesheet.svg");
    fs::write(
        stylesheet,
        "<?xml-stylesheet href='a.css'?><svg width='1' height='1'/>",
    )?;
    assert!(
        decode(&scratch.path("stylesheet.svg")).is_err(),
        "外部样式 PI 应继续被拒"
    );
    // 改名 .svg 的 PNG 与 AVIF 走 WIC 内容嗅探，与 QOI/TGA 回落行为一致。
    let png_disguise = scratch.path("raster.svg");
    {
        let output = fs::File::create(&png_disguise)?;
        let mut writer = png::Encoder::new(output, 1, 1).write_header()?;
        writer.write_image_data(&[128])?;
        writer.finish()?;
    }
    let image = decode(&png_disguise)?;
    assert_eq!((image.width, image.height), (1, 1));
    let avif_disguise = scratch.path("codec.svg");
    fs::copy(AVIF_FIXTURE, &avif_disguise)?;
    match decode(&avif_disguise) {
        Ok(image) => assert_eq!((image.width, image.height), (64, 48)),
        Err(error) if unavailable_codec(&error) => println!("AVIF 组件不可用，跳过该样本"),
        Err(error) => return Err(error),
    }
    // 以 '<' 开头的伪 SVG（XML 本身无效）仍是硬错误，不许悄悄交给别的解码器。
    fs::write(scratch.path("broken.svg"), "<svg <<<")?;
    assert!(decode(&scratch.path("broken.svg")).is_err());
    Ok(())
}

// 原创 3×2 RGBA 像素由 FFmpeg libjxl 以 distance=0 编码。保留原始码流供生产解码器读取。
const JXL_RGBA: &[u8] = b"\xff\x0a\x08\x40\xb0\x12\x08\x00\x10\x00\xcc\x00\x4b\x12\xc5\x82\x85\x24\xd6\x50\x6f\x7a\x21\x40\x70\x55\xeb\x7b\x7f\x17\x10\x03\x60\x52\x9b\xcc\xc6\x5f\x38\x57\x63\xad\x5b\xa1\x1f\x3a\x82\xdc\x7f\x2a\x84\x57\x67\x04\xa0\xa0\x5e\x10\x6e\xab\xbd\x88\x00";

#[test]
fn jxl_browses_codestream_and_container_with_exact_pixels() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN jxl_browses_codestream_and_container_with_exact_pixels\n",
    );
    let scratch = Scratch::new("jxl")?;
    let bare = scratch.path("1.jxl");
    let boxed = scratch.path("2.JXL");
    fs::write(&bare, JXL_RGBA)?;
    let mut container = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    container.extend_from_slice(&(JXL_RGBA.len() as u32 + 8).to_be_bytes());
    container.extend_from_slice(b"jxlc");
    container.extend_from_slice(JXL_RGBA);
    fs::write(&boxed, container)?;
    let directory = super::navigation::ImageDirectory::scan(&scratch.0, &bare)?;
    assert_eq!(directory.files, [bare, boxed]);
    for path in directory.files {
        let image = decode(&path)?;
        assert_eq!((image.width, image.height, image.stride), (3, 2, 12));
        assert_eq!(
            image.pixels,
            [
                19, 46, 101, 128, 0, 0, 0, 0, 231, 122, 18, 255, 50, 14, 2, 64, 1, 10, 215, 224,
                63, 131, 101, 255,
            ]
        );
    }
    Ok(())
}

#[test]
fn jxl_rejects_truncated_corrupt_and_oversized_data() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN jxl_rejects_truncated_corrupt_and_oversized_data\n",
    );
    let _com = std::env::var_os("PIXSTRIDE_DIAG_OWN_MTA")
        .map(|_| ComMta::initialize())
        .transpose()?;
    let scratch = Scratch::new("jxl-invalid")?;
    let path = scratch.path("invalid.jxl");
    for end in 0..JXL_RGBA.len() {
        fs::write(&path, &JXL_RGBA[..end])?;
        let _ = writeln!(std::io::stderr(), "TRACE jxl decode {end}");
        let _ = writeln!(std::io::stderr(), "ENTER jxl {end}");
        assert!(decode(&path).is_err(), "意外接受了 {end} 字节的 JPEG XL");
        let cached = super::WIC_FACTORY.with(|slot| slot.borrow().is_some());
        let _ = writeln!(std::io::stderr(), "LEAVE jxl {end} cached={cached}");
    }
    fs::write(&path, b"\0\0\0\x0cJXL \r\n\x87\ninvalid")?;
    assert!(decode(&path).is_err());

    // 同一编码器生成的 32768×1 灰度图像头足以触发尺寸校验。
    fs::write(&path, b"\xff\x0a\x00\x00\xff\xff\x00\x41\x71\x23\x08\x02\x01\x00\x1c\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0\x01\x1c\xc0")?;
    let identity = super::SourceIdentity::read(&path)?;
    let error = super::decode_wic_reserved(
        &path,
        &identity,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
        &mut |_| panic!("JPEG XL 尺寸检查必须在像素分配前运行"),
    )
    .expect_err("JPEG XL 超限尺寸");
    assert!(matches!(
        error.downcast_ref::<super::BudgetRejection>(),
        Some(super::BudgetRejection::Dimension { .. })
    ));
    let _ = writeln!(std::io::stderr(), "DONE jxl assertions");
    Ok(())
}

#[test]
fn multipage_tiff_rejects_cycles_and_missing_pages() -> Result<()> {
    let scratch = Scratch::new("tiff-index")?;
    let path = scratch.path("cycle.tif");
    write_tiff(&path, &[(4, 2)], true)?;
    assert!(super::tiff::identify(&path, 1, || true).is_err());
    let mut bytes = fs::read(&path)?;
    bytes[142..146].copy_from_slice(&8u32.to_le_bytes());
    fs::write(&path, bytes)?;
    assert!(super::tiff::identify(&path, 1, || true).is_err());
    assert!(
        super::tiff::identify(&path, 0, || true)?
            .tiff_page()
            .is_none()
    );
    Ok(())
}

#[test]
fn multipage_bigtiff_uses_selected_ifd_pixels_and_orientation() -> Result<()> {
    let scratch = Scratch::new("bigtiff-pages")?;
    let path = scratch.path("pages.tif");
    write_bigtiff(&path, 4, 2, false, false, false)?;
    let mut bytes = fs::read(&path)?;
    let next = bytes.len();
    // 第二页只有一个条带，目录内只需重定位 StripOffsets，方向改成 1。
    bytes.extend_from_within(16..);
    bytes[224..232].copy_from_slice(&(next as u64).to_le_bytes());
    let pixels = next + 216;
    bytes[next + 120..next + 128].copy_from_slice(&(pixels as u64).to_le_bytes());
    bytes[next + 140..next + 142].copy_from_slice(&1u16.to_le_bytes());
    bytes[pixels..pixels + 3].copy_from_slice(&[11, 22, 33]);
    fs::write(&path, bytes)?;
    let source = super::tiff::identify(&path, 1, || true)?;
    assert_eq!(source.tiff_page().unwrap().position(), (2, 2));
    let image = super::decode_wic(
        &path,
        &source,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
    )?;
    assert_eq!((image.width, image.height), (4, 2));
    assert_eq!(&image.pixels[..4], &[33, 22, 11, 255]);
    assert!(super::tiff::identify(&path, 2, || true).is_err());
    Ok(())
}

const HDR_AVIF: &str = "tests/fixtures/pq10.avif";
const HDR_HEIC: &str = "tests/fixtures/pq10.heic";

// 只有 WIC 在打开阶段报告已知组件错误时，允许跳过依赖该组件的像素判据。
fn unavailable_codec(error: &anyhow::Error) -> bool {
    let Some(code) = error
        .downcast_ref::<windows::core::Error>()
        .map(|e| e.code())
    else {
        return false;
    };
    wic_open_failure_shape(code.0 as u32).is_some()
        && error.to_string().contains(super::wic_open_hint(code))
        && error
            .to_string()
            .contains(&format!("0x{:08X}", code.0 as u32))
}

#[test]
fn hdr_heif_keeps_pq_codes_and_charges_the_rgba16_layout() -> Result<()> {
    let _com = ComMta::initialize()?;
    for file in [HDR_AVIF, HDR_HEIC] {
        let path = Path::new(file);
        let image = match decode(path) {
            Ok(image) => image,
            Err(error) if unavailable_codec(&error) => {
                println!("{file} WIC 组件不可用，像素未验");
                continue;
            }
            Err(error) => return Err(error),
        };
        assert_eq!(image.format, super::PixelFormat::Rgba16Pq2020);
        assert_eq!((image.width, image.height, image.stride), (512, 64, 4096));
        assert_eq!(image.byte_cost(), 512 * 64 * 8);
        let pixel = |x: usize, y: usize| {
            let base = y * image.stride as usize + x * 8;
            [0, 2, 4, 6].map(|offset| {
                let i = base + offset;
                u16::from_le_bytes([image.pixels[i], image.pixels[i + 1]])
            })
        };
        // 编码前的渐变为 256..767。核对每个位置和相邻码值，只统计灰阶数会把抖动也算进去。
        let mut levels = std::collections::HashSet::new();
        let mut worst = 0;
        for x in 0..512 {
            let p = pixel(x, 8);
            assert_eq!(p[3], u16::MAX);
            levels.insert(p[0]);
            let expected = ((x + 256) * 65535 / 1023) as u16;
            for v in &p[..3] {
                worst = worst.max(v.abs_diff(expected));
            }
        }
        println!(
            "{file} 红分量灰阶数={}，16 位最大码差={worst}",
            levels.len()
        );
        assert!(
            levels.len() > 256 && worst <= 4 * 65,
            "{file} 灰阶丢失或偏移"
        );
        for (i, expected) in [[800, 180, 180], [180, 800, 180], [180, 180, 800], [900; 3]]
            .into_iter()
            .enumerate()
        {
            let p = pixel(i * 128 + 64, 48);
            assert_eq!(p[3], u16::MAX);
            for (actual, value) in p.into_iter().zip(expected) {
                let code = (value * 65535u32 / 1023) as u16;
                assert!(actual.abs_diff(code) <= 4 * 65, "{file} 色块 {i} 为 {p:?}");
            }
        }
        let budget = super::ImageBudget {
            max_decoded_bytes: 512 * 64 * 4,
            ..Default::default()
        };
        let error = super::decode_wic_reserved(
            path,
            &super::SourceIdentity::read(path)?,
            budget,
            |_, _| {},
            || true,
            &mut |_| panic!("超出 RGBA16 预算时不应分配像素"),
        )
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<super::BudgetRejection>(),
            Some(super::BudgetRejection::DecodedBytes { bytes: 262144, .. })
        ));
    }
    Ok(())
}

#[test]
fn hdr_heif_rejects_truncation_and_eight_bit_pq() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Scratch::new("heif-hdr")?;
    let low = Path::new("tests/fixtures/pq8.heic");
    match decode(low) {
        Err(error) if unavailable_codec(&error) => println!("HEIC 组件不可用，8 位 PQ 未验"),
        Err(error) => assert!(format!("{error:#}").contains("8 位"), "{error:#}"),
        Ok(image) => assert_ne!(image.format, super::PixelFormat::Rgba16Pq2020),
    }
    for file in [HDR_AVIF, HDR_HEIC] {
        let data = fs::read(file)?;
        let broken = dir.0.join(Path::new(file).file_name().unwrap());
        let at = data.windows(4).position(|w| w == b"mdat").unwrap();
        fs::write(&broken, &data[..at + 4])?;
        let err = decode(&broken).expect_err("缺失图像数据时必须失败");
        println!("{file} 缺少图像数据时 {err:#}");
    }
    Ok(())
}

fn pq16_to_reference_nits(code: u16) -> f64 {
    let pq = f64::from(code) / 65535.;
    let power = pq.powf(1. / 78.84375);
    10000.
        * ((power - 0.8359375).max(0.) / (18.8515625 - 18.6875 * power)).powf(1. / 0.1593017578125)
}

#[test]
fn hdr_heif_p3_pq_preserves_highlights_and_primary_colors() -> Result<()> {
    let _com = ComMta::initialize()?;
    for file in [
        "tests/fixtures/heif-p3-pq.avif",
        "tests/fixtures/heif-p3-pq.heic",
    ] {
        let path = Path::new(file);
        let image = match decode(path) {
            Ok(image) => image,
            Err(error) if unavailable_codec(&error) => {
                println!("{file} 系统组件不可用");
                continue;
            }
            Err(error) => return Err(error),
        };
        assert_eq!(image.format, super::PixelFormat::Rgba16Pq2020);
        assert_eq!((image.width, image.height, image.stride), (512, 64, 4096));
        assert_eq!(image.byte_cost(), 262144);
        let pixel = |x: usize, y: usize| {
            let i = y * 4096 + x * 8;
            let codes = [0, 2, 4, 6].map(|offset| {
                u16::from_le_bytes([image.pixels[i + offset], image.pixels[i + offset + 1]])
            });
            assert_eq!(codes[3], 65535);
            [codes[0], codes[1], codes[2]].map(pq16_to_reference_nits)
        };
        // 编码源的三原色和白色均为 PQ 767/1023。参考值来自 P3-D65
        // 原色经 XYZ 变换到 BT.2020，裁掉 BT.2020 里约 -1 nit 的红色蓝分量。
        let reference = [
            [739.64, 44.88, 0.],
            [194.86, 924.05, 17.27],
            [46.68, 12.24, 965.09],
            [981.18; 3],
        ];
        for (i, expected) in reference.into_iter().enumerate() {
            let actual = pixel(i * 128 + 64, 48);
            println!("{file} 色块 {i} 的 BT.2020 亮度 {actual:.2?} nit");
            for (measured, expected) in actual.into_iter().zip(expected) {
                assert!((measured - expected).abs() <= 4. + 0.025 * expected);
            }
        }
        let budget = super::ImageBudget {
            max_decoded_bytes: 512 * 64 * 4,
            ..Default::default()
        };
        let error = super::decode_wic_reserved(
            path,
            &super::SourceIdentity::read(path)?,
            budget,
            |_, _| {},
            || true,
            &mut |_| panic!("P3 PQ 超出 RGBA16 预算时不应分配像素"),
        )
        .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<super::BudgetRejection>(),
            Some(super::BudgetRejection::DecodedBytes { bytes: 262144, .. })
        ));
    }
    Ok(())
}

#[test]
fn heif_hlg_keeps_the_existing_sdr_output() -> Result<()> {
    let _com = ComMta::initialize()?;
    let file = Path::new("tests/fixtures/heif-hlg.heic");
    let image = match decode(file) {
        Ok(image) => image,
        Err(error) if unavailable_codec(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    assert_eq!(image.format, super::PixelFormat::Bgra8Premultiplied);
    assert_eq!((image.width, image.height, image.stride), (512, 64, 2048));
    let red = |x: usize| image.pixels[8 * 2048 + x * 4 + 2];
    assert!(red(256) > red(0) && red(511) > red(256));
    Ok(())
}

const PQ12_HEIC: &str = "tests/fixtures/pq12.heic";

#[test]
fn heic_pq12_opens_with_highlights_and_sdr_mapping() -> Result<()> {
    let _com = ComMta::initialize()?;
    let path = Path::new(PQ12_HEIC);
    let identity = super::SourceIdentity::read(path)?;
    let pool = super::memory::CpuMemory::new(8 * 1024 * 1024);
    let mut reserve = |len| super::memory::allocate(len, pool.reserve(len as u64, false)?);
    let image = match super::decode_wic_reserved(
        path,
        &identity,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
        &mut reserve,
    ) {
        Ok(image) => image,
        Err(error) if unavailable_codec(&error) => {
            println!("{PQ12_HEIC} 系统组件不可用");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    assert_eq!(image.format, super::PixelFormat::Rgba16Pq2020);
    assert_eq!((image.width, image.height, image.stride), (512, 64, 4096));
    assert_eq!(image.byte_cost(), 262144);
    let output = image.byte_cost();
    let peak = pool.usage().peak;
    assert_eq!(pool.usage().total, output);
    let code = |x: usize, y: usize| {
        let at: usize = y * 4096 + x * 8;
        u16::from_le_bytes(image.pixels[at..at + 2].try_into().unwrap())
    };
    let highlights = [code(511, 8), code(448, 48)];
    let nits = highlights.map(pq16_to_reference_nits);
    println!("PQ12 HEIC: PQ={highlights:?} nits={nits:?} pool_peak={peak}");
    if peak > output {
        assert_eq!(highlights, [49099, 57613]);
    } else {
        assert!(highlights[0].abs_diff(49099) <= 256);
        assert!(highlights[1].abs_diff(57613) <= 256);
    }
    assert!(nits[0] > 930. && nits[1] > 3100.);
    let sdr = image.sdr_row(8);
    let red = [0, 256, 511].map(|x| sdr[x * 4 + 2]);
    println!("PQ12 HEIC: SDR 红分量 {red:?}");
    assert!(red[0] < red[1] && red[1] < red[2] && red[2] > 239);
    assert!(sdr.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    drop(image);
    assert_eq!(pool.usage().total, 0);

    if peak > output {
        for cap in [peak - 1, peak] {
            let pool = super::memory::CpuMemory::new(cap);
            let result = super::decode_wic_reserved(
                path,
                &identity,
                super::ImageBudget::default(),
                |_, _| {},
                || true,
                &mut |len| super::memory::allocate(len, pool.reserve(len as u64, false)?),
            );
            if cap == peak {
                assert_eq!(result?.byte_cost(), output);
                assert_eq!(pool.usage().peak, peak);
            } else {
                let error = result.unwrap_err();
                println!("PQ12 HEIC: 池上限 {cap}，{error:#}");
                assert!(error.to_string().contains("CPU 像素额度不足"));
            }
            assert_eq!(pool.usage().total, 0);
        }
    }
    Ok(())
}

#[test]
fn heic_pq12_does_not_publish_cancelled_or_changed_source() -> Result<()> {
    use std::{cell::Cell, os::windows::fs::OpenOptionsExt};

    let _com = ComMta::initialize()?;
    let path = Path::new(PQ12_HEIC);
    let identity = super::SourceIdentity::read(path)?;
    let pool = super::memory::CpuMemory::new(8 * 1024 * 1024);
    let allocations = Cell::new(0);
    let result = super::decode_wic_reserved(
        path,
        &identity,
        super::ImageBudget::default(),
        |_, _| {},
        || allocations.get() < 2,
        &mut |len| {
            allocations.set(allocations.get() + 1);
            super::memory::allocate(len, pool.reserve(len as u64, false)?)
        },
    );
    let uses_software = match result {
        Err(error) if unavailable_codec(&error) => return Ok(()),
        Err(error) => {
            assert!(error.is::<super::DecodeCancelled>(), "{error:#}");
            assert_eq!(allocations.get(), 2);
            true
        }
        Ok(image) => {
            assert_eq!(image.format, super::PixelFormat::Rgba16Pq2020);
            assert_eq!(allocations.get(), 1);
            false
        }
    };
    assert_eq!(pool.usage().total, 0);

    let scratch = Scratch::new("heic-source-revision")?;
    let copy = scratch.path("pq12.heic");
    fs::copy(path, &copy)?;
    let identity = super::SourceIdentity::read(&copy)?;
    // 解码所用的像素内容不变，时间戳变化代表文件修订已过期。
    let then = fs::metadata(&copy)?.modified()? + std::time::Duration::from_secs(10);
    let changed = Cell::new(false);
    let update = fs::OpenOptions::new()
        .access_mode(windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES.0)
        .open(&copy)?;
    let error = super::decode_wic_reserved(
        &copy,
        &identity,
        super::ImageBudget::default(),
        |metric, _| {
            if matches!(metric, crate::diagnostics::Metric::WicCopyPixels) {
                update.set_modified(then).expect("修改合成测试文件的修订");
                changed.set(true);
            }
        },
        || true,
        &mut |len| super::memory::allocate(len, pool.reserve(len as u64, false)?),
    )
    .unwrap_err();
    assert!(changed.get());
    assert_ne!(identity, super::SourceIdentity::read(&copy)?);
    assert!(
        error.to_string().contains("图片在解码期间发生变化"),
        "{error:#}"
    );
    assert_eq!(pool.usage().total, 0);
    println!("PQ12 HEIC: 软件取消={uses_software}，过期文件像素未发布");
    Ok(())
}

#[test]
fn heic_pq12_refuses_missing_payload() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Scratch::new("heic-pq12-broken")?;
    let path = dir.path("missing-payload.heic");
    let data = fs::read(PQ12_HEIC)?;
    let marker = data
        .windows(4)
        .position(|w| w == b"mdat")
        .expect("夹具应有 mdat");
    fs::write(&path, &data[..marker + 4])?;
    let pool = super::memory::CpuMemory::new(8 * 1024 * 1024);
    let allocations = std::cell::Cell::new(0);
    let error = super::decode_wic_reserved(
        &path,
        &super::SourceIdentity::read(&path)?,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
        &mut |len| {
            allocations.set(allocations.get() + 1);
            super::memory::allocate(len, pool.reserve(len as u64, false)?)
        },
    )
    .unwrap_err();
    println!("PQ12 HEIC 缺失 mdat 负载：{error:#}");
    assert_eq!(pool.usage().total, 0);
    if error
        .downcast_ref::<windows::core::Error>()
        .is_some_and(|e| e.code().0 as u32 == 0xC00D_36BE)
    {
        assert!(error.to_string().contains("图像数据损坏"));
        assert!(allocations.get() <= 1);
    }
    Ok(())
}

#[test]
fn heic_pq12_keeps_wic_hresult_when_software_declines() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Scratch::new("heic-pq12-declined")?;
    let path = dir.path("different-matrix.heic");
    let mut data = fs::read(PQ12_HEIC)?;
    let nclx = data
        .windows(4)
        .position(|w| w == b"nclx")
        .expect("夹具应有 nclx");
    // 将矩阵改为 BT.709，软件解码只接受 BT.2020 非恒定亮度矩阵。
    data[nclx + 9] = 1;
    fs::write(&path, data)?;
    let pool = super::memory::CpuMemory::new(8 * 1024 * 1024);
    let allocations = std::cell::Cell::new(0);
    let result = super::decode_wic_reserved(
        &path,
        &super::SourceIdentity::read(&path)?,
        super::ImageBudget::default(),
        |_, _| {},
        || true,
        &mut |len| {
            allocations.set(allocations.get() + 1);
            super::memory::allocate(len, pool.reserve(len as u64, false)?)
        },
    );
    match result {
        Ok(image) => {
            // 若这台机器的 WIC 能解码，软件路径依然不会接手。
            assert_eq!(allocations.get(), 1);
            drop(image);
        }
        Err(error) if allocations.get() > 1 => {
            let wic = error
                .downcast_ref::<windows::core::Error>()
                .expect("应保留原 WIC 错误");
            assert_eq!(wic.code().0 as u32, 0xC00D_3E8C);
            assert!(error.to_string().contains("12 位 HEIC"));
            println!("后备拒绝非 BT.2020 矩阵，保留 {error:#}");
        }
        Err(error) => {
            assert!(error.is::<windows::core::Error>(), "{error:#}");
        }
    }
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

fn check_pq12_ctb_coverage(path: &str, complete: bool) -> Result<()> {
    const SIDE: u32 = 512;
    const OUTPUT_BYTES: usize = SIDE as usize * SIDE as usize * 8;
    let pool = super::memory::CpuMemory::new(32 * 1024 * 1024);
    let mut allocate = |len| super::memory::allocate(len, pool.reserve(len as u64, false)?);
    let (mut pixels, charge) = allocate(OUTPUT_BYTES)?;
    pixels.fill(0xa5);

    // 直接调用实际后备入口，确保安装不同版本的 WIC 时也能测到覆盖检查。
    let decoded = super::heif::software::copy_pq12(
        Path::new(path),
        SIDE,
        SIDE,
        &mut pixels,
        &mut allocate,
        &|| true,
    )?;
    assert_eq!(decoded, complete, "{path}");
    assert_eq!(pool.usage().total, OUTPUT_BYTES as u64);
    if complete {
        // 全范围 12 位输入 2048，映射为 PQ16 32776，Alpha 为 65535。
        let gray = [8, 128, 8, 128, 8, 128, 255, 255];
        assert!(
            pixels.as_chunks::<8>().0.iter().all(|pixel| *pixel == gray),
            "{path}"
        );
    } else {
        assert!(pixels.iter().all(|&byte| byte == 0xa5), "{path}");
    }
    drop(pixels);
    drop(charge);
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn heic_pq12_ctb_rejects_missing_nonwpp_slice() -> Result<()> {
    check_pq12_ctb_coverage("tests/fixtures/pq12-ctb-nonwpp-missing.heic", false)
}

#[test]
fn heic_pq12_ctb_rejects_missing_wpp_slice() -> Result<()> {
    check_pq12_ctb_coverage("tests/fixtures/pq12-ctb-wpp-missing.heic", false)
}

#[test]
fn heic_pq12_ctb_decodes_complete_nonwpp_gray() -> Result<()> {
    check_pq12_ctb_coverage("tests/fixtures/pq12-ctb-nonwpp-gray.heic", true)
}

#[test]
fn heic_pq12_ctb_decodes_complete_wpp_gray() -> Result<()> {
    check_pq12_ctb_coverage("tests/fixtures/pq12-ctb-wpp-gray.heic", true)
}
