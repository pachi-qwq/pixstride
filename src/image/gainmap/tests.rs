//! 合成同一码流的 SDR 与 Ultra HDR JPEG，独立反算 PQ 亮度，并检查方向、ICC 与内存。

use super::*;
use crate::image::{
    ComMta, SourceIdentity,
    color_tests::linear_profile,
    decode_wic, decode_wic_reserved, memory,
    orientation_tests::{Fixture, decode, encode_wic_file},
};
use std::fs;

fn with_xmp(jpeg: &[u8], attrs: &str, body: &str) -> Vec<u8> {
    let xml = format!(
        r##"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
        <rdf:Description xmlns:g="http://ns.adobe.com/hdr-gain-map/1.0/"
        xmlns:c="http://ns.google.com/photos/1.0/container/"
        xmlns:i="http://ns.google.com/photos/1.0/container/item/"
        g:Version="1.0" {attrs}>{body}</rdf:Description></rdf:RDF>"##
    );
    let prefix = b"http://ns.adobe.com/xap/1.0/\0";
    let mut result = vec![255, 216, 255, 225];
    result.extend_from_slice(
        &u16::try_from(2 + prefix.len() + xml.len())
            .unwrap()
            .to_be_bytes(),
    );
    result.extend_from_slice(prefix);
    result.extend_from_slice(xml.as_bytes());
    result.extend_from_slice(&jpeg[2..]);
    result
}

fn pair(primary: &[u8], map: &[u8]) -> Vec<u8> {
    let body = format!(
        r#"<c:Directory><rdf:Seq>
        <rdf:li><c:Item i:Semantic="Primary" i:Mime="image/jpeg"/></rdf:li>
        <rdf:li><c:Item i:Semantic="GainMap" i:Mime="image/jpeg" i:Length="{}"/></rdf:li>
        </rdf:Seq></c:Directory>"#,
        map.len()
    );
    let mut jpeg = with_xmp(primary, "", &body);
    jpeg.extend_from_slice(map);
    jpeg
}

fn step_map(fixture: &Fixture) -> Result<Vec<u8>> {
    let path = fixture.root.join("step.jpg");
    let pixels: Vec<_> = (0..48 * 32)
        .flat_map(|i| [if i % 48 < 24 { 0 } else { 255 }; 3])
        .collect();
    encode_wic_file(&path, 48, 32, &pixels, &GUID_ContainerFormatJpeg)?;
    Ok(with_xmp(
        &fs::read(path)?,
        r#"g:GainMapMax="2" g:HDRCapacityMax="2" g:OffsetSDR="0" g:OffsetHDR="0""#,
        "",
    ))
}

fn nits(code: u16) -> f64 {
    let v = (f64::from(code) / 65535.).powf(32. / 2523.);
    10000. * ((v - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * v)).powf(16384. / 2610.)
}

#[test]
fn highlights_interpolate_after_rotation_and_icc() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = Fixture::new()?;
    let path = fixture.write("base.jpg", Some((3, 6)))?;
    let raw = decode(&path)?;
    let mut primary = fs::read(&path)?;
    let profile = linear_profile();
    let mut segment = vec![0xff, 0xe2];
    segment.extend_from_slice(&u16::try_from(profile.len() + 16)?.to_be_bytes());
    segment.extend_from_slice(b"ICC_PROFILE\0\x01\x01");
    segment.extend_from_slice(&profile);
    primary.splice(2..2, segment);
    fs::write(&path, &primary)?;
    let reference = decode(&path)?;
    assert_ne!(raw.pixels, reference.pixels);
    let hdr_path = fixture.root.join("hdr.jpg");
    fs::write(&hdr_path, pair(&primary, &step_map(&fixture)?))?;
    let hdr = decode(&hdr_path)?;
    assert_eq!((hdr.width, hdr.height, hdr.stride), (64, 96, 512));
    assert_eq!(hdr.format, PixelFormat::Rgba16Pq2020);
    // 原图左黑右白，顺时针旋转后上黑下白。两倍上采样只在中间两行混合。
    let mut max_error = 0_f64;
    for (i, (base, pixel)) in reference
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(hdr.pixels.as_chunks::<8>().0.iter())
        .enumerate()
    {
        let y = i / 64;
        let gain = match y {
            0..=46 => 1.,
            47 => 2_f64.sqrt(),
            48 => 8_f64.sqrt(),
            _ => 4.,
        };
        let [r, g, b] = [2, 1, 0].map(|c| {
            let x = f64::from(base[c]) / 255.;
            let l = if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            };
            l * 203. * gain
        });
        let expected = [
            0.627404 * r + 0.329283 * g + 0.043313 * b,
            0.069097 * r + 0.919540 * g + 0.011363 * b,
            0.016391 * r + 0.088013 * g + 0.895596 * b,
        ];
        for (pair, want) in pixel.as_chunks::<2>().0.iter().zip(expected) {
            let actual = nits(u16::from_le_bytes(*pair));
            max_error = max_error.max((actual - want).abs());
            assert!(
                (actual - want).abs() < 0.2,
                "像素 {i} 实际 {actual} 预期 {want}"
            );
        }
        assert_eq!(&pixel[6..], &[255, 255]);
    }
    let white = |y: usize| {
        let i = (64 * y + 32) * 8;
        nits(u16::from_le_bytes([hdr.pixels[i], hdr.pixels[i + 1]]))
    };
    let sdr = |y| hdr.sdr_row(y)[32 * 4 + 2];
    println!(
        "6144 pixels, max error {max_error:.4} nit, R {:.2} -> {:.2} nit, SDR {} -> {}",
        white(40),
        white(55),
        sdr(40),
        sdr(55)
    );
    assert!(white(55) > 3.8 * white(40));
    assert!(sdr(55) > sdr(40));
    Ok(())
}

