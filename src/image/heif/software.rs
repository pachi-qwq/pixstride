//! 单幅 12 位全范围 BT.2020 PQ HEIC 到 RGBA16 的软件路径，不依赖系统编解码器。
#![forbid(unsafe_code)]
mod container;
mod sps;
use rust_h265::{DecodeLimits, Decoder, parse_nal};

/// 在读文件前检查长度。不支持多图、网格或外部数据。
const MAX_INPUT: usize = 8 * 1024 * 1024;
const MAX_PIXELS: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Error {
    Container,
    Unsupported,
    Limit,
    Decode,
}

type Result<T> = std::result::Result<T, Error>;

/// 借用输入数据，调用者可根据尺寸先从自己的预算中申请输出缓冲。
struct Plan<'a>(container::Picture<'a>);

impl<'a> Plan<'a> {
    /// 先核对容器和输出上限。HEVC 编码尺寸另由解码器读取 SPS 后再次检查。
    fn inspect(data: &'a [u8], max_output_bytes: usize) -> Result<Self> {
        if data.len() > MAX_INPUT {
            return Err(Error::Limit);
        }
        let picture = container::parse(data)?;
        let (w, h) = (picture.width, picture.height);
        if !(2..=8192).contains(&w)
            || !(2..=8192).contains(&h)
            || !w.is_multiple_of(2)
            || !h.is_multiple_of(2)
            || w * h > MAX_PIXELS.min(max_output_bytes / 8)
            // 最大 CTB 为 64×64，细长图的补齐面积可能远大于输出面积。
            || w.next_multiple_of(64) * h.next_multiple_of(64) > 2 * w * h
        {
            return Err(Error::Limit);
        }
        Ok(Self(picture))
    }

    /// 返回按像素计的宽高，每个像素占八字节。
    fn dimensions(&self) -> (usize, usize) {
        (self.0.width, self.0.height)
    }

    /// 写入小端 RGBA16。传递函数仍为 PQ，不经过 sRGB 或 8 位中间结果。
    fn decode_limited(&self, dst: &mut [u8], memory: u64) -> Result<()> {
        let (w, h) = self.dimensions();
        if dst.len() != w * h * 8 {
            return Err(Error::Limit);
        }
        let limits = DecodeLimits {
            max_picture_pixels: (w * h) as u64,
            max_picture_memory_bytes: memory,
        };
        let mut decoder = Decoder::with_limits(limits).with_threads(1);
        let mut wavefront = false;
        for (index, bytes) in self.0.sets.into_iter().chain([self.0.slice]).enumerate() {
            let nal = parse_nal(bytes).ok_or(Error::Decode)?;
            if index == 1 && !sps::matches(&nal.rbsp, w, h) {
                return Err(Error::Unsupported);
            }
            if index == 2 {
                wavefront = sps::wavefront(&nal.rbsp).ok_or(Error::Unsupported)?;
            }
            if index == 3 {
                // 单线程逐行解码 WPP，每换一行会扫描整张去转义位置表。
                // CTB 最小为 16，按最多行数限制总读取量为 64 MiB 的 u32 表项。
                if wavefront && ((h - 1) / 16) * nal.epb_positions.len() > 4 * MAX_PIXELS {
                    return Err(Error::Limit);
                }
                // SliceJob 会复制 RBSP 和去转义位置表。计入原表容量，
                // 位置表密集的纯色图允许另占每像素 1 字节，其余至少 31 字节留给图像状态。
                let positions = nal.epb_positions.capacity() + nal.epb_positions.len();
                if bytes.len() + nal.rbsp.len() + positions * 4 > 4 * bytes.len() + w * h {
                    return Err(Error::Limit);
                }
            }
            match decoder.decode_nal(&nal) {
                Ok(None) => {}
                Err(rust_h265::DecodeError::ResourceLimit(_)) => return Err(Error::Limit),
                _ => return Err(Error::Decode),
            }
        }
        // flush 会把缺失的 CTB 填成中灰，之后无法和合法灰图区分。
        // 只交付每个 CTB 都已成功解码的图片，无法取得覆盖状态时也拒绝。
        if decoder.current_picture_complete() != Some(true) {
            return Err(Error::Decode);
        }
        let frame = decoder.flush().ok_or(Error::Decode)?;
        if decoder.next_error().is_some() || decoder.flush().is_some() {
            return Err(Error::Decode);
        }
        drop(decoder);
        if (frame.width as usize, frame.height as usize) != (w, h)
            || frame.bit_depth != 12
            || frame.chroma_format_idc != 1
        {
            return Err(Error::Unsupported);
        }
        let plane = |p: &rust_h265::PixelData, n| {
            p.len() == n && p.as_u16().is_some_and(|v| v.iter().all(|&x| x <= 4095))
        };
        if !plane(&frame.y, w * h) || !plane(&frame.u, w * h / 4) || !plane(&frame.v, w * h / 4) {
            return Err(Error::Decode);
        }
        let y = frame.y.as_u16().ok_or(Error::Decode)?;
        let cb = frame.u.as_u16().ok_or(Error::Decode)?;
        let cr = frame.v.as_u16().ok_or(Error::Decode)?;
        // 全范围 BT.2020 非恒定亮度。每组 2×2 像素共享同一对色差样本。
        for (i, pixel) in dst.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let j = i / w / 2 * (w / 2) + (i % w) / 2;
            let l = f64::from(y[i]);
            let u = f64::from(cb[j]) - 2048.;
            let v = f64::from(cr[j]) - 2048.;
            let r = l + 2. * (1. - 0.2627) * v;
            let b = l + 2. * (1. - 0.0593) * u;
            let g = (l - 0.2627 * r - 0.0593 * b) / 0.678;
            for (sample, code) in pixel
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip([r, g, b, 4095.])
            {
                let value = (code.clamp(0., 4095.) * 65535. / 4095.).round() as u16;
                sample.copy_from_slice(&value.to_le_bytes());
            }
        }
        Ok(())
    }
}

