//! APNG 动画容器：第三种合成器。结构预检由本模块自己扫块，位流解码交给仓库里已有的 `png` crate。
//!
//! ## 入口边界（本轮范围）
//!
//! 只有 **`.apng` 扩展名**进这条流水线，与 GIF/WebP 一样"扩展名选实现 + 内容标签复核"。
//! 带 `acTL` 的 `.png` 文件**不嗅探**：按 PNG 规范自己的后向兼容定义，不认识动画块的解码器忽略
//! 它们、显示静态默认图（<https://www.w3.org/TR/png-3/#apng-frame-based-animation>），
//! 所以它走普通 PNG 静态路径、内容标签是 `Static`、不进动画 Session。这条边界是刻意定的，
//! 不是"将来再说"：要跨出这一步得先改这里的判据。
//!
//! ## 为什么用 `png` crate 而不是 WIC
//!
//! 本仓库从没实测过 WIC 的 PNG 解码器面对真实 APNG 给什么（报几帧、是否替调用方合成完、
//! dispose 填什么色），而 `png` 0.18.1 的 APNG 块模型（`AnimationControl`/`FrameControl`/
//! `next_frame_info`）是公开且双向稳定的 API：既能读也能写，夹具因此能在测试内自造。
//! 静态首帧的显示仍走既有 WIC PNG 路径，两件事互不依赖（见 `image::decode_wic_reserved`）。
//!
//! ## 三套合成语义里 APNG 自己的那一格
//!
//! 规范依据：W3C《PNG Specification (Third Edition)》REC 2025-06-24，§4.9 帧动画。
//!
//! 1. **blend_op**（<https://www.w3.org/TR/png-3/#blend-op-values>）：0 SOURCE = 帧矩形连 alpha
//!    一起覆盖画布，1 OVER = 预乘 source-over。**默认是 0**，方向与 WebP 的默认相反，
//!    所以这里不能借 `webp::Composer` 的分支。
//! 2. **dispose_op**（<https://www.w3.org/TR/png-3/#dispose-op-values>）：0 NONE 不动；
//!    1 BACKGROUND = 把**该帧自己的矩形**清成"全透明黑 `[0,0,0,0]`"（规范术语
//!    fully transparent black，见 §2 词汇表与 #x4-9-4-canvas）——不是
//!    `compose::CanvasBackground::pixel()`，也与 bKGD 无关；2 PREVIOUS = 回退到"该帧绘制之前"
//!    那块区域的快照。首个受 fcTL 控制的帧没有"绘制之前"可言，按 BACKGROUND 处理：
//!    实现上就是"第一个受控帧不拍快照 ⇒ 回退动作退化成清成全透明黑"，不需要额外的首帧分支。
//!    bKGD 只作为 `Metadata::logical_background` 记录文件自述的底色，不参与任何恢复动作。
//! 3. **入口像素**：PNG 样本是直通 alpha（§6.2），`png` crate 交回的也是直通 RGBA/RGB/灰度，
//!    本模块在解码当口就换成全站契约的预乘 PBGRA，合成器只见预乘值。
//! 4. **输出画布**恒等于 IHDR 尺寸，逐帧不变（#x4-9-3-output-buffer）；帧矩形是**纯像素**偏移
//!    （#fcTL-structure），不像 WebP ANMF 那样以 2 像素为单位。
//! 5. **序列号**：fcTL 与 fdAT 共用一个从 0 起的计数器（#x4-9-2-sequence-numbers），跳号即错误。
//! 6. **首帧二义**：IDAT 之前有 fcTL ⇒ IDAT 就是第 0 帧（规范 Table 3，且那条 fcTL 必须描述整幅
//!    画布）；否则 IDAT 只是给非动画查看器的默认图，帧数要在 acTL 的 `num_frames` 之外 +1
//!    （Table 4）。两种排布都支持，各有一条夹具。
//!
//! ## 与 `png` crate 的两处严格度差
//!
//! * crate 的 `parse_actl`（png-0.18.1 `decoder/stream.rs`）遇到 `num_frames == 0` 或
//!   `num_frames`/`num_plays` 超过 `0x7FFFFFFF` 时**静默忽略 acTL**，把动画当静态图解；规范
//!   要求这三种取值是错误（#acTL-structure）。本模块在结构预检里自己读 acTL 并明确拒绝，
//!   也就是**比依赖严**。判据见 `apng_tests::apng_rejects_actl_that_the_dependency_would_ignore`。
//! * 反过来，crate 要求一帧的数据序列不被非数据块打断，而规范不约束 ancillary 块的位置
//!   （#x4-9-2）。本模块**不**为迁就它重排块：位流原样交给 crate，于是这一格上与 crate 同严
//!   （比规范严），用户看到中文错误而不是被静默改变语义。判据见
//!   `apng_tests::apng_text_chunk_between_frame_data_follows_the_dependency`。
//!
//! ## 内存口径
//!
//! `worst = 3 × canvas + max_patch + max_restore`，与 GIF/WebP 同一形状：两份在途输出、
//! 一份运行画布、一份当前子帧。`max_restore` 在存在任何 `DISPOSE_OP_PREVIOUS` 帧时按**一整幅
//! 画布**计（fcTL 允许子帧铺满画布，那就是最坏情况），不存在时计 0。恢复快照**不复用队列槽位**：
//! 槽位元素是 `Arc<FrameOutput>` 且恒为整幅画布、`pixels` 在 Arc 内不可变而快照必须可写、
//! 计费与 Drop 顺序契约不同、预卷阶段不申领 Credit 而恢复链必须已在推进。快照的申请顺序照
//! GIF 的做法——先释放上一份再申请当前的，写反就两份恢复缓冲共存、口径翻倍。

use super::{Metadata, Pixels};
use crate::image::{
    self, ImageBudget, ImageContent, SourceIdentity, check_decode_current, memory::CpuMemory,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    marker::PhantomData,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    rc::Rc,
};

