//! WebP 动画容器：自己解析 RIFF/VP8X/ANIM/ANMF 的帧描述，逐帧取**未合成**的帧像素，
//! 再按"整幅画布 + alpha 混合"合成。
//!
//! ## 为什么不能复用 `compose.rs` 的 GIF 语义
//!
//! GIF 交的是局部 Patch，disposal 有三种取值，其中"恢复上一帧"要额外存一份区域快照；
//! WebP 的 ANMF 只有两种 disposal（保留 / 恢复背景色）、blending 两种（source-over / 直接覆盖），
//! 帧矩形可以只盖画布一角。把 `Patch{rect,disposal,delay}` 拉去兼容 WebP 会同时污染两边的判据，
//! 所以这里另起一套合成器。
//!
//! ## 本机 WIC 的实测结论（探针 `release_webp_wic_frame_shape`，Win11 26300 自带 WebP 编解码器）
//!
//! 对 `tests/fixtures/webp-anim-basic.webp`（画布 4x4，第 1 帧是像素 (2,0) 处 2x2 的绿块）：
//!
//! 1. `IWICBitmapDecoder::GetFrameCount()` == ANMF 个数（3）——动画容器确实被展开成多帧。
//! 2. `IWICBitmapFrameDecode::GetSize()` 返回 **画布尺寸 4x4**，不是 ANMF 声明的 2x2。
//! 3. 第 1 帧的像素是 `RRGG/RRGG/RRRR/RRRR`：**已经替调用方做过前帧合成**（底下第 0 帧的红还在）。
//! 4. disposal 为"恢复背景"的那一帧，恢复区被填成 `[0,0,0,0]`，而 ANIM 块的背景色是
//!    `[10,20,30,255]`（PBGRA）——本机 WIC 一律按**透明**恢复，不读文件的背景色。
//!
//! 也就是说 WIC 把"合成"这件事自己做掉了，而且做第 4 条时与容器不一致。本仓库仍然要求
//! 合成语义由自己持有（`RestoreBackground` 要么透明、要么用文件自带背景色，和 GIF 同一策略），
//! 所以这里不用 WIC 的合成结果当输入：`Decoder::frame` 把 ANMF 里那段**帧位流**取出来，
//! 就地包成一个独立的 still-WebP（`RIFF/WEBP` + 原帧块，必要时补 `VP8X`），
//! 用 `CreateDecoderFromStream` 解出帧自己的矩形像素，交回本模块的 `Composer` 合成。
//! WIC 自己那份合成结果不丢弃：`webp_tests::webp_compositor_matches_wic_canvas` 拿它当
//! 第二个实现做交叉核对（透明背景模式下必须逐像素相同）。
//!
//! ## 容器字段的依据
//!
//! 《WebP Container Specification》的 VP8X / ANIM / ANMF 三张表，并与 libwebp 亲笔写出的文件
//! 逐字节对照过（见 `tests/fixtures/make_webp.py` 顶部）。两个容易踩的点：
//!
//! 1. **ANMF 的 Frame X / Frame Y 以 2 像素为单位**（规范原文 "the X coordinate ... is
//!    Frame X * 2"）。实测依据：手工把 field 写成 1，libwebp 的动画解码器把该帧落在像素 2 上；
//!    libwebp 自己编码一个起始于像素 3 的脏矩形时写出的 field 是 1、宽度扩到 2 像素。
//!    本模块在解析时就换算成像素，越界判定与合成一律用像素坐标。
//! 2. **ANIM 的背景色是 [Blue, Green, Red, Alpha]**，与本仓库全站的 PBGRA 契约同序，
//!    所以这里直接存 `[u8; 4]`，不做通道换位。
//!
//! 另注：WebP 容器**没有** GIF 的"恢复上一帧"disposal（那是 GIF disposal 3 独有的），
//! 只有"保留"和"恢复背景"两种，所以本合成器不需要区域快照缓冲。

use super::{Metadata, Pixels, compose::CanvasBackground};
use crate::image::{
    self, ImageBudget, ImageContent, SourceIdentity, check_decode_current, memory::CpuMemory,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom},
    marker::PhantomData,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    rc::Rc,
};
#[cfg(test)]
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom,
};
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::Imaging::{
            IWICBitmapDecoder, IWICImagingFactory, WICDecodeMetadataCacheOnDemand,
        },
    },
    core::PCWSTR,
};
// 仅测试构建的 WIC 交叉核对块用到实例化与容器 GUID 常量（P6 审阅 F4 后 release 不再构造）。
#[cfg(test)]
use windows::Win32::{
    Graphics::Imaging::{CLSID_WICImagingFactory, GUID_ContainerFormatWebp},
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};

/// 结构扫描允许触达的最大文件长度，与 GIF 预检同档。
pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 帧数上限。超了明确报错，不静默截断：帧表是常驻控制元数据，每条 `Frame` 40 字节，
/// 10000 帧把它压在 400 KB 以内（不计入像素额度，与 GIF 的"有界控制元数据"同一口径）。
pub(super) const MAX_FRAMES: u32 = 10_000;
/// **单帧解码后的像素硬上限**。WebP 帧矩形必须落在画布内，所以这条通常由画布尺寸先决定；
/// 保留独立判据，免得以后放宽画布上限时它跟着失守。
pub(super) const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;
/// 单帧 **压缩位流** 的字节上限。这段字节要拷进内存才能包成独立 RIFF 解码（见模块头），
/// 拷贝缓冲计入像素额度账本，因此需要独立额度。
pub(super) const MAX_FRAME_DATA_BYTES: u64 = 16 * 1024 * 1024;
/// 最多遍历的块数（含帧内层块与元数据块），防止畸形长度把扫描变成死循环。
const MAX_CHUNKS: u32 = 1_000_000;

