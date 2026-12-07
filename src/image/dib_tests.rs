//! `build_dib` 的纯函数证据：表头字段、负高度方向、行宽、像素搬运与自洽长度。
//!
//! 这里**不碰剪贴板**。所有断言都只看 `build_dib` 的返回值，所以默认 `cargo test`
//! 不会覆盖宿主机的剪贴板内容；真正把 CF_DIB 放进剪贴板的通路是另一个用例，
//! 它标记了 `#[ignore]`（见 `src/window.rs` 的 `release_clipboard_carries_the_dib_we_handed_it`）。

use super::{DIB_HEADER_BYTES, DecodedImage, PixelFormat, SourceIdentity, build_dib};
use anyhow::Result;

fn image(width: u32, height: u32, stride: u32, pixels: Vec<u8>) -> Result<DecodedImage> {
    Ok(DecodedImage {
        source: SourceIdentity::read(std::path::Path::new("Cargo.toml"))?,
        width,
        height,
        format: PixelFormat::Bgra8Premultiplied,
        stride,
        pixels,
        animation_poster: None,
        _charge: None,
    })
}

/// 每个像素的编码：alpha = 255，B = index，G = index * 2（模 256），R = index * 3（模 256）。
/// index 按自上而下、自左而右的行优先顺序编号，因此"第 0 行"与"最后一行"一眼可辨。
fn pixel(index: u32) -> [u8; 4] {
    [index as u8, (index * 2) as u8, (index * 3) as u8, 255]
}

