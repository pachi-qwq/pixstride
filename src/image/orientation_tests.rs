//! 使用同一 JPEG 码流的无方向参考结果验证实际 WIC 方向链，不比较 JPEG 编码前的颜色。

use super::*;
use std::sync::Arc;
use windows::Win32::{Foundation::GENERIC_WRITE, Graphics::Imaging::*};

/// 自行生成的非方形 JPEG；临时文件与正式仓库、私人样本隔离。
pub(crate) struct Fixture {
    pub(crate) root: std::path::PathBuf,
    jpeg: Vec<u8>,
}

impl Fixture {
    /// 在调用线程的 MTA 内生成 JPEG；返回对象拥有文件，并在析构时清理专用目录。
    pub(crate) fn new() -> Result<Self> {
        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!(
                "exif-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
        fs::create_dir_all(&root)?;
        let path = root.join("reference.jpg");
        // SAFETY: 调用者在本线程持有 ComMta；所有编码接口在函数返回前释放，文件在专用目录。
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            let wide = wide_nul(&path);
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let frame = frame.context("缺少 JPEG Frame")?;
            frame.Initialize(None)?;
            frame.SetSize(96, 64)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            anyhow::ensure!(format == GUID_WICPixelFormat24bppBGR, "JPEG 编码格式变化");
            let mut pixels = Vec::new();
            for y in 0..64 {
                for x in 0..96 {
                    let c = if (32..64).contains(&x) && (20..44).contains(&y) {
                        [240, 240, 240]
                    } else {
                        match (x >= 48, y >= 32) {
                            (false, false) => [12, 20, 230],
                            (true, false) => [20, 220, 15],
                            (false, true) => [230, 30, 20],
                            (true, true) => [20, 220, 230],
                        }
                    };
                    pixels.extend_from_slice(&c);
                }
            }
            frame.WritePixels(64, 96 * 3, &pixels)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(Self {
            jpeg: fs::read(path)?,
            root,
        })
    }

    /// 只插入 APP1；原 JPEG 压缩扫描保持逐字节相同。tag 为 TIFF type 和 inline value。
    pub(crate) fn write(&self, name: &str, tag: Option<(u16, u16)>) -> Result<std::path::PathBuf> {
        let mut out = self.jpeg[..2].to_vec();
        if let Some((kind, value)) = tag {
            let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0".to_vec();
            exif.extend_from_slice(&274u16.to_le_bytes());
            exif.extend_from_slice(&kind.to_le_bytes());
            exif.extend_from_slice(&(if kind == 7 { 2u32 } else { 1 }).to_le_bytes());
            exif.extend_from_slice(&value.to_le_bytes());
            exif.extend_from_slice(&[0; 6]);
            out.extend_from_slice(&[0xff, 0xe1]);
            out.extend_from_slice(&u16::try_from(exif.len() + 2)?.to_be_bytes());
            out.extend_from_slice(&exif);
        }
        out.extend_from_slice(&self.jpeg[2..]);
        let path = self.root.join(name);
        fs::write(&path, out)?;
        Ok(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 独立坐标 oracle：逐源像素映射，与 WIC 枚举/FlipRotator 无共享算法。
pub(crate) fn expected(reference: &DecodedImage, orientation: u16) -> (u32, u32, Vec<u8>) {
    let (w, h) = (reference.width, reference.height);
    let (ow, oh) = if (5..=8).contains(&orientation) {
        (h, w)
    } else {
        (w, h)
    };
    let mut out = vec![0; (ow * oh * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            let a = ((y * w + x) * 4) as usize;
            let b = ((dy * ow + dx) * 4) as usize;
            out[b..b + 4].copy_from_slice(&reference.pixels[a..a + 4]);
        }
    }
    (ow, oh, out)
}

/// 通过生产入口解码，调用者负责在同一线程保持 ComMta 存活。
pub(crate) fn decode(path: &Path) -> Result<DecodedImage> {
    decode_wic(
        path,
        &SourceIdentity::read(path)?,
        ImageBudget::default(),
        |_, _| {},
        || true,
    )
}

#[test]
fn exif_all_eight_pixel_maps_and_cpu_cache_revisions() -> Result<()> {
    let _com = ComMta::initialize()?;
    let fixture = Fixture::new()?;
    let reference = decode(&fixture.write("none.jpg", None)?)?;
    let mut cache = super::cache::CpuCache::new(ImageBudget::default().cpu_cache_bytes);
    let mut failures = Vec::new();
    let mut previous = None;
    for orientation in 1..=8 {
        let path = fixture.write("selected.jpg", Some((3, orientation)))?;
        // 内容修订使用不同长度，避免依赖文件系统时间精度。
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(&vec![0; usize::from(orientation)])?;
        let image = Arc::new(decode(&path)?);
        if let Some(key) = &previous {
            assert_ne!(key, &image.source);
        }
        let (w, h, pixels) = expected(&reference, orientation);
        assert_eq!(
            (image.width, image.height),
            (w, h),
            "orientation={orientation}"
        );
        let max_diff = image
            .pixels
            .iter()
            .zip(&pixels)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        if max_diff > 1 {
            failures.push((orientation, max_diff));
        }
        let matches: Vec<_> = (1..=8)
            .filter(|other| {
                let (rw, rh, p) = expected(&reference, *other);
                rw == image.width && rh == image.height && p == image.pixels
            })
            .collect();
        cache.insert(Arc::clone(&image));
        if let Some(key) = previous {
            assert!(cache.get(&key).is_none(), "CPU 不得复用旧文件修订");
        }
        let hit = cache.get(&image.source).unwrap();
        assert!(Arc::ptr_eq(&hit, &image));
        assert_eq!(cache.byte_cost(), image.byte_cost());
        println!(
            "EXIF orientation={orientation} size={w}x{h} max_channel_diff={max_diff} CPU_hit=true actual_matches={matches:?}"
        );
        previous = Some(image.source.clone());
    }
    for (name, tag) in [
        ("missing.jpg", None),
        ("zero.jpg", Some((3, 0))),
        ("nine.jpg", Some((3, 9))),
        ("wrong-type.jpg", Some((7, 6))),
    ] {
        let image = decode(&fixture.write(name, tag)?)?;
        assert_eq!(image.pixels, reference.pixels, "{name}");
        assert_eq!((image.width, image.height), (96, 64));
    }
    assert!(failures.is_empty(), "EXIF 像素差异：{failures:?}");
    Ok(())
}

use std::time::SystemTime;

/// 确定性合成像素，BGR24 行优先。`seed` 只用于让多个夹具文件的内容互不相同；
/// `seed = 0` 与 PR-02 解码基线探针原先内联的公式逐字节一致。
pub(crate) fn synthetic_bgr(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut bgr = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            bgr.push(((x * 7 + y * 3 + seed) & 0xff) as u8);
            bgr.push(((x * 3 + y * 11 + seed) & 0xff) as u8);
            bgr.push(((x ^ y ^ seed) & 0xff) as u8);
        }
    }
    bgr
}

/// 用 WIC 把 BGR24 像素编码成指定容器格式的文件；调用线程必须已持有 `ComMta`。
/// Release 性能探针共用这条编码路径，不再各自复制一遍 COM 流程。
pub(crate) fn encode_wic_file(
    path: &Path,
    width: u32,
    height: u32,
    bgr: &[u8],
    container: &windows::core::GUID,
) -> Result<()> {
    // SAFETY: 当前测试线程持有 ComMta，所有 COM 对象在函数返回前释放；`bgr` 由
    // synthetic_bgr 生成为 width × height × 3 字节，WritePixels 的高度与跨度与之吻合。
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        let wide = wide_nul(path);
        stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
        let encoder = factory.CreateEncoder(container, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.context("缺少编码 Frame")?;
        frame.Initialize(None)?;
        frame.SetSize(width, height)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WritePixels(height, width * 3, bgr)?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}

/// 使用 WIC 生成 1920×1080 合成 JPEG、PNG 与 BMP，多轮测量 EXIF 与冷解码各阶段耗时。
#[test]
#[ignore = "PR-02 常规图片解码与 EXIF 多轮性能基线探针；使用仓库外 PIXSTRIDE_TEST_ROOT"]
fn release_perf_regular_decode_suite() -> Result<()> {
    use crate::diagnostics::Metric;
    use std::cell::RefCell;

    let _com = ComMta::initialize()?;
    let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!(
            "perf-decode-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
    fs::create_dir_all(&root)?;
    let (w, h) = (1920u32, 1080u32);
    let bgr = synthetic_bgr(w, h, 0);
    let encode_wic =
        |path: &Path, container: &windows::core::GUID| encode_wic_file(path, w, h, &bgr, container);

    let jpg_plain = root.join("sample-1080p.jpg");
    let png_path = root.join("sample-1080p.png");
    let bmp_path = root.join("sample-1080p.bmp");
    encode_wic(&jpg_plain, &GUID_ContainerFormatJpeg)?;
    encode_wic(&png_path, &GUID_ContainerFormatPng)?;
    encode_wic(&bmp_path, &GUID_ContainerFormatBmp)?;

    let raw_jpg = fs::read(&jpg_plain)?;
    let jpg_exif6 = root.join("sample-1080p-exif6.jpg");
    let mut with_exif = raw_jpg[..2].to_vec();
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0".to_vec();
    exif.extend_from_slice(&274u16.to_le_bytes());
    exif.extend_from_slice(&3u16.to_le_bytes());
    exif.extend_from_slice(&1u32.to_le_bytes());
    exif.extend_from_slice(&6u16.to_le_bytes());
    exif.extend_from_slice(&[0; 6]);
    with_exif.extend_from_slice(&[0xff, 0xe1]);
    with_exif.extend_from_slice(&u16::try_from(exif.len() + 2)?.to_be_bytes());
    with_exif.extend_from_slice(&exif);
    with_exif.extend_from_slice(&raw_jpg[2..]);
    fs::write(&jpg_exif6, with_exif)?;

    let emit = |name: &str, samples: &[u128]| {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let min = sorted.first().copied().unwrap_or(0);
        let max = sorted.last().copied().unwrap_or(0);
        let p50 = sorted[(sorted.len() * 50).div_ceil(100).saturating_sub(1)];
        let p95 = sorted[(sorted.len() * 95).div_ceil(100).saturating_sub(1)];
        println!(
            "PERF_METRIC name={name} n={} min_us={min} p50_us={p50} p95_us={p95} max_us={max}",
            sorted.len()
        );
    };

    for (label, path) in [
        ("decode_1080p_jpg_plain", &jpg_plain),
        ("decode_1080p_jpg_exif6", &jpg_exif6),
        ("decode_1080p_png", &png_path),
        ("decode_1080p_bmp", &bmp_path),
    ] {
        let id = SourceIdentity::read(path)?;
        let mut totals = Vec::new();
        let mut exifs = Vec::new();
        let mut copies = Vec::new();
        let mut opens = Vec::new();
        let label_started = Instant::now();
        for round in 0..10 {
            let stages: RefCell<Vec<(Metric, Duration)>> = RefCell::new(Vec::new());
            let decoded = decode_wic(
                path,
                &id,
                ImageBudget::default(),
                |m, d| stages.borrow_mut().push((m, d)),
                || true,
            )?;
            assert!(decoded.pixels.len() == (w * h * 4) as usize);
            for (m, d) in stages.into_inner() {
                match m {
                    Metric::ImageDecodeTotal => totals.push(d.as_micros()),
                    Metric::WicExif => exifs.push(d.as_micros()),
                    Metric::WicCopyPixels => copies.push(d.as_micros()),
                    Metric::WicOpen => opens.push(d.as_micros()),
                    _ => {}
                }
            }
            // 单张极慢路径（如未缓存的 WIC 90° 旋转重解码）在至少两轮后停止，保留真实基线而不卡死测试。
            if round >= 1 && label_started.elapsed() >= Duration::from_secs(3) {
                break;
            }
        }
        emit(&format!("{label}_total"), &totals);
        if !exifs.is_empty() {
            emit(&format!("{label}_exif"), &exifs);
        }
        if !copies.is_empty() {
            emit(&format!("{label}_copy_pixels"), &copies);
        }
        if !opens.is_empty() {
            emit(&format!("{label}_open"), &opens);
        }
    }
    let _ = fs::remove_dir_all(&root);
    Ok(())
}
