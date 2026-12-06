//! 逐行读取非隔行静态 PNG，输出借用的 BGRA8 预乘像素；调用方不得将它当作完整图片缓冲区。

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

const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
const PNG_READ_BUFFER_BYTES: usize = 512 * 1024;

/// 解码前已经验证的 PNG 几何信息；不携带整个文件或 COM 接口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PngSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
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
#[derive(Debug)]
pub(crate) struct StreamReport {
    pub(crate) size: PngSize,
    pub(crate) rows: u32,
    pub(crate) owned_row_bytes: usize,
    pub(crate) elapsed: Duration,
    pub(crate) decode_rows: Duration,
    pub(crate) convert_rows: Duration,
    pub(crate) visitor: Duration,
}

/// 在分配前验证宽度和 64 位总像素计算；限制的是行，不拒绝超大总像素。
pub(crate) fn row_layout(size: PngSize, budget: StreamBudget) -> Result<usize> {
    ensure!(size.width > 0 && size.height > 0, "PNG 尺寸不能为零");
    let row = u64::from(size.width)
        .checked_mul(4)
        .context("PNG 行跨度溢出")?;
    let _total = row
        .checked_mul(u64::from(size.height))
        .context("PNG 总像素字节数溢出")?;
    ensure!(row <= budget.row_bytes as u64, "PNG 行缓冲超过预算");
    usize::try_from(row).context("PNG 行缓冲超过地址范围")
}