fn grid(width: u32, height: u32) -> Vec<u8> {
    (0..width * height).flat_map(pixel).collect()
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn i32_at(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

/// 表头十个字段逐个核对，含"负高度"这一条最容易写错方向的。
#[test]
fn dib_header_declares_32bpp_bi_rgb_with_negative_height() -> Result<()> {
    let (w, h) = (5u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let dib = build_dib(&source);
    assert_eq!(
        u32_at(&dib, 0),
        40,
        "biSize 必须是 BITMAPINFOHEADER 的 40 字节"
    );
    assert_eq!(u32_at(&dib, 0), DIB_HEADER_BYTES as u32);
    assert_eq!(i32_at(&dib, 4), 5, "biWidth");
    assert_eq!(
        i32_at(&dib, 8),
        -3,
        "biHeight 必须是负值，它才表示行序自上而下"
    );
    assert_eq!(u16_at(&dib, 12), 1, "biPlanes 按规范必须是 1");
    assert_eq!(u16_at(&dib, 14), 32, "biBitCount");
    assert_eq!(u32_at(&dib, 16), 0, "biCompression 必须是 BI_RGB");
    // 剩下五个字段全部为 0：BI_RGB 不需要调色板，也没有 AND 掩码。
    for (offset, name) in [
        (20usize, "biSizeImage"),
        (24, "biXPelsPerMeter"),
        (28, "biYPelsPerMeter"),
        (32, "biClrUsed"),
        (36, "biClrImportant"),
    ] {
        assert_eq!(u32_at(&dib, offset), 0, "{name} 应当留 0");
    }
    Ok(())
}

/// 像素必须逐字节原样搬运，行序不变：这是负高度换来的唯一好处，漏一次就颠倒。
#[test]
fn dib_payload_is_the_source_rows_in_the_same_order() -> Result<()> {
    let (w, h) = (4u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let dib = build_dib(&source);
    assert_eq!(dib.len(), DIB_HEADER_BYTES + (w * h * 4) as usize);
    assert_eq!(
        &dib[DIB_HEADER_BYTES..],
        &source.pixels[..],
        "像素段必须一字不改"
    );

    // 第一行与最后一行各自点名：万一有人翻了行，这两条会指向具体位置而不是只报长度差。
    let first_row = &dib[DIB_HEADER_BYTES..][..(w * 4) as usize];
    let last_row = &dib[dib.len() - (w * 4) as usize..];
    let want_first: Vec<u8> = (0..w).flat_map(pixel).collect();
    let want_last: Vec<u8> = ((h - 1) * w..h * w).flat_map(pixel).collect();
    assert_eq!(first_row, want_first.as_slice(), "DIB 第一行应是源图顶行");
    assert_eq!(last_row, want_last.as_slice(), "DIB 最后一行应是源图底行");
    Ok(())
}

/// 1×1 与奇数宽度：32bpp 下 width*4 天然 4 字节对齐，所以既没有 pad 也不多塞字节。
#[test]
fn dib_needs_no_row_padding_at_odd_widths_and_one_pixel() -> Result<()> {
    for (w, h) in [(1u32, 1u32), (3, 7), (7, 2), (1, 9)] {
        let source = image(w, h, w * 4, grid(w, h))?;
        let dib = build_dib(&source);
        assert_eq!(
            dib.len(),
            DIB_HEADER_BYTES + (w * h * 4) as usize,
            "{w}x{h} 的行宽 {w}x4 已对齐，不该出现 pad 字节"
        );
        assert_eq!(i32_at(&dib, 8), -(h as i32), "{w}x{h} 的 biHeight");
        assert_eq!(&dib[DIB_HEADER_BYTES..], &source.pixels[..]);
    }
    Ok(())
}

/// 预乘 alpha 原样带出：完全透明就是 [0,0,0,0]，不做反预乘、不"顺手"补白底。
#[test]
fn dib_keeps_premultiplied_alpha_without_touching_it() -> Result<()> {
    // 2×1：左半全透明（预乘下 RGB 必为 0），右半半透红的预乘值。
    let pixels = vec![0, 0, 0, 0, 128, 0, 0, 128];
    let source = image(2, 1, 8, pixels.clone())?;
    let dib = build_dib(&source);
    assert_eq!(&dib[DIB_HEADER_BYTES..DIB_HEADER_BYTES + 4], &[0, 0, 0, 0]);
    assert_eq!(
        &dib[DIB_HEADER_BYTES + 4..DIB_HEADER_BYTES + 8],
        &[128, 0, 0, 128]
    );
    // 反预乘会把那个 50% 的红色像素推成 [255,0,0,128]；这里仍是 128，也就是通道值一个没动。
    // 整个像素段与输入逐字节相等是最强的说法，比数非零字节可靠（表头里 -1 展开成四个 0xFF）。
    assert_eq!(&dib[DIB_HEADER_BYTES..], &pixels[..], "像素段被改写过");
    assert_eq!(i32_at(&dib, 8), -1, "单行图的 biHeight 仍是 -1");
    Ok(())
}

/// 长度自洽：缓冲比表头声称的短或长，都必须被补零或截断，而不是留给接收端去踩。
#[test]
fn dib_length_always_matches_its_own_header() -> Result<()> {
    // 短：表头说 4×2 行，实际只给了半张。
    let short = image(4, 2, 16, grid(4, 1))?;
    let dib = build_dib(&short);
    assert_eq!(dib.len(), DIB_HEADER_BYTES + 32);
    assert_eq!(
        &dib[DIB_HEADER_BYTES..DIB_HEADER_BYTES + 16],
        &short.pixels[..]
    );
    assert!(
        dib[DIB_HEADER_BYTES + 16..].iter().all(|byte| *byte == 0),
        "缺的行必须补零，不能留空或读到别的数据"
    );

    // 长：多给的尾巴不能混进负载。
    let mut bytes = grid(2, 1);
    bytes.extend_from_slice(&[9, 9, 9, 9]);
    let long = image(2, 1, 8, bytes)?;
    let dib = build_dib(&long);
    assert_eq!(dib.len(), DIB_HEADER_BYTES + 8);
    assert_eq!(&dib[DIB_HEADER_BYTES..], &long.pixels[..8]);
    Ok(())
}

/// 判别力自证：把负高度改成正高度（最常见的写错方向），上面第二条必须真的变红。
/// 这条不修改产品代码，只确认"方向"这个判据不是恒真摆设。
#[test]
fn positive_height_would_disagree_with_row_order() -> Result<()> {
    let (w, h) = (4u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let dib = build_dib(&source);
    let negative = i32_at(&dib, 8);
    assert_eq!(negative, -(h as i32));
    assert!(
        negative != h as i32,
        "biHeight 与 -biHeight 读数相同，说明这里根本没在判方向"
    );
    // 顶行字节不等于底行字节：翻行一定会被逐字节比较抓到。
    let top = &dib[DIB_HEADER_BYTES..][..(w * 4) as usize];
    let bottom = &dib[dib.len() - (w * 4) as usize..];
    assert_ne!(top, bottom, "顶行与底行字节相同的话，方向断言就没有判别力");
    Ok(())
}
