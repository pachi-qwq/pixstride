//! 从 WIC 的 HEIF 解码帧读取 PQ 高精度像素。

pub(super) mod software;

use anyhow::{Context, Result, bail, ensure};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppR10G10B10A2HDR10 as HDR10, GUID_WICPixelFormat64bppRGBAHalf,
    IWICBitmapFrameDecode, IWICBitmapSourceTransform, WICBitmapTransformRotate0,
};
use windows::core::Interface;

pub(super) const MF_E_INVALID_FORMAT: u32 = 0xC00D_3E8C;

pub(super) enum HdrSource {
    Hdr10 {
        transform: IWICBitmapSourceTransform,
        hevc12: bool,
    },
    P3PqScRgb,
}

/// 普通 HEIF 帧沿用原转换器。WIC 也能为 8 位 PQ 协商出 HDR10，
/// 因此还要核实主图的编码配置，不能仅根据目标 GUID 推断源位深。
pub(super) fn hdr_transform(
    frame: &IWICBitmapFrameDecode,
    path: &Path,
) -> Result<Option<HdrSource>> {
    // SAFETY: 解码线程持有 frame，返回的 GUID 按值复制。
    let native = unsafe { frame.GetPixelFormat() }?;
    if native != GUID_WICPixelFormat64bppRGBAHalf && native != HDR10 {
        return Ok(None);
    }
    let transform = frame
        .cast::<IWICBitmapSourceTransform>()
        .context("系统 HEIF 解码组件不提供 HDR 像素转换接口")?;
    let mut format = HDR10;
    // SAFETY: transform 与源帧同属当前 MTA，format 是可写的本地 GUID。
    unsafe { transform.GetClosestPixelFormat(&mut format) }
        .context("系统 HEIF 解码组件无法查询 HDR10 格式")?;
    if format != HDR10 {
        if native == GUID_WICPixelFormat64bppRGBAHalf
            && let Ok(meta) = read_meta(path)
            && let Ok(encoding) = primary_encoding(&meta)
            && matches!(encoding.depth, 10 | 12)
            && encoding.nclx == Some([0, 12, 0, 16, 0, 9, 128])
        {
            return Ok(Some(HdrSource::P3PqScRgb));
        }
        return Ok(None);
    }
    let meta = read_meta(path).context("读取 HDR HEIF 主图属性失败")?;
    let encoding = primary_encoding(&meta)?;
    ensure!(
        matches!(encoding.depth, 10 | 12),
        "HDR HEIF 需要 10 或 12 位编码，实际为 {} 位",
        encoding.depth
    );
    ensure!(
        encoding.nclx.is_none_or(|nclx| nclx[..4] == [0, 9, 0, 16]),
        "HDR HEIF 主图未标记为 BT.2020 PQ"
    );
    Ok(Some(HdrSource::Hdr10 {
        transform,
        hevc12: encoding.hevc && encoding.depth == 12,
    }))
}

/// 先将每像素 4 字节的 HDR10 写入已计费缓冲的前半段，再从尾部展开。
/// 展开时写入位置始终在尚未读取的像素之后，不需要第二份整图。
pub(super) fn copy_hdr10(
    transform: &IWICBitmapSourceTransform,
    width: u32,
    height: u32,
    pixels: &mut [u8],
    hevc12: bool,
) -> Result<()> {
    let packed_len = pixels.len() / 2;
    // SAFETY: 调用方按原始宽高检查并分配了每像素 8 字节。前半段恰好容纳
    // width * height 个 HDR10 像素，空矩形指针要求复制整帧，不缩放或旋转。
    unsafe {
        transform.CopyPixels(
            std::ptr::null(),
            width,
            height,
            &HDR10,
            WICBitmapTransformRotate0,
            width * 4,
            &mut pixels[..packed_len],
        )
    }
    .map_err(|error| pixel_error(error, hevc12))?;
    for i in (0..packed_len / 4).rev() {
        let word = u32::from_le_bytes(pixels[i * 4..i * 4 + 4].try_into().unwrap());
        let alpha = (word >> 30) * 21845;
        let dst = &mut pixels[i * 8..i * 8 + 8];
        for (channel, shift) in dst.as_chunks_mut::<2>().0.iter_mut().zip([0, 10, 20]) {
            let code = (word >> shift) & 1023;
            let premultiplied = ((code * alpha + 511) / 1023) as u16;
            channel.copy_from_slice(&premultiplied.to_le_bytes());
        }
        dst[6..].copy_from_slice(&(alpha as u16).to_le_bytes());
    }
    Ok(())
}

