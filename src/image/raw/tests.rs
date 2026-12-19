//! 直接生成单目录 CFA，没有缩略图、子目录或 JPEG 数据。

use super::*;
use crate::image::{ComMta, ImageBudget, SourceIdentity, decode_wic};
use std::fs;

fn test_root() -> Result<std::path::PathBuf> {
    let root = std::path::PathBuf::from(
        std::env::var_os("PIXSTRIDE_TEST_ROOT").expect("PIXSTRIDE_TEST_ROOT"),
    );
    fs::create_dir_all(&root)?;
    Ok(root)
}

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
    use windows::Win32::Graphics::Imaging::{
        GUID_ContainerFormatAdng, GUID_ContainerFormatTiff, GUID_VendorMicrosoft,
    };
    for container in [GUID_ContainerFormatAdng, GUID_ContainerFormatTiff] {
        assert!(require_sensor_decoder(container, MICROSOFT_RAW_DECODER).is_err());
    }
    assert!(require_sensor_decoder(RAW_CONTAINER, GUID_VendorMicrosoft).is_err());
}

#[test]
#[ignore = "需要安装 Microsoft Raw Image Extension"]
fn sensor_only_dng_decodes_at_native_size_and_rotates_bright_half() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = test_root()?;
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

#[test]
fn camera_extensions_are_browsable_without_claiming_file_associations() {
    for ext in EXTENSIONS {
        let path = std::path::PathBuf::from(format!("sample.{}", ext.to_uppercase()));
        assert!(crate::image::is_supported_path(&path));
        assert!(!crate::image::ASSOCIATION_EXTENSIONS.contains(ext));
    }
}

