//! 通过真实文件和解码入口核对色彩、透明度与像素精度。

use super::{ComMta, gif_tests::Directory, orientation_tests::decode};
use anyhow::Result;
use std::fs::File;

// 生成 ICC v2 矩阵配置。原色取适配到 D50 的 sRGB，曲线为线性，
// 因此参考值只需按 sRGB 编码公式计算，不依赖另一套色彩引擎。
fn linear_profile() -> Vec<u8> {
    let mut p = vec![0u8; 132 + 9 * 12];
    p[8..12].copy_from_slice(&[2, 0x10, 0, 0]);
    p[12..24].copy_from_slice(b"mntrRGB XYZ ");
    p[24..36].copy_from_slice(&[7, 232, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
    p[36..40].copy_from_slice(b"acsp");
    let white = [0xf6d6_u32, 0x10000, 0xd32d];
    for (slot, v) in p[68..80].chunks_exact_mut(4).zip(white) {
        slot.copy_from_slice(&v.to_be_bytes());
    }
    p[131] = 9;
    let mut index = 132;
    let mut tag = |name: &[u8; 4], data: &[u8]| {
        let offset = p.len() as u32;
        p[index..index + 4].copy_from_slice(name);
        p[index + 4..index + 8].copy_from_slice(&offset.to_be_bytes());
        p[index + 8..index + 12].copy_from_slice(&(data.len() as u32).to_be_bytes());
        p.extend_from_slice(data);
        p.resize(p.len().next_multiple_of(4), 0);
        index += 12;
    };
    for (name, xyz) in [
        (b"wtpt", white),
        (b"rXYZ", [0x6fa2, 0x38f5, 0x390]),
        (b"gXYZ", [0x6299, 0xb785, 0x18da]),
        (b"bXYZ", [0x24a0, 0xf84, 0xb6cf]),
    ] {
        let mut data = b"XYZ \0\0\0\0".to_vec();
        for v in xyz {
            data.extend_from_slice(&v.to_be_bytes());
        }
        tag(name, &data);
    }
    for name in [b"rTRC", b"gTRC", b"bTRC"] {
        tag(name, b"curv\0\0\0\0\0\0\0\0");
    }
    let mut desc = b"desc\0\0\0\0\0\0\0\x07Linear\0".to_vec();
    desc.resize(desc.len() + 78, 0);
    tag(b"desc", &desc);
    tag(b"cprt", b"text\0\0\0\0Pixstride\0");
    let len = p.len() as u32;
    p[..4].copy_from_slice(&len.to_be_bytes());
    p
}

fn patches(profile: Option<Vec<u8>>) -> Result<Vec<u8>> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("patch.png");
    let mut info = png::Info::with_size(3, 1);
    info.color_type = png::ColorType::Rgba;
    info.icc_profile = profile.map(Into::into);
    let mut writer = png::Encoder::with_info(File::create(&path)?, info)?.write_header()?;
    writer.write_image_data(&[128, 64, 32, 255, 128, 64, 32, 128, 128, 64, 32, 0])?;
    writer.finish()?;
    Ok(decode(&path)?.pixels)
}

#[test]
fn embedded_linear_icc_to_srgb_before_premultiplication() -> Result<()> {
    let pixels = patches(Some(linear_profile()))?;
    for (&actual, expected) in pixels
        .iter()
        .zip([99, 137, 188, 255, 50, 69, 94, 128, 0, 0, 0, 0])
    {
        assert!(actual.abs_diff(expected) <= 2, "{pixels:?}");
    }
    Ok(())
}

#[test]
fn untagged_png_keeps_original_premultiplied_bytes() -> Result<()> {
    assert_eq!(
        patches(None)?,
        [32, 64, 128, 255, 16, 32, 64, 128, 0, 0, 0, 0]
    );
    Ok(())
}

fn write_16(path: &std::path::Path, profile: Option<Vec<u8>>) -> Result<()> {
    let mut info = png::Info::with_size(3, 1);
    info.color_type = png::ColorType::Rgba;
    info.bit_depth = png::BitDepth::Sixteen;
    info.icc_profile = profile.map(Into::into);
    let mut writer = png::Encoder::with_info(File::create(path)?, info)?.write_header()?;
    let data: Vec<u8> = [
        32768u16, 16384, 8192, 65535, 32769, 16384, 8192, 65535, 65535, 0, 0, 32768,
    ]
    .into_iter()
    .flat_map(u16::to_be_bytes)
    .collect();
    writer.write_image_data(&data)?;
    writer.finish()?;
    Ok(())
}

#[test]
fn png16_preserves_low_bits_and_alpha_and_charges_eight_bytes() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("ramp.png");
    write_16(&path, None)?;
    let image = decode(&path)?;
    assert_eq!(image.byte_cost(), 24);
    assert_eq!(image.stride, 24);
    let values: Vec<_> = image
        .pixels
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    assert_eq!(
        &values[..8],
        &[32768, 16384, 8192, 65535, 32769, 16384, 8192, 65535]
    );
    // WIC 在预乘时可能向下取整，Alpha 本身及不透明像素必须精确。
    assert!(values[8].abs_diff(32768) <= 1);
    assert_eq!(&values[9..], &[0, 0, 32768]);
    Ok(())
}

