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
