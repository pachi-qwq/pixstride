//! 逐行读取超大静态图片（PNG、JPEG、TIFF 指定页），输出借用的 BGRA8 预乘像素；
//! 调用方不得将它当作完整图片缓冲区。
//!
//! PNG 由 `png` crate 按行解码，非隔行走行批流水线，Adam7 借助磁盘暂存重组完整行。
//! BigTIFF 按条带或瓦片读取，JPEG 和经典 TIFF 由 WIC 分批读取。
//! 各种行来源共用同一个输出契约：按行号升序、每行 `width * 4` 字节的预乘 BGRA，恰好交付
//! `height` 行。容器一律由魔术字节判定，不看扩展名。
//!
//! EXIF 方向属于几何而不属于像素：`StreamSize` 携带源图原生方向（JPEG 读 APP1 标签 274，
//! TIFF 读目录标签 274，PNG 取 1），而行来源永远按解码序交付。把方向烘焙进像素需要同时持有整幅帧
//! （镜像/180° 要倒带序，5..8 还要换轴），那正是这条路径要避免的事；方向由视图层的
//! `destination` 与 `swap_uv` 复合，静态路径才走 `apply_orientation_bgra` 那一步。

mod adam7;

use crate::image::tiff::Page;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand, WICRect,
};

const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
const PNG_READ_BUFFER_BYTES: usize = 512 * 1024;
/// JPEG 段表只在文件头部有限范围内游走：EXIF/ICC/XMP 再加若干量化表也远小于此，超过仍找不到
/// SOF 就当损坏拒绝，绝不为"也许在后面"把整段熵编码数据读进内存。
const JPEG_HEAD_SCAN_BYTES: u64 = 128 * 1024;
/// 行来源的容器种类；决定几何解析方式与解码线程形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    Png,
    Jpeg,
    Tiff,
    BigTiff,
}

impl Container {
    /// 用于错误文案与诊断日志的容器名；一律大写缩写，与 `src/image.rs` 的呈现保持一致。
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Tiff => "TIFF",
            Self::BigTiff => "BigTIFF",
        }
    }
}

/// 解码前已经验证的几何信息（任意受支持容器）；不携带整个文件或 COM 接口。
///
/// `orientation` 是**源图的原生 EXIF 方向**（1..=8），不是当前显示方向：条带行来源永远按解码序
/// 交付像素（行序契约在 `scan` 的文档注释里，`scan_wic_bands` 逐条实现它），方向只随几何往下走，
/// 由视图层复合。
/// 字段是私有的，只有 `new` / `oriented` 两个入口，且 `oriented` 拒绝 1..=8 之外的编号——
/// 非法方向在这条链上无法被表示出来，磁盘索引与渲染因此不可能拿到需要"再猜一次"的值。
/// TIFF 按页读取方向，PNG 以及无有效方向标签的图片按 1 显示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
    orientation: crate::view_transform::ViewOrientation,
}

impl StreamSize {
    /// 按存储顺序显示的几何（EXIF 1）。
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            orientation: crate::view_transform::ViewOrientation::IDENTITY,
        }
    }

    /// 带原生方向的几何；`code` 落在 1..=8 之外直接报错，不把非法方向带进金字塔。
    pub(crate) fn oriented(width: u32, height: u32, code: u16) -> Result<Self> {
        let orientation = crate::view_transform::ViewOrientation::from_exif(code)
            .with_context(|| format!("EXIF 方向 {code} 不是 1–8 的合法值"))?;
        Ok(Self {
            width,
            height,
            orientation,
        })
    }

    /// 源图原生方向，视图复用的正是这一个值。
    pub(crate) fn orientation(self) -> crate::view_transform::ViewOrientation {
        self.orientation
    }

    /// 原生方向的 EXIF 编号（恒为 1..=8）；写进磁盘索引的就是它。
    pub(crate) fn exif_orientation(self) -> u16 {
        self.orientation.exif_code()
    }
}

/// 解码器内部限制和调用方行缓冲限制分开计费；不是整个进程的硬内存上限。
#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamBudget {
    pub(crate) decoder_bytes: usize,
    pub(crate) row_bytes: usize,
}

impl Default for StreamBudget {
    fn default() -> Self {
        Self {
            decoder_bytes: 64 * 1024 * 1024,
            row_bytes: 4 * 1024 * 1024,
        }
    }
}

/// 单次行扫描的应用侧诊断，不表示屏幕呈现时间。
///
/// 各行来源对三个耗时字段的口径不同，按容器读，不要跨容器相加比较：
///
/// * PNG：`decode_rows` 是 `read_row` 与收尾累计，`convert_rows` 是样本转预乘 BGRA 累计，
///   `visitor` 是回调累计。Adam7 暂存文件的读写和偶数行重组只计入总耗时。
/// * BigTIFF 的读取和解压计入 decode_rows，差分还原和颜色转换计入 convert_rows。
/// * JPEG/经典 TIFF（`scan_wic_bands`）：WIC 把解码和逐像素格式转换合成在同一个 `CopyPixels` 调用里，
///   无法按行拆开，所以 `decode_rows` 是条带 `CopyPixels` 累计，`convert_rows` 只含一次性的
///   格式转换器初始化（本路径没有"每行另做一次转换"的阶段），`visitor` 仍是回调累计。
#[derive(Debug)]
pub(crate) struct StreamReport {
    pub(crate) container: Container,
    pub(crate) size: StreamSize,
    pub(crate) rows: u32,
    /// 本次扫描自己持有的行缓冲字节数：Adam7 使用三行缓冲，非隔行 PNG 使用行批池 + 一份预乘缓冲，WIC 持有条带，BigTIFF 持有采样行及输出缓冲。
    pub(crate) owned_row_bytes: usize,
    pub(crate) elapsed: Duration,
    pub(crate) decode_rows: Duration,
    pub(crate) convert_rows: Duration,
    pub(crate) visitor: Duration,
}

/// 在分配前验证宽度和 64 位总像素计算；限制的是行，不拒绝超大总像素。
///
/// `label` 只进入错误文案，让每个容器报出自己的名字；PNG 的文案与历史逐字一致。
fn layout(size: StreamSize, budget: StreamBudget, label: &str) -> Result<usize> {
    ensure!(
        size.width > 0 && size.height > 0,
        "{label} 尺寸不能为零",
        label = label
    );
    let row = u64::from(size.width)
        .checked_mul(4)
        .with_context(|| format!("{} 行跨度溢出", label))?;
    let _total = row
        .checked_mul(u64::from(size.height))
        .with_context(|| format!("{} 总像素字节数溢出", label))?;
    ensure!(
        row <= budget.row_bytes as u64,
        "{label} 行缓冲超过预算",
        label = label
    );
    usize::try_from(row).with_context(|| format!("{} 行缓冲超过地址范围", label))
}

/// PNG 行布局校验；保留既有文案，PNG 扫描与既有测试都按它断言。
pub(crate) fn row_layout(size: StreamSize, budget: StreamBudget) -> Result<usize> {
    layout(size, budget, "PNG")
}

/// 只知几何、不知容器的行布局校验；供缓存索引回读（`Plan::new`）这类容器无关的入口使用。
pub(crate) fn layout_any(size: StreamSize, budget: StreamBudget) -> Result<usize> {
    layout(size, budget, "大图")
}

/// 以顺序读取提示打开文件；大图路径只读，不改写源文件。
/// 显式锁定 `FILE_SHARE_READ|FILE_SHARE_WRITE|FILE_SHARE_DELETE=7`：2026-12-12 复核实测
/// std 默认共享位本身**含** DELETE（默认只读句柄存活期间同卷改名成功，`share_mode(1|2)`
/// 则报 ERROR_SHARING_VIOLATION，探针两个方向都验过）。这里仍写死而不依赖默认值，是为了
/// 防止未来 std 行为变化或本行改动把共享位收窄，让大图扫描/构建期间的存活句柄重新吃掉
/// 用户按 Delete 时的共享冲突。
fn open_source(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(crate::image::SOURCE_SHARE_MODE_RW)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
        .with_context(|| format!("打开图片头失败：{}", path.display()))
}

fn read_exact_at(file: &mut File, at: u64, buf: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(buf)?;
    Ok(())
}

/// 只读魔术字节判定容器，不看扩展名：`.png` 改名的 JPEG 与扩展名正确的 TIFF 都出现过，
/// 而选错行来源会把像素读歪，所以容器一律以文件内容为准。`inspect` 与 `scan` 共用它。
fn detect(file: &mut File) -> Result<Container> {
    let mut magic = [0u8; 8];
    let mut read = 0usize;
    file.seek(SeekFrom::Start(0))?;
    while read < magic.len() {
        match file.read(&mut magic[read..])? {
            0 => break,
            n => read += n,
        }
    }
    container_of(&magic[..read])
}

