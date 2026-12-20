//! 通过内置解码器读取静态图片，发布与 WIC 路径相同的预乘 BGRA8 像素。

mod jxl;
mod svg;
mod tga;

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Seek};
use std::os::windows::fs::OpenOptionsExt;

use anyhow::{Context, Result, ensure};

use super::{
    DecodedImage, ImageBudget, PixelFormat, SOURCE_SHARE_MODE, SourceIdentity,
    check_decode_current, checked_layout, memory, premultiply_channel_pixels,
};

pub(super) fn decode(
    identity: &SourceIdentity,
    budget: ImageBudget,
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    let Some(extension) = identity.path.extension().and_then(|value| value.to_str()) else {
        return Ok(None);
    };
    let is_tga = extension.eq_ignore_ascii_case("tga");
    let is_svg = extension.eq_ignore_ascii_case("svg");
    let is_jxl = extension.eq_ignore_ascii_case("jxl");
    if !is_tga && !is_svg && !is_jxl && !extension.eq_ignore_ascii_case("qoi") {
        return Ok(None);
    }

    let file = OpenOptions::new()
        .read(true)
        .share_mode(SOURCE_SHARE_MODE)
        .open(&identity.path)?;
    let mut reader = BufReader::new(file);
    if is_tga {
        return tga::decode(reader, identity, budget, is_current, allocate);
    }
    if is_svg {
        // 改名为 .svg 的栅格图片仍交给 WIC 按内容识别。
        if !starts_like_markup(reader.fill_buf()?) {
            return Ok(None);
        }
        return svg::decode(reader, identity, budget, is_current, allocate).map(Some);
    }
    if is_jxl {
        return jxl::decode(reader, identity, budget, is_current, allocate);
    }
    if !reader.fill_buf()?.starts_with(b"qoif") {
        // 扩展名改过的 PNG、JPEG 等仍由 WIC 嗅探。
        return Ok(None);
    }
    let mut decoder = qoi::Decoder::from_stream(&mut reader)
        .context("无法读取 QOI 文件头")?
        .with_channels(qoi::Channels::Rgba);
    let header = decoder.header();
    let (width, height) = (header.width, header.height);
    decode_pixels(
        identity,
        (width, height),
        budget,
        is_current,
        allocate,
        |pixels| {
            decoder
                .decode_to_buf(&mut *pixels)
                .context("无法解码 QOI 像素")?;
            ensure!(
                decoder.into_reader().stream_position()? == identity.length,
                "QOI 结束标记后仍有数据"
            );
            premultiply_rgba(pixels);
            Ok(())
        },
    )
    .map(Some)
}

/// 预检窗口内是否出现首个标记。跳过 UTF-8 BOM 与空白后必须见到 `<`，
/// 否则判定为二进制或纯文本内容，不当作 SVG 文档处理。
fn starts_like_markup(prefix: &[u8]) -> bool {
    let mut rest = prefix
        .strip_prefix([0xEF, 0xBB, 0xBF].as_slice())
        .unwrap_or(prefix);
    loop {
        match rest.first() {
            Some(b'<') => return true,
            Some(byte) if byte.is_ascii_whitespace() => rest = &rest[1..],
            _ => return false,
        }
    }
}

fn decode_pixels(
    identity: &SourceIdentity,
    (width, height): (u32, u32),
    budget: ImageBudget,
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
    decode: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<DecodedImage> {
    let (stride, len, _) = checked_layout(width, height, budget)?;
    check_decode_current(is_current)?;
    let (mut pixels, charge) = allocate(len)?;
    check_decode_current(is_current)?;
    decode(&mut pixels)?;
    check_decode_current(is_current)?;
    ensure!(
        *identity == SourceIdentity::read(&identity.path)?,
        "图片在解码期间发生变化，已丢弃本次结果"
    );
    check_decode_current(is_current)?;

    Ok(DecodedImage {
        source: identity.clone(),
        width,
        height,
        format: PixelFormat::Bgra8Premultiplied,
        stride,
        pixels,
        animation_poster: None,
        _charge: Some(charge),
    })
}

fn premultiply_rgba(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        let alpha = pixel[3];
        for channel in &mut pixel[..3] {
            *channel = premultiply_channel_pixels(*channel, alpha);
        }
    }
}