/// 一帧的容器描述。`rect` 是换算后的像素矩形；`overwrite`/`restore_background` 来自 ANMF flags；
/// `data_at`/`data_len` 指向 ANMF 里那段子图像块（`ALPH`/`VP8 `/`VP8L`）。
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) rect: [u32; 4],
    pub(super) duration_cs: u16,
    /// 容器 blending bit：true = 不做 alpha 混合，帧矩形直接覆盖画布。
    pub(super) overwrite: bool,
    /// 容器 disposal bit：true = 本帧显示完后，它的矩形恢复成背景色。
    pub(super) restore_background: bool,
    pub(super) data_at: u64,
    pub(super) data_len: u32,
}

/// 毫秒 → 百分之一秒。向上取整：宁可播得比文件写的慢一点，也不把 1 ms 读成 0 ms 抢拍。
/// 播放时钟另有下限策略（`playback_clock::delay`），这里只做单位换算。
fn centiseconds(duration_ms: u32) -> u16 {
    u16::try_from(duration_ms.div_ceil(10)).unwrap_or(u16::MAX)
}

#[derive(Debug)]
pub(super) struct Info {
    /// VP8X 画布尺寸；纯单帧静态容器时为 `[0, 0]`。
    pub(super) size: [u32; 2],
    pub(super) frames: u32,
    pub(super) loops: Option<u16>,
    /// ANIM 块的背景色，PBGRA 序。
    pub(super) background: Option<[u8; 4]>,
    /// 第一个 ANMF 的时长（百分之一秒）。静态解码路径把它放进 poster 元数据，
    /// 于是首帧显示后立即按文件的时长起播，不需要在 UI 侧再读一次文件。
    pub(super) poster_delay_cs: Option<u16>,
    pub(super) max_patch: u64,
    /// 逐帧描述，顺序 = 容器里 ANMF 的顺序 = WIC 动画解码器的帧索引
    /// （`Decoder::open` 核对帧数，`webp_tests` 交叉核对像素）。
    pub(super) table: Vec<Frame>,
}

impl Info {
    pub(super) fn animated(&self) -> bool {
        self.size[0] > 0 && self.size[1] > 0 && self.frames > 0
    }
}

/// 持有只读句柄的结构预检结果。句柄存活期间别人无法写入或删除该文件，于是"WIC 正在解的字节"
/// 与"预检过的字节"是同一份内容——与 `gif::CheckedGif` 同一手法。
pub(super) struct CheckedWebP {
    file: File,
    /// 帧位流的暂存缓冲走共同 CPU 额度，所以账本要跟着预检结果一起活到解码结束。
    pool: CpuMemory,
    pub(super) info: Info,
}

impl CheckedWebP {
    /// 从已锁定的只读句柄里读一段字节。克隆句柄而不是移动原句柄：原句柄要继续保命到 WIC 用完。
    fn read(&self, at: u64, length: usize) -> Result<Pixels> {
        let mut handle = self.file.try_clone().context("无法复用 WebP 只读句柄")?;
        handle
            .seek(SeekFrom::Start(at))
            .context("WebP 帧数据定位失败")?;
        let mut buffer = Pixels::new(&self.pool, length)?;
        handle
            .read_exact(&mut buffer.data)
            .context("WebP 帧位流读取失败或被截断")?;
        Ok(buffer)
    }
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

/// 顺序读 + 按块跳过的扫描器。只读块头和需要的字段，帧位流用 seek 跳过，
/// 因此"这个 webp 是不是动画"这一步不会把整个文件读进内存。
struct Scan<R> {
    reader: R,
    pos: u64,
    end: u64,
    chunks: u32,
}

impl<R: Read + Seek> Scan<R> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        ensure!(
            self.pos + N as u64 <= self.end,
            "WebP 在声明长度内 {} 字节处被截断（声明终点 {}）",
            self.pos,
            self.end
        );
        let mut data = [0; N];
        self.reader
            .read_exact(&mut data)
            .with_context(|| format!("WebP 结构在 {} 字节处读取失败", self.pos))?;
        self.pos += N as u64;
        Ok(data)
    }
    fn skip(&mut self, bytes: u64) -> Result<()> {
        let next = self.pos.checked_add(bytes).context("WebP 偏移溢出")?;
        if next >= self.end {
            self.pos = self.end;
            return Ok(());
        }
        self.reader
            .seek(SeekFrom::Start(next))
            .context("WebP 块定位失败")?;
        self.pos = next;
        Ok(())
    }
}