fn container_of(magic: &[u8]) -> Result<Container> {
    ensure!(
        !magic.is_empty(),
        "文件为空，不是受支持的大图容器（PNG/JPEG/TIFF）"
    );
    if magic.len() >= 8 && magic[..8] == *b"\x89PNG\r\n\x1a\n" {
        return Ok(Container::Png);
    }
    if magic.len() >= 3 && magic[..3] == [0xff, 0xd8, 0xff] {
        return Ok(Container::Jpeg);
    }
    let little = magic.len() >= 2 && magic[..2] == *b"II";
    let big = magic.len() >= 2 && magic[..2] == *b"MM";
    if magic.len() >= 4 && (little || big) {
        let version = if little {
            u16::from_le_bytes(magic[2..4].try_into()?)
        } else {
            u16::from_be_bytes(magic[2..4].try_into()?)
        };
        if version == 43 {
            return Ok(Container::BigTiff);
        }
        if version == 42 {
            return Ok(Container::Tiff);
        }
    }
    bail!(
        "不是受支持的大图容器：头部字节 {}",
        magic
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

/// 校验 PNG 固定 33 字节头；不解码 IDAT。`file` 的当前位置不保证，函数自己定位。
fn inspect_png(file: &mut File) -> Result<(StreamSize, bool)> {
    let mut h = [0u8; 33];
    read_exact_at(file, 0, &mut h)?;
    ensure!(
        &h[..8] == b"\x89PNG\r\n\x1a\n"
            && &h[12..16] == b"IHDR"
            && u32::from_be_bytes(h[8..12].try_into()?) == 13,
        "PNG 签名或 IHDR 非法"
    );
    ensure!(
        crc32fast::hash(&h[12..29]) == u32::from_be_bytes(h[29..33].try_into()?),
        "PNG IHDR CRC 错误"
    );
    let depth = h[24];
    let valid_depth = match h[25] {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    ensure!(
        valid_depth && h[26] == 0 && h[27] == 0 && h[28] <= 1,
        "PNG IHDR 编码参数非法"
    );
    Ok((
        StreamSize::new(
            u32::from_be_bytes(h[16..20].try_into()?),
            u32::from_be_bytes(h[20..24].try_into()?),
        ),
        h[28] == 1,
    ))
}

/// 从 JPEG 段表读取帧尺寸和原生 EXIF 方向。
/// 四分量帧还要检查 Adobe APP14 和第一个 SOS，确认四分量共用一个基线扫描。
fn inspect_jpeg(path: &Path, file: &mut File, length: u64) -> Result<StreamSize> {
    // SOI 之后的可用字节数；写成 `length.min(cap)` 会在小文件上多读两字节，让 `read_exact`
    // 因为撞到 EOF 而失败——4 KiB 的测试夹具正好会踩到。
    let head_len = length.saturating_sub(2).min(JPEG_HEAD_SCAN_BYTES) as usize;
    ensure!(head_len >= 2, "JPEG 只有签名，没有段表");
    // 尾部完整性：WIC 的 JPEG 解码器对"熵编码数据被截断"是宽容的——它交付剩余行而不报错，
    // 于是金字塔会安静地长成半张图。这条路径不能把"文件是否完整"外包给一个不检查它的组件，
    // 所以在分配前先确认尾部确实有 EOI（允许 EOI 之后有零碎填充，真实相机文件常有）。
    let tail_len = length.min(4096) as usize;
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    file.read_exact(&mut tail)?;
    ensure!(
        tail.windows(2).any(|pair| pair == [0xff, 0xd9]),
        "JPEG 尾部缺少 EOI 标记，文件被截断"
    );
    let mut head = vec![0u8; head_len];
    file.seek(SeekFrom::Start(2))?;
    file.read_exact(&mut head)?;
    let mut at = 0usize;
    let mut cmyk = None;
    let mut adobe_count = 0;
    let mut adobe_transform = None;
    // 段表上限按"每段至少 2 字节"给，防止被零长度段拖成死循环。
    for _ in 0..head_len / 2 + 1 {
        while at < head_len && head[at] != 0xff {
            at += 1;
        }
        while at < head_len && head[at] == 0xff {
            at += 1;
        }
        anyhow::ensure!(at < head_len, "JPEG 段表被截断");
        let marker = head[at];
        at += 1;
        ensure!(marker != 0xd9, "JPEG 段表在 SOF 或 SOS 之前结束");
        // RST、SOI 与 TEM 没有长度字段。
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        anyhow::ensure!(at + 2 <= head_len, "JPEG 段长度被截断");
        let size = u16::from_be_bytes(head[at..at + 2].try_into()?) as usize;
        anyhow::ensure!(size >= 2, "JPEG 段长度非法");
        let body = at + 2;
        anyhow::ensure!(body + size - 2 <= head_len, "JPEG 段超出头部范围");
        let end = body + size - 2;
        if marker == 0xee && head[body..end].starts_with(b"Adobe") {
            adobe_count += 1;
            adobe_transform = head[body..end].get(11).copied();
        }
        let is_sof = (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if is_sof {
            anyhow::ensure!(size >= 8, "JPEG SOF 段过短");
            let precision = head[body];
            ensure!(
                precision == 8,
                "超大 JPEG 路径暂不支持 {precision}-bit 精度，请另存为 8-bit JPEG"
            );
            let components = head[body + 5];
            ensure!(
                matches!(components, 1 | 3 | 4),
                "JPEG SOF 分量数非法：{components}"
            );
            ensure!(
                size == 8 + 3 * usize::from(components) && cmyk.is_none(),
                "JPEG SOF 长度或段数量非法"
            );
            let height = u16::from_be_bytes(head[body + 1..body + 3].try_into()?) as u32;
            let width = u16::from_be_bytes(head[body + 3..body + 5].try_into()?) as u32;
            // 算术编码与差分/无损编码（SOF3、SOF5..SOF7、SOF9..SOF15）WIC 的 JPEG 解码器不提供，
            // 提前拒绝，免得用户在金字塔构建中途才看到一条 HRESULT。
            ensure!(
                matches!(marker, 0xc0..=0xc2),
                "超大 JPEG 路径暂不支持该 JPEG 编码（SOF 0x{marker:02X}），请另存为基线或渐进 JPEG"
            );
            // EXIF 方向不再被拒绝，也**不进像素**：条带行来源永远按解码序交付（`scan` 的
            // 行序契约一字未改），原生方向随几何一起交给金字塔、磁盘索引与视图，由
            // `destination`（管符号）与 `swap_uv`（管轴序）在渲染时复合。
            // 静态路径相反：`src/image.rs` 的 `apply_orientation_bgra` 会把方向烘焙进像素，
            // 那需要一份等长缓冲，也就是攒整幅帧——正是这条路径不能做的事。两条路径因此
            // 在"显示结果"这一层相等，而不是在"字节序"这一层相等；等价性判据按前者写。
            let orientation = crate::image::parse_jpeg_exif_orientation(path);
            let geometry = StreamSize::oriented(width, height, orientation)?;
            if components != 4 {
                return Ok(geometry);
            }
            // 渐进 CMYK 的大图样本在 WIC 中占用超过 500 MiB。这里只接受基线编码。
            ensure!(
                marker == 0xc0,
                "超大 CMYK JPEG 仅支持基线编码（SOF 0xC0），请另存为基线 JPEG"
            );
            cmyk = Some((
                geometry,
                [
                    head[body + 6],
                    head[body + 9],
                    head[body + 12],
                    head[body + 15],
                ],
            ));
        }
        if marker == 0xda {
            let (geometry, mut frame_ids) = cmyk.context("JPEG 头部没有 SOF 段，无法确定尺寸")?;
            // Adobe APP14 的 0 表示反相 CMYK，2 表示 YCCK。WIC 会处理这两种编码。
            ensure!(
                adobe_count == 1 && matches!(adobe_transform, Some(0 | 2)),
                "超大 CMYK JPEG 需要 Adobe APP14（CMYK 或 YCCK）"
            );
            ensure!(
                size == 14 && head[body] == 4 && head[end - 3..end] == [0, 63, 0],
                "超大 CMYK JPEG 需要在同一个基线扫描中存储四个分量"
            );
            let mut scan_ids = [
                head[body + 1],
                head[body + 3],
                head[body + 5],
                head[body + 7],
            ];
            frame_ids.sort_unstable();
            scan_ids.sort_unstable();
            ensure!(
                frame_ids == scan_ids && frame_ids.windows(2).all(|pair| pair[0] != pair[1]),
                "CMYK JPEG 的 SOS 与 SOF 分量不符"
            );
            return Ok(geometry);
        }
        at = end;
    }
    bail!("JPEG 头部 {} 字节内找不到 SOF 段", head_len)
}

/// 在分配瓦片前检查 TIFF 的尺寸、位深和分量数。
fn inspect_tiff(file: &mut File, page: Option<Page>) -> Result<StreamSize> {
    let dir = crate::image::tiff::Directory::read(file, page)?;
    let width = dir.uniform(file, 256)?;
    let height = dir.uniform(file, 257)?;
    let bits = dir.uniform(file, 258)?;
    let photometric = dir.uniform(file, 262)?;
    let samples = dir.uniform(file, 277)?;
    let width = width.context("TIFF IFD 缺少 ImageWidth 标签")?;
    let height = height.context("TIFF IFD 缺少 ImageLength 标签")?;
    let bits = bits.context("TIFF IFD 缺少 BitsPerSample 标签")?;
    let samples = samples.unwrap_or(1);
    if photometric == Some(5) {
        ensure!(
            samples == 4 && bits == 8 && dir.is_cmyk_strip_layout(file)?,
            "超大 CMYK TIFF 仅支持按条带存储的 8-bit 交错 CMYK（无压缩或 LZW）"
        );
    }
    ensure!(
        matches!(samples, 1 | 3 | 4),
        "TIFF SamplesPerPixel 非法：{samples}"
    );
    ensure!(
        bits == 8 || bits == 16,
        "超大 TIFF 路径暂不支持 {bits}-bit 位深，请另存为 8-bit 或 16-bit RGB TIFF"
    );
    StreamSize::oriented(width, height, dir.orientation())
}

/// 容器 + 几何一次读齐；`inspect` 与 `scan` 共用，避免为同一文件重复开两次头。
fn inspect_container(path: &Path, page: Option<Page>) -> Result<(Container, StreamSize, bool)> {
    let mut file = open_source(path)?;
    let length = file.metadata()?.len();
    let container = detect(&mut file)?;
    ensure!(
        page.is_none() || matches!(container, Container::Tiff | Container::BigTiff),
        "所选文件已不是 TIFF"
    );
    let (size, interlaced) = match container {
        Container::Png => inspect_png(&mut file)?,
        Container::Jpeg => (inspect_jpeg(path, &mut file, length)?, false),
        Container::Tiff | Container::BigTiff => (inspect_tiff(&mut file, page)?, false),
    };
    layout(size, StreamBudget::default(), container.label())?;
    Ok((container, size, interlaced))
}

/// 只读容器头部拿几何，不解码像素。调用前仍须检查云文件驻留属性。
#[cfg(test)]
pub(crate) fn inspect(path: &Path) -> Result<StreamSize> {
    inspect_page(path, None)
}

pub(crate) fn inspect_page(path: &Path, page: Option<Page>) -> Result<StreamSize> {
    Ok(inspect_container(path, page)?.1)
}

/// 缓存准入同时预留 Adam7 前六遍需要的临时磁盘空间。
pub(crate) fn inspect_for_cache(path: &Path, page: Option<Page>) -> Result<(StreamSize, u64)> {
    let (_, size, interlaced) = inspect_container(path, page)?;
    let staging = if interlaced {
        adam7::staging_bytes(size)
    } else {
        0
    };
    Ok((size, staging))
}

/// 为可选元数据设较保守的压缩前上限，避免忽略文本/ICC 仍无法约束其他附加块。
/// 只跳转检查块头，文件偏移使用 u64；这不是对 IDAT 做随机区域解码。
fn check_chunks(file: &mut File, valid: &impl Fn() -> bool) -> Result<()> {
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(8))?;
    let mut ancillary = 0u64;
    for _ in 0..1_000_000 {
        ensure!(valid(), "PNG 扫描已取消");
        let mut h = [0u8; 8];
        file.read_exact(&mut h)?;
        let n = u64::from(u32::from_be_bytes(h[..4].try_into()?));
        ensure!(n <= 0x7fff_ffff, "PNG 块长度非法");
        if h[4] & 32 != 0 {
            ancillary = ancillary.checked_add(n).context("元数据长度溢出")?;
            ensure!(
                n <= 1024 * 1024 && ancillary <= 8 * 1024 * 1024,
                "PNG 附加元数据超过安全预算"
            );
        }
        ensure!(&h[4..8] != b"acTL", "超大图片路径暂不支持 APNG");
        let next = file
            .stream_position()?
            .checked_add(n + 4)
            .context("PNG 块偏移溢出")?;
        ensure!(next <= length, "PNG 块已截断");
        file.seek(SeekFrom::Start(next))?;
        if &h[4..8] == b"IEND" {
            ensure!(n == 0 && next == length, "PNG IEND 或尾部数据非法");
            file.seek(SeekFrom::Start(0))?;
            return Ok(());
        }
    }
    bail!("PNG 块数超过上限")
}

/// 把一次 WIC 调用失败写成仓库里唯一的 HRESULT 文案格式。
///
/// 与 `src/image.rs` 打开解码器失败时用的是同一句模板（`说明：路径（HRESULT 0x……）`），
/// 这样状态栏、日志和测试断言只需要认一种格式，不存在第二套写法。
fn wic_error(action: &str, path: &Path, error: windows::core::Error) -> anyhow::Error {
    let code = error.code();
    anyhow::Error::new(error).context(format!(
        "{action}：{}（HRESULT 0x{:08X}）",
        path.display(),
        code.0 as u32
    ))
}

/// JPEG/TIFF 的 WIC 条带行来源：把整幅帧切成"一次 `CopyPixels` 至多 `band_rows` 行"的顺序读取，
/// 每次只持有一份条带缓冲，交给 `visit` 的行仍然是预乘 BGRA8。
///
/// 与 PNG 行批的三点不同，都是刻意的：
///
/// 1. 只有一个线程。WIC 是同步 COM 调用，把工作搬去另一个线程不会让 `CopyPixels` 更快，
///    只会让调用线程在持有 `RowWriter` 时等数据；PNG 之所以分线程，是因为 inflate + 反滤波
///    是可以与预乘/写盘重叠的纯 CPU 段。
/// 2. 条带上界取 `StreamBudget::row_bytes`（默认 4 MiB），不是 PNG 的 16 MiB 行批目标。行预算
///    就是这个函数允许自己占用的行内存，超过它就必须报错而不是"再试一次大一点的缓冲"。
/// 3. 像素格式由 WIC 一次到位：始终转 `GUID_WICPixelFormat32bppPBGRA`，与 `src/image.rs`
///    静态路径用的是同一个目标 GUID。两边若选了不同格式，等价性测试就会去比两套不同的舍入，
///    "流式结果等于 WIC 全幅结果"这条判据立刻失效。
///    CMYK 也由同一转换器处理。瓦片使用 WIC 默认颜色转换，未读取嵌入的 ICC profile。
fn scan_wic_bands(
    path: &Path,
    page: Option<Page>,
    container: Container,
    size: StreamSize,
    budget: StreamBudget,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(u32, &[u8], StreamSize) -> Result<()>,
) -> Result<StreamReport> {
    let started = Instant::now();
    let label = container.label();
    ensure!(valid(), "{label} 扫描已取消");
    let stride = layout(size, budget, label)?;
    // 条带行数：先用行预算除行跨度，再叠加 PNG 路径同款的 128 行上限；窄图的行跨度小，
    // 单条带上限就是 128 行，宽图（行跨度接近 4 MiB）退化为 1 行。
    let band_rows = (budget.row_bytes / stride.max(1))
        .clamp(1, DECODE_BATCH_MAX_ROWS)
        .min(size.height.max(1) as usize)
        .max(1);
    let band_bytes = stride * band_rows;
    ensure!(
        band_bytes <= budget.row_bytes,
        "{label} 条带缓冲 {band_bytes} 字节超过行预算 {}",
        budget.row_bytes
    );
    let mut band = allocated(band_bytes)?;
    // 扫描线程自己负责 COM 生命周期：大图 Builder 线程与测试线程都不保证已经初始化 MTA，
    // 而 `ComMta` 是 RAII，`Drop` 会在 `CoUninitialize` 之前释放线程局部的 WIC Factory。
    let _com = crate::image::ComMta::initialize()?;
    let factory = crate::image::wic_factory()?;
    let open = Instant::now();
    let wide = crate::image::wide_nul(path);
    // 边界（P7 收口补充）：`OnDemand` 解码器存活期间，WIC 内部自开的文件句柄同样不含
    // DELETE 共享位（实测见 `image::recycle_share_tests`）。用户在这段扫描里按 Delete 时，
    // 删除流靠**代际失效让扫描在下一个个条带边界退出**、叠加执行器 20 次 × 25ms 的重试
    // 窗口收敛；若单个大条带的 `CopyPixels` 超过约 500ms 预算，删除会安全报错、条目放回
    // 原位并重新调度，状态不会损毁。
    // SAFETY: `wide` 是以 NUL 结尾的 UTF-16 缓冲，在本函数返回前保持有效；只读打开源文件。
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            windows::core::PCWSTR(wide.as_ptr()),
            None,
            windows::Win32::Foundation::GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    // 打开失败复用 `src/image.rs` 的那张提示表：缺解码组件与文件头损坏对用户是两件事，
    // 两条路径必须用同一句话、同一个 HRESULT 格式说同一件事。
    .map_err(|error| wic_error(crate::image::wic_open_hint(error.code()), path, error))?;
    // SAFETY: decoder 在当前 MTA 线程中创建并持有，目标帧在此线程内读取。
    let frames = unsafe { decoder.GetFrameCount() }.unwrap_or(0);
    let index = page.map_or(0, |p| p.index);
    ensure!(index == 0 || index < frames, "TIFF 页码越界");
    // SAFETY: 已核对 TIFF 帧索引，其余格式取默认首页。返回接口不跨线程。
    let frame = unsafe { decoder.GetFrame(index) }.map_err(|error| {
        wic_error(
            &format!("{label} 读取第 {index} 帧失败（共 {frames} 帧）"),
            path,
            error,
        )
    })?;
    let (mut width, mut height) = (0u32, 0u32);
    // SAFETY: 两个输出槽是本栈帧上的有效 u32。
    unsafe { frame.GetSize(&mut width, &mut height) }.map_err(|error| {
        wic_error(
            &format!("{label} 读取帧尺寸失败（共 {frames} 帧）"),
            path,
            error,
        )
    })?;
    ensure!(
        width == size.width && height == size.height,
        "{label} 在打开过程中改变：头 {}x{}，帧 {}x{}，共 {frames} 帧",
        size.width,
        size.height,
        width,
        height
    );
    let converter = unsafe { factory.CreateFormatConverter() }
        .map_err(|error| wic_error("创建 WIC 像素格式转换器失败", path, error))?;
    // SAFETY: `frame` 在转换器初始化期间由本线程持有；palette=None 表示真彩色转换，
    // 目标 GUID 指向静态常量。与 `src/image.rs` 的静态路径逐参数一致。
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .map_err(|error| wic_error(&format!("{label} 转换为预乘 BGRA8 失败"), path, error))?;
    let convert = open.elapsed();
    let source_len = std::fs::metadata(path)?.len();
    let mut delivered = 0u32;
    let mut decode = Duration::ZERO;
    let mut visitor = Duration::ZERO;
    while delivered < size.height {
        // 取消在两个粒度上检查：一次 `CopyPixels` 不能被抢占，但它最多只读 `band_rows` 行，
        // 所以带之间的这道把延迟上界锁在一条带；行循环里还有一道，锁在单行。
        // 两道是冗余的（去掉任一道，`wic_scan_cancels_between_bands_without_full_bitmap`
        // 仍然绿；两道一起去才红）——留着是因为代价是一次布尔读，而少一道最坏情况是
        // 多交付一整带。这条实测结果记在 decision.tsv 的 P4-TASK3-MUTUAL。
        ensure!(valid(), "{label} 扫描已取消");
        let take = band_rows.min((size.height - delivered) as usize) as u32;
        let rect = WICRect {
            X: 0,
            Y: delivered as i32,
            Width: size.width as i32,
            Height: take as i32,
        };
        let used = stride * take as usize;
        let at = Instant::now();
        // SAFETY: rect 完全落在已校验的帧尺寸内；`band[..used]` 长度恰为 stride × take，
        // 且 stride 是转换后 32bpp 的行跨度。
        let copied = unsafe { converter.CopyPixels(&rect, stride as u32, &mut band[..used]) };
        decode += at.elapsed();
        if let Err(error) = copied {
            return Err(wic_error(
                &format!("{label} 第 {delivered} 行起的条带像素读取失败"),
                path,
                error,
            ));
        }
        for slot in 0..take {
            let row = &band[slot as usize * stride..][..stride];
            let at = Instant::now();
            let visited = visit(delivered + slot, row, size);
            visitor += at.elapsed();
            visited?;
            // 行级取消：见上面条带检查的注释，两道是有意冗余，缺一不影响用例绿。
            ensure!(valid(), "{label} 扫描已取消");
        }
        delivered += take;
    }
    ensure!(delivered == size.height, "{label} 扫描行数量不符");
    ensure!(valid(), "{label} 扫描已取消");
    ensure!(
        std::fs::metadata(path)
            .map(|metadata| metadata.len())
            .unwrap_or(0)
            == source_len,
        "{label} 在扫描期间改变了文件大小"
    );
    Ok(StreamReport {
        container,
        size,
        rows: delivered,
        // 本路径只有一份条带缓冲：WIC 直接把预乘 BGRA 写进它，不再另设 PNG 那样的交接池。
        owned_row_bytes: band.capacity(),
        elapsed: started.elapsed(),
        decode_rows: decode,
        convert_rows: convert,
        visitor,
    })
}

/// 解码线程交给调用线程的一批展开后（未预乘）扫描行，按 `raw_len` 紧密排列。
struct RowBatch {
    y0: u32,
    rows: u32,
    data: Vec<u8>,
}

/// 单次扫描共享的行形状：原始行字节数、展开后的颜色类型与整幅几何。两个线程各自按值取用。
#[derive(Clone, Copy)]
struct RowShape {
    raw_len: usize,
    color: png::ColorType,
    size: StreamSize,
}

/// 行批字节目标：只决定交接次数与两线程能否重叠，不改变任何解码语义。48k 样本（行跨度
/// 192 000 字节）下 16 MiB 批 = 87 行，整幅约 369 次交接。
///
/// 慢盘（F: USB-SSD，写盘 12.6s）实测：2 MiB 批（10 行、3200 次交接）把两个线程拖成锁步——
/// 解码线程阻塞 9.5s 等交接、调用线程阻塞 7.9s 等数据，构建 21.4s；16 MiB 批 14.2s；32 MiB 批
/// （160 行）反而退化到 15.0s。快盘（E: NVMe，写盘 2.0s）实测：同会话与 HEAD 交替 A/B 10 对中
/// 9 对更快，构建中位数 16.3s → 13.6s（-17%）。
const DECODE_BATCH_BYTES: usize = 16 * 1024 * 1024;
/// 行批的最大行数，同时约束取消响应延迟与窄行图片的单批尺寸。
const DECODE_BATCH_MAX_ROWS: usize = 128;
/// 缓冲池个数：1 批在解码、1 批在飞、1 批待回收，让两个线程都不必等待分配。少于 2 个池时唯一
/// 的缓冲要在读完一批后才能复用，两线程重新串行化，因此 2 是流水线的下限。
/// 池总量 = 3 × 16 MiB = 48 MiB，记在 `StreamBudget::decoder_bytes` 的 64 MiB 解码额度内：
/// 48k 真实探针峰值工作集 113.9 MiB（HEAD 同路径 66.7 MiB），仍在 `CacheBudget::builder_bytes`
/// 的 128 MiB 预算内。2 池实测慢 5%（同会话 4 对全输）但省 16 MiB，取 3 池。
const DECODE_BATCH_POOL: usize = 3;
/// 首批行数上限：让构建期粗览预览不必等满一整批。48k 实测首帧粗览：基线 11.5-14.9ms，首批 4 行
/// 时 17.0-18.9ms，等满 87 行则要 48-56ms。
const FIRST_BATCH_ROWS: u32 = 4;

/// 完整行用于瓦片构建。Adam7 第一遍的行每隔八列取一个像素，只用于提前发布粗览。
pub(crate) enum ScanRow<'a> {
    Complete(u32, &'a [u8]),
    Adam7Preview(u32, &'a [u8]),
}

/// Adam7 暂存文件由缓存构建目录持有，空间在解码前已计入缓存磁盘预算。
pub(crate) struct Adam7Staging<'a> {
    pub(crate) path: &'a Path,
    pub(crate) bytes: u64,
}

/// 按 y 升序借出完整的预乘 BGRA8 行。Adam7 粗览行可先到达，不参与完成行数。
pub(crate) fn scan_with_staging(
    path: &Path,
    page: Option<Page>,
    budget: StreamBudget,
    staging: Option<Adam7Staging<'_>>,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(ScanRow<'_>, StreamSize) -> Result<()>,
) -> Result<StreamReport> {
    let (container, size, _) = inspect_container(path, page)?;
    match container {
        Container::Png => scan_png(path, size, budget, staging, valid, visit),
        Container::BigTiff => {
            crate::image::tiff::scan_big(path, page, size, budget, valid, |y, row, size| {
                visit(ScanRow::Complete(y, row), size)
            })
        }
        container => scan_wic_bands(
            path,
            page,
            container,
            size,
            budget,
            valid,
            |y, row, size| visit(ScanRow::Complete(y, row), size),
        ),
    }
}

#[cfg(test)]
pub(crate) fn scan(
    path: &Path,
    budget: StreamBudget,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(u32, &[u8], StreamSize) -> Result<()>,
) -> Result<StreamReport> {
    scan_with_staging(path, None, budget, None, valid, |row, size| match row {
        ScanRow::Complete(y, row) => visit(y, row, size),
        ScanRow::Adam7Preview(..) => Ok(()),
    })
}

/// 非隔行 PNG 将解码放在工作线程，Adam7 在调用线程解码和重组。
///
/// inflate + 反滤波在 `png` 的 `read_row` 里是同一段串行工作，预乘和写盘又必须留在持有
/// `RowWriter` 的调用线程上，所以这里把前者搬到工作线程、两边用有界行批队列对接。
///
/// E: NVMe 真实 48k 探针（同会话与 HEAD 交替，10 对）：解码 11.9s 与预乘+写盘 3.4s 重叠后只保留
/// 较长的一段，构建墙钟中位数 16.3s → 13.6s（-17%，9 胜 1 负）；像素输出与 HEAD 逐位一致
/// （8 224 561 220 字节缓存 `pixels.bin` SHA256 相同）。代价是两线程争抢内存带宽与写盘队列：
/// 调用线程的 visitor 3.12s → 3.40s、写盘 2.03s → 2.27s，首帧粗览 12.6ms → 18.4ms，峰值工作集
/// 66.7 MiB → 113.9 MiB。
fn scan_png(
    path: &Path,
    size: StreamSize,
    budget: StreamBudget,
    staging: Option<Adam7Staging<'_>>,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(ScanRow<'_>, StreamSize) -> Result<()>,
) -> Result<StreamReport> {
    let started = Instant::now();
    ensure!(valid(), "PNG 扫描已取消");
    let rgba_len = row_layout(size, budget)?;
    // 与 open_source 同一共享位（含 DELETE）：这个句柄会随 BufReader 活到整场扫描结束。
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(crate::image::SOURCE_SHARE_MODE_RW)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)?;
    check_chunks(&mut file, &valid)?;
    let mut options = png::DecodeOptions::default();
    options.set_ignore_checksums(false);
    options.set_skip_ancillary_crc_failures(false);
    options.set_ignore_text_chunk(true);
    options.set_ignore_iccp_chunk(true);
    let mut decoder = png::Decoder::new_with_options(
        BufReader::with_capacity(PNG_READ_BUFFER_BYTES, file),
        options,
    );
    decoder.set_limits(png::Limits {
        bytes: budget.decoder_bytes,
    });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let reader = decoder.read_info()?;
    ensure!(
        reader.info().animation_control.is_none(),
        "超大图片路径暂不支持 APNG"
    );
    ensure!(
        reader.info().width == size.width && reader.info().height == size.height,
        "PNG 在打开过程中改变"
    );
    let (color, depth) = reader.output_color_type();
    ensure!(depth == png::BitDepth::Eight, "PNG 输出不是 8-bit");
    let raw_len = reader
        .output_line_size(size.width)
        .context("PNG 输出行长度溢出")?;
    ensure!(raw_len <= budget.row_bytes, "PNG 输出行超过预算");
    let shape = RowShape {
        raw_len,
        color,
        size,
    };
    if reader.info().interlaced {
        let staging = staging.context("Adam7 PNG 缺少缓存暂存空间")?;
        return adam7::scan(reader, shape, staging, valid, visit, started);
    }
    // 批行数上界：16 MiB 目标、128 行上限，再叠加"池内总行数不超过半帧"的行数收缩（高度 ≥ 6 时
    // 才收缩得到）。因此 `owned_row_bytes` 的绝对上界恒为 3 × 16 MiB + 一行预乘缓冲 ≤ 52 MiB；
    // 行数 ≤ 3 的极矮图会让池子达到甚至超过整幅位图，但绝对量只有十几 MiB（行宽上限 4 MiB）。
    let frame_rows = (size.height as usize / (2 * DECODE_BATCH_POOL)).max(1);
    let batch_rows = (DECODE_BATCH_BYTES / raw_len.max(1))
        .clamp(1, DECODE_BATCH_MAX_ROWS)
        .min(frame_rows)
        .max(1) as u32;
    let batch_bytes = raw_len * batch_rows as usize;
    let mut bgra = allocated(rgba_len)?;
    // 在飞队列只留 1 批：实测再深并没有让调用线程更早拿到数据，反而多占一整批内存。
    let (tx, rx) = sync_channel::<Result<RowBatch>>(1);
    let (free_tx, free_rx) = sync_channel::<Vec<u8>>(DECODE_BATCH_POOL);
    for _ in 0..DECODE_BATCH_POOL {
        free_tx
            .send(allocated(batch_bytes)?)
            .map_err(|_| anyhow!("行批缓冲池初始化失败"))?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let (consumed, worker) = thread::scope(|scope| {
        let decoder_thread = scope
            .spawn(move || decode_rows_worker(reader, shape, batch_rows, free_rx, tx, worker_stop));
        // consume_rows 拿走两个通道端点，返回即丢弃；解码线程因此只可能被唤醒，不会被 join 卡住。
        let out = consume_rows(
            rx,
            free_tx,
            &mut bgra,
            shape,
            &valid,
            &mut |y, row, size| visit(ScanRow::Complete(y, row), size),
        );
        stop.store(true, Ordering::Relaxed);
        (out, decoder_thread.join())
    });
    let (decode_rows, worker_err) = worker.map_err(|_| anyhow!("PNG 解码线程 panic"))?;
    let (rows, convert_rows, visitor, consumer_err) = consumed;
    // 调用线程的错误（取消、写盘失败）优先，它才是用户实际触发的那条路径。
    if let Some(error) = consumer_err {
        return Err(error);
    }
    if let Some(error) = worker_err {
        return Err(error);
    }
    ensure!(rows == size.height, "PNG 扫描行数量不符");
    ensure!(valid(), "PNG 扫描已取消");
    Ok(StreamReport {
        container: Container::Png,
        size,
        rows,
        owned_row_bytes: batch_bytes * DECODE_BATCH_POOL + bgra.capacity(),
        elapsed: started.elapsed(),
        decode_rows,
        convert_rows,
        visitor,
    })
}

/// 解码线程：把 `read_row`（内含 inflate + 反滤波 + 元数据展开）按行批交给调用线程。
/// 返回 (解码阶段累计耗时, 交付/收尾错误)；错误只在这里记账，由调用线程统一抛出。
fn decode_rows_worker(
    mut reader: png::Reader<BufReader<File>>,
    shape: RowShape,
    batch_rows: u32,
    free_rx: Receiver<Vec<u8>>,
    tx: SyncSender<Result<RowBatch>>,
    stop: Arc<AtomicBool>,
) -> (Duration, Option<anyhow::Error>) {
    let RowShape { raw_len, size, .. } = shape;
    let total_rows = size.height;
    let mut decode = Duration::ZERO;
    let mut y = 0u32;
    while y < total_rows {
        if stop.load(Ordering::Relaxed) {
            return (decode, Some(anyhow!("PNG 扫描已取消")));
        }
        let mut data = match free_rx.recv() {
            Ok(data) => data,
            Err(_) => return (decode, None),
        };
        // 首批只交付几行：构建期粗览预览（P08-C）靠 visit 的早期行发布首帧，等一整批 16 MiB
        // 会把首帧从 ~15ms 推到 ~50ms。后续批按大粒度交接，把唤醒开销压到 390 次。
        let want = if y == 0 {
            FIRST_BATCH_ROWS.min(batch_rows)
        } else {
            batch_rows
        };
        let take = want.min(total_rows - y);
        // 缓冲由本函数与调用线程共用同一 `batch_rows` 算出；跨线程前再确认一次，宁可报错也不越界。
        if take as usize * raw_len > data.len() {
            return (
                decode,
                Some(anyhow!("行批缓冲装不下 {take} 行 × {raw_len} 字节")),
            );
        }
        let at = Instant::now();
        let read = (|| -> Result<()> {
            for slot in 0..take {
                let off = slot as usize * raw_len;
                ensure!(
                    reader.read_row(&mut data[off..off + raw_len])?.is_some(),
                    "PNG 缺少扫描行"
                );
            }
            Ok(())
        })();
        decode += at.elapsed();
        if let Err(error) = read {
            return (decode, Some(error));
        }
        if tx
            .send(Ok(RowBatch {
                y0: y,
                rows: take,
                data,
            }))
            .is_err()
        {
            return (decode, None);
        }
        y += take;
    }
    let at = Instant::now();
    let tail = (|| -> Result<()> {
        ensure!(reader.next_row()?.is_none(), "PNG 扫描行数量不符");
        Ok(reader.finish()?)
    })();
    decode += at.elapsed();
    (decode, tail.err())
}

/// 调用线程：预乘成 BGRA 后逐行交给 visitor，并把用完的行批送回缓冲池。
/// 返回 (已交付行数, 预乘耗时, visitor 耗时, 错误)。
fn consume_rows(
    rx: Receiver<Result<RowBatch>>,
    free_tx: SyncSender<Vec<u8>>,
    bgra: &mut [u8],
    shape: RowShape,
    valid: &impl Fn() -> bool,
    visit: &mut impl FnMut(u32, &[u8], StreamSize) -> Result<()>,
) -> (u32, Duration, Duration, Option<anyhow::Error>) {
    let RowShape {
        raw_len,
        color,
        size,
    } = shape;
    let mut rows = 0u32;
    let mut convert = Duration::ZERO;
    let mut visitor = Duration::ZERO;
    while rows < size.height {
        if !valid() {
            return (rows, convert, visitor, Some(anyhow!("PNG 扫描已取消")));
        }
        let batch = match rx.recv() {
            Ok(Ok(batch)) => batch,
            Ok(Err(error)) => return (rows, convert, visitor, Some(error)),
            Err(_) => {
                return (
                    rows,
                    convert,
                    visitor,
                    Some(anyhow!("PNG 解码线程提前结束")),
                );
            }
        };
        let RowBatch { y0, rows: n, data } = batch;
        for slot in 0..n {
            let off = slot as usize * raw_len;
            let at = Instant::now();
            let converted = convert_row(&data[off..off + raw_len], bgra, color);
            convert += at.elapsed();
            if let Err(error) = converted {
                return (rows, convert, visitor, Some(error));
            }
            if !valid() {
                return (rows, convert, visitor, Some(anyhow!("PNG 扫描已取消")));
            }
            let at = Instant::now();
            let visited = visit(y0 + slot, bgra, size);
            visitor += at.elapsed();
            if let Err(error) = visited {
                return (rows, convert, visitor, Some(error));
            }
            rows += 1;
        }
        // 归还缓冲只在解码线程还活着时才有必要；它已退出时归还必然失败，但剩余的批仍留在通道里
        // 可读，所以这里不能当成错误——否则会漏掉尾批，把正常的收尾报成"扫描行数量不符"。
        let _ = free_tx.send(data);
    }
    (rows, convert, visitor, None)
}

thread_local! {
    /// 测试专用计数：本线程经 `allocated` 申请过几次、共多少字节。
    ///
    /// `allocated` 是这条路径**唯一**的行/条带/像素缓冲入口（PNG 的行批池、预乘缓冲与 WIC 条带
    /// 都走它），所以"在分配像素缓冲之前就拒绝"是一句可以观测的判断，而不只是措辞。头检自己的
    /// 段表小缓冲（`inspect_jpeg` 的 `head`/`tail`）故意不经它：那不是像素内存。
    #[cfg(test)]
    static PIXEL_ALLOCATIONS: std::cell::Cell<(u32, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// 把本线程的像素缓冲计数清零；紧接着跑一条应当被拒的扫描，再读回来断言仍是 0。
#[cfg(test)]
pub(crate) fn reset_pixel_allocations() {
    PIXEL_ALLOCATIONS.with(|value| value.set((0, 0)));
}

/// 自上次清零以来本线程经 `allocated` 申请的（次数, 字节数）。
#[cfg(test)]
pub(crate) fn pixel_allocations() -> (u32, usize) {
    PIXEL_ALLOCATIONS.with(|value| value.get())
}

/// 使用可返回错误的分配，调用方已验证相应资源预算。
pub(crate) fn allocated(len: usize) -> Result<Vec<u8>> {
    #[cfg(test)]
    PIXEL_ALLOCATIONS.with(|value| {
        let (count, bytes) = value.get();
        value.set((count + 1, bytes + len));
    });
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .context("像素/缓存内存分配失败")?;
    bytes.resize(len, 0);
    Ok(bytes)
}

#[inline(always)]
fn premultiply_channel(c: u8, a: u8) -> u8 {
    // 对所有 0..=255 组合与 (c * a + 127) / 255 逐位一致，避免每像素整数除法。
    let t = u32::from(c) * u32::from(a) + 127;
    ((t + 1 + (t >> 8)) >> 8) as u8
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn convert_rgba_avx2(raw: &[u8], output: &mut [u8]) {
    use std::arch::x86_64::*;

    let chunks = raw.len() / 32;
    let swap_rb = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);
    let c127 = _mm256_set1_epi16(127);
    let c1 = _mm256_set1_epi16(1);

    let mut i = 0usize;
    while i < chunks {
        let off = i * 32;
        // SAFETY: raw 与 output 等长且 off + 32 <= len，使用未对齐向量加载。
        let px = unsafe { _mm256_loadu_si256(raw.as_ptr().add(off).cast()) };
        let res = if _mm256_testc_si256(px, alpha_mask) != 0 {
            _mm256_shuffle_epi8(px, swap_rb)
        } else {
            let lo = _mm256_cvtepu8_epi16(_mm256_castsi256_si128(px));
            let hi = _mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(px));

            let lo_bgra = _mm256_shufflehi_epi16::<0xC6>(_mm256_shufflelo_epi16::<0xC6>(lo));
            let lo_a = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(lo_bgra));
            let lo_t = _mm256_add_epi16(_mm256_mullo_epi16(lo_bgra, lo_a), c127);
            let lo_p = _mm256_srli_epi16::<8>(_mm256_add_epi16(
                _mm256_add_epi16(lo_t, c1),
                _mm256_srli_epi16::<8>(lo_t),
            ));
            let lo_out = _mm256_blend_epi16::<0x88>(lo_p, lo_bgra);

            let hi_bgra = _mm256_shufflehi_epi16::<0xC6>(_mm256_shufflelo_epi16::<0xC6>(hi));
            let hi_a = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(hi_bgra));
            let hi_t = _mm256_add_epi16(_mm256_mullo_epi16(hi_bgra, hi_a), c127);
            let hi_p = _mm256_srli_epi16::<8>(_mm256_add_epi16(
                _mm256_add_epi16(hi_t, c1),
                _mm256_srli_epi16::<8>(hi_t),
            ));
            let hi_out = _mm256_blend_epi16::<0x88>(hi_p, hi_bgra);

            _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi16(lo_out, hi_out))
        };
        // SAFETY: output 与 raw 等长且 off + 32 <= output.len()，使用未对齐存储。
        unsafe { _mm256_storeu_si256(output.as_mut_ptr().add(off).cast(), res) };
        i += 1;
    }

    let tail = chunks * 32;
    convert_rgba_scalar(&raw[tail..], &mut output[tail..]);
}

