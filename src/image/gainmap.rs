//! 从 Ultra HDR JPEG 的 SDR 主图和嵌入式增益图重建 BT.2020 PQ 像素。
//! 仅在整个输出就绪后替换主图，文件损坏或内存不足时保留已校色、定向的 SDR 结果。
//!
//! This product includes Gain Map technology under license by Adobe.

#[cfg(test)]
mod tests;
mod xmp;

use super::{
    DecodedImage, ImageBudget, PixelFormat, apply_orientation_bgra, check_decode_current,
    checked_layout, checked_pixel_layout, memory::Charge, wic_factory, wide_nul,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::Imaging::{
            GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone,
            WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
        },
    },
    core::PCWSTR,
};
pub(super) use xmp::locate;

fn read_parameters(path: &Path, region: xmp::Region) -> Result<xmp::Parameters> {
    let mut file = File::open(path)?;
    let mut marker = [0; 2];
    for end in [region.primary_end, region.start + region.length] {
        file.seek(SeekFrom::Start(
            end.checked_sub(2).context("JPEG 边界无效")?,
        ))?;
        file.read_exact(&mut marker)?;
        ensure!(marker == [0xff, 0xd9], "JPEG 缺少结束标记");
    }
    file.seek(SeekFrom::Start(region.start))?;
    let mut header = [0; 64 * 1024];
    let len = header.len().min(region.length as usize);
    file.read_exact(&mut header[..len])?;
    xmp::parameters(&header[..len]).context("增益图元数据无效")
}

struct Map {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    _charge: Charge,
}

fn decode_map(
    image: &DecodedImage,
    region: xmp::Region,
    orientation: u16,
    mut budget: ImageBudget,
    current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, Charge)>,
) -> Result<Map> {
    let factory = wic_factory()?;
    let path = wide_nul(&image.source.path);
    // SAFETY: UTF-16 路径以 NUL 结尾。子流只能读目录中已检查的区间，
    // WIC 对象在当前 MTA 内持有上游 COM 引用，直到像素复制结束。
    let (frame, converter) = unsafe {
        let source = factory.CreateStream()?;
        source.InitializeFromFilename(PCWSTR(path.as_ptr()), GENERIC_READ.0)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromIStreamRegion(&source, region.start, region.length)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        ensure!(
            decoder.GetContainerFormat()? == GUID_ContainerFormatJpeg,
            "增益图格式无效"
        );
        (decoder.GetFrame(0)?, factory.CreateFormatConverter()?)
    };
    let (mut w, mut h) = (0, 0);
    // SAFETY: frame 属于当前线程，两个输出指针指向不同的局部变量。
    unsafe { frame.GetSize(&mut w, &mut h) }?;
    // SAFETY: 帧在本线程持有，GetPixelFormat 只返回像素格式 GUID。
    let format = unsafe { frame.GetPixelFormat() }?;
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat8bppGray, GUID_WICPixelFormat24bppBGR,
    };
    ensure!(
        format == GUID_WICPixelFormat8bppGray || format == GUID_WICPixelFormat24bppBGR,
        "不支持的增益图像素格式"
    );
    budget.max_decoded_bytes = budget.max_decoded_bytes.min(32 * 1024 * 1024);
    let (stride, len, _) = checked_layout(w, h, budget)?;
    let (width, height) = if (5..=8).contains(&orientation) {
        (h, w)
    } else {
        (w, h)
    };
    // 缩小后的尺寸允许一像素取整误差，拒绝将无关的附图拉伸到主图。
    ensure!(
        width <= image.width
            && height <= image.height
            && (u64::from(width) * u64::from(image.height))
                .abs_diff(u64::from(height) * u64::from(image.width))
                <= u64::from(image.width.max(image.height)),
        "增益图尺寸与主图不符"
    );
    check_decode_current(current)?;
    let (mut pixels, charge) = allocate(len)?;
    // SAFETY: frame 与 converter 同属当前 MTA，目标切片长 stride × h。
    // 增益是编码后的数值，不能套用附图的 ICC 或独立方向。
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
    }
    let (pixels, charge) = apply_orientation_bgra(
        pixels,
        charge,
        w as usize,
        h as usize,
        orientation,
        allocate,
    )?;
    Ok(Map {
        width: width as usize,
        height: height as usize,
        pixels,
        _charge: charge,
    })
}

