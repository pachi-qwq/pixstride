//! 自行生成小型 GIF89a；LZW 每像素重置字典，参考结果由人工坐标表给出，不依赖合成器。

use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

/// 固定全局调色板，便于独立计算每个最终像素。
pub const PALETTE: [[u8; 3]; 4] = [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]];

#[derive(Clone)]
/// 自行生成的描述符；允许显式构造非法元数据供错误测试使用。
pub struct Frame {
    pub rect: [u16; 4],
    pub indices: Vec<u8>,
    pub disposal: u8,
    pub delay: u16,
    pub transparent: bool,
    pub palette: Option<[[u8; 3]; 4]>,
}

/// 在专用目录写 GIF89a；此编码器只服务确定性实验，不是正式产品功能。
pub fn write(path: &Path, size: [u16; 2], frames: &[Frame], loops: Option<u16>) -> Result<()> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&size[0].to_le_bytes());
    out.extend_from_slice(&size[1].to_le_bytes());
    out.extend_from_slice(&[0x81, 0, 0]);
    for c in PALETTE {
        out.extend_from_slice(&c);
    }
    if let Some(n) = loops {
        out.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01");
        out.extend_from_slice(&n.to_le_bytes());
        out.push(0);
    }
    for f in frames {
        out.extend_from_slice(&[0x21, 0xf9, 4, (f.disposal << 2) | u8::from(f.transparent)]);
        out.extend_from_slice(&f.delay.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0x2c]);
        for v in f.rect {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.push(if f.palette.is_some() { 0x81 } else { 0 });
        if let Some(p) = f.palette {
            for c in p {
                out.extend_from_slice(&c);
            }
        }
        out.push(2);
        let mut packed = Vec::new();
        let mut bits = 0u32;
        let mut count = 0;
        for code in f.indices.iter().flat_map(|i| [4, *i]).chain([5]) {
            bits |= u32::from(code) << count;
            count += 3;
            while count >= 8 {
                packed.push(bits as u8);
                bits >>= 8;
                count -= 8;
            }
        }
        if count > 0 {
            packed.push(bits as u8);
        }
        for block in packed.chunks(255) {
            out.push(block.len() as u8);
            out.extend_from_slice(block);
        }
        out.push(0);
    }
    out.push(0x3b);
    std::fs::write(path, out)?;
    Ok(())
}

/// 覆盖四种 Disposal、偏移、透明和局部调色板的五帧样本。
pub fn sample() -> Vec<Frame> {
    vec![
        Frame {
            rect: [0, 0, 4, 3],
            indices: vec![1; 12],
            disposal: 0,
            delay: 0,
            transparent: false,
            palette: None,
        },
        Frame {
            rect: [1, 0, 2, 2],
            indices: vec![2, 0, 0, 2],
            disposal: 1,
            delay: 1,
            transparent: true,
            palette: None,
        },
        Frame {
            rect: [0, 1, 2, 1],
            indices: vec![3, 3],
            disposal: 2,
            delay: 2,
            transparent: false,
            palette: None,
        },
        Frame {
            rect: [3, 0, 1, 3],
            indices: vec![1; 3],
            disposal: 3,
            delay: 10,
            transparent: false,
            palette: Some([[0, 0, 0], [255, 255, 0], [0, 255, 0], [0, 0, 255]]),
        },
        Frame {
            rect: [0, 2, 1, 1],
            indices: vec![2],
            disposal: 1,
            delay: 3,
            transparent: false,
            palette: None,
        },
    ]
}

/// 显式 Release 探针共用的合成动画成员，顺序即报告顺序。
pub(crate) const CASES: [&str; 8] = [
    "small",
    "medium",
    "large",
    "partial",
    "short",
    "loop-once",
    "loop-twice",
    "loop-thrice",
];

/// 中/大画布与局部帧样本：Disposal 与 delay 按帧号轮转，像素数量按画布或 64×64 方块。
pub(crate) fn repeated(size: [u16; 2], count: usize, partial: bool) -> Vec<Frame> {
    (0..count)
        .map(|i| {
            let rect = if partial {
                [(i % 400) as u16, ((i * 3) % 400) as u16, 64, 64]
            } else {
                [0, 0, size[0], size[1]]
            };
            Frame {
                rect,
                indices: vec![1 + (i % 3) as u8; usize::from(rect[2]) * usize::from(rect[3])],
                disposal: (i % 4) as u8,
                delay: (i % 11) as u16,
                transparent: false,
                palette: None,
            }
        })
        .collect()
}