#[test]
fn invalid_auxiliary_preserves_every_primary_pixel() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = Fixture::new()?;
    let path = fixture.write("plain.jpg", Some((3, 8)))?;
    let primary = fs::read(&path)?;
    let reference = decode(&path)?;
    assert!(locate(&primary, primary.len() as u64).is_none());
    let map = step_map(&fixture)?;
    let hdr = pair(&primary, &map);
    let mut damaged = map.clone();
    *damaged.last_mut().unwrap() = 0;
    let invalid = with_xmp(&primary, r#"g:GainMapMax="NaN" g:HDRCapacityMax="2""#, "");
    let unsupported = with_xmp(
        &primary,
        r#"g:GainMapMax="2" g:HDRCapacityMax="2" g:BaseRenditionIsHDR="True""#,
        "",
    );
    let mut cases = vec![
        pair(&primary, &damaged),
        pair(&primary, &invalid),
        pair(&primary, &unsupported),
        pair(&primary, &primary),
        hdr[..hdr.len() - 1].to_vec(),
        hdr[..hdr.len() - map.len() / 2].to_vec(),
    ];
    let mut corrupt = map.clone();
    corrupt[0] = 0;
    cases.push(pair(&primary, &corrupt));
    for (i, data) in cases.iter().enumerate() {
        let path = fixture.root.join(format!("invalid-{i}.jpg"));
        fs::write(&path, data)?;
        let fallback = decode(&path)?;
        assert_eq!(fallback.format, PixelFormat::Bgra8Premultiplied);
        assert_eq!(fallback.pixels, reference.pixels);
    }
    Ok(())
}

#[test]
fn temporary_pixels_are_charged_and_released() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = Fixture::new()?;
    let path = fixture.write("base.jpg", None)?;
    let primary = fs::read(&path)?;
    let reference = decode(&path)?;
    let hdr = fixture.root.join("hdr.jpg");
    fs::write(&hdr, pair(&primary, &step_map(&fixture)?))?;
    let identity = SourceIdentity::read(&hdr)?;
    let budget = ImageBudget {
        max_decoded_bytes: 96 * 64 * 4,
        ..ImageBudget::default()
    };
    let fallback = decode_wic(&hdr, &identity, budget, |_, _| {}, || true)?;
    assert_eq!(fallback.pixels, reference.pixels);
    let peak = 96 * 64 * 12 + 48 * 32 * 4;
    for limit in [peak - 1, peak] {
        let pool = memory::CpuMemory::new(limit);
        let image = decode_wic_reserved(
            &hdr,
            &identity,
            ImageBudget::default(),
            |_, _| {},
            || true,
            &mut |len| memory::allocate(len, pool.reserve(len as u64, false)?),
        )?;
        if limit == peak {
            assert_eq!(image.format, PixelFormat::Rgba16Pq2020);
            assert_eq!(pool.usage().peak, peak);
            assert_eq!(image.byte_cost(), 96 * 64 * 8);
        } else {
            assert_eq!(image.pixels, reference.pixels);
        }
        assert_eq!(pool.usage().total, image.byte_cost());
        drop(image);
        assert_eq!(pool.usage().total, 0);
    }
    Ok(())
}