fn convert_rgba_scalar(raw: &[u8], output: &mut [u8]) {
    for (src, dst) in raw
        .as_chunks::<4>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<4>().0)
    {
        let a = src[3];
        if a == 255 {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        } else if a == 0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            dst[0] = premultiply_channel(src[2], a);
            dst[1] = premultiply_channel(src[1], a);
            dst[2] = premultiply_channel(src[0], a);
            dst[3] = a;
        }
    }
}

fn convert_row(raw: &[u8], output: &mut [u8], color: png::ColorType) -> Result<()> {
    let channels = match color {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        _ => bail!("PNG 格式展开失败"),
    };
    ensure!(
        raw.len() / channels == output.len() / 4 && raw.len().is_multiple_of(channels),
        "PNG 行布局不符"
    );
    // 和预乘 BGRA 契约一致；在当前编码值域按四舍五入计算，不做 ICC/HDR 转换。
    match color {
        png::ColorType::Rgba => {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: 已在运行期确认 CPU 支持 AVX2，且上方 ensure 保证 raw 与 output 等长。
                unsafe { convert_rgba_avx2(raw, output) };
                return Ok(());
            }
            convert_rgba_scalar(raw, output);
        }
        png::ColorType::Rgb => {
            for (src, dst) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(output.as_chunks_mut::<4>().0)
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
        }
        png::ColorType::Grayscale => {
            for (&g, dst) in raw.iter().zip(output.as_chunks_mut::<4>().0) {
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
                dst[3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (src, dst) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(output.as_chunks_mut::<4>().0)
            {
                let a = src[1];
                let v = premultiply_channel(src[0], a);
                dst[0] = v;
                dst[1] = v;
                dst[2] = v;
                dst[3] = a;
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// 测试暂存根目录的命名公式（纯函数，同 tick 唯一性用例直接喂参数）。
    /// pid 挡进程间撞名，墙钟 tick 挡进程重启后撞旧目录，seq 挡同进程同 tick 的并发撞名——
    /// 少了 seq 就是 2026-12-18 那批红形的来源：Windows 墙钟按 100ns 甚至更粗粒度前进，
    /// 两条线程落在同一个 tick 会拿到逐字符相同的名字。
    fn scratch_dir_name(prefix: &str, pid: u32, tick: u128, seq: u64) -> String {
        format!("{prefix}-{pid}-{tick}-{seq}")
    }

    /// 全仓测试共用的独占暂存根目录：`PIXSTRIDE_TEST_ROOT` 存在则落在仓库外，
    /// 命名 `前缀-pid-墙钟纳秒-进程内序号`，`create_dir` 独占创建，
    /// 撞 `AlreadyExists` 换序号重试（预算 `ROOT_RETRY_BUDGET`）。
    /// 各测试模块的本地 Scratch/TempDir 一律转发到这里，不再各自拼名字。
    pub(crate) fn scratch_root(prefix: &str) -> std::path::PathBuf {
        let base = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&base).unwrap();
        for _ in 0..ROOT_RETRY_BUDGET {
            let seq = NEXT_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tick = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = base.join(scratch_dir_name(prefix, std::process::id(), tick, seq));
            match std::fs::create_dir(&p) {
                Ok(()) => return p,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("无法为测试创建独占根目录 {p:?}：{error}"),
            }
        }
        panic!(
            "测试根目录连续 {ROOT_RETRY_BUDGET} 次独占创建都撞到已存在路径：{}",
            base.display()
        )
    }

    /// 大图表语的仓库外根目录（前缀 `stage-c-` 是门禁与探针日志既有的指认形状）。
    pub(crate) fn root(name: &str) -> std::path::PathBuf {
        scratch_root(&format!("stage-c-{name}"))
    }

    /// 同一 pid + 同一 tick 下，序号必须把名字逐个分开；负面对照行演示旧裸公式的形状。
    #[test]
    fn scratch_dir_names_are_unique_within_one_clock_tick() {
        let tick = 1_797_000_000_000_000_000; // 任意固定值：这里测的正是「tick 相同」时的行为
        let names: Vec<String> = (0..64)
            .map(|seq| scratch_dir_name("pixstride-formats-jpg", 4242, tick, seq))
            .collect();
        let distinct: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "同 tick 下 64 个序号得到重名");
        // 负面对照：旧形状（前缀+tick，无序号、无 pid 之外维度）同 tick 必同名。
        let old_a = format!("pixstride-formats-jpg-{tick}");
        let old_b = format!("pixstride-formats-jpg-{tick}");
        assert_eq!(old_a, old_b, "对照行本身要能演示撞名，否则这条证据是空的");
    }

    /// 栅栏同刻放行 64 线程 × 8 轮独占创建：路径两两不同且真实存在。
    /// 与 `image::navigation::tests::concurrent_scratch_directories_never_collide` 同配方；
    /// 不加栅栏的散循环抓不住同 tick 撞车（2026-12-18 实测三轮全绿放行过旧命名）。
    #[test]
    fn scratch_roots_never_collide_across_barriered_threads() {
        const THREADS: usize = 64;
        const ROUNDS: usize = 8;
        let mut created: Vec<std::path::PathBuf> = Vec::new();
        for _ in 0..ROUNDS {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let barrier = std::sync::Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        scratch_root("race-stream")
                    })
                })
                .collect();
            for h in handles {
                created.push(h.join().unwrap());
            }
        }
        let distinct: std::collections::HashSet<&std::path::PathBuf> = created.iter().collect();
        assert_eq!(
            distinct.len(),
            created.len(),
            "{} 次独占申请里出现共享目录",
            created.len()
        );
        for p in &created {
            assert!(p.is_dir(), "独占申请返回了不存在的目录 {p:?}");
        }
        for p in &created {
            let _ = std::fs::remove_dir_all(p);
        }
    }

    /// 独占创建的重试预算，与 `image::gif_tests::NEXT_FIXTURE_RETRY_BUDGET` 同口径。
    const ROOT_RETRY_BUDGET: u32 = 64;
    /// 本进程内单调递增的夹具序号，保证同一时钟 tick 里的并发申请也各得其所。
    static NEXT_ROOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub(crate) fn generate(path: &Path, width: u32, height: u32) -> Result<()> {
        let mut e = png::Encoder::new(std::io::BufWriter::new(File::create(path)?), width, height);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut writer = e.write_header()?;
        {
            let mut stream = writer.stream_writer()?;
            let mut row = allocated(width as usize * 4)?;
            for y in 0..height {
                for x in 0..width {
                    let p = &mut row[x as usize * 4..x as usize * 4 + 4];
                    p.copy_from_slice(&[
                        (x % 256) as u8,
                        (y % 256) as u8,
                        ((x + y) % 256) as u8,
                        if (x + y) % 3 == 0 { 128 } else { 255 },
                    ]);
                }
                stream.write_all(&row)?;
            }
            stream.finish()?;
        }
        writer.finish()?;
        Ok(())
    }

    /// 合成像素公式；编码端与断言端共用同一份，抄两遍迟早各自漂移。
    ///
    /// 半透明带按 `(x + y) % 3` 分布，预乘分支（alpha 0/128/255）与 PNG 夹具同形。
    fn fixture_pixel(x: u32, y: u32, page: u32) -> [u8; 4] {
        [
            (x % 256) as u8,
            ((y + page * 37) % 256) as u8,
            ((x * 3 + y) % 256) as u8,
            if (x + y).is_multiple_of(3) { 128 } else { 255 },
        ]
    }

    /// 用系统 WIC 编码器把合成像素写成 JPEG（单页、不透明）或 TIFF（可多页、带 alpha）。
    ///
    /// 选"测试里现编"（任务给的路线 a）而不是提交二进制夹具：仓库里没有 `image` crate，
    /// 手写 JPEG 等于自己实现一遍 DCT + Huffman，那不是夹具而是第二个编解码器；而
    /// `tests/fixtures` 的已提交二进制约定要求字节可复现，现编的字节由系统 WIC 版本决定，
    /// 所以这里刻意*不*往仓库里写任何二进制，全部产物落在 `PIXSTRIDE_TEST_ROOT` 下并随用例删除。
    /// 代价是同一段像素在不同 Windows 图像扩展版本上编码出的字节可能不同——判据因此全部建立在
    /// "解码结果与 `decode_wic` 一致"上，不去比编码字节。
    fn encode_with_wic(
        path: &Path,
        container: &windows::core::GUID,
        pages: &[(u32, u32)],
        pixel_format: &windows::core::GUID,
        channels: usize,
    ) -> Result<()> {
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::{IWICImagingFactory, WICBitmapEncoderNoCache};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::core::PCWSTR;
        // 夹具自己负责 COM：`scan` 与对照的 `decode_wic` 都要求当前线程已初始化 MTA，
        // 而测试线程不保证这点。`ComMta` 是引用计数式的 RAII 包装，重复初始化只会配对递增。
        let _com = crate::image::ComMta::initialize()?;
        let factory: IWICImagingFactory =
            // SAFETY: 调用方已初始化当前线程的 COM MTA；进程内 COM Factory 由本地变量持有，
            // 在函数返回前释放，早于 `ComMta` 的 CoUninitialize。
            unsafe { CoCreateInstance(&windows::Win32::Graphics::Imaging::CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .context("创建 WIC Imaging Factory 失败")?;
        let wide = crate::image::wide_nul(path);
        // SAFETY: 全部 WIC 对象在同一 MTA 线程上创建并在本函数内释放；`wide` 以 NUL 结尾且
        // 在调用期间有效。
        unsafe {
            let stream = factory.CreateStream()?;
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
            let encoder = factory.CreateEncoder(container, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            for (page, (width, height)) in pages.iter().enumerate() {
                let page = page as u32;
                let (mut frame, mut options) = (None, None);
                encoder.CreateNewFrame(&mut frame, &mut options)?;
                let frame = frame.context("缺少编码帧")?;
                frame.Initialize(None)?;
                frame.SetSize(*width, *height)?;
                let mut format = *pixel_format;
                frame.SetPixelFormat(&mut format)?;
                ensure!(
                    format == *pixel_format,
                    "WIC 把测试编码像素格式换成了 {format:?}，夹具与断言不再一致"
                );
                let stride = *width as usize * channels;
                // 只有 PBGRA 目标才在写入前预乘；WIC 的 TIFF 编码器会把请求的 PBGRA 换成 BGRA
                // （见下面的 `SetPixelFormat` 一致性检查），夹具必须按它真正接受的格式写直通 alpha。
                let premultiply = *pixel_format
                    == windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppPBGRA;
                let mut rows = vec![0u8; stride * *height as usize];
                for y in 0..*height {
                    for x in 0..*width {
                        let [r, g, b, a] = fixture_pixel(x, y, page);
                        let at = (y as usize * stride) + x as usize * channels;
                        // 通道顺序按格式给：BGR(A) 一律直通 alpha 写入，预乘只在 PBGRA 下做。
                        // 写成非预乘而声称是 PBGRA，等于让夹具自带一层看不见的舍入。
                        let (b2, g2, r2) = if premultiply && a != 255 {
                            (
                                premultiply_channel(b, a),
                                premultiply_channel(g, a),
                                premultiply_channel(r, a),
                            )
                        } else {
                            (b, g, r)
                        };
                        rows[at] = b2;
                        rows[at + 1] = g2;
                        rows[at + 2] = r2;
                        if channels == 4 {
                            rows[at + 3] = a;
                        }
                    }
                }
                frame.WritePixels(*height, stride as u32, &rows)?;
                frame.Commit()?;
            }
            encoder.Commit()?;
        }
        Ok(())
    }

    /// 单页 JPEG 夹具。
    pub(crate) fn generate_jpeg(path: &Path, width: u32, height: u32) -> Result<()> {
        encode_with_wic(
            path,
            &windows::Win32::Graphics::Imaging::GUID_ContainerFormatJpeg,
            &[(width, height)],
            &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat24bppBGR,
            3,
        )
    }

    /// 在 SOI 之后插入一段只含 Orientation=`code` 的 APP1/EXIF，压缩扫描数据逐字节不变。
    ///
    /// 与 `image::orientation_tests::Fixture::write` 同一手法（那里是普通尺寸，这里是超大图）：
    /// 手写 JPEG 等于再造一个编码器，而方向这件事只需要一个段表条目就能钉住。放在 SOI 之后第一段，
    /// `parse_jpeg_exif_orientation` 先看到它，就不会再去看 WIC 编码器自己写的 APP0/APP1。
    pub(crate) fn write_exif_orientation(path: &Path, code: u16) -> Result<()> {
        let bytes = std::fs::read(path)?;
        anyhow::ensure!(bytes.starts_with(&[0xff, 0xd8]), "夹具不是 JPEG");
        let mut exif = Vec::new();
        exif.extend_from_slice(b"Exif\0\0");
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes()); // TIFF 版本
        exif.extend_from_slice(&8u32.to_le_bytes()); // IFD0 紧跟 8 字节头
        exif.extend_from_slice(&1u16.to_le_bytes()); // 1 条目录项
        exif.extend_from_slice(&274u16.to_le_bytes()); // Orientation
        exif.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // 数量
        exif.extend_from_slice(&code.to_le_bytes()); // 内联值
        exif.extend_from_slice(&0u16.to_le_bytes());
        exif.extend_from_slice(&0u32.to_le_bytes()); // 下一个 IFD：无
        let mut patched = Vec::with_capacity(bytes.len() + exif.len() + 4);
        patched.extend_from_slice(&bytes[..2]);
        patched.extend_from_slice(&[0xff, 0xe1]);
        patched.extend_from_slice(&u16::try_from(exif.len() + 2)?.to_be_bytes());
        patched.extend_from_slice(&exif);
        patched.extend_from_slice(&bytes[2..]);
        std::fs::write(path, patched)?;
        Ok(())
    }

    /// 带 EXIF 方向的单页 JPEG 夹具：像素与 `generate_jpeg` 完全相同，只多一段方向 APP1。
    pub(crate) fn generate_jpeg_oriented(
        path: &Path,
        width: u32,
        height: u32,
        code: u16,
    ) -> Result<()> {
        generate_jpeg(path, width, height)?;
        write_exif_orientation(path, code)
    }

    /// 多页 TIFF 夹具；`pages` 每一项是一页的尺寸，页与页的像素由 `fixture_pixel` 的 page 位移区分。
    ///
    /// 用 32bppBGRA（直通 alpha）而不是 PBGRA：实测 WIC 的 TIFF 编码器会把请求的 PBGRA 换成
    /// BGRA，硬要求 PBGRA 会让夹具根本写不出来。直通 alpha 反而是更有力的判据——两条路径都
    /// 必须各自在解码端做同一次预乘，预乘口径不一致时等价性测试立刻红。
    pub(crate) fn generate_tiff(path: &Path, pages: &[(u32, u32)]) -> Result<()> {
        encode_with_wic(
            path,
            &windows::Win32::Graphics::Imaging::GUID_ContainerFormatTiff,
            pages,
            &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA,
            4,
        )
    }

    fn cmyk_fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/cmyk")
            .join(name)
    }

    fn assert_cmyk_bands(
        path: &Path,
        container: Container,
        width: u32,
        height: u32,
        orientation: u16,
        budget: StreamBudget,
    ) -> Result<()> {
        let size = inspect(path)?;
        assert_eq!(
            (size.width, size.height, size.exif_orientation()),
            (width, height, orientation)
        );
        let mut next = 0;
        let mut colors = [[0; 4]; 6];
        super::reset_pixel_allocations();
        let report = scan(
            path,
            budget,
            || true,
            |y, row, geometry| {
                assert_eq!((y, geometry), (next, size));
                assert_eq!(row.len(), width as usize * 4);
                next += 1;
                if y == height / 4 || y == height * 3 / 4 {
                    for (slot, x) in [width / 6, width / 2, width * 5 / 6]
                        .into_iter()
                        .enumerate()
                    {
                        let i = usize::from(y >= height / 2) * 3 + slot;
                        let at = x as usize * 4;
                        colors[i].copy_from_slice(&row[at..at + 4]);
                    }
                }
                Ok(())
            },
        )?;
        let (buffers, bytes) = super::pixel_allocations();
        assert_eq!(
            (next, report.rows, report.container, buffers),
            (height, height, container, 1)
        );
        assert_eq!(report.owned_row_bytes, bytes);
        assert!(
            bytes > 0
                && bytes <= budget.row_bytes
                && (bytes as u64) < u64::from(width) * u64::from(height) * 4
        );

        // WIC 的默认 CMYK 转换使用系统颜色。用色块关系核对反相、各墨色与 K。
        let [white, cyan, magenta, yellow, black, mixed] = colors;
        assert!(colors.iter().all(|pixel| pixel[3] == 255), "{colors:?}");
        assert!(white[..3].iter().all(|&v| v > 230), "{colors:?}");
        assert!(black[..3].iter().all(|&v| v < 70), "{colors:?}");
        assert!(cyan[0] > 120 && cyan[1] > 100 && cyan[2] < 80, "{colors:?}");
        assert!(
            magenta[0] > 80 && magenta[1] < 90 && magenta[2] > 150,
            "{colors:?}"
        );
        assert!(
            yellow[0] < 80 && yellow[1] > 160 && yellow[2] > 160,
            "{colors:?}"
        );
        assert!(mixed[0] < mixed[1] && mixed[1] < mixed[2], "{colors:?}");
        println!("{} {report:?} BGRA={colors:?}", path.display());
        Ok(())
    }

    #[test]
    fn cmyk_jpeg_bands_match_the_small_image_and_adobe_colors() -> Result<()> {
        let budget = StreamBudget {
            row_bytes: 96 * 4 * 7,
            ..StreamBudget::default()
        };
        for (name, orientation) in [("adobe-cmyk.jpg", 6), ("adobe-ycck.jpg", 1)] {
            let path = cmyk_fixture(name);
            assert_cmyk_bands(&path, Container::Jpeg, 96, 80, orientation, budget)?;
            println!(
                "{name} 与小图的最大通道差为 {}",
                assert_matches_full_decode(&path, budget, Container::Jpeg)?
            );
        }
        Ok(())
    }

    #[test]
    fn cmyk_tiff_bands_match_the_small_image_and_ink_colors() -> Result<()> {
        let budget = StreamBudget {
            row_bytes: 96 * 4 * 7,
            ..StreamBudget::default()
        };
        for name in ["cmyk-raw.tif", "cmyk-lzw.tif"] {
            let path = cmyk_fixture(name);
            assert_cmyk_bands(&path, Container::Tiff, 96, 80, 6, budget)?;
            println!(
                "{name} 与小图的最大通道差为 {}",
                assert_matches_full_decode(&path, budget, Container::Tiff)?
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "通过 PIXSTRIDE_STRESS_IMAGE 指定仓库外的 CMYK 合成大图"]
    fn cmyk_large_wic_probe() -> Result<()> {
        let path = std::path::PathBuf::from(
            std::env::var_os("PIXSTRIDE_STRESS_IMAGE").context("缺少 PIXSTRIDE_STRESS_IMAGE")?,
        );
        let (w, h) = (8192, 8256);
        let (container, orientation) = match path.file_name().and_then(|name| name.to_str()) {
            Some("adobe-cmyk.jpg") => (Container::Jpeg, 6),
            Some("adobe-ycck.jpg") => (Container::Jpeg, 1),
            Some("cmyk-raw.tif" | "cmyk-lzw.tif") => (Container::Tiff, 6),
            _ => bail!("请指定 make_cmyk.py --large 生成的基线 JPEG 或 TIFF"),
        };
        assert!(
            u64::from(w) * u64::from(h) * 4
                > crate::image::ImageBudget::default().max_decoded_bytes
        );
        assert_cmyk_bands(&path, container, w, h, orientation, StreamBudget::default())
    }

    /// 用 WIC 读出全幅预乘 BGRA，作为流式结果的对照；与 PNG 等价性测试同一套判据。
    fn wic_full_decode(path: &Path) -> Result<crate::image::DecodedImage> {
        let _com = crate::image::ComMta::initialize()?;
        let source = crate::image::SourceIdentity::read(path)?;
        crate::image::decode_wic(
            path,
            &source,
            crate::image::ImageBudget::default(),
            |_, _| {},
            || true,
        )
    }

    /// EXIF 方向编号 → "存储在第 (x,y) 的那个像素显示在哪个位置"的定义式。
    ///
    /// 这张表按 EXIF 规范独立写出，与 `image::orientation_tests::expected`（既有 oracle，
    /// 覆盖 1..=8）同一条定义式，**不调用** `ViewOrientation`：等价性判据必须由被测代码之外的
    /// 东西算出来。否则方向矩阵写反时参照和实现一起错、用例照样绿——这正是带方向的等价性
    /// 最容易做成假绿的地方。
    fn exif_display_map(code: u16, x: u32, y: u32, w: u32, h: u32) -> (u32, u32) {
        match code {
            2 => (w - 1 - x, y),
            3 => (w - 1 - x, h - 1 - y),
            4 => (x, h - 1 - y),
            5 => (y, x),
            6 => (h - 1 - y, x),
            7 => (h - 1 - y, w - 1 - x),
            8 => (y, w - 1 - x),
            _ => (x, y),
        }
    }

    /// 逐像素比对流式输出与 `decode_wic` 全幅输出，容差沿用 PNG 用例的 ±1（预乘舍入）。
    ///
    /// **按方向映射，不按行号直接比**：`decode_wic` 会先把 EXIF 方向烘焙进像素（静态路径的既定
    /// 语义，代价是攒下整幅帧），而条带行来源永远按解码序交付。于是"流式第 y 行 == 参照第 y 行"
    /// 只在方向 1 成立；带 2..8 的夹具必须把交付的像素按定义式放回显示序，再与参照整帧比。
    /// 判据本身没有放宽：仍然是**四通道逐像素**、覆盖整幅、容差 ±1，只是坐标口径换成
    /// "两条路径显示出来的那张图"——那才是它们应当相遇的那一层。
    /// 行序契约照旧断言：条带必须严格按解码序恰好交付原生 `height` 行（契约见 `scan` 的文档注释）。
    fn assert_matches_full_decode(
        path: &Path,
        budget: StreamBudget,
        expected_container: Container,
    ) -> Result<usize> {
        let size = inspect(path)?;
        let code = size.exif_orientation();
        let reference = wic_full_decode(path)?;
        let (display_width, display_height) = if (5..=8).contains(&code) {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        assert_eq!(
            (reference.width, reference.height),
            (display_width, display_height),
            "静态路径没有按 EXIF {code} 换向，参照与判据不再是同一件事"
        );
        let stride = reference.stride as usize;
        anyhow::ensure!(
            reference.pixels.len() == stride * reference.height as usize,
            "参照整帧长度与行跨度不符"
        );
        // 流式侧先把解码序的行按定义式摊进显示序缓冲，再一次性与参照比；
        // 边交付边比会漏掉"两行写到同一个显示位置"这种覆盖错误（镜像/转置才犯得出来）。
        let mut delivered = vec![0u8; display_width as usize * display_height as usize * 4];
        let mut order = Vec::new();
        let report = scan(
            path,
            budget,
            || true,
            |y, row, size| {
                order.push(y);
                anyhow::ensure!(
                    row.len() == usize::try_from(size.width)? * 4,
                    "行长度 {:#x} 与宽度 {} 不符",
                    row.len(),
                    size.width
                );
                for x in 0..size.width as usize {
                    let (dx, dy) = exif_display_map(code, x as u32, y, size.width, size.height);
                    let at = (dy as usize * display_width as usize + dx as usize) * 4;
                    delivered[at..at + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                }
                Ok(())
            },
        )?;
        assert_eq!(report.container, expected_container);
        assert_eq!(
            report.rows, size.height,
            "条带必须按原生行数交付，与显示方向无关"
        );
        assert_eq!(
            order,
            (0..size.height).collect::<Vec<u32>>(),
            "行序被打乱（条带的交付契约就是解码序）"
        );
        let mut worst = 0u8;
        let mut first_bad = None;
        for y in 0..display_height as usize {
            for x in 0..display_width as usize {
                let actual = &delivered[(y * display_width as usize + x) * 4..][..4];
                let expected = &reference.pixels[y * stride + x * 4..][..4];
                for channel in 0..4 {
                    let diff = actual[channel].abs_diff(expected[channel]);
                    if diff > worst {
                        worst = diff;
                    }
                    if diff > 1 && first_bad.is_none() {
                        first_bad = Some(format!(
                            "显示({x},{y}) 通道 {channel}：流式 {} vs 静态 {}",
                            actual[channel], expected[channel]
                        ));
                    }
                }
            }
        }
        anyhow::ensure!(
            worst <= 1,
            "WIC 像素差异超过预乘舍入误差（EXIF {code}）：{}",
            first_bad.unwrap_or_default()
        );
        Ok(worst as usize)
    }

    /// `root()` 的独占性守卫：并发申请的根目录必须两两不同。共用根目录的用例会共用同一个
    /// `tiles` 缓存根，一条用例的清理就会打到另一条正在使用的缓存上（与
    /// `image::gif_tests::fixture_directories_stay_isolated_under_concurrent_requests` 同一条防线）。
    #[test]
    fn test_roots_stay_isolated_under_concurrent_requests() {
        const THREADS: usize = 16;
        const PER_THREAD: usize = 4;
        let gate = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let mut workers = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let gate = std::sync::Arc::clone(&gate);
            workers.push(std::thread::spawn(move || {
                gate.wait();
                (0..PER_THREAD)
                    .map(|_| root("isolation"))
                    .collect::<Vec<std::path::PathBuf>>()
            }));
        }
        let mut roots = Vec::with_capacity(THREADS * PER_THREAD);
        for worker in workers {
            roots.extend(worker.join().expect("夹具线程异常退出"));
        }
        let distinct = roots.iter().collect::<std::collections::HashSet<_>>().len();
        assert_eq!(
            distinct,
            roots.len(),
            "{THREADS} 线程 × {PER_THREAD} 次并发申请只拿到 {distinct} 条不同根目录"
        );
        for path in &roots {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[test]
    fn jpeg_bands_match_the_wic_full_decode() -> Result<()> {
        let root = root("jpeg-rows");
        let path = root.join("own.jpg");
        generate_jpeg(&path, 1025, 769)?;
        let worst = assert_matches_full_decode(&path, StreamBudget::default(), Container::Jpeg)?;
        // 一份条带缓冲必须远小于整幅位图，否则"流式"只是换了个名字的整幅解码。
        let full = 1025usize * 769 * 4;
        let report = scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(()))?;
        assert!(report.owned_row_bytes <= StreamBudget::default().row_bytes);
        assert!(report.owned_row_bytes < full, "条带缓冲超过整幅位图");
        println!(
            "JPEG bands: 1025x769 owned_row_bytes={}/{} full={} worst_diff={worst}",
            report.owned_row_bytes,
            StreamBudget::default().row_bytes,
            full,
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn tiff_orientation_matches_static_pixels_for_all_eight_codes() -> Result<()> {
        let root = root("tiff-orientation");
        for code in 1..=8 {
            let path = root.join(format!("{code}.tif"));
            crate::image::formats_tests::write_oriented_tiff(&path, &[(37, 21)], true, code)?;
            assert_eq!(inspect(&path)?.exif_orientation(), code);
            assert_eq!(
                assert_matches_full_decode(&path, StreamBudget::default(), Container::Tiff)?,
                0
            );
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn tiff_bands_match_the_wic_full_decode_and_take_page_zero() -> Result<()> {
        let root = root("tiff-rows");
        let path = root.join("own.tif");
        // 第 1 页尺寸刻意不同：取错页时 `inspect` 的几何与 `decode_wic` 立刻对不上。
        generate_tiff(&path, &[(901, 733), (301, 211)])?;
        let size = inspect(&path)?;
        assert_eq!(
            (size.width, size.height),
            (901, 733),
            "多页 TIFF 应按首页给几何"
        );
        let worst = assert_matches_full_decode(&path, StreamBudget::default(), Container::Tiff)?;
        // 第 0 页的像素公式：page=0，所以 (x, y) 处是 (x, y, 3x+y)，alpha 按 (x+y)%3 给 128/255。
        // 交付契约是预乘 BGRA，所以断言端自己按公式做一次预乘，而不是拿原始值去比。
        // 取一处两页必然不同的列，把"确实读的是第 0 页"钉成像素断言，而不只是尺寸断言。
        let mut hits = 0usize;
        scan(
            &path,
            StreamBudget::default(),
            || true,
            |y, row, _| {
                let [b, g, r, a] = row[40..44].try_into()?;
                let [expect_r, expect_g, expect_b, expect_a] = fixture_pixel(10, y, 0);
                let want = |value: u8| premultiply_channel(value, expect_a);
                anyhow::ensure!(
                    a == expect_a
                        && b.abs_diff(want(expect_b)) <= 1
                        && g.abs_diff(want(expect_g)) <= 1
                        && r.abs_diff(want(expect_r)) <= 1,
                    "第 {y} 行第 10 列不是第 0 页的预乘像素：读到 [{b},{g},{r},{a}]"
                );
                hits += 1;
                Ok(())
            },
        )?;
        assert_eq!(hits, 733);
        println!("TIFF page 0: 901x733 worst_diff={worst}");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn wic_band_buffer_stays_within_the_row_budget() -> Result<()> {
        let root = root("jpeg-budget");
        let path = root.join("wide.jpg");
        // 行跨度 4096 × 4 = 16 KiB：把行预算压到刚好两行，条带就必须被预算夹住。
        generate_jpeg(&path, 4096, 65)?;
        let budget = StreamBudget {
            row_bytes: 32 * 1024,
            ..StreamBudget::default()
        };
        let report = scan(&path, budget, || true, |_, _, _| Ok(()))?;
        assert_eq!(report.rows, 65);
        assert_eq!(report.container, Container::Jpeg);
        // 这条是变异判据 (c)：去掉预算夹取后 owned_row_bytes 会立刻越过 row_bytes。
        assert!(
            report.owned_row_bytes <= budget.row_bytes,
            "条带缓冲 {} 字节超过行预算 {}",
            report.owned_row_bytes,
            budget.row_bytes
        );
        assert!(
            report.owned_row_bytes < 4096 * 65 * 4,
            "条带缓冲不小于整幅位图，说明这不是流式路径"
        );
        // 比行跨度还小的预算必须被拒绝，而不是偷偷分配一个更大的缓冲。
        let tight = StreamBudget {
            row_bytes: 4096,
            ..StreamBudget::default()
        };
        let message = scan(&path, tight, || true, |_, _, _| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(message.contains("JPEG"), "文案应点明容器：{message}");
        assert!(message.contains("预算"), "文案应指向预算：{message}");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn wic_scan_cancels_between_bands_without_full_bitmap() -> Result<()> {
        let root = root("jpeg-cancel");
        let path = root.join("own.jpg");
        generate_jpeg(&path, 1025, 769)?;
        let budget = StreamBudget {
            row_bytes: 64 * 1024,
            ..StreamBudget::default()
        };
        let delivered = std::cell::Cell::new(0u32);
        let active = std::cell::Cell::new(true);
        let error = scan(
            &path,
            budget,
            || active.get(),
            |y, _, _| {
                delivered.set(y + 1);
                if y >= 8 {
                    active.set(false);
                }
                Ok(())
            },
        )
        .expect_err("取消后必须报错");
        let text = format!("{error:#}");
        assert!(text.contains("取消"), "取消文案应含「取消」：{text}");
        assert!(
            delivered.get() < 769,
            "取消后仍交付了整幅 {} 行，说明没有真正中断",
            delivered.get()
        );
        // 可观测的峰值就是这条路径自己持有的行内存；它必须始终小于整幅位图，
        // 这才是"没有把整帧攒出来"的那条硬证据。
        let peak = scan(&path, budget, || true, |_, _, _| Ok(()))?.owned_row_bytes;
        assert!(peak <= budget.row_bytes);
        assert!(peak < 1025 * 769 * 4, "条带峰值 {peak} 不小于整幅位图");
        println!(
            "JPEG cancel: delivered={}/769 rows, band_peak={peak} bytes, row_budget={}, full_bitmap={}",
            delivered.get(),
            budget.row_bytes,
            1025 * 769 * 4
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn containers_come_from_magic_bytes_not_extension() -> Result<()> {
        let root = root("magic");
        // 内容是 JPEG、扩展名是 .png：按内容判定容器，几何与像素都走 JPEG 条带。
        let mislabeled = root.join("actually-jpeg.png");
        generate_jpeg(&mislabeled, 513, 257)?;
        let size = inspect(&mislabeled)?;
        assert_eq!((size.width, size.height), (513, 257));
        assert_eq!(
            scan(
                &mislabeled,
                StreamBudget::default(),
                || true,
                |_, _, _| Ok(())
            )?
            .container,
            Container::Jpeg
        );
        // 内容是 PNG、扩展名是 .jpg：仍然走 PNG 行批，owned_row_bytes 的口径保持 PNG 原样。
        let reversed = root.join("actually-png.jpg");
        generate(&reversed, 64, 48)?;
        let report = scan(
            &reversed,
            StreamBudget::default(),
            || true,
            |_, _, _| Ok(()),
        )?;
        assert_eq!(report.container, Container::Png);
        assert_eq!((report.size.width, report.size.height), (64, 48));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn unreadable_and_unsupported_inputs_fail_in_plain_chinese_without_panicking() -> Result<()> {
        let root = root("wic-corrupt");
        let expect_error = |path: &Path, need: &str, case: &str| -> Result<()> {
            let error = scan(path, StreamBudget::default(), || true, |_, _, _| Ok(()))
                .err()
                .with_context(|| format!("{case} 必须失败而不是交付半张图"))?;
            let text = format!("{error:#}");
            anyhow::ensure!(
                text.chars()
                    .any(|c| (0x4e00..=0x9fff).contains(&(c as u32))),
                "{case} 的提示应是中文：{text}"
            );
            anyhow::ensure!(text.contains(need), "{case} 的提示应含「{need}」：{text}");
            println!("{case} → {text}");
            Ok(())
        };
        // 截断 JPEG：实测 WIC 对被砍掉扫描数据的 JPEG 是宽容的，它照样交付剩下的行而不报错，
        // 所以"截断"这件事只能由本路径自己判（尾部没有 EOI 就是截断），不能等 WIC 给 HRESULT。
        let jpeg = root.join("own.jpg");
        generate_jpeg(&jpeg, 801, 601)?;
        let full = std::fs::read(&jpeg)?;
        let truncated = root.join("truncated.jpg");
        std::fs::write(&truncated, &full[..full.len() / 3])?;
        expect_error(&truncated, "截断", "截断 JPEG")?;
        // 只留头部几十字节（连 SOF 都没写完）：走的是段表截断那条分支，同样是中文判据。
        let stub = root.join("stub.jpg");
        std::fs::write(&stub, &full[..24])?;
        expect_error(&stub, "JPEG", "只剩头的 JPEG")?;
        // 有 JPEG 签名、段表却是垃圾的伪装文件：在头检阶段就失败，不必走到 WIC；
        // 判据是"点名容器并说明段表哪里不对"，而不是硬要求一条没发生过的 HRESULT。
        let wrong_codec = root.join("wrong-codec.jpg");
        std::fs::write(
            &wrong_codec,
            b"\xff\xd8\xff\xe0not a jpeg payload at all\xff\xd9",
        )?;
        expect_error(&wrong_codec, "JPEG", "伪装成 JPEG 的数据")?;

        let empty = root.join("empty.jpg");
        std::fs::write(&empty, b"")?;
        expect_error(&empty, "为空", "零字节文件")?;

        let bogus = root.join("bogus.png");
        std::fs::write(&bogus, b"not any image container at all")?;
        expect_error(&bogus, "不是受支持的大图容器", "假魔术字节")?;

        let bigtiff = root.join("big.tif");
        std::fs::write(&bigtiff, b"II\x2b\x00\x08\x00\x00\x00")?;
        expect_error(&bigtiff, "BigTIFF", "BigTIFF")?;

        // 12-bit 位深：本路径的 8/16-bit 契约之外，头检就在分配前拒掉。
        let odd = root.join("twelve.tif");
        write_raw_tiff(&odd, 64, 48, 12, 3, 2)?;
        expect_error(&odd, "位深", "12-bit TIFF")?;
        // 16-bit CMYK TIFF 超出已验证的 8-bit 范围。
        let cmyk = root.join("cmyk.tif");
        write_raw_tiff(&cmyk, 64, 48, 16, 4, 5)?;
        expect_error(&cmyk, "CMYK", "CMYK TIFF")?;
        // 头声明了像素、文件里却没有：IFD 自洽所以头检放行，失败发生在 WIC 交付像素时，
        // 这条才是"必须带 HRESULT"的那个契约——读不出像素的唯一格式。
        let no_data = root.join("no-data.tif");
        write_raw_tiff(&no_data, 96, 64, 8, 3, 2)?;
        let shrink = root.join("shrunk.tif");
        let bytes = std::fs::read(&no_data)?;
        std::fs::write(&shrink, &bytes[..bytes.len() - 96 * 64 * 3 / 2])?;
        expect_error(&shrink, "HRESULT", "缺像素数据的 TIFF")?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 手写最小 TIFF：只有头部、一个 IFD 与交错未压缩像素，用来合成 WIC 编码器给不了的子格式
    /// （非 8-bit 位深、16-bit CMYK）。多页 TIFF 用上面的 `generate_tiff`，那条才是"取第 0 页"的判据。
    fn write_raw_tiff(
        path: &Path,
        width: u32,
        height: u32,
        bits: u32,
        samples: u32,
        photometric: u32,
    ) -> Result<()> {
        let short = |value: u16| value.to_le_bytes();
        let long = |value: u32| value.to_le_bytes();
        let mut file = File::create(path)?;
        file.write_all(b"II")?;
        file.write_all(&short(42))?;
        file.write_all(&long(8))?;
        const IFD_BYTES: u32 = 2 + 12 * 10 + 4;
        let samples_at = 8 + IFD_BYTES;
        let data_at = samples_at + 2 * samples;
        file.write_all(&short(10))?;
        let entries: [(u16, u16, u32, u32); 10] = [
            (256, 4, 1, width),
            (257, 4, 1, height),
            (258, 3, samples, samples_at),
            (259, 3, 1, 1),
            (262, 3, 1, photometric),
            (273, 4, 1, data_at),
            (277, 3, 1, samples),
            (278, 4, 1, height),
            (279, 4, 1, width * height * samples * bits / 8),
            (284, 3, 1, 1),
        ];
        for (tag, kind, count, value) in entries {
            file.write_all(&short(tag))?;
            file.write_all(&short(kind))?;
            file.write_all(&long(count))?;
            file.write_all(&long(value))?;
        }
        file.write_all(&long(0))?;
        for _ in 0..samples {
            file.write_all(&short(bits as u16))?;
        }
        for y in 0..height {
            for x in 0..width {
                let [r, g, b, a] = fixture_pixel(x, y, 0);
                for sample in 0..samples {
                    let value = match sample {
                        0 => r,
                        1 => g,
                        2 => b,
                        _ => a,
                    };
                    if bits == 16 {
                        file.write_all(&(value as u16).to_le_bytes())?;
                    } else {
                        file.write_all(&[value])?;
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn sixteen_bit_tiff_is_streamed_or_refused_without_lying_about_pixels() -> Result<()> {
        let root = root("tiff16");
        let path = root.join("rgb16.tif");
        write_raw_tiff(&path, 337, 211, 16, 3, 2)?;
        // 这条用例的意义是"不许半采信"：要么整幅与 `decode_wic` 一致（说明本路径确实接住了
        // 16-bit），要么明确报错；任何情况下都不能交付一批行数不对或来源不明的像素。
        let reference = wic_full_decode(&path);
        let report = scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(()));
        match (report, reference) {
            (Ok(report), Ok(reference)) => {
                assert_eq!(report.rows, reference.height);
                assert_eq!(report.container, Container::Tiff);
                println!(
                    "16-bit TIFF streamed: {}x{} owned_row_bytes={}",
                    report.size.width, report.size.height, report.owned_row_bytes
                );
            }
            (Err(error), _) => {
                let text = format!("{error:#}");
                assert!(
                    text.contains("取消") || text.contains("HRESULT") || text.contains("不支持"),
                    "16-bit TIFF 的失败提示应可行动：{text}"
                );
                println!("16-bit TIFF refused → {text}");
            }
            (Ok(_), Err(error)) => {
                bail!("流式路径接受了 16-bit TIFF，但对照的静态路径读不出来：{error:#}");
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// EXIF 1..=8 的超大 JPEG 全部接受：几何保持原生、像素保持解码序、方向随 `StreamSize`
    /// 一路带到视图，并且与"已烘焙方向"的静态整帧**逐像素**相等（判据见
    /// `assert_matches_full_decode`，映射表按 EXIF 定义式独立写出）。
    ///
    /// 这条同时钉住三件容易各自漂移的事：方向编号 ↔ `ViewOrientation` 的唯一换算点、
    /// "带方向不再被拒"、以及"接受方向不等于开始攒整帧"。
    #[test]
    fn exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference() -> Result<()> {
        let root = root("jpeg-orientation");
        let mut readings = Vec::new();
        for code in 1..=8u16 {
            let path = root.join(format!("oriented-{code}.jpg"));
            generate_jpeg_oriented(&path, 601, 401, code)?;
            let size = inspect(&path)?;
            assert_eq!(
                (size.width, size.height),
                (601, 401),
                "EXIF {code} 不该改动原生几何——换向发生在视图层"
            );
            assert_eq!(
                size.exif_orientation(),
                code,
                "EXIF {code} 没有随几何带下来"
            );
            let view = size.orientation();
            assert_eq!(view.exif_code(), code, "EXIF {code} 编号往返不一致");
            assert_eq!(
                view.display_size((601, 401)),
                if (5..=8).contains(&code) {
                    (401, 601)
                } else {
                    (601, 401)
                },
                "EXIF {code} 的显示宽高与定义式不符"
            );
            let worst =
                assert_matches_full_decode(&path, StreamBudget::default(), Container::Jpeg)?;
            // "不攒整帧"的硬证据：条带自有内存远小于整幅位图，5..8 换轴也不例外。
            let report = scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(()))?;
            let full = 601usize * 401 * 4;
            assert!(
                report.owned_row_bytes < full,
                "EXIF {code} 的条带缓冲 {} 不小于整幅位图 {full}",
                report.owned_row_bytes
            );
            assert_eq!(report.size, size, "扫描报告的几何与头检不一致");
            assert_eq!(report.rows, 401);
            readings.push(format!(
                "EXIF {code}: owned_row_bytes={}/{} worst_diff={worst}",
                report.owned_row_bytes, full
            ));
            std::fs::remove_file(&path)?;
        }
        println!("oriented JPEG bands: {}", readings.join(" | "));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 换轴方向（5..8）下条带仍按原生行交付、行数仍等于原生高度，且行预算被夹到极小时
    /// 也不会退化成"整帧一次读完"——那是方向带进像素的旧做法留下的形状。
    #[test]
    fn transposed_orientations_keep_band_order_and_row_budget() -> Result<()> {
        let root = root("jpeg-transposed");
        for code in [5u16, 6, 7, 8] {
            let path = root.join(format!("transposed-{code}.jpg"));
            generate_jpeg_oriented(&path, 517, 263, code)?;
            let budget = StreamBudget {
                row_bytes: 64 * 1024,
                ..StreamBudget::default()
            };
            let mut order = Vec::new();
            let report = scan(
                &path,
                budget,
                || true,
                |y, row, size| {
                    order.push(y);
                    anyhow::ensure!(
                        row.len() == usize::try_from(size.width)? * 4,
                        "EXIF {code} 交付的行宽不是原生宽度"
                    );
                    Ok(())
                },
            )?;
            assert_eq!(
                order,
                (0..263u32).collect::<Vec<u32>>(),
                "EXIF {code} 的交付顺序不再等于解码序"
            );
            assert_eq!(report.rows, 263);
            assert!(report.owned_row_bytes <= budget.row_bytes);
            assert!(report.owned_row_bytes < 517 * 263 * 4);
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 没有 APP1、以及方向编号非法（0 / 9）的 JPEG：条带路径给出的必须是**方向 1**，
    /// 与静态路径 `decode_wic` 的处理逐字一致（那里 `parse_jpeg_exif_orientation` 也回落到 1）。
    /// 这条是"两条路径不能对同一文件给出两种朝向"的边界版本。
    #[test]
    fn missing_or_illegal_exif_orientation_falls_back_to_upright_like_the_static_path() -> Result<()>
    {
        use crate::image::orientation_tests::Fixture;
        let _com = crate::image::ComMta::initialize()?;
        let fixture = Fixture::new()?;
        for (name, tag) in [("none", None), ("zero", Some(0u16)), ("nine", Some(9u16))] {
            let path = fixture.write(&format!("big-{name}.jpg"), tag.map(|v| (3, v)))?;
            let size = inspect(&path)?;
            assert_eq!(
                size.exif_orientation(),
                1,
                "{name}：非法/缺失方向必须回落成 1，不能默认成别的档"
            );
            let worst =
                assert_matches_full_decode(&path, StreamBudget::default(), Container::Jpeg)?;
            println!(
                "{name} → orientation={}, rows={}, worst_diff={worst}",
                size.exif_orientation(),
                size.height
            );
        }
        Ok(())
    }

    /// 段表里**第一个** SOF 段的 `FF` 字节位置；返回 `ff`，则标记码在 `ff+1`、SOF 的分量数在
    /// `ff+9`（`FF <marker> <len:2> <precision> <height:2> <width:2> <components>`）。
    ///
    /// 必须按段表走，不能用 `windows(2).position([0xff,0xc0])`：量化表与 Huffman 表的原始字节里
    /// 就可能出现 `FF C0`，那条捷径会把补丁打到 DQT 中间去——几何被改坏、而 SOF 检查照样放行。
    fn jpeg_sof_offset(bytes: &[u8]) -> Result<usize> {
        anyhow::ensure!(bytes.starts_with(&[0xff, 0xd8]), "夹具不是 JPEG");
        let mut at = 2usize;
        while at + 3 < bytes.len() {
            anyhow::ensure!(bytes[at] == 0xff, "段表不合规：位置 {at} 缺 0xFF 前缀");
            let marker = bytes[at + 1];
            // 进入熵编码数据或收尾就没有 SOF 可改了；独立标记（RST/SOI/EOI/TEM）没有长度字段。
            if matches!(marker, 0xda | 0xd9) {
                break;
            }
            if marker == 0x01 || marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
                at += 2;
                continue;
            }
            let len = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
            anyhow::ensure!(len >= 2, "位置 {at} 的段长度非法");
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                anyhow::ensure!(at + 9 < bytes.len(), "SOF 段被截断");
                anyhow::ensure!(
                    bytes[at + 4] == 8 && matches!(bytes[at + 9], 1 | 3),
                    "SOF 段不是预期的 8-bit 三通道基线码流"
                );
                return Ok(at);
            }
            at += 2 + len;
        }
        bail!("夹具的段表里没有 SOF 段")
    }

    /// 真正不支持的编码一律在**分配像素缓冲之前**被拒绝：交付行数为 0、`allocated` 次数为 0。
    ///
    /// 这条用例过去叫 `exif_oriented_jpeg_is_refused_before_any_allocation`，名字里有两点不成立：
    /// 方向 2..8 现在被接受（本次改动），而"分配前"当时只是措辞——`inspect_jpeg` 在此之前已经
    /// 堆分配过头部段表缓冲。现在"分配前"有可观测计数：`PIXEL_ALLOCATIONS` 只统计 `allocated`
    /// 那条像素/行/条带缓冲入口，头检的段表小缓冲不算像素，也不该算进来。
    /// 保留的判据（而不是放宽）：中文文案点名容器与不支持的原因、行数为 0、像素缓冲次数为 0。
    #[test]
    fn unsupported_encodings_are_refused_before_any_pixel_buffer() -> Result<()> {
        let root = root("unsupported-encodings");
        // 伪造 SOF 分量数，段长度和分量表仍是原来的三分量。
        let jpeg = root.join("cmyk.jpg");
        generate_jpeg(&jpeg, 337, 211)?;
        let mut bytes = std::fs::read(&jpeg)?;
        let sof = jpeg_sof_offset(&bytes)?;
        bytes[sof + 9] = 4;
        std::fs::write(&jpeg, &bytes)?;
        // 算术编码 JPEG：把基线 SOF 标记 C0 换成 C9（SOF9）。WIC 的编码器给不出这种码流，
        // 换标记字节就够了——本路径在段表阶段就拒，压根没走到解码器。
        let plain = root.join("plain.jpg");
        generate_jpeg(&plain, 337, 211)?;
        let arithmetic = root.join("arithmetic.jpg");
        let mut bytes = std::fs::read(&plain)?;
        let sof = jpeg_sof_offset(&bytes)?;
        bytes[sof + 1] = 0xc9;
        std::fs::write(&arithmetic, &bytes)?;
        // BigTIFF 的 8 字节 IFD 偏移缺失，必须在分配前报告截断。
        let bigtiff = root.join("big.tif");
        std::fs::write(&bigtiff, b"II\x2b\x00\x08\x00\x00\x00")?;
        // 手写 12-bit RGB 与 16-bit CMYK TIFF 的头部。
        let twelve = root.join("twelve.tif");
        write_raw_tiff(&twelve, 64, 48, 12, 3, 2)?;
        let cmyk_tiff = root.join("cmyk.tif");
        write_raw_tiff(&cmyk_tiff, 64, 48, 16, 4, 5)?;
        // 尾检：砍掉后三分之二的码流（EOI 随之消失）同样不得进入像素分配。
        let truncated = root.join("truncated.jpg");
        let whole = std::fs::read(&plain)?;
        std::fs::write(&truncated, &whole[..whole.len() / 3])?;

        let direct = cmyk_fixture("direct-cmyk.jpg");
        let progressive = cmyk_fixture("adobe-cmyk-progressive.jpg");
        for (case, path, need) in [
            ("伪造 CMYK JPEG", &jpeg, "SOF"),
            ("没有 Adobe APP14 的 CMYK JPEG", &direct, "APP14"),
            ("渐进 CMYK JPEG", &progressive, "基线编码"),
            ("算术编码 JPEG", &arithmetic, "SOF 0xC9"),
            ("BigTIFF", &bigtiff, "BigTIFF"),
            ("12-bit TIFF", &twelve, "位深"),
            ("16-bit CMYK TIFF", &cmyk_tiff, "CMYK"),
            ("截断 JPEG", &truncated, "截断"),
        ] {
            // 先验头检本身（分配前的那道门），再验整条扫描：两条都必须失败。
            let head = format!("{:#}", inspect(path).unwrap_err());
            anyhow::ensure!(
                head.chars()
                    .any(|c| (0x4e00..=0x9fff).contains(&(c as u32))),
                "{case} 的提示应是中文：{head}"
            );
            anyhow::ensure!(head.contains(need), "{case} 的提示应含「{need}」：{head}");
            super::reset_pixel_allocations();
            let mut delivered = 0u32;
            let error = scan(
                path,
                StreamBudget::default(),
                || true,
                |y, _, _| {
                    delivered = delivered.max(y + 1);
                    Ok(())
                },
            )
            .err()
            .with_context(|| format!("{case} 必须失败而不是交付半张图"))?;
            let (count, bytes_allocated) = super::pixel_allocations();
            anyhow::ensure!(
                count == 0 && bytes_allocated == 0,
                "{case} 在拒绝之前已经申请了 {count} 次共 {bytes_allocated} 字节像素缓冲"
            );
            anyhow::ensure!(
                delivered == 0,
                "{case} 在被拒之前还交付了 {delivered} 行像素"
            );
            let text = format!("{error:#}");
            anyhow::ensure!(text.contains(need), "{case} 的扫描文案应同指一处：{text}");
            println!("{case} → {head}（pixels=0 rows=0）");
        }
        // 成功扫描作为像素缓冲计数的正对照。
        // 同一线程上一条**成功**的扫描必须把计数推到非零。计数是 thread-local 的，
        // 所以这里同时证明了两件事——JPEG 条带在调用线程分配，PNG 的行批池也在调用线程初始化
        // （`scan_png` 在 `thread::scope` 之前就把 DECODE_BATCH_POOL 个缓冲 send 进队列）。
        super::reset_pixel_allocations();
        let mut ok_rows = 0u32;
        scan(
            &plain,
            StreamBudget::default(),
            || true,
            |y, _, _| {
                ok_rows = ok_rows.max(y + 1);
                Ok(())
            },
        )?;
        let (jpeg_count, jpeg_bytes) = super::pixel_allocations();
        anyhow::ensure!(
            jpeg_count > 0 && jpeg_bytes > 0 && ok_rows == 211,
            "正对照失效：成功的 JPEG 扫描只计到 {jpeg_count} 次 / {jpeg_bytes} 字节、交付 {ok_rows} 行；\
             那么上面所有 pixels=0 的断言都不成立"
        );
        let png = root.join("positive-control.png");
        generate(&png, 257, 129)?;
        super::reset_pixel_allocations();
        scan(&png, StreamBudget::default(), || true, |_, _, _| Ok(()))?;
        let (png_count, png_bytes) = super::pixel_allocations();
        anyhow::ensure!(
            png_count as usize >= DECODE_BATCH_POOL && png_bytes > 0,
            "正对照失效：PNG 行批池的分配没有计到调用线程（{png_count} 次 / {png_bytes} 字节）"
        );
        println!("正对照 pixels: jpeg={jpeg_count}/{jpeg_bytes} png={png_count}/{png_bytes}");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 显式生成并保留自己的 GUI 样本；只写入唯一测试子目录，供人工验收后清理。
    #[test]
    #[ignore = "人工 GUI 样本生成器，保留仓库外合成文件"]
    fn release_prepare_gui_samples() -> Result<()> {
        let root = root("gui-samples");
        generate(&root.join("ordinary.png"), 97, 73)?;
        generate(&root.join("wide.png"), 20000, 257)?;
        generate(&root.join("build-cancel.png"), 20000, 2049)?;
        std::fs::write(root.join("broken.png"), b"not a png")?;
        println!("Synthetic GUI samples retained at {}", root.display());
        Ok(())
    }

    #[test]
    fn rows_match_wic_and_can_cancel_without_full_bitmap() -> Result<()> {
        let root = root("rows");
        let path = root.join("own.png");
        generate(&path, 37, 19)?;
        let source = crate::image::SourceIdentity::read(&path)?;
        let _com = crate::image::ComMta::initialize()?;
        let wic = crate::image::decode_wic(
            &path,
            &source,
            crate::image::ImageBudget::default(),
            |_, _| {},
            || true,
        )?;
        let report = scan(
            &path,
            StreamBudget::default(),
            || true,
            |y, row, _| {
                let expected = &wic.pixels[y as usize * 37 * 4..(y as usize + 1) * 37 * 4];
                ensure!(
                    row.iter().zip(expected).all(|(a, b)| a.abs_diff(*b) <= 1),
                    "WIC 像素差异超过预乘舍入误差"
                );
                Ok(())
            },
        )?;
        assert_eq!(report.rows, 19);
        assert!(report.owned_row_bytes < wic.pixels.len());
        assert_eq!(report.size.width, 37);
        let active = std::cell::Cell::new(true);
        assert!(
            scan(
                &path,
                StreamBudget::default(),
                || active.get(),
                |y, _, _| {
                    if y == 2 {
                        active.set(false);
                    }
                    Ok(())
                }
            )
            .is_err()
        );
        assert!(row_layout(StreamSize::new(u32::MAX, u32::MAX), StreamBudget::default()).is_err());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn rejects_crc_truncation_and_metadata_bombs() -> Result<()> {
        let root = root("malformed");
        let path = root.join("own.png");
        generate(&path, 8, 8)?;
        let good = std::fs::read(&path)?;
        let at = good
            .windows(4)
            .position(|b| b == b"IDAT")
            .context("缺少 IDAT")?;
        let mut bad = good.clone();
        bad[at + 5] ^= 1;
        std::fs::write(&path, bad)?;
        assert!(scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(())).is_err());
        std::fs::write(&path, &good[..good.len() - 6])?;
        assert!(scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(())).is_err());
        let mut bomb = good[..33].to_vec();
        bomb.extend_from_slice(&(2 * 1024 * 1024u32).to_be_bytes());
        bomb.extend_from_slice(b"tEXt");
        bomb.resize(bomb.len() + 2 * 1024 * 1024 + 4, 0);
        bomb.extend_from_slice(&good[33..]);
        std::fs::write(&path, bomb)?;
        assert!(
            scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(()))
                .unwrap_err()
                .to_string()
                .contains("元数据")
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn expands_rgb_gray_palette_and_rejects_invalid_headers() -> Result<()> {
        let root = root("colors");
        for (name, color, raw, expected) in [
            (
                "rgb",
                png::ColorType::Rgb,
                vec![20, 40, 60],
                vec![60, 40, 20, 255],
            ),
            (
                "gray",
                png::ColorType::Grayscale,
                vec![80],
                vec![80, 80, 80, 255],
            ),
            (
                "gray-alpha",
                png::ColorType::GrayscaleAlpha,
                vec![80, 128],
                vec![40, 40, 40, 128],
            ),
            (
                "palette",
                png::ColorType::Indexed,
                vec![0],
                vec![30, 20, 10, 128],
            ),
        ] {
            let path = root.join(format!("{name}.png"));
            let mut e = png::Encoder::new(File::create(&path)?, 1, 1);
            e.set_color(color);
            e.set_depth(png::BitDepth::Eight);
            if color == png::ColorType::Indexed {
                e.set_palette(vec![20, 40, 60]);
                e.set_trns(vec![128]);
            }
            let mut w = e.write_header()?;
            w.write_image_data(&raw)?;
            w.finish()?;
            scan(
                &path,
                StreamBudget::default(),
                || true,
                |_, row, _| {
                    assert_eq!(row, expected);
                    Ok(())
                },
            )?;
        }
        let path = root.join("header.png");
        generate(&path, 8, 8)?;
        let original = std::fs::read(&path)?;
        for (byte, value) in [(24, 12), (28, 2)] {
            let mut b = original.clone();
            b[byte] = value;
            let crc = crc32fast::hash(&b[12..29]);
            b[29..33].copy_from_slice(&crc.to_be_bytes());
            std::fs::write(&path, b)?;
            assert!(inspect(&path).is_err());
        }
        let mut apng = original[..33].to_vec();
        apng.extend_from_slice(&8u32.to_be_bytes());
        let mut chunk = b"acTL".to_vec();
        chunk.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0]);
        apng.extend_from_slice(&chunk);
        apng.extend_from_slice(&crc32fast::hash(&chunk).to_be_bytes());
        apng.extend_from_slice(&original[33..]);
        std::fs::write(&path, apng)?;
        assert!(scan(&path, StreamBudget::default(), || true, |_, _, _| Ok(())).is_err());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 单线程参考实现：沿用 P10 之前的顺序（read_row → convert_row → 回调），只用公开的 png API
    /// 与同一个 `convert_row`。行批化把解码搬到工作线程后，每一行的字节必须与它逐位相同。
    fn scan_sequential(
        path: &Path,
        budget: StreamBudget,
        mut visit: impl FnMut(u32, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let size = inspect(path)?;
        let rgba_len = row_layout(size, budget)?;
        let file = OpenOptions::new().read(true).open(path)?;
        let mut options = png::DecodeOptions::default();
        options.set_ignore_checksums(false);
        options.set_skip_ancillary_crc_failures(false);
        options.set_ignore_text_chunk(true);
        options.set_ignore_iccp_chunk(true);
        let mut decoder = png::Decoder::new_with_options(
            BufReader::with_capacity(PNG_READ_BUFFER_BYTES, file),
            options,
        );
        decoder.set_limits(png::Limits {
            bytes: budget.decoder_bytes,
        });
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info()?;
        let (color, _) = reader.output_color_type();
        let raw_len = reader
            .output_line_size(size.width)
            .ok_or_else(|| anyhow!("PNG 输出行长度溢出"))?;
        let mut raw = allocated(raw_len)?;
        let mut bgra = allocated(rgba_len)?;
        for y in 0..size.height {
            ensure!(reader.read_row(&mut raw)?.is_some(), "PNG 缺少扫描行");
            convert_row(&raw, &mut bgra, color)?;
            visit(y, &bgra)?;
        }
        ensure!(reader.next_row()?.is_none(), "PNG 扫描行数量不符");
        reader.finish()?;
        Ok(())
    }

    fn write_fixture(path: &Path, color: png::ColorType, filter: png::Filter) -> Result<()> {
        let (w, h) = (137u32, 331u32);
        let channels = match color {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            _ => 1,
        };
        let mut e = png::Encoder::new(File::create(path)?, w, h);
        e.set_color(color);
        e.set_depth(png::BitDepth::Eight);
        e.set_filter(filter);
        let mut writer = e.write_header()?;
        {
            let mut stream = writer.stream_writer()?;
            let mut row = vec![0u8; (w as usize) * channels];
            for y in 0..h {
                for x in 0..w {
                    for (k, slot) in row[x as usize * channels..][..channels]
                        .iter_mut()
                        .enumerate()
                    {
                        *slot = if k + 1 == channels && channels != 1 {
                            // .alpha 通道：混合半透明与不透明，逼出预乘舍入的每一条分支。
                            match (x + y) % 3 {
                                0 => 128,
                                1 => 0,
                                _ => 255,
                            }
                        } else {
                            (x * 7 + y * 13 + k as u32 * 29) as u8
                        };
                    }
                }
                stream.write_all(&row)?;
            }
            stream.finish()?;
        }
        writer.finish()?;
        Ok(())
    }

    /// 行批 + 工作线程不得改变任何一行的字节、顺序或行数：与单线程参考逐位对比。
    #[test]
    fn threaded_row_batches_emit_bit_identical_rows_in_order() -> Result<()> {
        let root = root("threaded-rows");
        for (name, color, filter) in [
            ("rgba-paeth", png::ColorType::Rgba, png::Filter::Paeth),
            ("rgba-up", png::ColorType::Rgba, png::Filter::Up),
            ("rgba-adaptive", png::ColorType::Rgba, png::Filter::Adaptive),
            ("rgb-avg", png::ColorType::Rgb, png::Filter::Avg),
            ("rgb-sub", png::ColorType::Rgb, png::Filter::Sub),
            (
                "gray-none",
                png::ColorType::Grayscale,
                png::Filter::NoFilter,
            ),
            (
                "grayalpha-paeth",
                png::ColorType::GrayscaleAlpha,
                png::Filter::Paeth,
            ),
        ] {
            let path = root.join(format!("{name}.png"));
            write_fixture(&path, color, filter)?;
            let (w, h) = (137u32, 331u32);
            let mut order = Vec::new();
            let mut threaded = Vec::new();
            let report = scan(
                &path,
                StreamBudget::default(),
                || true,
                |y, row, _| {
                    order.push(y);
                    threaded.extend_from_slice(row);
                    Ok(())
                },
            )?;
            assert_eq!(order, (0..h).collect::<Vec<u32>>(), "{name} 行序被打乱");
            assert_eq!(report.rows, h, "{name} 行数不符");
            // 半帧上限：流式扫描的自有内存必须始终小于整幅位图。
            assert!(
                report.owned_row_bytes < (w as usize * h as usize * 4),
                "{name} 行批自有内存超过整幅位图：{}",
                report.owned_row_bytes
            );
            // 绝对上限：行批池要始终落在 `StreamBudget::decoder_bytes` 的解码额度内，否则
            // `price_build` 的 Builder 预算（128 MiB）会被流水线的缓冲吃掉。
            assert!(
                report.owned_row_bytes <= DECODE_BATCH_BYTES * DECODE_BATCH_POOL + (w as usize * 4),
                "{name} 行批自有内存超过解码额度：{}",
                report.owned_row_bytes
            );
            let mut sequential = Vec::new();
            scan_sequential(&path, StreamBudget::default(), |_, row| {
                sequential.extend_from_slice(row);
                Ok(())
            })?;
            assert_eq!(threaded.len(), sequential.len(), "{name} 输出长度不符");
            assert_eq!(threaded, sequential, "{name} 与单线程参考不一致");
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 在独立进程中扫描并**自报** `owned_row_bytes`（`scan` 自己算出的条带字节数），供父诊断当判据；
    /// 父诊断同时外部读取进程 `PeakWorkingSet64`，那个数只作信息、不再参与判定（见
    /// `release_wic_band_memory_probe` 的注释）。自报量与 OS 采样无关，轮间逐字节可复现。
    #[test]
    #[ignore = "独立行内存诊断，由父诊断指定合成 PNG"]
    fn stream_memory_child() -> Result<()> {
        let path = std::env::var_os("PIXSTRIDE_STREAM_PROBE").context("缺少合成样本路径")?;
        let r = scan(
            Path::new(&path),
            StreamBudget::default(),
            || true,
            |_, _, _| Ok(()),
        )?;
        println!(
            "STREAM rows={} width={} owned_row_bytes={} elapsed_us={}",
            r.rows,
            r.size.width,
            r.owned_row_bytes,
            r.elapsed.as_micros()
        );
        Ok(())
    }

    /// WIC 条带路径的整幅不物化证据：在独立子进程里扫一张合成 JPEG，用**产品自报的条带字节数**
    /// `owned_row_bytes`（生产点 `scan_wic_bands` 的 `owned_row_bytes: band.capacity()`）判定；
    /// 子进程的 `PeakWorkingSet64` 仍然打印，但只作信息。这条判据要挡的是"看着像流式、其实 WIC
    /// 把整帧攒进了内存"。
    ///
    /// 为什么把峰值工作集从判据降为信息（台账 P5）：它是**全进程**指标，读数由采样时机与构建后的
    /// 系统页缓存状态决定，与条带有没物化整帧没有因果关系。三次全新 target 目录的首跑都是同一个
    /// 形状——首轮红、后五轮绿：3072 档首轮读到 25,169,920 / 25,161,728 / 25,169,920，第二轮起读到
    /// 13,807,616 一类数，差一个量级。但红轮泄漏的 child.txt 自报 `owned_row_bytes=1572864`、
    /// `elapsed_us` 19,015-20,165，与绿轮逐字节、逐量级相同；三份红轮的夹具 JPEG 跨目录 SHA-256 也
    /// 完全一致，所以既不是"WIC 冷缓存多干了活"，也不是"夹具这轮才生成"（夹具每轮现生成、且生成在
    /// 父进程里，进不了子进程的工作集；每个 case 又是新进程，谈不上堆没收缩）。同一份 exe 与同一份
    /// 夹具在暖态用 1ms 忙轮询采样，峰值稳在 13.65-13.68 MiB，而私有提交峰恒为 3.87 MiB——涨的是
    /// 36 个模块共 56.6 MiB 映射映像里落进工作集的那部分驻留页，不是这条路径多分配的像素。1024 档
    /// 的读数还在 3.47M 与 12.73M 之间二态跳（高水位标志在进程退出后就采不到了），这个数连自己量到
    /// 谁都不稳定。拿它设门只会得到一台随机变红的机器。
    ///
    /// 新判据从 `scan_wic_bands` 的算式推出（`stride = width × 4`；
    /// `band_rows = (row_bytes / stride).clamp(1, DECODE_BATCH_MAX_ROWS).min(height)`；
    /// `owned = stride × band_rows`），逐条保住旧探针真正想证明的东西：
    /// 1. 条带缓冲明显小于整幅位图：每档 `owned ≤ row_bytes`（默认 4 MiB）且 `owned × 2 < full`。
    ///    1024 档 524,288 是 4,194,304 的 1/8，3072 档 1,572,864 是 37,748,736 的 1/24。
    /// 2. 面积涨 9 倍只让条带涨 3 倍（1024→3072，两档都被 128 行上限夹住，故 `owned[1] ==
    ///    owned[0] × 3` 取等号）：条带量随**宽度**线性，不随**面积**线性。攒整帧的写法会在这
    ///    一条或上一条立刻变红。
    /// 3. 第三档是**带 EXIF 方向 6** 的同尺寸 JPEG：方向只是随几何往下走的一个整数，绝不该多出
    ///    一份像素缓冲，所以这里要求 `owned[2] == owned[1]` 逐字节相等。旧判据只能给"两档峰值
    ///    差 < full/8"的模糊界，因为峰值本身有噪声；换成自报量之后可以钉成等号——哪天有人改成
    ///    "先烘焙旋转再切条带"，这一档会先崩。
    #[test]
    #[ignore = "Release WIC 条带内存诊断，自己生成合成 JPEG（含一档带 EXIF），不读取私人图片"]
    fn release_wic_band_memory_probe() -> Result<()> {
        let root = root("wic-memory");
        let budget = StreamBudget::default();
        let mut owned = Vec::new();
        for (edge, code) in [(1024u32, 1u16), (3072, 1), (3072, 6)] {
            let path = root.join(format!("own-{edge}-{code}.jpg"));
            if code == 1 {
                generate_jpeg(&path, edge, edge)?;
            } else {
                generate_jpeg_oriented(&path, edge, edge, code)?;
            }
            let full = usize::try_from(edge)? * usize::try_from(edge)? * 4;
            let child_out = root.join("child.txt");
            let script = format!(
                "$p = Start-Process -FilePath '{}' -ArgumentList 'stream_memory_child --ignored --nocapture' -PassThru -WindowStyle Hidden -RedirectStandardOutput '{}' -RedirectStandardError '{}'; $peak=0L; while (!$p.HasExited) {{ $p.Refresh(); $peak=[Math]::Max($peak,$p.PeakWorkingSet64); Start-Sleep -Milliseconds 5 }}; Write-Output ('PEAK_WORKING_SET_BYTES='+$peak); exit $p.ExitCode",
                std::env::current_exe()?
                    .to_string_lossy()
                    .replace('\'', "''"),
                child_out.to_string_lossy().replace('\'', "''"),
                root.join("error.txt").to_string_lossy().replace('\'', "''")
            );
            let output = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &script])
                .env("PIXSTRIDE_STREAM_PROBE", &path)
                .output()?;
            ensure!(
                output.status.success(),
                "内存子进程失败：{}",
                String::from_utf8_lossy(&output.stderr)
            );
            // 峰值读数只证明采样脚本确实跑起来了（读数有效性），不是内存判据。
            let stdout = String::from_utf8_lossy(&output.stdout);
            let peak: u64 = stdout
                .lines()
                .find_map(|line| line.trim().strip_prefix("PEAK_WORKING_SET_BYTES="))
                .context("缺少进程内存数据")?
                .parse()?;
            ensure!(peak > 0, "子进程没有报出工作集");
            // 判据用的字节数由子进程自己报：`scan` 交出的 `owned_row_bytes`，同进程、确定、可复算。
            let report = std::fs::read_to_string(&child_out)
                .with_context(|| format!("缺少子进程自报文件 {}", child_out.display()))?;
            let line = report
                .lines()
                .rev()
                .find(|line| line.starts_with("STREAM "))
                .context("子进程没有自报条带内存")?;
            let field = |key: &str| -> Result<u64> {
                line.split_whitespace()
                    .find_map(|token| token.strip_prefix(key))
                    .map(str::parse::<u64>)
                    .transpose()?
                    .with_context(|| format!("子进程自报缺少 {key}"))
            };
            let (rows, width, bytes) = (
                field("rows=")?,
                field("width=")?,
                field("owned_row_bytes=")?,
            );
            // 自报值必须属于这一张夹具，否则"条带够小"说的是别的图。
            ensure!(
                rows == u64::from(edge) && width == u64::from(edge),
                "edge={edge} EXIF {code} 的子进程交付 rows={rows} width={width}，与本次夹具尺寸不符"
            );
            ensure!(bytes > 0, "edge={edge} EXIF {code} 自报条带缓冲为 0");
            // 结构上界：条带缓冲就是 `StreamBudget::row_bytes` 允许占用的行内存（`scan_wic_bands`
            // 在分配前自己 ensure 过一遍，这里从调用方复核，口径与 release_streaming_memory_probe 一致）。
            ensure!(
                bytes <= budget.row_bytes as u64,
                "edge={edge} EXIF {code} 的条带缓冲 {bytes} 字节超过行预算 {}",
                budget.row_bytes
            );
            // 条带缓冲必须明显小于整幅位图，否则"条带"只是名词。
            ensure!(
                bytes * 2 < full as u64,
                "edge={edge}x{edge} EXIF {code} 的条带缓冲 {bytes} 不小于整幅位图 {full} 的一半，条带路径物化了整帧"
            );
            println!(
                "edge={edge} full_frame_bytes={full} owned_row_bytes={bytes} peak_working_set={peak} source_bytes={}",
                std::fs::metadata(&path)?.len()
            );
            owned.push(bytes);
        }
        // 边长 3 倍（面积 9 倍）：条带缓冲只该涨 3 倍——两档的行数都被 128 上限夹住，所以字节数
        // 只随宽度线性。取等号是刻意的：这正是"没攒整帧"的算术证明，攒帧会涨到 9 倍。
        ensure!(
            owned[1] == owned[0] * 3,
            "边长 3 倍（面积 9 倍）后条带缓冲从 {} 变成 {}，不再只随宽度线性（应恰为 3 倍）；条带行数没被预算夹住",
            owned[0],
            owned[1]
        );
        // 带 EXIF 的第三档：同尺寸、同像素量，只是多一段方向 APP1，条带字节数一个都不许多。
        ensure!(
            owned[2] == owned[1],
            "同一尺寸换一档 EXIF 方向就让条带缓冲从 {} 变成 {}；方向被烘焙成了额外的像素缓冲",
            owned[1],
            owned[2]
        );
        // 三档的 `bytes ≤ row_bytes` 与 `bytes × 2 < full` 都在循环内逐档判过；峰值只在循环内
        // 检查"读到了数"（读数有效性），不参与内存判定（台账 P5）。
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 行批路径「不攒整帧」的**路径级**证据。旧版本量的是子进程 `PeakWorkingSet64` 的两档差值，
    /// 那个数是全进程指标（含测试二进制自身底噪，P4 审阅记过它的方差近 90%），不能当这条路径的证据。
    /// 这里改用 `scan` 自报的 `owned_row_bytes`：它由代码自己算出（行批池 `batch_bytes ×
    /// DECODE_BATCH_POOL` + 一份单行预乘缓冲），是同进程、确定、可复算的字节数，与 OS 采样无关。
    ///
    /// 三条判据都从"正确读法得数恰为真"推出，不是凭感觉设阈值：
    /// 1. 结构硬上界：`owned_row_bytes ≤ 3 × DECODE_BATCH_BYTES + row_bytes`（≤ 52 MiB），这是
    ///    `scan_png` 注释里写死的池总量；任何合法高度都不该越过它，越过了就是池算错或没夹 batch_rows。
    /// 2. 条带比整幅小：`owned_row_bytes < width × height × 4`。普适成立——batch_rows 被
    ///    `height/6` 与 128 双重夹住，所以池总量恒 < 整幅的一半加一行。
    /// 3. 亚线性：高度从 256 涨到 4096（16 倍），`owned_row_bytes` 只从约 4 MiB 涨到约 12 MiB
    ///    （3 倍），因为撞上 `DECODE_BATCH_MAX_ROWS = 128` 后就不再随高度增长。整幅线性涨 16 倍而
    ///    owned 涨幅被压在个位数倍——这正是"流式不随高度攒整帧"的算术证明。
    #[test]
    #[ignore = "Release C1 内存诊断，生成自己的小型压缩 PNG，不读取私人图片"]
    fn release_streaming_memory_probe() -> Result<()> {
        let root = root("memory");
        let budget = StreamBudget::default();
        let structural_cap = DECODE_BATCH_BYTES * DECODE_BATCH_POOL + budget.row_bytes;
        let width = 8192u32;
        let mut owned = Vec::new();
        let mut fulls = Vec::new();
        for height in [256u32, 4096] {
            let path = root.join(format!("own-{height}.png"));
            generate(&path, width, height)?;
            let report = scan(&path, budget, || true, |_, _, _| Ok(()))?;
            let full = width as usize * height as usize * 4;
            ensure!(
                report.owned_row_bytes <= structural_cap,
                "height={height} 行批自有内存 {} 超过结构硬上界 {structural_cap}",
                report.owned_row_bytes
            );
            ensure!(
                report.owned_row_bytes < full,
                "height={height} 行批自有内存 {} 不小于整幅位图 {full}，说明这条路径攒了整帧",
                report.owned_row_bytes
            );
            owned.push(report.owned_row_bytes);
            fulls.push(full);
            println!(
                "STREAM height={height} owned_row_bytes={} full_frame_bytes={full} \
                 rows={} compressed_bytes={}",
                report.owned_row_bytes,
                report.rows,
                std::fs::metadata(&path)?.len(),
            );
        }
        // 高度 16 倍（256→4096），owned_row_bytes 撞上限后只涨到约 3 倍；用 8 倍做宽裕判据，
        // 它挡的是"改成按高度攒整帧"那种回退（那样会线性涨到 16 倍并越过整幅一半）。
        ensure!(
            owned[1] <= owned[0] * 8 && owned[1] < fulls[1] / 2,
            "高度 16 倍让行批自有内存从 {} 涨到 {}（整幅 {}），不像流式",
            owned[0],
            owned[1],
            fulls[1]
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn fast_convert_row_matches_exact_premultiply_for_all_256x256_pairs() -> Result<()> {
        let mut raw = Vec::with_capacity(256 * 256 * 4);
        let mut expected = Vec::with_capacity(256 * 256 * 4);
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let r = c;
                let g = c.wrapping_mul(3);
                let b = c.wrapping_add(17);
                raw.extend_from_slice(&[r, g, b, a]);
                expected.push(((u16::from(b) * u16::from(a) + 127) / 255) as u8);
                expected.push(((u16::from(g) * u16::from(a) + 127) / 255) as u8);
                expected.push(((u16::from(r) * u16::from(a) + 127) / 255) as u8);
                expected.push(a);
            }
        }
        // 含非 8 像素对齐的尾部长度，同时验证 SIMD 主循环与标量尾部。
        for tail_pixels in [0usize, 1, 3, 7] {
            let mut input = raw.clone();
            let mut reference = expected.clone();
            for i in 0..tail_pixels {
                let (r, g, b, a) = (i as u8 * 37, 200, 91, if i % 2 == 0 { 255 } else { 113 });
                input.extend_from_slice(&[r, g, b, a]);
                reference.push(((u16::from(b) * u16::from(a) + 127) / 255) as u8);
                reference.push(((u16::from(g) * u16::from(a) + 127) / 255) as u8);
                reference.push(((u16::from(r) * u16::from(a) + 127) / 255) as u8);
                reference.push(a);
            }
            let mut actual = vec![0u8; input.len()];
            convert_row(&input, &mut actual, png::ColorType::Rgba)?;
            assert_eq!(actual, reference, "tail_pixels={tail_pixels}");
        }
        Ok(())
    }
}