fn spec(name: &str) -> Option<([u16; 2], Vec<Frame>, Option<u16>)> {
    Some(match name {
        "small" => ([4, 3], sample(), Some(0)),
        "medium" => ([512, 256], repeated([512, 256], 128, false), Some(1)),
        "large" => ([2048, 1024], repeated([2048, 1024], 4, false), None),
        "partial" => ([512, 512], repeated([512, 512], 128, true), Some(0)),
        "short" => {
            let mut frames = repeated([512, 256], 128, false);
            for (index, frame) in frames.iter_mut().enumerate() {
                frame.delay = [0, 1, 2, 3, 10][index % 5];
            }
            ([512, 256], frames, Some(0))
        }
        "loop-once" | "loop-twice" | "loop-thrice" => {
            let mut frames = sample();
            for frame in &mut frames {
                frame.delay = 30;
            }
            let loops = match name {
                "loop-once" => None,
                "loop-twice" => Some(1),
                _ => Some(2),
            };
            ([4, 3], frames, loops)
        }
        _ => return None,
    })
}

/// 仓库目录的标签取自本文件自身的摘要（FNV-1a）。生成逻辑、帧表或 LZW 编码器改过任何一个字，
/// 标签就换到新目录，旧目录原地不动——于是"探针读到旧内容的夹具"这种状态不可能出现，
/// 也就没有任何一步需要覆盖别人正在解码的文件。
fn repository_tag() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in include_str!("fixture.rs").as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 夹具仓库目录。文档里那些"人工打开 partial.gif / 把 medium.gif 交给 release exe"的步骤
/// 需要真实路径，所以 `release_animation_prepare` 会把它连同摘要标签一起打印出来。
pub(crate) fn case_dir() -> Result<PathBuf> {
    let root = PathBuf::from(
        std::env::var_os("PIXSTRIDE_TEST_ROOT").context("设置仓库外 PIXSTRIDE_TEST_ROOT")?,
    )
    .join("animation-fixtures")
    .join(repository_tag());
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

/// 确保命名夹具存在并返回路径。并发探针各自"补写自己那份临时文件再改名占位"：
/// Windows 上 rename 不覆盖已存在的目标，先占住者胜，其余看到文件已存在即为成功。
/// 因此并行运行既不会读到写了一半的文件，也不会把别人正在解码的文件换掉。
pub(crate) fn case_file(name: &str) -> Result<PathBuf> {
    let root = case_dir()?;
    let path = root.join(format!("{name}.gif"));
    if path.is_file() {
        return Ok(path);
    }
    let (size, frames, loops) = spec(name).context("未知的动画夹具名，请核对 CASES")?;
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = root.join(format!("{name}.gif.tmp-{}-{serial}", std::process::id()));
    let wrote = write(&temp, size, &frames, loops);
    if let Err(error) = wrote {
        let _ = std::fs::remove_file(&temp);
        return Err(error).context("写入动画夹具临时文件失败");
    }
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(&temp);
        // 目标已存在（另一个探针先占了位）就是成功；除此之外才是真失败。
        ensure!(path.is_file(), "动画夹具占位失败：{error}");
    }
    Ok(path)
}

/// 按手工坐标表给出每帧的完整画布，不调用待测合成器。
pub fn oracle() -> Vec<Vec<u8>> {
    // r/g/b/y/k 表示不透明红绿蓝黄黑；矩形偏移及恢复结果直接列出。
    [
        "rrrrrrrrrrrr",
        "rgrrrrgrrrrr",
        "rgrrbbgrrrrr",
        "rgrykkgyrrry",
        "rgrrkkgrgrrr",
    ]
    .iter()
    .map(|s| {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(|c| match c {
                'r' => [0, 0, 255, 255],
                'g' => [0, 255, 0, 255],
                'b' => [255, 0, 0, 255],
                'y' => [0, 255, 255, 255],
                _ => [0, 0, 0, 255],
            })
            .collect()
    })
    .collect()
}