/// 给单目录 CFA 增加一张带独立尺寸的 JPEG；损坏样本仅改原始像素条的偏移。
pub(crate) fn write_dual_dng(
    path: &Path,
    width: u32,
    height: u32,
    valid_sensor: bool,
) -> Result<()> {
    let jpeg = path.with_extension("jpg");
    crate::large::stream::tests::generate_jpeg(&jpeg, width, height)?;
    let jpeg = fs::read(jpeg)?;
    let mut bytes = cfa(6);
    let next = 10 + usize::from(u16::from_le_bytes([bytes[8], bytes[9]])) * 12;
    let ifd = bytes.len() as u32;
    bytes[next..next + 4].copy_from_slice(&ifd.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    for (tag, value) in [(513u16, ifd + 30), (514, jpeg.len() as u32)] {
        bytes.extend(tag.to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(value.to_le_bytes());
    }
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(jpeg);
    if !valid_sensor {
        let strip = bytes[10..next]
            .as_chunks_mut::<12>()
            .0
            .iter_mut()
            .find(|entry| entry[..2] == 273u16.to_le_bytes())
            .unwrap();
        strip[8..].copy_from_slice(&u32::MAX.to_le_bytes());
    }
    fs::write(path, bytes)?;
    Ok(())
}

#[test]
#[ignore = "需要安装 Microsoft Raw Image Extension"]
fn equal_size_preview_and_damaged_sensor_are_distinguishable() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let budget = ImageBudget::default();
    let pool = crate::image::memory::CpuMemory::new(budget.cpu_cache_bytes);
    for valid in [true, false] {
        let path = root.join(format!("raw-equal-{valid}-{}.dng", std::process::id()));
        write_dual_dng(&path, 96, 64, valid)?;
        let source = SourceIdentity::read(&path)?;
        let preview = embedded(&source, budget, || true, &mut |len| {
            crate::image::memory::allocate(len, pool.reserve(len as u64, false)?)
        })?
        .expect("应读到内嵌图");
        assert_eq!((preview.width, preview.height), (64, 96));
        let full = decode_wic(&path, &source, budget, |_, _| {}, || true);
        if valid {
            let full = full?;
            assert_eq!((full.width, full.height), (64, 96));
            assert_ne!(preview.pixels, full.pixels);
        } else {
            assert!(full.is_err(), "损坏的原始条不能充当显影结果");
        }
    }
    Ok(())
}

#[test]
#[ignore = "需要安装 Microsoft Raw Image Extension"]
fn worker_publishes_embedded_jpeg_then_developed_sensor_pixels() -> Result<()> {
    use crate::image::{
        ImageContent,
        worker::{ImageLoader, LoaderMessage},
    };
    use std::time::{Duration, Instant};
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let path = root.join(format!("raw-dual-{}.dng", std::process::id()));
    write_dual_dng(&path, 24, 16, true)?;
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.set_image_generation(1);
    let loader = ImageLoader::start(ImageBudget::default(), shared)?;
    let now = Instant::now();
    loader.request_identity(1, path.clone(), now, Vec::new(), None);
    let mut preview = None;
    loop {
        anyhow::ensure!(now.elapsed() < Duration::from_secs(15), "RAW 解码线程超时");
        match loader.try_receive() {
            Some(LoaderMessage::IdentityResolved { result, .. }) => {
                loader.request_decode(crate::app::ResolvedSelection {
                    generation: 1,
                    path: path.clone(),
                    identity: result.map_err(anyhow::Error::msg)?,
                    requested_at: now,
                    preloads: vec![],
                })
            }
            Some(LoaderMessage::RawPreview { image, .. }) => {
                assert_eq!((image.width, image.height), (16, 24));
                assert_eq!(image.source.content, ImageContent::RawPreview);
                preview = Some(image);
            }
            Some(LoaderMessage::Current { result, .. }) => {
                let (full, hit) = result.map_err(anyhow::Error::msg)?;
                let preview = preview.expect("显影前应收到内嵌预览");
                assert!(!hit);
                assert_ne!(preview.source, full.source);
                assert!(preview.source.same_revision(&full.source));
                assert_eq!((full.width, full.height), (64, 96));
                assert!(
                    full.pixels[24 * full.stride as usize + 32 * 4]
                        .saturating_sub(full.pixels[72 * full.stride as usize + 32 * 4])
                        > 100
                );
                break;
            }
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    Ok(())
}

#[test]
fn raw_component_error_preserves_the_action_and_corruption_stays_distinct() {
    let missing = HRESULT(0x88982f50u32 as i32);
    assert!(open_hint(missing).contains("Microsoft Raw Image Extension"));
    let corrupt = HRESULT(0x88982f60u32 as i32);
    assert_eq!(open_hint(corrupt), crate::image::wic_open_hint(corrupt));
}

#[test]
#[ignore = "需要安装 Microsoft Raw Image Extension"]
fn changing_only_bayer_samples_changes_developed_colour() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let path = root.join(format!("raw-colour-{}.dng", std::process::id()));
    let mut bytes = cfa(1);
    let strip = bytes.len() - 96 * 64 * 2;
    for y in 0..64 {
        for x in 0..96 {
            let at = strip + 2 * (96 * y + x);
            let high = if x < 48 {
                x % 2 == 0 && y % 2 == 0
            } else {
                x % 2 == 1 && y % 2 == 1
            };
            bytes[at..at + 2].copy_from_slice(&(if high { 3500u16 } else { 90 }).to_le_bytes());
        }
    }
    fs::write(&path, bytes)?;
    let img = decode_wic(
        &path,
        &SourceIdentity::read(&path)?,
        ImageBudget::default(),
        |_, _| {},
        || true,
    )?;
    let rgb = |x| {
        let at = 32 * img.stride as usize + 4usize * x;
        [img.pixels[at + 2], img.pixels[at + 1], img.pixels[at]]
    };
    let left = rgb(24usize);
    let right = rgb(72usize);
    assert!(
        left[0].saturating_sub(left[2]) > 40 && right[2].saturating_sub(right[0]) > 40,
        "左侧 {left:?}，右侧 {right:?}"
    );
    Ok(())
}

#[test]
#[ignore = "需要 PIXSTRIDE_TEST_ROOT"]
fn preview_survives_without_decodable_sensor_data() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let jpg = root.join(format!("raw-only-preview-{}.jpg", std::process::id()));
    crate::large::stream::tests::generate_jpeg(&jpg, 32, 16)?;
    let jpeg = fs::read(jpg)?;
    let mut file = vec![0u8; 128];
    file[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
    file[84..88].copy_from_slice(&128u32.to_be_bytes());
    file[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    file.extend(jpeg);
    let path = root.join(format!("raw-without-sensor-{}.raf", std::process::id()));
    fs::write(&path, file)?;
    let source = SourceIdentity::read(&path)?;
    let budget = ImageBudget::default();
    let pool = crate::image::memory::CpuMemory::new(budget.cpu_cache_bytes);
    let image = embedded(&source, budget, || true, &mut |len| {
        crate::image::memory::allocate(len, pool.reserve(len as u64, false)?)
    })?
    .expect("RAF 区间应返回嵌入图");
    assert_eq!((image.width, image.height), (32, 16));
    assert_eq!(image.source.content, crate::image::ImageContent::RawPreview);
    assert!(decode_wic(&path, &source, budget, |_, _| {}, || true).is_err());
    Ok(())
}

#[test]
#[ignore = "需要 PIXSTRIDE_TEST_ROOT"]
fn prefers_larger_jpeg_subifd_and_ignores_cfa() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let mut jpeg = Vec::new();
    for width in [32, 64, 128] {
        let path = root.join(format!("raw-subifd-{}-{width}.jpg", std::process::id()));
        crate::large::stream::tests::generate_jpeg(&path, width, 16)?;
        jpeg.push(fs::read(path)?);
    }

    let mut bytes = b"II\x2a\0\x08\0\0\0".to_vec();
    const LIST: u32 = 50;
    const PREVIEW: u32 = 58;
    const CFA: u32 = 124;
    const JPEG_START: u32 = 190;
    let preview_jpeg = JPEG_START + jpeg[0].len() as u32;
    let cfa_jpeg = preview_jpeg + jpeg[1].len() as u32;
    let mut write_ifd = |offset, entries: &[(u16, u16, u32, u32)]| {
        assert_eq!(bytes.len() as u32, offset);
        bytes.extend((entries.len() as u16).to_le_bytes());
        for &(tag, kind, count, value) in entries {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(kind.to_le_bytes());
            bytes.extend(count.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes());
        if offset == 8 {
            assert_eq!(bytes.len() as u32, LIST);
            bytes.extend(PREVIEW.to_le_bytes());
            bytes.extend(CFA.to_le_bytes());
        }
    };
    write_ifd(
        8,
        &[
            (330, 4, 2, LIST),
            (513, 4, 1, JPEG_START),
            (514, 4, 1, jpeg[0].len() as u32),
        ],
    );
    for (offset, photometric, start, len) in [
        (PREVIEW, 6, preview_jpeg, jpeg[1].len()),
        (CFA, 32803, cfa_jpeg, jpeg[2].len()),
    ] {
        write_ifd(
            offset,
            &[
                (254, 4, 1, 1),
                (259, 3, 1, 7),
                (262, 3, 1, photometric),
                (273, 4, 1, start),
                (279, 4, 1, len as u32),
            ],
        );
    }
    assert_eq!(bytes.len() as u32, JPEG_START);
    for item in jpeg {
        bytes.extend(item);
    }
    let path = root.join(format!("raw-subifd-{}.dng", std::process::id()));
    fs::write(&path, bytes)?;
    let source = SourceIdentity::read(&path)?;
    let budget = ImageBudget::default();
    let pool = crate::image::memory::CpuMemory::new(budget.cpu_cache_bytes);
    let image = embedded(&source, budget, || true, &mut |len| {
        crate::image::memory::allocate(len, pool.reserve(len as u64, false)?)
    })?
    .expect("应读出 SubIFD 声明的预览");
    assert_eq!(image.source.content, crate::image::ImageContent::RawPreview);
    assert_eq!((image.width, image.height), (64, 16));
    Ok(())
}

#[test]
#[ignore = "使用 PIXSTRIDE_TEST_ROOT 写入误名样本"]
fn renamed_png_and_jpeg_report_the_detected_format() -> Result<()> {
    use crate::i18n::{Locale, with_locale};
    let _com = ComMta::initialize()?;
    let root = test_root()?;
    let png = root.join(format!("renamed-png-{}.dng", std::process::id()));
    let jpeg = root.join(format!("renamed-jpeg-{}.nef", std::process::id()));
    crate::large::stream::tests::generate(&png, 32, 16)?;
    crate::large::stream::tests::generate_jpeg(&jpeg, 32, 16)?;
    for (path, format, suffix) in [(png, "PNG", ".png"), (jpeg, "JPEG", ".jpg")] {
        let identity = SourceIdentity::read(&path)?;
        let error =
            decode_wic(&path, &identity, ImageBudget::default(), |_, _| {}, || true).unwrap_err();
        let mismatch = error
            .downcast_ref::<ExtensionMismatch>()
            .expect("已知容器应提示更正扩展名");
        for (locale, expected) in [(Locale::ZhCn, "扩展名"), (Locale::En, "extension")] {
            let message = with_locale(locale, || mismatch.to_string());
            println!("{format} {locale:?} {message}");
            assert!(
                message.contains(format) && message.contains(expected) && message.contains(suffix)
            );
            assert!(!message.contains("Raw Image Extension"));
        }
    }
    Ok(())
}

mod camera_samples;
