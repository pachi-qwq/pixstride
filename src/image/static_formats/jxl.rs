//! 增量读取 JPEG XL，在渲染完整静态帧前核对尺寸与内存预算。

use std::io::{BufRead, Read};

use anyhow::{Context, Result, anyhow, ensure};
use jxl_oxide::{AllocTracker, EnumColourEncoding, InitializeResult, JxlImage, RenderingIntent};

use super::{
    DecodedImage, ImageBudget, SourceIdentity, check_decode_current, decode_pixels, memory,
    premultiply_channel_pixels,
};

const INPUT_LIMIT: u64 = 64 * 1024 * 1024;
const HEADER_LIMIT: u64 = 2 * 1024 * 1024;
const DECODER_GRID_LIMIT: usize = 192 * 1024 * 1024;

pub(super) fn decode(
    mut reader: impl BufRead,
    identity: &SourceIdentity,
    budget: ImageBudget,
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    let prefix = reader.fill_buf()?;
    if !prefix.starts_with(b"\xff\x0a") && !prefix.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
        return Ok(None);
    }
    ensure!(identity.length <= INPUT_LIMIT, "JPEG XL 文件超过 64 MiB");
    let mut pending = [0; 8192];
    let mut valid = 0;
    let mut header_read = 0;
    let mut decoder = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(DECODER_GRID_LIMIT))
        .build_uninit();
    let mut image = loop {
        header_read += feed(&mut reader, &mut pending, &mut valid, |bytes| {
            decoder.feed_bytes(bytes)
        })? as u64;
        ensure!(header_read <= HEADER_LIMIT, "JPEG XL 文件头超过 2 MiB");
        check_decode_current(is_current)?;
        match decoder
            .try_init()
            .map_err(|error| anyhow!("无法读取 JPEG XL 文件头：{error}"))?
        {
            InitializeResult::NeedMoreData(next) => decoder = next,
            InitializeResult::Initialized(image) => break image,
        }
    };
    ensure!(
        image.image_header().metadata.animation.is_none(),
        "暂不支持播放动态 JPEG XL"
    );
    let associated = image
        .image_header()
        .metadata
        .ec_info
        .iter()
        .find_map(|channel| channel.alpha_associated())
        .unwrap_or(false);
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let (width, height) = (image.width(), image.height());

    decode_pixels(
        identity,
        (width, height),
        budget,
        is_current,
        allocate,
        |pixels| {
            while !image.is_loading_done() {
                feed(&mut reader, &mut pending, &mut valid, |bytes| {
                    image.feed_bytes(bytes)
                })?;
                check_decode_current(is_current)?;
            }
            image
                .finalize()
                .map_err(|error| anyhow!("JPEG XL 容器不完整：{error}"))?;
            let frame = image
                .render_frame(0)
                .map_err(|error| anyhow!("无法解码 JPEG XL：{error}"))?;
            let mut stream = frame.stream();
            let channels = stream.channels() as usize;
            ensure!(
                (1..=4).contains(&channels) && (stream.width(), stream.height()) == (width, height),
                "JPEG XL 解码后的尺寸或通道数无效"
            );

            let mut samples = [0u8; 4096];
            for block in pixels.chunks_mut(samples.len()) {
                check_decode_current(is_current)?;
                let samples = &mut samples[..block.len() / 4 * channels];
                ensure!(
                    stream.write_to_buffer(samples) == samples.len(),
                    "JPEG XL 像素数据不完整"
                );
                for (source, pixel) in samples
                    .chunks_exact(channels)
                    .zip(block.as_chunks_mut::<4>().0)
                {
                    let (r, g, b, a) = match *source {
                        [gray] => (gray, gray, gray, 255),
                        [gray, alpha] => (gray, gray, gray, alpha),
                        [r, g, b] => (r, g, b, 255),
                        [r, g, b, a] => (r, g, b, a),
                        _ => unreachable!("JPEG XL 通道数已检查"),
                    };
                    let premultiply = |value: u8| {
                        if associated {
                            value.min(a)
                        } else {
                            premultiply_channel_pixels(value, a)
                        }
                    };
                    pixel.copy_from_slice(&[premultiply(b), premultiply(g), premultiply(r), a]);
                }
            }
            Ok(())
        },
    )
    .map(Some)
}

/// 容器解析器可能将跨块盒头留给下一次调用，保留这部分字节。
fn feed(
    reader: &mut impl Read,
    pending: &mut [u8],
    valid: &mut usize,
    parse: impl FnOnce(&[u8]) -> jxl_oxide::Result<usize>,
) -> Result<usize> {
    let count = reader
        .read(&mut pending[*valid..])
        .context("无法读取 JPEG XL 数据")?;
    ensure!(count != 0, "JPEG XL 文件被截断");
    *valid += count;
    let consumed =
        parse(&pending[..*valid]).map_err(|error| anyhow!("JPEG XL 数据无效：{error}"))?;
    pending.copy_within(consumed..*valid, 0);
    *valid -= consumed;
    Ok(count)
}