/// 结构扫描允许触达的最大文件长度，与 GIF/WebP 预检同档。
pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 帧数上限：超了明确报错而不是静默截断。帧表是常驻控制元数据，每条 24 字节，
/// 10000 帧压在 240 KB 以内，不计入像素额度（与 GIF/WebP 同一口径）。
pub(super) const MAX_FRAMES: u32 = 10_000;
/// 单帧**解码后**像素硬上限。子帧矩形必须落在画布内，所以这条通常先由画布预算决定；
/// 保留独立判据，免得以后放宽画布上限时它跟着失守。
pub(super) const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;
/// 单帧**压缩位流**（该帧 IDAT/fdAT 载荷之和）的字节上限。PNG 是无损格式，画布上限已经挡住
/// "解压后有多大"，这条挡的是"解压一帧要吞掉多少压缩字节"，也就是单帧最坏耗时。取值比 WebP
/// 的同名额度宽松没有意义：PNG 的帧位流本来就比同样画布的 VP8 小一个量级。
pub(super) const MAX_FRAME_DATA_BYTES: u64 = 16 * 1024 * 1024;
/// `png` crate 的 `Limits.bytes` 是**累计分配计数器**而不是峰值：每定位一帧就按该子帧一行宽扣
/// 一次、永不返还。本模块的峰值口径由 `worst_pixels` 负责，这条只当最后一道防线，取值必须大于
/// "帧数上限 × 单边上限 × 4"才不会在合法文件上误报：10_000 × 16_384 × 4 = 655_360_000 字节
/// （约 625 MiB）。
const CRATE_ALLOC_BUDGET: usize = 10_000 * 16_384 * 4;
/// acTL 的 `num_frames`/`num_plays` 规范上界（2^31-1，#acTL-structure）。
const SPEC_MAX_U31: u32 = 0x7FFF_FFFF;
/// 每块固定尾部开销：4 字节 CRC。
const CHUNK_CRC_BYTES: u64 = 4;
/// dispose_op 原值常量，写死在这里供合成器与用例共用（0 NONE、1 BACKGROUND、2 PREVIOUS）。
pub(super) const DISPOSE_OP_NONE: u8 = 0;
pub(super) const DISPOSE_OP_BACKGROUND: u8 = 1;
pub(super) const DISPOSE_OP_PREVIOUS: u8 = 2;

/// 一帧的容器描述。`rect` 是 fcTL 的像素矩形；`controlled` 为 false 只可能是 Table 4 里那张
/// "IDAT 不属于动画序列"的默认图——它没有 fcTL，因此没有时长与 blend/dispose，按整幅覆盖处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Descriptor {
    pub(super) rect: [u32; 4],
    pub(super) delay_cs: u16,
    /// blend_op == 1（OVER）：按预乘 alpha 合成；false = SOURCE，帧矩形直接覆盖。
    pub(super) over: bool,
    /// dispose_op 原值：0/1/2。
    pub(super) dispose: u8,
    pub(super) controlled: bool,
}

#[derive(Debug)]
pub(super) struct Info {
    /// IHDR 尺寸，也就是逐帧恒定的输出画布尺寸。
    pub(super) size: [u32; 2],
    /// 本 Session 会交回的帧数：受 fcTL 控制的帧数，加上"IDAT 不入序列"时那张默认图。
    pub(super) frames: u32,
    /// acTL `num_plays` 原值（0 = 无限）。播放政策不在本模块。
    pub(super) loops: Option<u32>,
    /// bKGD 换算后的 PBGRA；文件没写或换算缺料时为 None。仅作记录，不参与 dispose。
    pub(super) background: Option<[u8; 4]>,
    /// 第 0 帧的时长（百分之一秒），静态解码路径据此起播。
    pub(super) poster_delay_cs: Option<u16>,
    pub(super) max_patch: u64,
    pub(super) max_restore: u64,
    /// acTL 声明的受控帧数，用于与 `png` crate 的解析结果互相核对。
    pub(super) declared_frames: u32,
    /// IDAT 是否被算作第 0 帧（Table 3 = true，Table 4 = false）。
    pub(super) idat_is_first_frame: bool,
    /// 逐帧描述。轻量探测（`poster_info`）不建这张表。
    pub(super) table: Vec<Descriptor>,
}

impl Info {
    pub(super) fn animated(&self) -> bool {
        self.size[0] > 0 && self.size[1] > 0 && self.frames > 0
    }
}

/// 秒的分数 → 百分之一秒。规则由本模块定死（不照抄 WebP 的向上取整，那是另一格语义）：
///
/// * `den == 0`：按 100 处理，即 `num` 本身就是百分秒（与 GIF 的百分秒口径一致）；
/// * `num == 0`：记 0，"尽快"的下限交给既有播放时钟（`playback_clock::delay` 把 0 和 1 都当 100 ms）；
/// * 其余四舍五入 `round(num * 100 / den)`，超过 `u16::MAX` 夹到 `u16::MAX`。
pub(super) fn centiseconds(num: u16, den: u16) -> u16 {
    if num == 0 {
        return 0;
    }
    let den = u64::from(if den == 0 { 100 } else { den });
    // 四舍五入写成 (2a + b) / 2b：`(a + b/2)/b` 在 b 为奇数时会少进半格。
    let cs = (2 * u64::from(num) * 100 + den) / (2 * den);
    u16::try_from(cs).unwrap_or(u16::MAX)
}