#[test]
fn png16_icc_stays_high_precision() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("linear.png");
    write_16(&path, Some(linear_profile()))?;
    let image = decode(&path)?;
    assert_eq!(image.byte_cost(), 24);
    let r = u16::from_le_bytes([image.pixels[0], image.pixels[1]]);
    assert!(r.abs_diff(48192) < 150, "{r}");
    assert_ne!(r % 257, 0);
    Ok(())
}

#[test]
fn png16_rejects_before_allocation_when_only_bgra_fits() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("over.png");
    write_16(&path, None)?;
    let budget = super::ImageBudget {
        max_decoded_bytes: 16,
        ..Default::default()
    };
    let err = super::decode_wic_reserved(
        &path,
        &super::SourceIdentity::read(&path)?,
        budget,
        |_, _| {},
        || true,
        &mut |_| panic!("不应分配超限像素"),
    )
    .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<super::BudgetRejection>(),
        Some(super::BudgetRejection::DecodedBytes { bytes: 24, .. })
    ));
    Ok(())
}

#[test]
fn jpeg_icc_with_exif_rotation_maps_the_same_patch_to_srgb() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = super::orientation_tests::Fixture::new()?;
    let plain = fixture.write("plain.jpg", Some((3, 6)))?;
    let reference = decode(&plain)?;
    let jpeg = std::fs::read(&plain)?;
    let mut tagged = jpeg[..2].to_vec();
    let profile = linear_profile();
    tagged.extend_from_slice(&[0xff, 0xe2]);
    tagged.extend_from_slice(&u16::try_from(profile.len() + 16)?.to_be_bytes());
    tagged.extend_from_slice(b"ICC_PROFILE\0\x01\x01");
    tagged.extend_from_slice(&profile);
    tagged.extend_from_slice(&jpeg[2..]);
    let path = plain.with_file_name("tagged.jpg");
    std::fs::write(&path, tagged)?;
    let image = decode(&path)?;
    assert_eq!((image.width, image.height), (64, 96));
    for (x, y) in [(8, 8), (8, 80), (52, 8), (52, 80)] {
        let i = (y * 64 + x) * 4;
        for c in i..i + 3 {
            let original = f64::from(reference.pixels[c]) / 255.;
            let expected = (255. * (1.055 * original.powf(1. / 2.4) - 0.055)).round() as u8;
            assert!(
                image.pixels[c].abs_diff(expected) <= 3,
                "{} -> {} (预期 {expected})",
                reference.pixels[c],
                image.pixels[c]
            );
        }
    }
    Ok(())
}

#[test]
fn png16_without_alpha_keeps_low_bits() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    for (color, count) in [(png::ColorType::Rgb, 3), (png::ColorType::Grayscale, 1)] {
        let path = dir.0.join(format!("{count}.png"));
        let mut enc = png::Encoder::new(File::create(&path)?, 2, 1);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Sixteen);
        let mut writer = enc.write_header()?;
        let bytes: Vec<u8> = [32768u16, 32769]
            .into_iter()
            .flat_map(|v| std::iter::repeat_n(v, count))
            .flat_map(u16::to_be_bytes)
            .collect();
        writer.write_image_data(&bytes)?;
        writer.finish()?;
        let image = decode(&path)?;
        assert_eq!(image.stride, 16, "{color:?}");
        for (i, pixel) in image.pixels.chunks_exact(8).enumerate() {
            let value = 32768 + i as u16;
            let rgba: Vec<_> = pixel
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            assert_eq!(rgba, [value, value, value, 65535], "{color:?}");
        }
    }
    Ok(())
}