fn pixel_error(error: windows::core::Error, hevc12: bool) -> anyhow::Error {
    let code = error.code().0 as u32;
    let hint = match (code, hevc12) {
        (MF_E_INVALID_FORMAT, true) => "Windows 解码器拒绝了 12 位 HEIC 图像数据",
        (0xC00D_36BE | 0x8898_2F60 | 0x8898_2F61, _) => "HDR HEIF 文件头或图像数据损坏",
        _ => "WIC 无法解码 HDR HEIF 像素",
    };
    anyhow::Error::new(error).context(format!("{hint}（HRESULT 0x{code:08X}）"))
}

// WIC 为实测的 P3 PQ 配置交付线性 scRGB。使用 80 nit 白点将其转成
// 绝对亮度，再转入 BT.2020 和 PQ，供现有 HDR 输出使用。
pub(super) fn copy_p3_pq(
    frame: &IWICBitmapFrameDecode,
    stride: u32,
    pixels: &mut [u8],
) -> Result<()> {
    // SAFETY: frame 由当前 MTA 持有。调用方按 RGBAHalf 的 8 字节像素检查
    // 行跨度和缓冲长度。空矩形指针要求复制整帧。
    unsafe { frame.CopyPixels(std::ptr::null(), stride, pixels) }
        .map_err(|error| pixel_error(error, false))?;
    for pixel in pixels.as_chunks_mut::<8>().0 {
        let [r, g, b, alpha] =
            [0, 2, 4, 6].map(|i| half_to_float(u16::from_le_bytes([pixel[i], pixel[i + 1]])));
        ensure!(
            [r, g, b, alpha].into_iter().all(f32::is_finite) && (0. ..=1.).contains(&alpha),
            "WIC 返回无效的 HEIF 半浮点像素"
        );
        let bt2020 = [
            0.627404 * r + 0.329283 * g + 0.043313 * b,
            0.069097 * r + 0.91954 * g + 0.011362 * b,
            0.016391 * r + 0.088013 * g + 0.895595 * b,
        ];
        let pq = bt2020.map(|x| {
            let y = (x * (80. / 10000.)).clamp(0., 1.).powf(2610. / 16384.);
            ((3424. / 4096. + 2413. / 128. * y) / (1. + 2392. / 128. * y)).powf(2523. / 32.)
        });
        for (channel, value) in pixel.as_chunks_mut::<2>().0.iter_mut().zip([
            pq[0] * alpha,
            pq[1] * alpha,
            pq[2] * alpha,
            alpha,
        ]) {
            *channel = ((value * 65535.).round() as u16).to_le_bytes();
        }
    }
    Ok(())
}

fn half_to_float(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let fraction = u32::from(bits & 0x03ff);
    match (bits >> 10) & 31 {
        0 => {
            f32::from(bits & 0x03ff)
                * if sign == 0 {
                    1. / 16777216.
                } else {
                    -1. / 16777216.
                }
        }
        31 => f32::from_bits(sign | 0x7f80_0000 | fraction << 13),
        exponent => f32::from_bits(sign | ((u32::from(exponent) + 112) << 23) | fraction << 13),
    }
}

// 只读取 meta。mdat 可能很大且排在 meta 前面，按盒长跳过它。
fn read_meta(path: &Path) -> Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut offset = 0;
    for _ in 0..128 {
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into()?));
        let mut header_len = 8;
        if size == 1 {
            let mut extended = [0; 8];
            file.read_exact(&mut extended)?;
            size = u64::from_be_bytes(extended);
            header_len = 16;
        } else if size == 0 {
            size = len - offset;
        }
        ensure!(
            size >= header_len && size <= len - offset,
            "HEIF 盒长度越界"
        );
        if &header[4..] == b"meta" {
            ensure!(size <= 4 * 1024 * 1024, "HEIF meta 超过 4 MiB");
            let mut data = vec![0; (size - header_len) as usize];
            file.read_exact(&mut data)?;
            return Ok(data);
        }
        offset += size;
        file.seek(SeekFrom::Start(offset))?;
    }
    bail!("HEIF 头部找不到 meta")
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, tail) = bytes.split_at_checked(n).context("HEIF 属性被截断")?;
    *bytes = tail;
    Ok(head)
}

fn number(bytes: &mut &[u8], len: usize) -> Result<u32> {
    Ok(take(bytes, len)?
        .iter()
        .fold(0, |n, &b| (n << 8) | u32::from(b)))
}

fn next_box<'a>(bytes: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let size = number(bytes, 4)? as usize;
    let kind = take(bytes, 4)?;
    ensure!(size >= 8, "HEIF 属性盒长度非法");
    Ok((kind, take(bytes, size - 8)?))
}

fn child<'a>(mut bytes: &'a [u8], name: &[u8]) -> Result<&'a [u8]> {
    while !bytes.is_empty() {
        let (kind, body) = next_box(&mut bytes)?;
        if kind == name {
            return Ok(body);
        }
    }
    bail!("HEIF 缺少 {} 属性", String::from_utf8_lossy(name))
}