/// 解析 WebP 容器。`animation=true` 时逐帧校验矩形是否越出画布并给出帧表；
/// `animation=false` 只回答"是不是动画、多少帧、首帧多久"，供静态解码路径决定是否带
/// poster 元数据，不因此把整个文件读进内存。
fn inspect(mut reader: impl Read + Seek, limit: u64, animation: bool) -> Result<Info> {
    let head = {
        let mut scan = Scan {
            reader: &mut reader,
            pos: 0,
            end: limit,
            chunks: 0,
        };
        scan.take::<12>()?
    };
    ensure!(
        head[..4] == *b"RIFF" && head[8..12] == *b"WEBP",
        "不是 RIFF/WEBP 容器"
    );
    let declared = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    ensure!(
        declared <= MAX_FILE_BYTES,
        "WebP 声明的文件长度 {declared} 超过 64 MiB 上限"
    );
    reader
        .seek(SeekFrom::Start(12))
        .context("WebP 定位到首块失败")?;
    let mut scan = Scan {
        reader: &mut reader,
        pos: 12,
        // RIFF File Size 从第 8 字节算起，所以块区终点是 8 + declared。
        end: (8 + declared).min(limit),
        chunks: 0,
    };
    let mut size = [0u32; 2];
    let mut animated = false;
    let mut loops = None;
    let mut background = None;
    let mut frames = 0u32;
    let mut poster_delay_cs = None;
    let mut max_patch = 0u64;
    let mut table = Vec::new();
    let mut seen_anim = false;
    let mut simple = false;
    while scan.pos + 8 <= scan.end {
        scan.chunks += 1;
        ensure!(scan.chunks <= MAX_CHUNKS, "WebP 块数量超过预检上限 1000000");
        let head = scan.take::<8>()?;
        let fourcc = [head[0], head[1], head[2], head[3]];
        let length = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        ensure!(
            u64::from(length) <= MAX_FILE_BYTES,
            "WebP 块 {} 声明长度 {length} 超过 64 MiB 上限",
            String::from_utf8_lossy(&fourcc)
        );
        // ANMF 的 16 字节帧头紧接块头之后，帧位流从帧头之后开始。
        let data_at = scan.pos + 16;
        let data_len = length.saturating_sub(16);
        let payload_end = scan.pos + u64::from(length);
        match fourcc.as_slice() {
            b"VP8X" => {
                ensure!(length == 10, "WebP VP8X 块长度必须为 10，实际 {length}");
                let ext = scan.take::<10>()?;
                // MSB0 编号下 bit0..1 与 bit7 保留且 MUST 为 0：Alpha=bit3、Animation=bit6。
                ensure!(ext[0] & 0xC1 == 0, "WebP VP8X 保留位非零");
                animated = ext[0] & 0x02 != 0;
                size = [1 + u24(&ext[4..7]), 1 + u24(&ext[7..10])];
                ensure!(size[0].checked_mul(size[1]).is_some(), "WebP 画布尺寸溢出");
            }
            b"ANIM" => {
                ensure!(animated, "WebP ANIM 块出现在非动画容器里，语义不明确");
                ensure!(length == 6, "WebP ANIM 块长度必须为 6，实际 {length}");
                ensure!(!seen_anim, "WebP 含重复 ANIM 块");
                let anim = scan.take::<6>()?;
                background = Some([anim[0], anim[1], anim[2], anim[3]]);
                loops = Some(u16::from_le_bytes([anim[4], anim[5]]));
                seen_anim = true;
            }
            b"ANMF" => {
                ensure!(animated, "WebP 未置 Animation 标记却含 ANMF 帧块");
                ensure!(
                    seen_anim && size[0] > 0 && size[1] > 0,
                    "WebP ANMF 出现在 VP8X/ANIM 之前，容器块顺序非法"
                );
                ensure!(
                    length >= 16,
                    "WebP ANMF 块长度不足 16 字节帧头，实际 {length}"
                );
                frames += 1;
                ensure!(
                    frames <= MAX_FRAMES,
                    "WebP 帧数超过上限 10000，已拒绝而不是截断"
                );
                let header = scan.take::<16>()?;
                // Frame X/Y 以 2 像素为单位（见模块头注释），换算成像素后再判越界。
                let x = u24(&header[0..3])
                    .checked_mul(2)
                    .context("WebP Frame X 溢出")?;
                let y = u24(&header[3..6])
                    .checked_mul(2)
                    .context("WebP Frame Y 溢出")?;
                let rect = [x, y, 1 + u24(&header[6..9]), 1 + u24(&header[9..12])];
                let flags = header[15];
                ensure!(
                    flags & 0xFC == 0,
                    "WebP ANMF 保留位非零（flags 0x{flags:02X}）"
                );
                if frames == 1 {
                    poster_delay_cs = Some(centiseconds(u24(&header[12..15])));
                }
                if animation {
                    let fit = rect[0].checked_add(rect[2]).is_some_and(|v| v <= size[0])
                        && rect[1].checked_add(rect[3]).is_some_and(|v| v <= size[1]);
                    ensure!(
                        fit && rect[2] > 0 && rect[3] > 0,
                        "WebP 帧矩形 {rect:?} 越出画布 {size:?}"
                    );
                    let patch = u64::from(rect[2]) * u64::from(rect[3]) * 4;
                    ensure!(
                        patch <= MAX_FRAME_BYTES,
                        "WebP 单帧解码后 {patch} 字节，超过单帧上限 {} 字节",
                        MAX_FRAME_BYTES
                    );
                    ensure!(
                        u64::from(data_len) <= MAX_FRAME_DATA_BYTES,
                        "WebP 帧位流 {data_len} 字节，超过压缩数据上限 {} 字节",
                        MAX_FRAME_DATA_BYTES
                    );
                    // 位流至少要有 4 字节块标签 + 4 字节块尺寸才可能被解出；在准入就拒，
                    // 而不是等 `decoded_frame` 惰性踩到（P6 收尾审阅 F3：预取队列会把逐帧错误
                    // 堵成挂起，损坏必须在 open 就变成中文错误）。
                    ensure!(
                        data_len >= 8,
                        "WebP 第 {frames} 帧位流过短（{data_len} 字节），无法构成图像块"
                    );
                    max_patch = max_patch.max(patch);
                    table.push(Frame {
                        rect,
                        duration_cs: centiseconds(u24(&header[12..15])),
                        overwrite: flags & 0x02 != 0,
                        restore_background: flags & 0x01 != 0,
                        data_at,
                        data_len,
                    });
                }
            }
            b"VP8 " | b"VP8L" => {
                ensure!(
                    !animated,
                    "WebP 动画容器的帧必须包在 ANMF 里，不能是裸图像块"
                );
                simple = true;
            }
            // ICCP/EXIF/XMP/未知块：按 RIFF 跳过。规范只要求重建所需块保持顺序，
            // 元数据块与未知块可以乱序，这里不为它们改变动画判定。
            _ => {}
        }
        // 跳到下一块（奇数长度补 1 字节）。声明长度超出实际文件时交给 take() 报截断。
        let next = payload_end + u64::from(length & 1);
        scan.skip(next.saturating_sub(scan.pos))?;
    }
    if simple && !animated {
        // 单帧静态 WebP：交给静态路径，动画 Session 在这里就明确拒绝。
        ensure!(
            !animation,
            "WebP 只含单帧位流，静态图片请走普通解码路径而不是动画 Session"
        );
        return Ok(Info {
            size,
            frames: 1,
            loops,
            background,
            poster_delay_cs,
            max_patch,
            table,
        });
    }
    ensure!(animated, "WebP 未置 VP8X Animation 标记，不是动画容器");
    ensure!(seen_anim, "WebP 动画容器缺少 ANIM 块");
    ensure!(frames > 0, "WebP 动画容器没有 ANMF 帧块（0 帧）");
    if animation {
        ensure!(
            table.len() as u32 == frames,
            "WebP 帧表长度 {} 与帧数 {frames} 不符",
            table.len()
        );
    }
    Ok(Info {
        size,
        frames,
        loops,
        background,
        poster_delay_cs,
        max_patch,
        table,
    })
}

