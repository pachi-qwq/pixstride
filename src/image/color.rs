//! 在解码线程内把 WIC 帧的嵌入式 ICC 转成 sRGB，随后才由格式转换器预乘 Alpha。

use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameDecode, IWICColorTransform, IWICImagingFactory,
    WICColorContextProfile,
};

/// 无配置、配置损坏或系统不支持该变换时沿用原像素。只取至多四个上下文，
/// 不从文件指定的计数分配数组。EXIF 色彩空间标记本身不是 ICC。
pub(super) fn to_srgb(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    high: bool,
) -> Option<IWICColorTransform> {
    let mut count = 0;
    // SAFETY: frame 和 factory 同属当前 MTA，首次调用只写 count。
    unsafe { frame.GetColorContexts(&mut [], &mut count) }.ok()?;
    if !(1..=4).contains(&count) {
        return None;
    }
    let mut contexts = [None, None, None, None];
    let slots = &mut contexts[..count as usize];
    for slot in slots.iter_mut() {
        // SAFETY: factory 仍在当前线程持有，空上下文由 slots 持有至变换初始化完成。
        *slot = Some(unsafe { factory.CreateColorContext() }.ok()?);
    }
    // SAFETY: 每个槽位都持有可初始化的上下文，切片长度限制了 WIC 可写的个数。
    unsafe { frame.GetColorContexts(slots, &mut count) }.ok()?;
    for profile in slots.iter().flatten() {
        // SAFETY: profile 来自上面的有效槽位。长度查询只写 bytes，不复制配置内容。
        unsafe {
            let mut bytes = 0;
            // 空切片的指针非空，WIC 可在写出所需长度后返回 WINCODEC_ERR_INSUFFICIENTBUFFER。
            // 调用失败且未写出长度时 bytes 仍为零，同样跳过。
            let _ = profile.GetProfileBytes(&mut [], &mut bytes);
            if profile.GetType().ok()? != WICColorContextProfile
                || !(128..=4 * 1024 * 1024).contains(&bytes)
            {
                continue;
            }
            let target = factory.CreateColorContext().ok()?;
            target.InitializeFromExifColorSpace(1).ok()?;
            let transform = factory.CreateColorTransformer().ok()?;
            let output = if high {
                windows::Win32::Graphics::Imaging::GUID_WICPixelFormat64bppRGBA
            } else {
                GUID_WICPixelFormat32bppBGRA
            };
            transform
                .Initialize(frame, profile, &target, &output)
                .ok()?;
            return Some(transform);
        }
    }
    None
}

impl super::DecodedImage {
    // 旧的 SDR 导出格式只接受预乘 BGRA8。普通图直接借用，高精度图只转换当前行。
    pub(super) fn sdr_row(&self, y: usize) -> std::borrow::Cow<'_, [u8]> {
        let stride = self.stride as usize;
        let start = y.saturating_mul(stride).min(self.pixels.len());
        let row = &self.pixels[start..start.saturating_add(stride).min(self.pixels.len())];
        if self.format == super::PixelFormat::Bgra8Premultiplied {
            return row.into();
        }
        let mut out = Vec::with_capacity(row.len() / 2);
        for p in row.chunks_exact(8) {
            if self.format == super::PixelFormat::Rgba16Pq2020 {
                out.extend_from_slice(&pq_to_bgra(p));
                continue;
            }
            let channel =
                |i: usize| ((u32::from(u16::from_le_bytes([p[i], p[i + 1]])) + 128) / 257) as u8;
            out.extend_from_slice(&[channel(4), channel(2), channel(0), channel(6)]);
        }
        out.into()
    }
}

/// WIC 不提供 cICP 的统一查询接口。只在 16 位 PNG 检查首个 IDAT 前的块头，
/// 依长度跳过负载，不按块长度分配。超过上限时拒绝猜测传递函数。
pub(super) fn png16_format(path: &std::path::Path) -> anyhow::Result<super::PixelFormat> {
    use super::PixelFormat;
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    file.seek(SeekFrom::Start(8))?;
    for _ in 0..256 {
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap());
        match &header[4..] {
            b"IDAT" | b"PLTE" => return Ok(PixelFormat::Rgba16Srgb),
            b"cICP" => {
                anyhow::ensure!(len == 4, "PNG cICP 长度错误");
                let mut codes = [0; 4];
                let mut crc = [0; 4];
                file.read_exact(&mut codes)?;
                file.read_exact(&mut crc)?;
                let mut hash = crc32fast::Hasher::new();
                hash.update(b"cICP");
                hash.update(&codes);
                anyhow::ensure!(
                    hash.finalize() == u32::from_be_bytes(crc),
                    "PNG cICP 校验失败"
                );
                return match codes {
                    [9, 16, 0, 1] => Ok(PixelFormat::Rgba16Pq2020),
                    [_, 16 | 18, _, _] => anyhow::bail!("不支持此 HDR PNG 的色域、传递函数或范围"),
                    _ => Ok(PixelFormat::Rgba16Srgb),
                };
            }
            _ => {
                file.seek_relative(i64::from(len) + 4)?;
            }
        }
    }
    anyhow::bail!("PNG 色彩信息前的块数超过上限")
}

// SDR 导出与 PSMain 采用相同的 ST 2084 反变换、BT.2020 到 BT.709 的
// 原色转换和亮度映射。按亮度统一缩放三个分量，避免分别压缩引起色偏。
fn pq_to_bgra(p: &[u8]) -> [u8; 4] {
    let sample = |i: usize| f32::from(u16::from_le_bytes([p[i], p[i + 1]]));
    let a = sample(6);
    if a == 0.0 {
        return [0; 4];
    }
    let nits = |i| {
        let v = (sample(i) / a).min(1.0).powf(32.0 / 2523.0);
        10000.0
            * ((v - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * v))
                .powf(16384.0 / 2610.0)
    };
    let [r, g, b] = [0, 2, 4].map(nits);
    let denom = 100.0 + 0.2627 * r + 0.678 * g + 0.0593 * b;
    let encode = |v: f32| {
        let x = (v / denom).clamp(0.0, 1.0);
        let s = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (s * a / 257.0).round() as u8
    };
    [
        encode(-0.018151 * r - 0.100579 * g + 1.11873 * b),
        encode(-0.12455 * r + 1.1329 * g - 0.008349 * b),
        encode(1.660491 * r - 0.587641 * g - 0.07285 * b),
        (a / 257.0).round() as u8,
    ]
}