/// 持有只读句柄的结构预检结果。句柄存活期间别人无法写入或删除该文件，于是"预检过的字节"
/// 与"crate 正在解的字节"是同一份内容——与 `gif::CheckedGif`、`CheckedWebP` 同一手法。
pub(super) struct CheckedApng {
    file: File,
    pub(super) info: Info,
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn be16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// 顺序读 + 按块跳过的块扫描器：只读块头与需要的载荷（acTL/fcTL/PLTE/bKGD），其余用 seek
/// 跳过，因此"这个 PNG 是不是动画、多少帧"不把整个文件读进内存。
struct Scan<R> {
    reader: R,
    pos: u64,
    end: u64,
}

impl<R: Read + Seek> Scan<R> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        ensure!(
            self.pos + N as u64 <= self.end,
            "APNG 在 {pos} 字节处被截断（文件终点 {}）",
            self.end,
            pos = self.pos,
        );
        let mut data = [0; N];
        self.reader
            .read_exact(&mut data)
            .with_context(|| format!("APNG 结构在 {} 字节处读取失败", self.pos))?;
        self.pos += N as u64;
        Ok(data)
    }

    fn take_vec(&mut self, bytes: usize) -> Result<Vec<u8>> {
        ensure!(
            self.pos + bytes as u64 <= self.end,
            "APNG 块载荷在 {pos} 字节处被截断（文件终点 {}）",
            self.end,
            pos = self.pos,
        );
        let mut data = vec![0u8; bytes];
        self.reader
            .read_exact(&mut data)
            .with_context(|| format!("APNG 块载荷在 {} 字节处读取失败", self.pos))?;
        self.pos += bytes as u64;
        Ok(data)
    }

    fn skip(&mut self, bytes: u64) -> Result<()> {
        let next = self.pos.checked_add(bytes).context("APNG 偏移溢出")?;
        ensure!(
            next <= self.end,
            "APNG 块在 {pos} 字节处声明再读 {bytes} 字节，越出文件终点 {}",
            self.end,
            pos = self.pos,
        );
        if bytes > 0 {
            self.reader
                .seek(SeekFrom::Start(next))
                .context("APNG 块跳过定位失败")?;
        }
        self.pos = next;
        Ok(())
    }

    /// 读一块的头，返回（类型，载荷字节数）。
    fn head(&mut self) -> Result<([u8; 4], u64)> {
        let header = self.take::<8>()?;
        let length = u64::from(be32(&header[0..4]));
        let remaining = self.end - self.pos;
        ensure!(
            length.saturating_add(CHUNK_CRC_BYTES) <= remaining,
            "APNG 在 {} 字节处声明了 {length} 字节的块，超出文件剩余长度",
            self.pos,
        );
        Ok(([header[4], header[5], header[6], header[7]], length))
    }
}