#[test]
fn rejects_invalid_parameters_and_limits() {
    let jpeg = [255, 216, 255, 217];
    for extra in [
        r#"g:Gamma="0""#,
        r#"g:Gamma="inf""#,
        r#"g:GainMapMin="4""#,
        r#"g:OffsetHDR="-1""#,
        r#"g:HDRCapacityMin="2""#,
    ] {
        let map = with_xmp(
            &jpeg,
            &format!(r#"g:GainMapMax="2" g:HDRCapacityMax="2" {extra}"#),
            "",
        );
        assert!(xmp::parameters(&map).is_none());
    }
    let map = with_xmp(
        &jpeg,
        r#"g:HDRCapacityMax="3""#,
        r#"<g:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></g:GainMapMax>"#,
    );
    let params = xmp::parameters(&map).unwrap();
    assert_eq!(params.max, [1., 2., 3.]);
    assert_eq!(params.offset_sdr, [1. / 64.; 3]);
    let file = pair(&jpeg, &map);
    for n in 0..file.len() {
        assert!(locate(&file[..n], n as u64).is_none());
    }
}

#[test]
#[ignore = "需要 PIXSTRIDE_TEST_ROOT/gain 下 Android platform-samples 的两张 JPEG"]
fn android_samples() -> Result<()> {
    let _com = ComMta::initialize()?;
    let root = std::path::PathBuf::from(
        std::env::var_os("PIXSTRIDE_TEST_ROOT").context("缺少样本根目录")?,
    )
    .join("gain");
    for (name, length) in [("lamps.jpg", 36661), ("ultrahdr_cityscape.jpg", 197104)] {
        let path = root.join(name);
        let mut header = [0; 65536];
        let mut file = File::open(&path)?;
        file.read_exact(&mut header)?;
        let region = locate(&header, file.metadata()?.len()).context("缺少主图目录")?;
        assert_eq!(region.length, length);
        let image = decode(&path)?;
        assert_eq!(image.format, PixelFormat::Rgba16Pq2020);
        assert_eq!(image.width * image.height, 4080 * 3072);
        let peak = image
            .pixels
            .as_chunks::<8>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .max()
            .unwrap();
        println!(
            "{name} {}x{}, map {length} bytes, peak red {:.2} nit, {} bytes",
            image.width,
            image.height,
            nits(peak),
            image.byte_cost()
        );
        assert!(nits(peak) > 203.);
        assert_eq!(image.sdr_row(0).len(), image.width as usize * 4);
    }
    Ok(())
}

#[test]
fn rgb_gain_uses_gamma_and_both_offsets() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = Fixture::new()?;
    let base = fixture.write("plain.jpg", None)?;
    let reference = decode(&base)?;
    let path = fixture.root.join("rgb.jpg");
    encode_wic_file(
        &path,
        48,
        32,
        &[32, 64, 128].repeat(48 * 32),
        &GUID_ContainerFormatJpeg,
    )?;
    let map = decode(&path)?;
    let secondary = with_xmp(
        &fs::read(&path)?,
        r#"g:Gamma="2" g:GainMapMin="-1" g:HDRCapacityMax="3" g:OffsetSDR="0.1" g:OffsetHDR="0.05""#,
        r#"<g:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></g:GainMapMax>"#,
    );
    let path = fixture.root.join("combined.jpg");
    fs::write(&path, pair(&fs::read(base)?, &secondary))?;
    let image = decode(&path)?;
    assert_eq!(image.format, PixelFormat::Rgba16Pq2020);
    // 用单独解码的 JPEG 样本值计算参考亮度，排除编码量化误差。
    let i = 32 * 96 + 48;
    let [r, g, b] = [2, 1, 0].map(|c| {
        let code = f64::from(reference.pixels[4 * i + c]) / 255.;
        let linear = ((code + 0.055) / 1.055).powf(2.4);
        let t = (f64::from(map.pixels[c]) / 255.).sqrt();
        let gain = 2_f64.powf(-1. + (4 - c) as f64 * t);
        203. * ((linear + 0.1) * gain - 0.05)
    });
    let expected = [
        0.627404 * r + 0.329283 * g + 0.043313 * b,
        0.069097 * r + 0.919540 * g + 0.011363 * b,
        0.016391 * r + 0.088013 * g + 0.895596 * b,
    ];
    for (p, want) in image.pixels[8 * i..]
        .as_chunks::<2>()
        .0
        .iter()
        .zip(expected)
    {
        let actual = nits(u16::from_le_bytes(*p));
        assert!((actual - want).abs() < 0.2, "实际 {actual} 预期 {want}");
    }
    Ok(())
}

#[test]
fn directory_rejects_oversize_and_overflow() {
    for size in [16 * 1024 * 1024 + 1, u64::MAX] {
        let body = format!(
            r#"<c:Directory><rdf:Seq>
        <rdf:li><c:Item i:Semantic="Primary" i:Mime="image/jpeg" i:Padding="1"/></rdf:li>
        <rdf:li><c:Item i:Semantic="GainMap" i:Mime="image/jpeg" i:Length="{size}"/></rdf:li>
        </rdf:Seq></c:Directory>"#
        );
        let header = with_xmp(&[255, 216, 255, 217], "", &body);
        assert!(locate(&header, u64::MAX).is_none());
    }
}
