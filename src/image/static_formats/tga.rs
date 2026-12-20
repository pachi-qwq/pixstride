//! 读取 TGA 的原始或 RLE 像素，将四种原点统一为左上角。

use std::io::{BufRead, Read, Seek, SeekFrom};

use anyhow::{Context, Result, bail, ensure};

use super::{
    DecodedImage, ImageBudget, SourceIdentity, check_decode_current, decode_pixels, memory,
    premultiply_channel_pixels,
};

#[derive(Clone, Copy)]
enum Alpha {
    Ignore,
    Straight,
    Premultiplied,
}

pub(super) fn decode(
    mut reader: impl BufRead + Seek,
    identity: &SourceIdentity,
    budget: ImageBudget,
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    let mut header = [0; 18];
    if reader.read_exact(&mut header).is_err()
        || header[1] > 1
        || !matches!(header[2], 1 | 2 | 3 | 9 | 10 | 11)
    {
        return Ok(None);
    }
    let map = header[1] == 1;
    let palette_at = u16::from_le_bytes([header[3], header[4]]);
    let palette_len = u16::from_le_bytes([header[5], header[6]]);
    let palette_depth = header[7];
    let width = u32::from(u16::from_le_bytes([header[12], header[13]]));
    let height = u32::from(u16::from_le_bytes([header[14], header[15]]));
    let depth = header[16];
    let descriptor = header[17];
    let kind = header[2] & 7;
    let rle = header[2] & 8 != 0;
    ensure!(descriptor & 0xc0 == 0, "不支持交错存储的 TGA");
    ensure!(
        match kind {
            1 => map && palette_len != 0 && matches!(depth, 8 | 16),
            2 => matches!(depth, 15 | 16 | 24 | 32),
            3 => matches!(depth, 8 | 16),
            _ => false,
        } && (!map || matches!(palette_depth, 15 | 16 | 24 | 32)),
        "TGA 像素类型或调色板无效"
    );
    let (alpha, data_end) = alpha_and_data_end(&mut reader, identity.length, descriptor)?;
    reader.seek(SeekFrom::Start(18 + u64::from(header[0])))?;
    let data_start = reader.stream_position()?;
    ensure!(data_start <= data_end, "TGA 图像 ID 被截断");
    let mut reader = reader.take(data_end - data_start);

    decode_pixels(
        identity,
        (width, height),
        budget,
        is_current,
        allocate,
        |pixels| {
            let mut palette = Vec::with_capacity(usize::from(palette_len) * usize::from(map));
            if map {
                for _ in 0..palette_len {
                    palette.push(read_color(&mut reader, palette_depth, false, alpha)?);
                }
            }

            let width = width as usize;
            let height = height as usize;
            let mut offset = 0;
            let count = pixels.len() / 4;
            let mut packet = [0; 1];
            let mut next_check = 0;
            while offset < count {
                if offset >= next_check {
                    check_decode_current(is_current)?;
                    next_check = offset + 4096;
                }
                let (len, repeat) = if rle {
                    reader
                        .read_exact(&mut packet)
                        .context("TGA RLE 数据被截断")?;
                    (usize::from(packet[0] & 0x7f) + 1, packet[0] & 0x80 != 0)
                } else {
                    (1, false)
                };
                ensure!(len <= count - offset, "TGA RLE 像素数超过图像尺寸");

                let mut pixel = [0; 4];
                for index in 0..len {
                    if index == 0 || !repeat {
                        pixel = if kind == 1 {
                            let mut entry = [0; 2];
                            reader.read_exact(&mut entry[..usize::from(depth / 8)])?;
                            let index = u16::from_le_bytes(entry).checked_sub(palette_at);
                            *index
                                .and_then(|index| palette.get(usize::from(index)))
                                .context("TGA 调色板索引超出范围")?
                        } else {
                            read_color(&mut reader, depth, kind == 3, alpha)?
                        };
                    }
                    let (mut x, mut y) = (offset % width, offset / width);
                    if descriptor & 0x10 != 0 {
                        x = width - 1 - x;
                    }
                    if descriptor & 0x20 == 0 {
                        y = height - 1 - y;
                    }
                    let start = (y * width + x) * 4;
                    pixels[start..start + 4].copy_from_slice(&pixel);
                    offset += 1;
                }
            }
            Ok(())
        },
    )
    .map(Some)
    .context("无法解码 TGA 像素")
}

fn alpha_and_data_end(
    reader: &mut (impl Read + Seek),
    length: u64,
    descriptor: u8,
) -> Result<(Alpha, u64)> {
    let from_header = if descriptor & 0x0f == 0 {
        Alpha::Ignore
    } else {
        Alpha::Straight
    };
    let mut footer = [0; 26];
    if length < 18 + footer.len() as u64 {
        return Ok((from_header, length));
    }
    let footer_at = reader.seek(SeekFrom::End(-(footer.len() as i64)))?;
    reader.read_exact(&mut footer)?;
    if &footer[8..] != b"TRUEVISION-XFILE.\0" {
        return Ok((from_header, length));
    }
    let extension = u64::from(u32::from_le_bytes(footer[..4].try_into()?));
    let developer = u64::from(u32::from_le_bytes(footer[4..8].try_into()?));
    let mut data_end = footer_at;
    if developer != 0 {
        ensure!((18..footer_at).contains(&developer), "TGA 开发者区偏移无效");
        data_end = data_end.min(developer);
    }
    if extension == 0 {
        return Ok((from_header, data_end));
    }
    ensure!(
        extension >= 18 && extension + 495 <= footer_at,
        "TGA 扩展区被截断"
    );
    let mut kind = [0; 1];
    reader.seek(SeekFrom::Start(extension + 494))?;
    reader.read_exact(&mut kind)?;
    let alpha = match kind[0] {
        0 | 1 => Alpha::Ignore,
        2 | 3 => Alpha::Straight,
        4 => Alpha::Premultiplied,
        _ => bail!("TGA 扩展区的透明度类型无效"),
    };
    Ok((alpha, data_end.min(extension)))
}

fn read_color(reader: &mut impl Read, depth: u8, gray: bool, alpha: Alpha) -> Result<[u8; 4]> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes[..usize::from(depth.div_ceil(8))])?;
    let [b, g, r, a] = bytes;
    let mut pixel = match (gray, depth) {
        (true, 8 | 16) => [b, b, b, if depth == 16 { g } else { 255 }],
        (false, 15 | 16) => {
            let packed = u16::from_le_bytes([b, g]);
            let channel = |shift| {
                let value = ((packed >> shift) & 31u16) as u8;
                (value << 3) | (value >> 2)
            };
            let a = if depth == 15 || packed & 0x8000 != 0 {
                255
            } else {
                0
            };
            [channel(0), channel(5), channel(10), a]
        }
        (false, 24) => [b, g, r, 255],
        (false, 32) => [b, g, r, a],
        _ => bail!("不支持 {depth} 位 TGA 像素"),
    };
    match alpha {
        Alpha::Ignore => pixel[3] = 255,
        Alpha::Straight => {
            let alpha = pixel[3];
            for channel in &mut pixel[..3] {
                *channel = premultiply_channel_pixels(*channel, alpha);
            }
        }
        Alpha::Premultiplied => {}
    }
    Ok(pixel)
}