/// 扫块并组装帧表。`full_table` 为 false 时只做静态路径需要的轻量探测：仍然逐块走一遍并做
/// 同样的合法性判断（于是"探测说它是动画"与"Session 能不能开"不会互相打脸），但不留帧表。
fn inspect<R: Read + Seek>(mut scan: Scan<R>, full_table: bool) -> Result<Info> {
    let signature = scan.take::<8>()?;
    ensure!(
        signature == *b"\x89PNG\r\n\x1a\n",
        "PNG 文件签名不符，不是 APNG 容器"
    );
    let (kind, length) = scan.head()?;
    ensure!(
        kind == *b"IHDR" && length == 13,
        "APNG 第一块必须是 13 字节的 IHDR（实际 {} 块、{length} 字节）",
        String::from_utf8_lossy(&kind),
    );
    let header = scan.take::<13>()?;
    let (width, height) = (be32(&header[0..4]), be32(&header[4..8]));
    let (bit_depth, color_type, compression, filter, interlace) =
        (header[8], header[9], header[10], header[11], header[12]);
    scan.skip(CHUNK_CRC_BYTES)?;
    ensure!(width > 0 && height > 0, "APNG 的 IHDR 尺寸为零");
    ensure!(
        matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        "APNG 的 IHDR 位深非法：{bit_depth}"
    );
    ensure!(
        matches!(color_type, 0 | 2 | 3 | 4 | 6),
        "APNG 的 IHDR 颜色类型非法：{color_type}"
    );
    ensure!(
        compression == 0 && filter == 0,
        "APNG 压缩/滤波方式非法（compression {compression}、filter {filter}）"
    );
    // 规范允许隔行动画，但本仓库的大图 PNG 路径同样拒绝 Adam7（`large::stream`），动画路径不
    // 例外：逐子帧的 pass 交织会把合成器变成第二套解交织实现。
    ensure!(
        interlace == 0,
        "APNG 动画路径不支持隔行（Adam7）PNG，请另存为非隔行 APNG"
    );
    let canvas = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|n| n.checked_mul(4))
        .context("APNG 画布字节数溢出")?;

    let mut actl: Option<(u32, u32)> = None;
    let mut table: Vec<Descriptor> = Vec::new();
    // fcTL 与 fdAT 共用一个从 0 起的计数器。IDAT 不带序号，但 fcTL 的序号照常 +1，
    // 所以"IDAT 是第 0 帧"排布里 IDAT 之后的下一个 fcTL 必须是 1。
    let mut next_sequence = 0u32;
    let mut saw_idat = false;
    let mut saw_fdat = false;
    let mut awaiting_frame_data = false;
    // IDAT 之前出现过 fcTL ⇒ IDAT 就是第 0 帧（Table 3）；否则它是给非动画查看器的默认图，
    // 不计入 acTL 的 num_frames，但确实是本 Session 交回的第 0 帧（Table 4）。
    let mut idat_is_first_frame = false;
    let mut controlled = 0u32;
    let mut max_patch = 0u64;
    let mut has_previous = false;
    let mut poster_delay_cs: Option<u16> = None;
    let mut palette: Option<Vec<u8>> = None;
    let mut bkgd: Option<Vec<u8>> = None;
    // 当前帧已累计的压缩字节数，服务 MAX_FRAME_DATA_BYTES。
    let mut frame_data_bytes = 0u64;

    loop {
        let (kind, length) = scan.head()?;
        if kind == *b"IEND" {
            break;
        }
        // ancillary 块（tEXt/pHYs/…）不改这两个状态：规范不约束它们的位置。
        match kind.as_slice() {
            b"acTL" => {
                awaiting_frame_data = false;
                ensure!(
                    !saw_idat,
                    "acTL 出现在 IDAT 之后，APNG 的动画控制块必须先于图像数据"
                );
                ensure!(actl.is_none(), "APNG 出现多个 acTL 块");
                ensure!(length == 8, "acTL 载荷应为 8 字节，实际 {length}");
                let payload = scan.take::<8>()?;
                let (num_frames, num_plays) = (be32(&payload[0..4]), be32(&payload[4..8]));
                // crate 在这三种取值上会静默忽略 acTL 继续当静态图解；规范要求报错，本模块跟规范。
                ensure!(
                    num_frames > 0,
                    "acTL 的 num_frames 为 0：规范要求按错误处理，`png` 依赖会静默当成静态 PNG"
                );
                ensure!(
                    num_frames <= SPEC_MAX_U31,
                    "acTL 的 num_frames {num_frames} 超过规范上界 {SPEC_MAX_U31}，\
                     `png` 依赖会静默忽略 acTL"
                );
                ensure!(
                    num_plays <= SPEC_MAX_U31,
                    "acTL 的 num_plays {num_plays} 超过规范上界 {SPEC_MAX_U31}"
                );
                ensure!(
                    num_frames <= MAX_FRAMES,
                    "APNG 帧数 {num_frames} 超过上限 {MAX_FRAMES}，已拒绝而不是截断"
                );
                actl = Some((num_frames, num_plays));
            }
            b"fcTL" => {
                ensure!(length == 26, "fcTL 载荷应为 26 字节，实际 {length}");
                let payload = scan.take::<26>()?;
                let sequence = be32(&payload[0..4]);
                // fcTL 字段顺序：sequence_number, width, height, x_offset, y_offset,
                // delay_num, delay_den, dispose_op, blend_op（#fcTL-structure）。
                let rect = [
                    be32(&payload[12..16]),
                    be32(&payload[16..20]),
                    be32(&payload[4..8]),
                    be32(&payload[8..12]),
                ];
                let (delay_num, delay_den) = (be16(&payload[20..22]), be16(&payload[22..24]));
                let (dispose, blend) = (payload[24], payload[25]);
                ensure!(
                    sequence == next_sequence,
                    "fcTL 序列号 {sequence} 与应有值 {next_sequence} 不符：\
                     fcTL 与 fdAT 共用一个连续计数器"
                );
                next_sequence = next_sequence.checked_add(1).context("APNG 序列号溢出")?;
                ensure!(
                    dispose <= DISPOSE_OP_PREVIOUS,
                    "APNG 的 dispose_op {dispose} 非法（只允许 0/1/2）"
                );
                ensure!(blend <= 1, "APNG 的 blend_op {blend} 非法（只允许 0/1）");
                ensure!(rect[2] > 0 && rect[3] > 0, "APNG 帧矩形尺寸为 0：{rect:?}");
                ensure!(
                    rect[0].checked_add(rect[2]).is_some_and(|n| n <= width)
                        && rect[1].checked_add(rect[3]).is_some_and(|n| n <= height),
                    "APNG 帧矩形 {rect:?} 越出画布 {width}×{height}"
                );
                if !saw_idat {
                    // 这条 fcTL 描述的就是默认图 = IDAT。规范要求它铺满画布（crate 的
                    // `validate_default_image` 引用同一条），否则 IDAT 的字节数与 IHDR 对不上。
                    ensure!(
                        rect == [0, 0, width, height],
                        "IDAT 之前的 fcTL 按规范必须描述整幅默认图，实际 {rect:?}"
                    );
                    idat_is_first_frame = true;
                }
                let descriptor = Descriptor {
                    rect,
                    delay_cs: centiseconds(delay_num, delay_den),
                    over: blend == 1,
                    dispose,
                    controlled: true,
                };
                controlled += 1;
                if controlled == 1 && idat_is_first_frame {
                    poster_delay_cs = Some(descriptor.delay_cs);
                }
                let patch = u64::from(rect[2])
                    .checked_mul(u64::from(rect[3]))
                    .and_then(|n| n.checked_mul(4))
                    .context("APNG 帧字节数溢出")?;
                ensure!(
                    patch <= MAX_FRAME_BYTES,
                    "APNG 单帧解码后 {patch} 字节，超过单帧上限 {MAX_FRAME_BYTES} 字节"
                );
                max_patch = max_patch.max(patch);
                has_previous |= dispose == DISPOSE_OP_PREVIOUS;
                awaiting_frame_data = true;
                frame_data_bytes = 0;
                if full_table {
                    table.push(descriptor);
                }
            }
            b"IDAT" => {
                ensure!(
                    !saw_fdat,
                    "IDAT 出现在 fdAT 之后：PNG 要求默认图的图像数据先于帧数据"
                );
                saw_idat = true;
                awaiting_frame_data = false;
                frame_data_bytes = frame_data_bytes.saturating_add(length);
                ensure!(
                    frame_data_bytes <= MAX_FRAME_DATA_BYTES,
                    "APNG 单帧压缩位流超过上限 {MAX_FRAME_DATA_BYTES} 字节"
                );
                scan.skip(length)?;
            }
            b"fdAT" => {
                ensure!(
                    saw_idat,
                    "fdAT 出现在 IDAT 之前：APNG 的帧数据必须在默认图之后"
                );
                ensure!(awaiting_frame_data, "fdAT 序列之前缺少描述它的 fcTL");
                ensure!(
                    length >= 4,
                    "fdAT 载荷不足 4 字节，装不下序列号（{length}）"
                );
                let payload = u64::from(be32(&scan.take::<4>()?));
                ensure!(
                    payload == u64::from(next_sequence),
                    "fdAT 序列号 {payload} 与应有值 {next_sequence} 不符"
                );
                next_sequence = next_sequence.checked_add(1).context("APNG 序列号溢出")?;
                saw_fdat = true;
                frame_data_bytes = frame_data_bytes.saturating_add(length - 4);
                ensure!(
                    frame_data_bytes <= MAX_FRAME_DATA_BYTES,
                    "APNG 单帧压缩位流超过上限 {MAX_FRAME_DATA_BYTES} 字节"
                );
                scan.skip(length - 4)?;
            }
            b"PLTE" => {
                ensure!(!saw_idat, "PLTE 出现在 IDAT 之后：调色板必须在图像数据之前");
                awaiting_frame_data = false;
                let keep = length.min(768);
                palette = Some(scan.take_vec(usize::try_from(keep)?)?);
                scan.skip(length - keep)?;
            }
            b"bKGD" => {
                awaiting_frame_data = false;
                let keep = length.min(6);
                let payload = scan.take_vec(usize::try_from(keep)?)?;
                if bkgd.is_none() {
                    bkgd = Some(payload);
                }
                scan.skip(length - keep)?;
            }
            _ => {
                // 其余块按类型跳过。注意：规范不约束 ancillary 块的位置，而 `png` crate 要求
                // 一帧的数据序列不被打断（模块头第 2 条）。这里**不**替它重排块，所以这种排布
                // 会在解码阶段由 crate 报错，错误文案仍是中文。
                scan.skip(length)?;
            }
        }
        scan.skip(CHUNK_CRC_BYTES)?;
    }

    let (declared_frames, num_plays) = actl.context("PNG 不含 acTL 块，不是 APNG 动画")?;
    ensure!(
        controlled == declared_frames,
        "acTL 声明 {declared_frames} 帧，实际读到 {controlled} 个 fcTL"
    );
    if !idat_is_first_frame {
        // Table 4：IDAT 先出现 ⇒ 它是**给不懂 APNG 的查看器**看的默认图。
        // 规范 §4.9.1 原文："Otherwise, the static image is not part of the animation."
        // 所以它不进发布帧表：它只在静态路径上作为首帧显示（`image::decode_wic_reserved`
        // 走 WIC 解 IDAT），动画的第 0 帧是第一个 fcTL 那帧。
        // 但 `poster_delay_cs` 仍然记 0——poster 元数据描述的就是这张默认图。
        poster_delay_cs = Some(0);
        // 默认图那一段图像数据仍要被跨过（`next_frame_info` 会把它 inflate 掉），
        // 依赖在那期间持有一整幅行缓冲，所以最坏子帧按整幅计，不是白拿。
        max_patch = max_patch.max(canvas);
    }
    // 两种排布的发布帧数都等于 acTL 声明的 fcTL 个数（Table 3 的 IDAT 本身就占一个 fcTL 名额，
    // Table 4 的默认图不占）——上限检查在 acTL 那一臂做过，这里不再重复。
    let frames = controlled;
    Ok(Info {
        size: [width, height],
        frames,
        loops: Some(num_plays),
        background: logical_background(color_type, bkgd.as_deref(), palette.as_deref()),
        poster_delay_cs,
        max_patch,
        max_restore: if has_previous { canvas } else { 0 },
        declared_frames,
        idat_is_first_frame,
        table,
    })
}

