//! 直接生成单目录 CFA，没有缩略图、子目录或 JPEG 数据。

use super::*;
use crate::image::{ComMta, ImageBudget, SourceIdentity, decode_wic};
use std::fs;

fn cfa(orientation: u16) -> Vec<u8> {
    let mut tags = Vec::new();
    let short = |n: u16| n.to_le_bytes().to_vec();
    let long = |n: u32| n.to_le_bytes().to_vec();
    for (id, val) in [
        (256, 96),
        (257, 64),
        (273, 0),
        (278, 64),
        (279, 96 * 64 * 2),
        (50717, 4095),
    ] {
        tags.push((id, 4, 1, long(val)));
    }
    for (id, val) in [
        (258, 16),
        (259, 1),
        (262, 32803),
        (274, orientation),
        (277, 1),
        (284, 1),
        (50778, 21),
    ] {
        tags.push((id, 3, 1, short(val)));
    }
    let matrix: Vec<_> = (0..9)
        .flat_map(|i| [u32::from(i % 4 == 0), 1])
        .flat_map(u32::to_le_bytes)
        .collect();
    tags.extend([
        (33421, 3, 2, vec![2, 0, 2, 0]),
        (33422, 1, 4, vec![0, 1, 1, 2]),
        (50706, 1, 4, vec![1, 4, 0, 0]),
        (50707, 1, 4, vec![1, 1, 0, 0]),
        (50708, 2, 14, b"Pixstride CFA\0".to_vec()),
        (50721, 10, 9, matrix),
        (
            50728,
            5,
            3,
            [1u32; 6].into_iter().flat_map(u32::to_le_bytes).collect(),
        ),
    ]);
    tags.sort_by_key(|t| t.0);
    let base = 14 + 12 * tags.len();
    let strip = base
        + tags
            .iter()
            .filter(|tag| tag.3.len() > 4)
            .map(|tag| tag.3.len())
            .sum::<usize>();
    let mut file = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    file.extend(short(tags.len() as u16));
    let mut extra = Vec::new();
    for (id, kind, count, mut value) in tags {
        if id == 273 {
            value = long(strip as u32);
        }
        if value.len() > 4 {
            let offset = base + extra.len();
            extra.extend(value);
            value = long(offset as u32);
        }
        file.extend(short(id));
        file.extend(short(kind));
        file.extend(long(count));
        value.resize(4, 0);
        file.extend(value);
    }
    file.extend(long(0));
    file.extend(extra);
    assert_eq!(file.len(), strip);
    for _ in 0..64 {
        for x in 0..96 {
            file.extend(short(if x < 48 { 3000 } else { 70 }));
        }
    }
    file
}

#[test]
fn rejects_preview_only_container() {
    assert!(
        require_sensor_decoder(windows::Win32::Graphics::Imaging::GUID_ContainerFormatTiff)
            .is_err()
    );
}

#[test]
#[ignore = "需要安装 Microsoft Raw Image Extension"]
fn sensor_only_dng_decodes_at_native_size_and_rotates_bright_half() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = std::path::PathBuf::from(
        std::env::var_os("PIXSTRIDE_TEST_ROOT").expect("PIXSTRIDE_TEST_ROOT"),
    );
    fs::create_dir_all(&root)?;
    for o in [1, 6] {
        let path = root.join(format!("raw-sensor-{}-{o}.dng", std::process::id()));
        fs::write(&path, cfa(o))?;
        let image = decode_wic(
            &path,
            &SourceIdentity::read(&path)?,
            ImageBudget::default(),
            |_, _| {},
            || true,
        )?;
        let (w, h) = (image.width, image.height);
        assert_eq!((w, h), if o == 1 { (96, 64) } else { (64, 96) });
        let blue = |x: u32, y: u32| image.pixels[(y * image.stride + x * 4) as usize];
        let bright = blue(w / 4, h / 4);
        let dark = if o == 1 {
            blue(3 * w / 4, h / 4)
        } else {
            blue(w / 4, 3 * h / 4)
        };
        assert!(
            bright.saturating_sub(dark) > 100,
            "bright={bright}, dark={dark}"
        );
    }
    Ok(())
}