/// 只读固定 33 字节头信息，不解码 IDAT。调用前仍须检查云文件驻留属性。
pub(crate) fn inspect(path: &Path) -> Result<PngSize> {
    let mut file = File::open(path).context("打开 PNG 头失败")?;
    let mut h = [0u8; 33];
    file.read_exact(&mut h)?;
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
    ensure!(
        h[24] <= 8 && h[28] == 0,
        "超大 PNG 路径暂不支持 16-bit 或 Adam7 隔行"
    );
    let size = PngSize {
        width: u32::from_be_bytes(h[16..20].try_into()?),
        height: u32::from_be_bytes(h[20..24].try_into()?),
    };
    row_layout(size, StreamBudget::default())?;
    Ok(size)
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
    size: PngSize,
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

/// 依次借出一行 PBGRA8。行切片只在回调期间有效；取消在行和阶段之间检查，不能中断 OS 文件调用。
///
/// inflate + 反滤波在 `png` 的 `read_row` 里是同一段串行工作，预乘和写盘又必须留在持有
/// `RowWriter` 的调用线程上，所以这里把前者搬到工作线程、两边用有界行批队列对接。
///
/// E: NVMe 真实 48k 探针（同会话与 HEAD 交替，10 对）：解码 11.9s 与预乘+写盘 3.4s 重叠后只保留
/// 较长的一段，构建墙钟中位数 16.3s → 13.6s（-17%，9 胜 1 负）；像素输出与 HEAD 逐位一致
/// （8 224 561 220 字节缓存 `pixels.bin` SHA256 相同）。代价是两线程争抢内存带宽与写盘队列：
/// 调用线程的 visitor 3.12s → 3.40s、写盘 2.03s → 2.27s，首帧粗览 12.6ms → 18.4ms，峰值工作集
/// 66.7 MiB → 113.9 MiB。
pub(crate) fn scan(
    path: &Path,
    budget: StreamBudget,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(u32, &[u8], PngSize) -> Result<()>,
) -> Result<StreamReport> {
    let started = Instant::now();
    ensure!(valid(), "PNG 扫描已取消");
    let size = inspect(path)?;
    let rgba_len = row_layout(size, budget)?;
    let mut file = OpenOptions::new()
        .read(true)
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
    decoder.set_transformations(png::Transformations::EXPAND);
    let reader = decoder.read_info()?;
    ensure!(
        !reader.info().interlaced && reader.info().animation_control.is_none(),
        "不支持隔行/动画 PNG"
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
    let shape = RowShape {
        raw_len,
        color,
        size,
    };
    let (consumed, worker) = thread::scope(|scope| {
        let decoder_thread = scope
            .spawn(move || decode_rows_worker(reader, shape, batch_rows, free_rx, tx, worker_stop));
        // consume_rows 拿走两个通道端点，返回即丢弃；解码线程因此只可能被唤醒，不会被 join 卡住。
        let out = consume_rows(rx, free_tx, &mut bgra, shape, &valid, &mut visit);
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
    visit: &mut impl FnMut(u32, &[u8], PngSize) -> Result<()>,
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

/// 使用可返回错误的分配，调用方已验证相应资源预算。
pub(crate) fn allocated(len: usize) -> Result<Vec<u8>> {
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
    for (src, dst) in raw.chunks_exact(4).zip(output.chunks_exact_mut(4)) {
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
        raw.len() / channels == output.len() / 4 && raw.len() % channels == 0,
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
            for (src, dst) in raw.chunks_exact(3).zip(output.chunks_exact_mut(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
        }
        png::ColorType::Grayscale => {
            for (&g, dst) in raw.iter().zip(output.chunks_exact_mut(4)) {
                dst[0] = g;
                dst[1] = g;
                dst[2] = g;
                dst[3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (src, dst) in raw.chunks_exact(2).zip(output.chunks_exact_mut(4)) {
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

    pub(crate) fn root(name: &str) -> std::path::PathBuf {
        let base = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let p = base.join(format!(
            "stage-c-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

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
        assert!(
            row_layout(
                PngSize {
                    width: u32::MAX,
                    height: u32::MAX
                },
                StreamBudget::default()
            )
            .is_err()
        );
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
    fn expands_rgb_gray_palette_and_rejects_unsupported_headers() -> Result<()> {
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
        for (byte, value) in [(24, 16), (28, 1)] {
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

    /// 在独立进程中扫描，外部读取进程 PeakWorkingSet64；结果不含 OS 文件缓存。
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

    #[test]
    #[ignore = "Release C1 内存诊断，生成自己的小型压缩 PNG，不读取私人图片"]
    fn release_streaming_memory_probe() -> Result<()> {
        let root = root("memory");
        let mut peaks = Vec::new();
        for height in [256, 8192] {
            let path = root.join(format!("own-{height}.png"));
            generate(&path, 8192, height)?;
            let script = format!(
                "$p = Start-Process -FilePath '{}' -ArgumentList 'stream_memory_child --ignored --nocapture' -PassThru -WindowStyle Hidden -RedirectStandardOutput '{}' -RedirectStandardError '{}'; $peak=0L; while (!$p.HasExited) {{ $p.Refresh(); $peak=[Math]::Max($peak,$p.PeakWorkingSet64); Start-Sleep -Milliseconds 5 }}; Write-Output ('PEAK_WORKING_SET_BYTES='+$peak); exit $p.ExitCode",
                std::env::current_exe()?
                    .to_string_lossy()
                    .replace('\'', "''"),
                root.join("child.txt").to_string_lossy().replace('\'', "''"),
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
            let stdout = String::from_utf8_lossy(&output.stdout);
            let peak: u64 = stdout
                .lines()
                .find_map(|line| line.trim().strip_prefix("PEAK_WORKING_SET_BYTES="))
                .context("缺少进程内存数据")?
                .parse()?;
            ensure!(
                peak > 0 && peak < 64 * 1024 * 1024,
                "行解码进程工作集超过诊断上限"
            );
            peaks.push(peak);
            println!(
                "height={height} compressed_bytes={} {} {}",
                std::fs::metadata(path)?.len(),
                String::from_utf8_lossy(&output.stdout),
                std::fs::read_to_string(root.join("child.txt"))?
            );
        }
        ensure!(
            peaks[0].abs_diff(peaks[1]) < 8 * 1024 * 1024,
            "增加高度导致进程工作集过度增长"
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