/// bKGD → PBGRA。规范按颜色类型给 1/2/6 字节载荷；索引型要查 PLTE，查不到就不猜。
fn logical_background(
    color_type: u8,
    bkgd: Option<&[u8]>,
    palette: Option<&[u8]>,
) -> Option<[u8; 4]> {
    let payload = bkgd?;
    match color_type {
        0 if payload.len() == 2 => {
            let gray = payload[0];
            Some([gray, gray, gray, 255])
        }
        2 if payload.len() == 6 => Some([payload[4], payload[2], payload[0], 255]),
        3 if payload.len() == 1 => {
            let at = usize::from(payload[0]).checked_mul(3)?;
            let rgb = palette?.get(at..at + 3)?;
            Some([rgb[2], rgb[1], rgb[0], 255])
        }
        _ => None,
    }
}

/// 只读 + `FILE_SHARE_READ|FILE_SHARE_DELETE=5` 的锁定打开：预检和后续解码共用，别人不能
/// 在我们的句柄存活期间改这个文件的内容；但允许删除共享，播放中按 Delete 才能进回收站。
fn open_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(crate::image::SOURCE_SHARE_MODE)
        .open(path)
        .context("无法只读锁定 APNG")
}

fn check_animation_file(path: &Path, current: &impl Fn() -> bool) -> Result<CheckedApng> {
    check_decode_current(current)?;
    let file = open_file(path)?;
    let length = file.metadata()?.len();
    ensure!(
        length <= MAX_FILE_BYTES,
        "APNG 结构扫描上限为 {} 字节，当前文件 {length} 字节过大",
        MAX_FILE_BYTES,
    );
    // 预检只按块头 seek，逐块读 8/13/26 字节；不加缓冲层，`&File` 自己就是 `Read + Seek`。
    let info = inspect(
        Scan {
            reader: &file,
            pos: 0,
            end: length,
        },
        true,
    )?;
    Ok(CheckedApng { file, info })
}

/// 静态解码路径用的轻量判定：是不是动画、多少帧、首帧多久。结构读不通返回 None——
/// 静态 PNG 的既有显示行为不因动画探测而变红，真正的坏文件仍会在解码时给出自己的错误。
/// 调用方只在扩展名是 `.apng` 时才用它（`image::decode_wic_reserved`）。
pub(super) fn poster_info(path: &Path) -> Option<Info> {
    let file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    if length > MAX_FILE_BYTES {
        return None;
    }
    let info = inspect(
        Scan {
            reader: &file,
            pos: 0,
            end: length,
        },
        false,
    )
    .ok()?;
    info.animated().then_some(info)
}