/// 静态解码路径用的轻量判定：是不是动画、多少帧、首帧多久。
/// 结构读不通就返回 None——静态 WebP 的既有显示行为不因动画探测而变红，
/// 真正的坏文件仍会在 WIC 解码时给出带 HRESULT 的错误。
pub(super) fn poster_info(path: &Path) -> Option<Info> {
    let file = File::open(path).ok()?;
    let limit = file.metadata().ok()?.len().min(MAX_FILE_BYTES);
    let mut reader = BufReader::with_capacity(4096, &file);
    let info = inspect(&mut reader, limit, false).ok()?;
    info.animated().then_some(info)
}

fn check_animation_file(
    path: &Path,
    budget: ImageBudget,
    pool: &CpuMemory,
    current: &impl Fn() -> bool,
) -> Result<CheckedWebP> {
    check_decode_current(current)?;
    // FILE_SHARE_READ|FILE_SHARE_DELETE=5：预检和 WIC 都可读，句柄存活期间不许改内容；
    // 允许 DELETE 是为了播放中按 Delete 能真的进回收站（同卷改名不再被本句柄卡住）。
    let file = OpenOptions::new()
        .read(true)
        .share_mode(crate::image::SOURCE_SHARE_MODE)
        .open(path)
        .context("无法只读锁定 WebP")?;
    let length = file.metadata()?.len();
    ensure!(
        length <= MAX_FILE_BYTES,
        "WebP 结构扫描上限为 64 MiB，当前文件 {length} 字节过大"
    );
    let mut reader = BufReader::with_capacity(4096, &file);
    let info = inspect(&mut reader, length, true)?;
    let (_, _, canvas) = image::checked_layout(info.size[0], info.size[1], budget)?;
    let worst_pixels = canvas
        .checked_mul(3)
        .and_then(|n| n.checked_add(info.max_patch))
        .ok_or_else(|| anyhow::anyhow!("WebP 动画工作集溢出"))?;
    ensure!(
        worst_pixels <= budget.max_decoded_bytes,
        "WebP 动画像素工作集 {worst_pixels} 字节超过单图解码上限；可继续使用静态 Poster"
    );
    Ok(CheckedWebP {
        file,
        info,
        pool: pool.clone(),
    })
}

fn identity(path: &Path) -> Result<SourceIdentity> {
    let mut source = SourceIdentity::read(path)?;
    ensure!(
        source.content == ImageContent::Static
            && source
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("webp")),
        "WebP 动画 Session 只接受 .webp 入口"
    );
    source.content = ImageContent::WebPAnimationV1;
    Ok(source)
}