// pitm 指定主图，ipma 将图像 ID 关联到 ipco 的属性序号。缩略图的位深不能替代主图。
struct PrimaryEncoding {
    depth: u8,
    hevc: bool,
    nclx: Option<[u8; 7]>,
}

fn primary_encoding(mut meta: &[u8]) -> Result<PrimaryEncoding> {
    take(&mut meta, 4)?;
    let mut pitm = child(meta, b"pitm")?;
    let version = number(&mut pitm, 4)? >> 24;
    ensure!(version <= 1, "未知的 HEIF pitm 版本");
    let primary = number(&mut pitm, if version == 0 { 2 } else { 4 })?;
    let iprp = child(meta, b"iprp")?;
    let mut props = child(iprp, b"ipco")?;
    let mut associations = child(iprp, b"ipma")?;
    let flags = number(&mut associations, 4)?;
    ensure!(flags & !0x0100_0001 == 0, "未知的 HEIF ipma 版本或标志");
    let id_len = if flags >> 24 == 0 { 2 } else { 4 };
    let index_len = if flags & 1 == 0 { 1 } else { 2 };
    let mut indices = Vec::new();
    for _ in 0..number(&mut associations, 4)? {
        let id = number(&mut associations, id_len)?;
        let count = number(&mut associations, 1)?;
        for _ in 0..count {
            let index = number(&mut associations, index_len)?;
            if id == primary {
                indices.push(index & if index_len == 1 { 0x7f } else { 0x7fff });
            }
        }
        if id == primary {
            break;
        }
    }
    let mut coded = None;
    let mut pixi = None;
    let mut nclx = None;
    // 属性序号从 1 开始，最高位为 essential 标志。序号 0 表示没有关联属性。
    indices.retain(|&id| id != 0);
    indices.sort_unstable();
    let mut selected = indices.into_iter().peekable();
    let mut index = 0;
    while !props.is_empty() {
        let (kind, data) = next_box(&mut props)?;
        index += 1;
        if selected.peek() != Some(&index) {
            continue;
        }
        selected.next();
        match kind {
            b"colr" if data.starts_with(b"nclx") => {
                ensure!(nclx.is_none() && data.len() == 11, "HEIF nclx 属性非法");
                nclx = Some(data[4..].try_into()?);
            }
            b"pixi" => {
                ensure!(
                    pixi.is_none() && data.len() == 8 && data[4] == 3 && data[5..] == [data[5]; 3],
                    "HEIF pixi 分量不一致"
                );
                pixi = Some(data[5]);
            }
            b"av1C" => {
                ensure!(
                    coded.is_none() && data.len() >= 4 && data[0] == 0x81,
                    "AV1 配置非法"
                );
                coded = Some((
                    match data[2] & 0x60 {
                        0x40 => 10,
                        0x60 => 12,
                        _ => 8,
                    },
                    false,
                ));
            }
            b"hvcC" => {
                ensure!(
                    coded.is_none() && data.len() >= 23 && data[0] == 1,
                    "HEVC 配置非法"
                );
                ensure!(data[17] & 7 == data[18] & 7, "HEVC 亮度与色度位深不一致");
                coded = Some((8 + (data[17] & 7), true));
            }
            _ => {}
        }
    }
    ensure!(selected.next().is_none(), "HEIF 主图的属性序号越界或重复");
    let (depth, hevc) = coded.context("无法确定 HEIF 主图的 AV1 或 HEVC 位深")?;
    ensure!(
        pixi.is_none_or(|bits| bits == depth),
        "HEIF pixi 与编码位深不一致"
    );
    Ok(PrimaryEncoding { depth, hevc, nclx })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_heif_only_trusts_the_primary_images_own_depth() -> Result<()> {
        for name in ["pq10.avif", "pq10.heic"] {
            let meta = read_meta(&Path::new("tests/fixtures").join(name))?;
            assert_eq!(primary_encoding(&meta)?.depth, 10);
            let mut wrong_depth = meta.clone();
            let pixi = meta.windows(4).position(|bytes| bytes == b"pixi").unwrap();
            wrong_depth[pixi + 9..pixi + 12].fill(8);
            assert!(primary_encoding(&wrong_depth).is_err());

            let mut wrong_id = meta.clone();
            let ipma = meta.windows(4).position(|bytes| bytes == b"ipma").unwrap();
            wrong_id[ipma + 13] = 2;
            assert!(primary_encoding(&wrong_id).is_err());
            for end in 0..meta.len() {
                assert!(primary_encoding(&meta[..end]).is_err());
            }
        }
        let low = read_meta(Path::new("tests/fixtures/pq8.heic"))?;
        assert_eq!(primary_encoding(&low)?.depth, 8);
        Ok(())
    }
}