fn identity(path: &Path) -> Result<SourceIdentity> {
    let mut source = SourceIdentity::read(path)?;
    ensure!(
        source.content == ImageContent::Static
            && source
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("apng")),
        "APNG 动画 Session 只接受 .apng 入口"
    );
    source.content = ImageContent::ApngAnimationV1;
    Ok(source)
}

/// 按 `png` crate 的口径打开一个流式 Reader：严校验 CRC、忽略文本/ICC 载荷、一律展开成
/// 8-bit 带 alpha 的直通样本（与 `large::stream::scan_png` 同一组选项，动画块除外）。
///
/// `File::try_clone` 复制的是同一个 OS 句柄，**读写位置是共享的**：预检把句柄读到了文件尾，
/// 所以这里必须先归零，否则 crate 从文件末尾开始找 PNG 签名。
fn open_reader(mut file: File) -> Result<png::Reader<std::io::BufReader<File>>> {
    file.seek(SeekFrom::Start(0))
        .context("APNG 解码流归零失败")?;
    let mut options = png::DecodeOptions::default();
    options.set_ignore_checksums(false);
    options.set_skip_ancillary_crc_failures(false);
    options.set_ignore_text_chunk(true);
    options.set_ignore_iccp_chunk(true);
    let mut decoder = png::Decoder::new_with_options(std::io::BufReader::new(file), options);
    decoder.set_limits(png::Limits {
        bytes: CRATE_ALLOC_BUDGET,
    });
    // EXPAND 负责调色板与位深展开，ALPHA 让灰度/RGB 也带上 alpha 通道，STRIP_16 把 16-bit
    // 样本降到 8-bit。三者合起来，输出每像素恒为 2 或 4 个直通字节。
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    decoder.read_info().map_err(decode_error)
}

/// `png` 的错误描述是英文的，套一层中文主干，保证用户看到的是可行动的一句话而不是 crate 术语。
fn decode_error(error: png::DecodingError) -> anyhow::Error {
    anyhow::anyhow!("APNG 位流解码失败：{error}")
}

pub(super) struct Decoder {
    /// 单向流：`png` 的 Reader 只能顺序前进，索引回退时重开流（见 `frame`）。
    reader: png::Reader<std::io::BufReader<File>>,
    checked: CheckedApng,
    /// 流当前指向的帧下标；也就是"下一帧要从这里开始交回"。
    position: u32,
    /// crate 展开后每个像素的字节数（2 = 灰度+alpha，4 = RGBA）。
    samples: usize,
    pub(super) metadata: Metadata,
    _thread: PhantomData<Rc<()>>,
}

/// 一帧**尚未合成**的子帧像素，已换成预乘 PBGRA。
pub(super) struct Layer {
    pub(super) rect: [u32; 4],
    pub(super) over: bool,
    pub(super) dispose: u8,
    /// 这一帧有没有 fcTL。false 只可能是 Table 4 的默认图，它既没有 op 也没有时长。
    pub(super) controlled: bool,
    pub(super) delay_cs: u16,
    pub(super) pixels: Pixels,
}

impl Decoder {
    pub(super) fn open(path: &Path, pool: &CpuMemory, current: &impl Fn() -> bool) -> Result<Self> {
        image::check_decode_current(current)?;
        let source = identity(path)?;
        let checked = check_animation_file(&source.path, current)?;
        let info = &checked.info;
        let [width, height] = info.size;
        let (_, _, canvas) = image::checked_layout(width, height, ImageBudget::default())?;
        // 额度模型：两份在途输出（2×canvas）+ 运行画布（1×canvas）+ 当前子帧（max_patch）
        // + DISPOSE_OP_PREVIOUS 的整幅恢复快照（max_restore）。
        let worst_pixels = canvas
            .checked_mul(3)
            .and_then(|n| n.checked_add(info.max_patch))
            .and_then(|n| n.checked_add(info.max_restore))
            .ok_or_else(|| anyhow::anyhow!("APNG 动画工作集溢出"))?;
        ensure!(
            worst_pixels <= pool.animation_limit(),
            "APNG 动画最坏像素工作集 {worst_pixels} 字节超过子额度；可继续使用静态 Poster"
        );
        let metadata = Metadata {
            source: source.clone(),
            width,
            height,
            frames: info.frames,
            raw_loop: info.loops,
            logical_background: info.background,
            worst_pixels,
        };
        image::check_decode_current(current)?;
        let reader = open_reader(checked.file.try_clone().context("无法复用 APNG 只读句柄")?)?;
        // 与 crate 的解析结果互相核对：任何一处不符都说明"预检过的字节"与"正在解的字节"不是一份，
        // 或者依赖的 APNG 行为变了——宁可报错也不按猜的帧数播。
        let parsed = reader.info();
        ensure!(
            parsed.width == width && parsed.height == height,
            "APNG 在预检与打开之间发生变化"
        );
        ensure!(
            parsed
                .animation_control
                .is_some_and(|control| control.num_frames == info.declared_frames),
            "APNG 的 acTL 帧数与预检不符（`png` 依赖可能因 num_frames 越界而忽略 acTL）"
        );
        // 两种 IDAT 排布的分歧点：`read_info` 读到的 `frame_control` 只有"IDAT 之前有 fcTL"
        // 才非空。两边不一致就是我们对块顺序的理解和依赖的不一样，不能按猜的帧数播。
        ensure!(
            parsed.frame_control.is_some() == info.idat_is_first_frame,
            "APNG 的 IDAT 排布（{}）与 `png` 依赖的理解不符",
            if info.idat_is_first_frame {
                "IDAT 即第 0 帧"
            } else {
                "IDAT 不入动画序列"
            },
        );
        let (color_type, bit_depth) = reader.output_color_type();
        ensure!(
            bit_depth == png::BitDepth::Eight,
            "APNG 输出位深不是 8-bit：{bit_depth:?}"
        );
        let samples = color_type.samples();
        ensure!(
            (1..=4).contains(&samples),
            "APNG 输出每像素 {samples} 字节，超出本模块的换算表"
        );
        ensure!(
            identity(&source.path)? == source,
            "APNG 在 Session 初始化期间发生修订"
        );
        image::check_decode_current(current)?;
        Ok(Self {
            reader,
            checked,
            position: 0,
            samples,
            metadata,
            _thread: PhantomData,
        })
    }