pub(super) struct Decoder {
    /// 动画容器解码器：`open` 用它核对容器 GUID 与帧数；生产路径之后不再取用，
    /// 交叉核对探针（`wic_canvas` / `wic_frame_count`）才需要它一直活到 Session 结束。
    /// 本机没有微软商店 WebP Image Extension 时为 `None`（CI 环境），生产路径不受影响。
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "帧像素走内置纯 Rust 解码；该引用只为容器核对与测试交叉核对保活"
        )
    )]
    decoder: Option<IWICBitmapDecoder>,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "交叉核对探针（wic_canvas）在测试构建里才取用；生产路径不读它"
        )
    )]
    factory: Option<IWICImagingFactory>,
    /// 本机 WIC 对 WebP 的可用性。缺组件与「文件打不开」分开记，
    /// 交叉核对跳过时能说清是哪一种，而不是统一变成一个 0 帧。
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "只有测试与诊断探针读它；生产路径不依赖 WIC 可用性"
        )
    )]
    wic: WebpWic,
    pub(super) metadata: Metadata,
    // 句柄最后释放，保证帧位流读取期间禁止外部新建写入/删除句柄。
    _checked: CheckedWebP,
    _thread: PhantomData<Rc<()>>,
}

/// 一帧的解码结果：帧矩形自己的像素（尚未合成）与容器给的合成参数。
pub(super) struct Layer {
    pub(super) rect: [u32; 4],
    /// 独立 RIFF 解出来的实际位图尺寸，`frame()` 里断言它等于 ANMF 声明的帧尺寸。
    pub(super) decoded: [u32; 2],
    pub(super) overwrite: bool,
    pub(super) restore_background: bool,
    pub(super) delay_cs: u16,
    pub(super) pixels: Pixels,
}