/// WIC 复制 HDR10 失败后尝试 12 位 HEIC。返回 false 时调用者继续报告原 WIC 错误。
/// 输入与临时额度只存活到本次调用结束，输出由调用者事先计费。
pub(in crate::image) fn copy_pq12(
    path: &std::path::Path,
    width: u32,
    height: u32,
    pixels: &mut [u8],
    allocate: &mut impl FnMut(usize) -> anyhow::Result<(Vec<u8>, crate::image::memory::Charge)>,
    is_current: &impl Fn() -> bool,
) -> anyhow::Result<bool> {
    use crate::image::check_decode_current;
    use std::io::Read;

    check_decode_current(is_current)?;
    let area = u64::from(width) * u64::from(height);
    if area == 0 || area > MAX_PIXELS as u64 || area * 8 != pixels.len() as u64 {
        return Ok(false);
    }
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if !(1..=MAX_INPUT as u64).contains(&len) {
        return Ok(false);
    }
    let (data, _input_charge) = allocate(len as usize)?;
    let mut data = data;
    file.read_exact(&mut data)?;
    let Ok(plan) = Plan::inspect(&data, pixels.len()) else {
        return Ok(false);
    };
    if plan.dimensions() != (width as usize, height as usize) {
        return Ok(false);
    }
    check_decode_current(is_current)?;
    // 现有接口同时交付 Vec 和额度票据。解码器自管工作区，先释放占位 Vec，
    // 票据保留到帧与中间表销毁。按单帧估算上限的两倍再加 NAL 解析空间预留。
    let picture_bytes = area * 16 + 512 * 1024;
    let (placeholder, _scratch_charge) = allocate((picture_bytes * 2 + len * 4) as usize)?;
    drop(placeholder);
    let decoded = plan.decode_limited(pixels, picture_bytes).is_ok();
    check_decode_current(is_current)?;
    Ok(decoded)
}

#[cfg(test)]
mod tests;