    /// 交回第 `index` 帧**未被合成**的子帧像素。
    ///
    /// `png` 的 Reader 是单向的，所以索引回退（新一轮扫描、或步进后退到更早的帧）时重开流；
    /// 重开只重新解析块头，成本与文件长度成正比、与已解码帧数无关。正常播放一律是升序访问，
    /// 走不到重开这条路。
    pub(super) fn frame(
        &mut self,
        index: u32,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<Layer> {
        image::check_decode_current(current)?;
        ensure!(index < self.metadata.frames, "APNG 帧索引越界");
        let descriptor = *self
            .checked
            .info
            .table
            .get(usize::try_from(index).unwrap_or(usize::MAX))
            .ok_or_else(|| anyhow::anyhow!("APNG 帧表缺少第 {index} 项"))?;
        // 发布帧号 → 依赖流的帧号：Table 4 时流的第 0 帧是那张**不发布**的默认图，
        // 所以整个流比发布表多走一格（Table 3 为 0，两者一一对应）。
        let offset = u32::from(!self.checked.info.idat_is_first_frame);
        let target = index.saturating_add(offset);
        if target < self.position {
            self.rewind()?;
        }
        // 归零之后必然 `target >= position`；重开流是这条不变量唯一的补救手段。
        debug_assert!(target >= self.position);
        while self.position < target {
            self.advance()?;
        }
        let [x, y, w, h] = descriptor.rect;
        let length = usize::try_from(u64::from(w) * u64::from(h) * 4)?;
        ensure!(
            u64::try_from(length)? <= MAX_FRAME_BYTES,
            "APNG 单帧解码后 {length} 字节，超过单帧上限 {MAX_FRAME_BYTES} 字节"
        );
        if descriptor.controlled {
            if let Some(control) = self.reader.info().frame_control {
                let declared = [
                    control.x_offset,
                    control.y_offset,
                    control.width,
                    control.height,
                ];
                let expected = [x, y, w, h];
                ensure!(
                    declared == expected,
                    "fcTL 声明的矩形 {declared:?} 与预检的帧表 {expected:?} 不符"
                );
            }
        }
        let mut pixels = Pixels::new(pool, length)?;
        let line = w as usize * self.samples;
        let mut rows = 0u32;
        loop {
            let row = match self.reader.next_row() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(error) => return Err(decode_error(error)),
            };
            let source = row.data();
            ensure!(
                source.len() == line,
                "APNG 子帧行宽 {} 字节与 fcTL 声明的 {w} 像素 × {} 通道不符",
                source.len(),
                self.samples,
            );
            ensure!(rows < h, "APNG 子帧行数多于 fcTL 声明的 {h}");
            let at = rows as usize * w as usize * 4;
            convert_into(
                source,
                &mut pixels.data[at..at + w as usize * 4],
                self.samples,
            );
            rows += 1;
            image::check_decode_current(current)?;
        }
        ensure!(
            rows == h,
            "APNG 子帧交回 {rows} 行，fcTL 声明 {h} 行（子帧 {w}×{h}）"
        );
        // 交回之后立刻把流推到下一帧：`next_row` 读到 None 只会收尾当前数据序列，
        // 不会自己跨过下一个 fcTL，所以这一步必须由本模块做。最后一帧之后没有可推的帧，
        // 再取帧必然先经过 rewind。
        if target + 1 < offset + self.metadata.frames {
            self.advance()?;
        } else {
            self.position = offset + self.metadata.frames;
        }
        Ok(Layer {
            rect: [x, y, w, h],
            over: descriptor.over,
            dispose: descriptor.dispose,
            controlled: descriptor.controlled,
            delay_cs: descriptor.delay_cs,
            pixels,
        })
    }

    /// 把流推到下一帧：只读块头直到下一段图像数据开始，不解像素。
    fn advance(&mut self) -> Result<()> {
        self.reader.next_frame_info().map_err(decode_error)?;
        self.position += 1;
        Ok(())
    }

    fn rewind(&mut self) -> Result<()> {
        let file = self
            .checked
            .file
            .try_clone()
            .context("无法复用 APNG 只读句柄")?;
        self.reader = open_reader(file)?;
        self.position = 0;
        Ok(())
    }
}

/// 直通样本 → 预乘 PBGRA（全站像素契约）。预乘公式与 `large::stream::premultiply_channel`
/// 逐位一致：`(c * a + 127) / 255`。灰度补三份相同通道，没有 alpha 的布局按不透明处理。
fn convert_into(source: &[u8], target: &mut [u8], samples: usize) {
    debug_assert_eq!(target.len() / 4 * 4, target.len());
    debug_assert_eq!(source.len() / samples * samples, source.len());
    for (from, to) in source.chunks_exact(samples).zip(target.chunks_exact_mut(4)) {
        let (red, green, blue, alpha) = match samples {
            4 => (from[0], from[1], from[2], from[3]),
            3 => (from[0], from[1], from[2], 255),
            2 => (from[0], from[0], from[0], from[1]),
            _ => (from[0], from[0], from[0], 255),
        };
        to[0] = premultiply_channel(blue, alpha);
        to[1] = premultiply_channel(green, alpha);
        to[2] = premultiply_channel(red, alpha);
        to[3] = alpha;
    }
}

#[inline(always)]
fn premultiply_channel(value: u8, alpha: u8) -> u8 {
    // 与 `(value * alpha + 127) / 255` 对所有 0..=255 组合逐位一致，避免每像素整数除法。
    let scaled = u32::from(value) * u32::from(alpha) + 127;
    ((scaled + 1 + (scaled >> 8)) >> 8) as u8
}