/// 以像素中心为采样点，图像边缘使用最近的增益值。
fn axis(i: usize, source: usize, target: usize) -> (usize, usize, f32) {
    let p = ((i as f32 + 0.5) * source as f32 / target as f32 - 0.5).clamp(0., (source - 1) as f32);
    let lo = p as usize;
    (lo, (lo + 1).min(source - 1), p - lo as f32)
}

fn linear_srgb(i: usize) -> f32 {
    let v = i as f32 / 255.;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// ST 2084 的绝对峰值为 10000 nit，SDR 参考白采用 203 nit。
fn pq(linear: f32) -> [u8; 2] {
    let x = (linear * (203. / 10000.))
        .clamp(0., 1.)
        .powf(2610. / 16384.);
    let encoded = ((3424. / 4096. + 2413. / 128. * x) / (1. + 2392. / 128. * x)).powf(2523. / 32.);
    ((encoded * 65535.).round() as u16).to_le_bytes()
}

/// 缓存完整 HDR 结果，不按当前显示器的亮度上限裁剪。SDR 由现有显示与导出路径转换。
pub(super) fn reconstruct(
    image: &mut DecodedImage,
    region: xmp::Region,
    orientation: u16,
    budget: ImageBudget,
    current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, Charge)>,
) -> Result<()> {
    let (stride, len, _) = checked_pixel_layout(image.width, image.height, budget, 8)?;
    let params = read_parameters(&image.source.path, region)?;
    let map = decode_map(image, region, orientation, budget, current, allocate)?;
    check_decode_current(current)?;
    let (mut pixels, charge) = allocate(len)?;
    let linear: [f32; 256] = std::array::from_fn(linear_srgb);
    let rows = image.pixels.chunks_exact(image.stride as usize);
    for (y, (row, output)) in rows
        .zip(pixels.chunks_exact_mut(stride as usize))
        .enumerate()
    {
        check_decode_current(current)?;
        let (top, bottom, fy) = axis(y, map.height, image.height as usize);
        for (x, (base, out)) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(output.as_chunks_mut::<8>().0.iter_mut())
            .enumerate()
        {
            let (left, right, fx) = axis(x, map.width, image.width as usize);
            let [r, g, b] = std::array::from_fn(|c| {
                let sample = |u, v| f32::from(map.pixels[(v * map.width + u) * 4 + 2 - c]);
                let line = |v| sample(left, v) * (1. - fx) + sample(right, v) * fx;
                let encoded = (line(top) * (1. - fy) + line(bottom) * fy) / 255.;
                let t = if params.gamma[c] == 1. {
                    encoded
                } else {
                    encoded.clamp(0., 1.).powf(1. / params.gamma[c])
                };
                let gain = (params.min[c] + t * (params.max[c] - params.min[c])).exp2();
                ((linear[base[2 - c] as usize] + params.offset_sdr[c]) * gain
                    - params.offset_hdr[c])
                    .max(0.)
            });
            // WIC 已把主图 ICC 转为 sRGB。应用增益后再将线性 RGB 转为 BT.2020。
            out[0..2].copy_from_slice(&pq(0.627404 * r + 0.329283 * g + 0.043313 * b));
            out[2..4].copy_from_slice(&pq(0.069097 * r + 0.919540 * g + 0.011363 * b));
            out[4..6].copy_from_slice(&pq(0.016391 * r + 0.088013 * g + 0.895596 * b));
            out[6..8].fill(255);
        }
    }
    image.pixels = pixels;
    image._charge = Some(charge);
    image.stride = stride;
    image.format = PixelFormat::Rgba16Pq2020;
    Ok(())
}
