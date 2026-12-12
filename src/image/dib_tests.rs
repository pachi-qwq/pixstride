//! `build_dib` / `build_png` 的纯函数证据：表头字段、bottom-up 方向、行序倒置、
//! 预乘→直通 alpha 还原、像素搬运与自洽长度。
//!
//! 这里**不碰剪贴板**。所有断言都只看两个构建函数的返回值，默认 `cargo test` 不会覆盖
//! 宿主机的剪贴板内容；真正把三格式放进剪贴板的通路是另一个用例，它标记了 `#[ignore]`
//! （见 `src/window.rs` 的 `release_clipboard_carries_the_three_formats_we_handed_it`）。

use super::{DIB_HEADER_BYTES, DecodedImage, PixelFormat, SourceIdentity, build_dib, build_png};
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

/// 源图第 `row` 行（自上而下编号）的期望字节。
fn source_row(width: u32, row: u32) -> Vec<u8> {
    (row * width..(row + 1) * width).flat_map(pixel).collect()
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

/// 表头十个字段逐个核对，含"正高度"这条 P7 换向后最容易被改回去的。
#[test]
fn dib_header_declares_32bpp_bi_rgb_with_positive_height() -> Result<()> {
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
        3,
        "biHeight 必须是正值：bottom-up 是主流接收端唯一都认的方向（P7 人工验收：top-down 时 QQ 拒收）"
    );
    assert_eq!(u16_at(&dib, 12), 1, "biPlanes 按规范必须是 1");
    assert_eq!(u16_at(&dib, 14), 32, "biBitCount");
    assert_eq!(u32_at(&dib, 16), 0, "biCompression 必须是 BI_RGB");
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

/// bottom-up 的行序是这次换向的全部成本，必须逐行点名：负载第一行是源图**底行**。
#[test]
fn dib_payload_rows_are_flipped_to_bottom_up() -> Result<()> {
    let (w, h) = (4u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let dib = build_dib(&source);
    assert_eq!(dib.len(), DIB_HEADER_BYTES + (w * h * 4) as usize);
    let row_bytes = (w * 4) as usize;
    for payload_row in 0..h {
        // DIB 第 i 行（自下而上）对应源图第 height-1-i 行（自上而下）。
        let want = source_row(w, h - 1 - payload_row);
        let start = DIB_HEADER_BYTES + (payload_row as usize) * row_bytes;
        assert_eq!(
            &dib[start..start + row_bytes],
            want.as_slice(),
            "DIB 第 {payload_row} 行应为源图第 {} 行",
            h - 1 - payload_row
        );
    }
    // 顶行与底行字节不同：漏翻/多翻一次都会逐字节可见，这条断言保证判别力。
    assert_ne!(
        &dib[DIB_HEADER_BYTES..DIB_HEADER_BYTES + row_bytes],
        &source.pixels[..row_bytes],
        "底行与源顶行相同说明测试像素没有可辨方向"
    );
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
        assert_eq!(i32_at(&dib, 8), h as i32, "{w}x{h} 的 biHeight 必须为正");
        let row_bytes = (w * 4) as usize;
        let top = &source.pixels[..row_bytes];
        let first = &dib[DIB_HEADER_BYTES..DIB_HEADER_BYTES + row_bytes];
        let last = &dib[dib.len() - row_bytes..];
        assert_eq!(last, top, "{w}x{h}: 单/多行的源顶行都必须落在 DIB 末行");
        assert_eq!(
            first,
            source_row(w, h - 1).as_slice(),
            "{w}x{h}: DIB 首行必须是源图底行"
        );
    }
    Ok(())
}

/// 预乘 alpha 原样带出：完全透明就是 [0,0,0,0]，DIB 不做反预乘、不"顺手"补白底。
#[test]
fn dib_keeps_premultiplied_alpha_without_touching_it() -> Result<()> {
    // 2×1（单行 ⇒ 翻转不改变顺序）：左半全透明，右半 50% 蓝的预乘值。
    let pixels = vec![0, 0, 0, 0, 128, 0, 0, 128];
    let source = image(2, 1, 8, pixels.clone())?;
    let dib = build_dib(&source);
    assert_eq!(&dib[DIB_HEADER_BYTES..], &pixels[..], "像素段被改写过");
    assert_eq!(i32_at(&dib, 8), 1, "单行图的 biHeight 是正的 1");
    Ok(())
}

/// 长度自洽：缓冲比表头声称的短或长，都必须被补零或截断，而不是留给接收端去踩。
#[test]
fn dib_length_always_matches_its_own_header() -> Result<()> {
    // 短：表头说 4×2 行，实际只给了源图的顶行——bottom-up 下缺的是**负载首行**。
    let short = image(4, 2, 16, grid(4, 1))?;
    let dib = build_dib(&short);
    assert_eq!(dib.len(), DIB_HEADER_BYTES + 32);
    assert!(
        dib[DIB_HEADER_BYTES..DIB_HEADER_BYTES + 16]
            .iter()
            .all(|byte| *byte == 0),
        "缺失的底行必须补零占住负载首行"
    );
    assert_eq!(
        &dib[DIB_HEADER_BYTES + 16..],
        &short.pixels[..],
        "给出的顶行必须落在负载末行，而不是错位填进首行"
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

/// 判别力自证：负高度 + 顺序搬运是 P6 旧形状，必须与本实现的字节序列**不等**。
#[test]
fn top_down_same_order_would_disagree() -> Result<()> {
    let (w, h) = (4u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let dib = build_dib(&source);
    // 手工构造旧形状：负高度、**其余表头字段与现实现逐字节对齐**、像素原样。
    let mut legacy = Vec::new();
    legacy.extend_from_slice(&40u32.to_le_bytes());
    legacy.extend_from_slice(&(w as i32).to_le_bytes());
    legacy.extend_from_slice(&(-(h as i32)).to_le_bytes());
    legacy.extend_from_slice(&1u16.to_le_bytes()); // biPlanes（偏移 12，P7 收口补齐）
    legacy.extend_from_slice(&32u16.to_le_bytes()); // biBitCount（偏移 14，同上）
    legacy.resize(DIB_HEADER_BYTES, 0);
    legacy.extend_from_slice(&source.pixels[..]);
    // P7 收口补强：先把 biHeight 之外（0..8 与 12..40）的表头字节钉成**相等**，再断言整个
    // 表头不等——否则 planes/bitcount 从 0 到 1/32 的差异就让 assert_ne 恒真，"表头在判方向"
    // 是假象。钉完之后，表头唯一允许的差异区间只剩 8..12 的 biHeight 本身。
    assert_eq!(
        &dib[..8],
        &legacy[..8],
        "biSize/biWidth 段不该不同，它不等是判据之外的噪声"
    );
    assert_eq!(
        &dib[12..DIB_HEADER_BYTES],
        &legacy[12..DIB_HEADER_BYTES],
        "biPlanes 起的表头尾段不该不同"
    );
    assert_ne!(
        &dib[..DIB_HEADER_BYTES],
        &legacy[..DIB_HEADER_BYTES],
        "表头方向位没在判（两段相等时表头必须仍因 biHeight 不等）"
    );
    assert_eq!(i32_at(&dib, 8), h as i32);
    assert_ne!(
        &dib[DIB_HEADER_BYTES..],
        &legacy[DIB_HEADER_BYTES..],
        "行序断言没有判别力（多行时负载首行必须不等于源顶行）"
    );
    Ok(())
}

/// 用 png crate 把 build_png 的产物解回来，返回 (宽, 高, RGBA 字节)。
/// 第二方解码器判读是必须的：自写自读只能证明字节稳定，证不出"是合法 PNG"。
fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let mut buffer = vec![0u8; usize::try_from(width * height * 4)?];
    reader.next_frame(&mut buffer)?;
    Ok((width, height, buffer))
}

/// 全不透明：PNG 直通等于预乘，解码回来的 RGBA 必须与源像素逐通道相等（BGRA→RGBA 换序）。
#[test]
fn png_encodes_opaque_pixels_losslessly_as_straight_rgba() -> Result<()> {
    let (w, h) = (4u32, 3u32);
    let source = image(w, h, w * 4, grid(w, h))?;
    let encoded = build_png(&source)?;
    assert_eq!(&encoded[..8], b"\x89PNG\r\n\x1a\n", "缺 PNG 签名");
    let (dw, dh, decoded) = decode_png(&encoded)?;
    assert_eq!((dw, dh), (w, h));
    for index in 0..w * h {
        let src = pixel(index); // B,G,R,A（预乘，A=255）
        let got = &decoded[(index * 4) as usize..(index * 4 + 4) as usize];
        assert_eq!(
            got,
            &[src[2], src[1], src[0], 255][..],
            "第 {index} 像素：不透明时 PNG 必须等于原通道（仅换到 RGBA 序）"
        );
    }
    Ok(())
}

/// 半透明必须反预乘：(128,0,0,128)BGRA → 直通蓝 255；alpha=0 整像素归零。
#[test]
fn png_unpremultiplies_and_zeroes_fully_transparent() -> Result<()> {
    // 1×2：顶行 = [全透明, 50% 蓝(预乘)]；底行 = 全不透明红。
    let pixels = vec![
        0, 0, 0, 0, 128, 0, 0, 128, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let source = image(2, 2, 8, pixels)?;
    let encoded = build_png(&source)?;
    let (dw, dh, decoded) = decode_png(&encoded)?;
    assert_eq!((dw, dh), (2, 2));
    assert_eq!(&decoded[0..4], &[0, 0, 0, 0], "全透明像素必须归 [0,0,0,0]");
    assert_eq!(
        &decoded[4..8],
        &[0, 0, 255, 128],
        "预乘 (128,0,0,128) 的 50% 蓝还原后应为直通 (0,0,255,128)"
    );
    assert_eq!(&decoded[8..12], &[255, 0, 0, 255], "第二行不透明红");
    assert_eq!(&decoded[12..16], &[255, 255, 255, 255], "第二行不透明白");
    Ok(())
}

/// 长度语义与 build_dib 同一套：短缓冲缺像素按零处理，不 panic 也不截行。
#[test]
fn png_survives_short_buffer_like_dib_does() -> Result<()> {
    let short = image(4, 2, 16, grid(4, 1))?;
    let encoded = build_png(&short)?;
    let (dw, dh, decoded) = decode_png(&encoded)?;
    assert_eq!((dw, dh), (4, 2), "表头几何必须保持");
    // PNG 行序自上而下：给出的顶行在第 0 行，缺失的底行（y=1）补零。
    for x in 0..4u32 {
        let src = pixel(x);
        assert_eq!(
            &decoded[(x * 4) as usize..4 + (x * 4) as usize],
            &[src[2], src[1], src[0], 255][..],
            "PNG 第 0 行必须是给出的源顶行"
        );
    }
    assert!(
        decoded[16..32].iter().all(|byte| *byte == 0),
        "缺失的底行必须整行补零（含 alpha=0）"
    );
    Ok(())
}