/// APNG 合成器：整幅画布 + blend_op/dispose_op。与 `compose.rs`（GIF）、`webp.rs`（WebP）
/// 并列的第三种参数化，三条语义互不借用分支。
pub(super) struct Composer {
    canvas: Pixels,
    width: u32,
    height: u32,
    /// 上一帧的矩形与它的 dispose_op，以及"该帧绘制之前"那块区域的快照。
    /// 快照独立于输出队列（模块头给了四条结构理由）。快照为 None 只有一种来源：那帧是本轮里
    /// 第一个受 fcTL 控制的帧，它没有"绘制之前"可回退。
    previous: Option<([u32; 4], u8, Option<Pixels>)>,
    /// 本轮已经画过至少一个受 fcTL 控制的帧。Table 4 的默认图不算，所以它单独一位。
    controlled_seen: bool,
}

impl Composer {
    pub(super) fn new(pool: &CpuMemory, width: u32, height: u32) -> Result<Self> {
        let (_, len, _) = image::checked_layout(width, height, ImageBudget::default())?;
        Ok(Self {
            canvas: Pixels::new(pool, len)?,
            width,
            height,
            previous: None,
            controlled_seen: false,
        })
    }

    pub(super) fn pixels(&self) -> &[u8] {
        &self.canvas.data
    }

    pub(super) fn reset(&mut self) {
        self.previous = None;
        self.controlled_seen = false;
        self.canvas.data.fill(0);
    }

    pub(super) fn apply(
        &mut self,
        layer: &Layer,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<()> {
        let [x, y, w, h] = layer.rect;
        ensure!(
            w > 0
                && h > 0
                && x.checked_add(w).is_some_and(|n| n <= self.width)
                && y.checked_add(h).is_some_and(|n| n <= self.height)
                && u64::from(w) * u64::from(h) * 4 == layer.pixels.data.len() as u64,
            "APNG 帧布局非法"
        );
        if let Some((rect, dispose, saved)) = self.previous.take() {
            // `take` 之后再申请当前快照：先释放上一份恢复区，避免两份恢复缓冲共存让口径翻倍。
            match dispose {
                DISPOSE_OP_NONE => {}
                // BACKGROUND = 全透明黑。刻意不取 `CanvasBackground::pixel()`：规范给的就是
                // fully transparent black，与文件自述的 bKGD 或观看器底色无关。
                DISPOSE_OP_BACKGROUND => self.fill(rect, [0, 0, 0, 0], current)?,
                DISPOSE_OP_PREVIOUS => match saved {
                    Some(saved) => self.restore(rect, &saved, current)?,
                    // 没有快照 = 那帧是本轮第一个受 fcTL 控制的帧，"绘制之前"不存在。
                    // 按决策当 BACKGROUND 处理：清成全透明黑，而不是回退到 Table 4 的默认图。
                    None => self.fill(rect, [0, 0, 0, 0], current)?,
                },
                other => bail!("APNG 的 dispose_op {other} 非法"),
            }
        }
        // 快照存的是"本帧绘制之前"的这块区域；第一个受控帧不拍快照，它的 PREVIOUS 因此
        // 退化成全透明黑（见上）。Table 4 的默认图不占这个名额，它没有 fcTL。
        let first_controlled = layer.controlled && !self.controlled_seen;
        self.controlled_seen |= layer.controlled;
        let mut saved = if layer.dispose == DISPOSE_OP_PREVIOUS && !first_controlled {
            Some(Pixels::new(pool, layer.pixels.data.len())?)
        } else {
            None
        };
        let row_bytes = (w * 4) as usize;
        for row in 0..h {
            check_decode_current(current)?;
            let src = (row * w * 4) as usize;
            let dst = (((y + row) * self.width + x) * 4) as usize;
            let target = &mut self.canvas.data[dst..dst + row_bytes];
            if let Some(saved) = &mut saved {
                saved.data[src..src + row_bytes].copy_from_slice(target);
            }
            let source = &layer.pixels.data[src..src + row_bytes];
            for (from, to) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
                if layer.over {
                    // blend_op=OVER：预乘 source-over，out = src + dst × (255 - src.a) / 255。
                    // 两端都是预乘值，不需要再除回 alpha；`premultiply_channel` 就是那一次乘法。
                    let keep = 255 - from[3];
                    for channel in 0..4 {
                        to[channel] =
                            from[channel].saturating_add(premultiply_channel(to[channel], keep));
                    }
                } else {
                    // blend_op=SOURCE（默认）：连 alpha 一起覆盖，透明像素把底下的内容擦掉。
                    to.copy_from_slice(from);
                }
            }
        }
        self.previous = Some((layer.rect, layer.dispose, saved));
        Ok(())
    }

    fn fill(&mut self, rect: [u32; 4], value: [u8; 4], current: &impl Fn() -> bool) -> Result<()> {
        for row in 0..rect[3] {
            check_decode_current(current)?;
            let at = (((rect[1] + row) * self.width + rect[0]) * 4) as usize;
            for pixel in self.canvas.data[at..at + (rect[2] * 4) as usize].chunks_exact_mut(4) {
                pixel.copy_from_slice(&value);
            }
        }
        Ok(())
    }

    fn restore(
        &mut self,
        rect: [u32; 4],
        saved: &Pixels,
        current: &impl Fn() -> bool,
    ) -> Result<()> {
        for row in 0..rect[3] {
            check_decode_current(current)?;
            let at = (((rect[1] + row) * self.width + rect[0]) * 4) as usize;
            let target = &mut self.canvas.data[at..at + (rect[2] * 4) as usize];
            let start = (row * rect[2] * 4) as usize;
            target.copy_from_slice(&saved.data[start..start + target.len()]);
        }
        Ok(())
    }
}