impl Decoder {
    pub(super) fn open(path: &Path, pool: &CpuMemory, current: &impl Fn() -> bool) -> Result<Self> {
        image::check_decode_current(current)?;
        let source = identity(path)?;
        let checked = check_animation_file(&source.path, ImageBudget::default(), pool, current)?;
        let info = &checked.info;
        let [width, height] = info.size;
        let (_, _, canvas) = image::checked_layout(width, height, ImageBudget::default())?;
        // 额度模型：运行画布 + 两份在途输出（3×canvas）+ 当前帧像素（max_patch，与在途输出
        // 重叠期为 +1）+ 位流暂存窗口。暂存窗口的来历（P6 收尾审阅 F2）：`decoded_frame` 里
        // 源缓冲 bytes 与拼装的 riff **同时**在世（先填 riff 后 drop bytes），两者上界都是
        // MAX_FRAME_DATA_BYTES+容器头；这段现在走 Pixels 记账，旧实现是裸 Vec，注释说记账而
        // 实际漏记——准入过、真跑超、budget_error 测不出，正是"先记账再分配"要挡的形状。
        // straight（≤max_patch）与 pixels 的重叠期已被 max_patch 项与 2×staging 中较大者覆盖：
        // MAX_FRAME_BYTES（单帧上限）≤ 2×(MAX_FRAME_DATA_BYTES+30) 恒成立。
        let staging_window = (MAX_FRAME_DATA_BYTES + 12 + 18) * 2;
        let worst_pixels = canvas
            .checked_mul(3)
            .and_then(|n| n.checked_add(info.max_patch))
            .and_then(|n| n.checked_add(staging_window))
            .ok_or_else(|| anyhow::anyhow!("WebP 动画工作集溢出"))?;
        ensure!(
            worst_pixels <= pool.animation_limit(),
            "WebP 动画最坏像素工作集 {worst_pixels} 字节超过子额度；可继续使用静态 Poster"
        );
        let metadata = Metadata {
            source: source.clone(),
            width,
            height,
            frames: info.frames,
            // ANIM 的循环计数是 u16，`Metadata::raw_loop` 为 APNG 的 4 字节 num_plays 拓宽成
            // u32 之后，这里只做一次无损转换，WebP 的值域与播放政策不变。
            raw_loop: info.loops.map(u32::from),
            logical_background: info.background,
            worst_pixels,
        };
        image::check_decode_current(current)?;
        // 帧像素走内置纯 Rust 解码，WIC 只用作交叉核对（容器 GUID + 帧数），且**只在测试
        // 构建里核对**：像素路径已与扩展脱钩，release 不该为一处没人读的判定多付一次 COM
        // 往返（P6 收尾审阅 F4）。缺组件（CI 的 0x88982F8B）时 factory/decoder 为 None。
        #[cfg(test)]
        let availability = wic_webp_probe(&source.path);
        #[cfg(not(test))]
        let availability = WebpWic::Present; // release 不探测；该字段只有测试读，此值永不出门。
        #[cfg_attr(not(test), expect(unused_mut, reason = "release 不构造交叉核对引用"))]
        let mut factory = None;
        #[cfg_attr(not(test), expect(unused_mut, reason = "release 不构造交叉核对引用"))]
        let mut decoder = None;
        #[cfg(test)]
        if availability == WebpWic::Present {
            // SAFETY: 调用者在当前线程持有 ComMta；COM 接口只在本 MTA 内使用。
            let wic_factory: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
            let wide = image::wide_nul(&source.path);
            // SAFETY: 有效的 NUL UTF16 路径；checked 的只读句柄在 Decoder 全生命周期保留。
            let wic_decoder = unsafe {
                wic_factory.CreateDecoderFromFilename(
                    PCWSTR(wide.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
            }?;
            // SAFETY: decoder 仅由本 MTA 调用；两个数值用于比较而不是分配帧列表。
            ensure!(
                unsafe { wic_decoder.GetContainerFormat() }? == GUID_ContainerFormatWebp
                    && unsafe { wic_decoder.GetFrameCount() }? == metadata.frames,
                "WIC WebP 容器或帧数与预检不符"
            );
            factory = Some(wic_factory);
            decoder = Some(wic_decoder);
        }
        ensure!(
            identity(&source.path)? == source,
            "WebP 在 Session 初始化期间发生修订"
        );
        image::check_decode_current(current)?;
        Ok(Self {
            decoder,
            factory,
            wic: availability,
            metadata,
            _checked: checked,
            _thread: PhantomData,
        })
    }

    /// 本机 WIC 对 WebP 的可用性判定，供测试与诊断探针说清"交叉核对为什么跳过"。
    #[cfg(test)]
    pub(super) fn wic_availability(&self) -> WebpWic {
        self.wic
    }

    /// 解出第 `index` 帧**未被合成**的像素：ANMF 里那段位流就地在内存里解出，
    /// 走纯 Rust 的 image-webp（`decoded_frame`），不再依赖本机 WIC 的 WebP 扩展。
    /// 这样合成状态只在本模块的 `Composer` 里，不会把 WIC 的合成结果当成第二个真相源。
    pub(super) fn frame(
        &mut self,
        index: u32,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<Layer> {
        image::check_decode_current(current)?;
        let slot = usize::try_from(index)
            .ok()
            .filter(|n| *n < self._checked.info.table.len())
            .ok_or_else(|| anyhow::anyhow!("WebP 帧索引越界"))?;
        let descriptor = self._checked.info.table[slot];
        let [x, y, w, h] = descriptor.rect;
        let length = usize::try_from(u64::from(w) * u64::from(h) * 4)?;
        ensure!(
            u64::try_from(length)? <= MAX_FRAME_BYTES,
            "WebP 单帧解码后 {length} 字节，超过单帧上限 {} 字节",
            MAX_FRAME_BYTES
        );
        let (decoded, samples) = self.decoded_frame(descriptor, pool, current)?;
        debug_assert_eq!(
            decoded.len(),
            usize::try_from(u64::from(w) * u64::from(h) * samples as u64).unwrap(),
            "内置解码必须交回帧矩形自己的像素"
        );
        let mut pixels = Pixels::new(pool, length)?;
        image::check_decode_current(current)?;
        image::straight_to_premultiplied_bgra(&decoded, samples, &mut pixels.data);
        image::check_decode_current(current)?;
        Ok(Layer {
            rect: [x, y, w, h],
            decoded: [w, h],
            overwrite: descriptor.overwrite,
            restore_background: descriptor.restore_background,
            delay_cs: descriptor.duration_cs,
            pixels,
        })
    }

    /// 纯 Rust 解出第 `index` 帧的位流像素。返回（直通样本，每像素字节数 3 或 4）。
    /// image-webp 交回的是帧矩形自己的像素（未合成、直通 alpha），不是画布尺寸——
    /// 这与 WIC 动画解码器交回"已合成的整幅画布"是两件事，也是本仓库坚持自己合成的原因。
    ///
    /// ANMF 里的帧位流是**裸图像块**（`VP8L`，必要时 `ALPH` + `VP8 `/`VP8L`），不带 RIFF 头。
    /// image-webp 只认完整容器，所以先把它包成 `RIFF + WEBP +（必要时 VP8X）+ 原帧块`，
    /// 再交给 `read_image`。封装规则与旧实现 `standalone_frame` 一致（那是走 WIC 时的同一件事）。
    fn decoded_frame(
        &mut self,
        frame: Frame,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<(Vec<u8>, usize)> {
        let [_, _, w, h] = frame.rect;
        // 帧位流 → 内存，拼成完整 WebP 容器交给 image-webp。这段字节走共同 CPU 额度
        // （与旧实现 `standalone_frame` 的暂存缓冲同一账本语义）。
        let bytes = self._checked.read(frame.data_at, frame.data_len as usize)?;
        let probe = &bytes.data;
        // 先验长度再切片：ANMF 只保证 length>=16，body 可以合法地为 0 字节，
        // 直接 probe[..4] 会 panic，破坏"损坏文件只出中文错误"的契约（P6 收尾审阅 F3）。
        ensure!(
            probe.len() >= 8,
            "WebP 帧位流过短（{} 字节），连块标签都放不下",
            probe.len()
        );
        let (need_vp8x, first_is_alph) = match &probe[..4] {
            b"ALPH" => (true, true),
            b"VP8 " | b"VP8L" => (false, false),
            other => bail!(
                "WebP 帧内层块不是 ALPH/VP8/VP8L（实际 {}）",
                String::from_utf8_lossy(other)
            ),
        };
        if first_is_alph && probe.len() < 8 {
            bail!("WebP 帧内 ALPH 之后缺少图像块");
        }
        let header = if need_vp8x { 12 + 18 } else { 12 };
        // 暂存缓冲按"先记账再分配"走共同额度：它与输出 pixels 在 `frame()` 里**同时**存在
        // （straight 在两者之间，由 open 的 max_patch 项计费），漏记就等于让动画峰值
        // 超模型却测不出——旧实现 standalone_frame 也是 Pixels 记账，注释说的是同一账本。
        let mut riff = Pixels::new(pool, header + frame.data_len as usize)?;
        riff.data.clear();
        riff.data.extend_from_slice(b"RIFF");
        riff.data
            .extend_from_slice(&u32::try_from(header + frame.data_len as usize - 8)?.to_le_bytes());
        riff.data.extend_from_slice(b"WEBP");
        if need_vp8x {
            riff.data.extend_from_slice(b"VP8X");
            riff.data.extend_from_slice(&10u32.to_le_bytes());
            riff.data.push(0x10); // Alpha=bit3（MSB0），Animation 位必须为 0。
            riff.data.extend_from_slice(&[0, 0, 0]);
            riff.data.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
            riff.data.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        }
        riff.data.extend_from_slice(&bytes.data);
        drop(bytes);
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(&riff.data))
            .map_err(|error| anyhow::anyhow!("WebP 帧位流解码失败：{error}"))?;
        ensure!(
            decoder.dimensions() == (w, h),
            "WebP 帧位流尺寸 {:?} 与 ANMF 声明 {:?} 不符",
            decoder.dimensions(),
            [w, h]
        );
        ensure!(!decoder.is_animated(), "WebP 帧位流本身不应当是动画容器");
        let samples = if decoder.has_alpha() { 4 } else { 3 };
        let mut straight =
            vec![0u8; usize::try_from(u64::from(w) * u64::from(h) * samples as u64)?];
        decoder
            .read_image(&mut straight)
            .map_err(|error| anyhow::anyhow!("WebP 帧位流解码失败：{error}"))?;
        image::check_decode_current(current)?;
        Ok((straight, samples))
    }

    /// 仅测试：WIC 动画解码器报出的帧数，用来和容器里的 ANMF 个数对照。
    /// 本机没有 WebP 扩展时返回 None（此时交叉核对退化为跳过，核心正确性由手写参考表覆盖）。
    #[cfg(test)]
    pub(super) fn wic_frame_count(&self) -> Option<u32> {
        let decoder = self.decoder.as_ref()?;
        // SAFETY: 只读取计数，不分配帧列表；接口只在本 MTA 使用。
        unsafe { decoder.GetFrameCount() }.ok()
    }
    /// 仅测试：WIC 动画解码器自己合成的第 `index` 帧整幅画布（PBGRA）。
    /// 用作本模块 `Composer` 的第二实现交叉核对，不参与生产路径。
    /// 本机没有 WebP 扩展时返回 None。
    #[cfg(test)]
    pub(super) fn wic_canvas(&self, index: u32, pool: &CpuMemory) -> Result<Option<Vec<u8>>> {
        let (Some(decoder), Some(factory)) = (&self.decoder, &self.factory) else {
            return Ok(None);
        };
        // SAFETY: index 已在 open 里与 GetFrameCount 对上；接口只在本 MTA 使用。
        let frame: IWICBitmapFrameDecode = unsafe { decoder.GetFrame(index) }?;
        let (mut w, mut h) = (0u32, 0u32);
        // SAFETY: 两个 u32 输出槽有效。
        unsafe { frame.GetSize(&mut w, &mut h) }?;
        let converter = unsafe { factory.CreateFormatConverter() }?;
        // SAFETY: frame 存活，输出契约是 PBGRA8。
        unsafe {
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
        }?;
        let mut out = vec![0u8; usize::try_from(u64::from(w) * u64::from(h) * 4)?];
        // SAFETY: 长度与 stride 与上面算出的尺寸一致。
        unsafe { converter.CopyPixels(std::ptr::null(), w * 4, &mut out) }?;
        let _ = pool;
        Ok(Some(out))
    }
}

/// 本机 WIC 对 WebP 的可用性判定，三种情形分开，因为它们对用户的含义不同。
///
/// * `Present`：装了解码组件，交叉核对可用。
/// * `MissingCodec`：环境缺组件——这是 CI 的真实情形，**不是**用户文件的任何问题。
/// * `Other`：其它打开失败（文件损坏等）。参照拿不到，但生产像素已由内置路径给出，
///   所以同样降级；分开记是因为它值得在诊断里看见，而不是被算成"没装扩展"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WebpWic {
    Present,
    MissingCodec { code: u32 },
    Other { code: u32 },
}

/// 判定一个 HRESULT 是否表示「本机没有可用的 WebP WIC 组件」。
///
/// 三个码的语义都按 Windows SDK 10.0.26100.0 的 `winerror.h` 原文核过，不是照抄名字：
/// * `0x88982F50` `WINCODEC_ERR_COMPONENTNOTFOUND`：容器没有注册解码组件。
/// * `0x80040154` `REGDB_E_CLASSNOTREG`：COM 类未注册（同类情形，`wic_open_hint` 一直这么读）。
/// * `0x88982F8B` `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`：组件初始化失败——
///   **这才是 windows-latest 上跑 WebP 实际返回的那个码**（PR #14 的 rust 检查回执原文写着
///   「7 条 WebP 用例报 WIC 0x88982F8B 组件初始化失败」）。只匹配前两个码会让真 CI 直接抛错，
///   内置解码路径修好了也照样红，所以这条必须算进来。
///
/// 刻意**不**把 `0x88982F60`（`WINCODEC_ERR_BADIMAGE`，图像无法识别）算作"组件缺失"：
/// 那是文件本身坏了，把它读成"环境没有扩展"会让交叉核对静默消失、掩盖真问题。
pub(super) fn webp_wic_from_hresult(code: i32) -> WebpWic {
    const COMPONENT_NOT_FOUND: i32 = 0x8898_2F50u32 as i32;
    const CLASS_NOT_REGISTERED: i32 = 0x8004_0154u32 as i32;
    const COMPONENT_INITIALIZE_FAILURE: i32 = 0x8898_2F8Bu32 as i32;
    if matches!(
        code,
        COMPONENT_NOT_FOUND | CLASS_NOT_REGISTERED | COMPONENT_INITIALIZE_FAILURE
    ) {
        WebpWic::MissingCodec { code: code as u32 }
    } else {
        WebpWic::Other { code: code as u32 }
    }
}

/// 探测本机 WIC 能否解这个 WebP。`PIXSTRIDE_WEBP_NO_WIC` 在有扩展的机器上复现缺组件情形。
/// 只在测试构建里调用（P6 审阅 F4）：release 的像素路径与 WIC 可用性无关，不再为它付 COM 往返。
#[cfg_attr(not(test), expect(dead_code, reason = "交叉核对仅测试构建执行"))]
pub(super) fn wic_webp_probe(path: &Path) -> WebpWic {
    if std::env::var_os("PIXSTRIDE_WEBP_NO_WIC").is_some() {
        return WebpWic::MissingCodec { code: 0x8898_2F8B };
    }
    let Ok(factory) = image::wic_factory() else {
        return WebpWic::Other { code: 0 };
    };
    let wide = image::wide_nul(path);
    // SAFETY: 有效的 NUL UTF16 路径，只读打开；返回的解码器在本函数内即丢弃。
    match unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    } {
        Ok(_) => WebpWic::Present,
        Err(error) => webp_wic_from_hresult(error.code().0),
    }
}

/// 整幅画布合成器。WebP 不需要 GIF 那种"恢复上一帧"的区域快照，
/// 所以常驻内存只有画布本身，峰值比同尺寸 GIF 少一份 restore 缓冲。
pub(super) struct Composer {
    pub(super) canvas: Pixels,
    width: u32,
    height: u32,
    background: CanvasBackground,
    /// 上一帧的矩形与 disposal 位。
    previous: Option<([u32; 4], bool)>,
}

impl Composer {
    pub(super) fn new(
        pool: &CpuMemory,
        width: u32,
        height: u32,
        background: CanvasBackground,
    ) -> Result<Self> {
        let (_, len, _) = image::checked_layout(width, height, ImageBudget::default())?;
        Ok(Self {
            canvas: Pixels::new(pool, len)?,
            width,
            height,
            background,
            previous: None,
        })
    }
    pub(super) fn pixels(&self) -> &[u8] {
        &self.canvas.data
    }
    pub(super) fn reset(&mut self) {
        self.previous = None;
        self.canvas.data.fill(0);
    }
    pub(super) fn apply(&mut self, layer: &Layer, current: &impl Fn() -> bool) -> Result<()> {
        let [x, y, w, h] = layer.rect;
        ensure!(
            w > 0
                && h > 0
                && x.checked_add(w).is_some_and(|n| n <= self.width)
                && y.checked_add(h).is_some_and(|n| n <= self.height)
                && u64::from(w) * u64::from(h) * 4 == layer.pixels.data.len() as u64
                // 位图尺寸必须正好是帧矩形（`frame()` 已核对过一次，这里是消费侧的防线）。
                && layer.decoded == [w, h],
            "WebP 帧布局非法"
        );
        if let Some((rect, restore)) = self.previous.take()
            && restore
        {
            // 上一帧 dispose=1：把**它的**矩形恢复成背景。`Viewer` 是 alpha 0（棋盘透出），
            // `Solid` 是 ANIM 自带的背景色——与 GIF disposal 2 在这条流水线上同一策略，
            // 也是本机 WIC 唯一做错的地方（它一律恢复透明，见模块头实测第 4 条）。
            let fill = self.background.pixel();
            for row in 0..rect[3] {
                check_decode_current(current)?;
                let at = (((rect[1] + row) * self.width + rect[0]) * 4) as usize;
                for pixel in self.canvas.data[at..at + (rect[2] * 4) as usize]
                    .as_chunks_mut::<4>()
                    .0
                {
                    pixel.copy_from_slice(&fill);
                }
            }
        }
        let row_bytes = (w * 4) as usize;
        for row in 0..h {
            check_decode_current(current)?;
            let src = (row * w * 4) as usize;
            let dst = (((y + row) * self.width + x) * 4) as usize;
            let source = &layer.pixels.data[src..src + row_bytes];
            let target = &mut self.canvas.data[dst..dst + row_bytes];
            for (from, to) in source
                .as_chunks::<4>()
                .0
                .iter()
                .zip(target.as_chunks_mut::<4>().0)
            {
                if layer.overwrite {
                    // blending=1：帧矩形原样盖住画布，透明像素连底下的内容一起擦掉。
                    to.copy_from_slice(from);
                } else {
                    // blending=0：预乘 PBGRA 上的 source-over。逐通道
                    // out = src + (dst * (255 - src.a) + 255) >> 8；两端都是预乘值，无需再除回。
                    let scale = 255 - u32::from(from[3]);
                    for channel in 0..4 {
                        let kept = (u32::from(to[channel]) * scale + 255) >> 8;
                        to[channel] =
                            u8::try_from(u32::from(from[channel]) + kept).unwrap_or(u8::MAX);
                    }
                }
            }
        }
        self.previous = Some((layer.rect, layer.restore_background));
        Ok(())
    }
}
