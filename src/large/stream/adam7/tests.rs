//! 用 png 的整幅读取结果核对扫描行、缓存像素和粗览采样。

use super::*;
use crate::large::{
    cache::{self, CacheBudget, OverBudget},
    progress::Stage,
    stream::{self, StreamBudget, tests::root},
};
use flate2::{Compression, write::ZlibEncoder};
use png::{BitDepth, ColorType};
use std::{
    path::Path,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
};

fn write_fixture(path: &Path, info: png::Info<'_>) -> Result<()> {
    let pattern = [
        b"16462646",
        b"77777777",
        b"56565656",
        b"77777777",
        b"36463646",
        b"77777777",
        b"56565656",
        b"77777777",
    ];
    let mut deflate = ZlibEncoder::new(Vec::new(), Compression::fast());
    for pass in 1..=if info.interlaced { 7 } else { 1 } {
        for y in 0..info.height {
            let xs = (0..info.width).filter(|&x| {
                !info.interlaced || pattern[y as usize % 8][x as usize % 8] == b'0' + pass
            });
            let mut row = vec![0]; // 测试夹具使用 PNG 的 None 滤波。
            for (i, x) in xs.enumerate() {
                let n = x * 173 + y * 431;
                match info.color_type {
                    ColorType::Indexed => {
                        let entry = ((x + y) % 4) as u8;
                        if i % 4 == 0 {
                            row.push(0);
                        }
                        *row.last_mut().unwrap() |= entry << (6 - 2 * (i % 4));
                    }
                    ColorType::Grayscale => {
                        let value: u16 = if n == 0 {
                            0x1234
                        } else {
                            0x1200 | (n & 255) as u16
                        };
                        row.extend_from_slice(&value.to_be_bytes());
                    }
                    ColorType::Rgba => {
                        for value in [n * 11, n * 19, n * 29, n * 31] {
                            row.extend_from_slice(&(value as u16).to_be_bytes());
                        }
                    }
                    _ => unreachable!(),
                }
            }
            if row.len() > 1 {
                deflate.write_all(&row)?;
            }
        }
    }
    let mut writer = png::Encoder::with_info(File::create(path)?, info)?.write_header()?;
    writer.write_chunk(png::chunk::IDAT, &deflate.finish()?)?;
    writer.finish()?;
    Ok(())
}

fn reference(path: &Path) -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut raw = vec![0; reader.output_buffer_size().context("参考输出过大")?];
    let output = reader.next_frame(&mut raw)?;
    let mut bgra = Vec::new();
    for pixel in raw[..output.buffer_size()].chunks_exact(output.color_type.samples()) {
        let (r, g, b, a) = match pixel {
            [gray, a] => (*gray, *gray, *gray, *a),
            [r, g, b, a] => (*r, *g, *b, *a),
            _ => panic!("参考输出缺少 alpha"),
        };
        let premultiply = |v| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
        bgra.extend_from_slice(&[premultiply(b), premultiply(g), premultiply(r), a]);
    }
    Ok(bgra)
}

#[test]
fn sixteen_bit_and_adam7_match_png_full_decode() -> Result<()> {
    let dir = root("png-pixel-parity");
    let path = dir.join("image.png");
    let scratch = dir.join("adam7.tmp");
    let mut pixels = 0;
    for (width, height, color_type, interlaced) in [
        (257, 79, ColorType::Rgba, false),
        (251, 77, ColorType::Grayscale, false),
        (257, 81, ColorType::Rgba, true),
        (1, 19, ColorType::Rgba, true),
        (23, 1, ColorType::Rgba, true),
        (1, 1, ColorType::Rgba, true),
        (15, 17, ColorType::Indexed, true),
        (21, 18, ColorType::Grayscale, true),
    ] {
        let mut info = png::Info::with_size(width, height);
        info.color_type = color_type;
        info.interlaced = interlaced;
        info.bit_depth = if color_type == ColorType::Indexed {
            BitDepth::Two
        } else {
            BitDepth::Sixteen
        };
        if color_type == ColorType::Indexed {
            info.palette = Some(vec![0, 0, 0, 90, 140, 200, 255, 50, 90, 90, 255, 50].into());
            info.trns = Some(vec![0, 32, 128, 255].into());
        }
        if color_type == ColorType::Grayscale {
            info.trns = Some(vec![0x12, 0x34].into());
        }
        write_fixture(&path, info)?;
        let expected = reference(&path)?;
        let (_, bytes) = stream::inspect_for_cache(&path, None)?;
        let staging = interlaced.then_some(Adam7Staging {
            path: &scratch,
            bytes,
        });
        let mut rows = 0;
        let stride = width as usize * 4;
        stream::reset_pixel_allocations();
        let report = stream::scan_with_staging(
            &path,
            None,
            StreamBudget::default(),
            staging,
            || true,
            |row, _| {
                if let ScanRow::Complete(y, row) = row {
                    assert_eq!(y, rows);
                    assert_eq!(
                        row,
                        &expected[y as usize * stride..][..stride],
                        "行 {y} / {width}×{height}"
                    );
                    rows += 1;
                }
                Ok(())
            },
        )?;
        assert_eq!(rows, height);
        let (_, allocated) = stream::pixel_allocations();
        assert!(allocated > 0 && allocated <= report.owned_row_bytes);
        if interlaced {
            assert!(allocated <= 3 * stride);
        }
        assert!(!scratch.exists());
        pixels += u64::from(width) * u64::from(height);
    }
    println!("PNG 行扫描，逐像素比较 {pixels} 个像素");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn adam7_cache_matches_pixels_publishes_early_and_charges_staging() -> Result<()> {
    let dir = root("adam7-cache");
    let path = dir.join("image.png");
    let cache_root = dir.join("tiles");
    let width = crate::image::ImageBudget::default().max_dimension + 1;
    let height = 53;
    let mut info = png::Info::with_size(width, height);
    info.color_type = ColorType::Rgba;
    info.bit_depth = BitDepth::Sixteen;
    info.interlaced = true;
    write_fixture(&path, info)?;
    let expected = reference(&path)?;
    let (size, staging) = stream::inspect_for_cache(&path, None)?;
    let rows_done = Arc::new(AtomicBool::new(false));
    let preview_early = Arc::new(AtomicBool::new(false));
    let sink = {
        let rows_done = Arc::clone(&rows_done);
        let preview_early = Arc::clone(&preview_early);
        let expected = &expected;
        Box::new(move |frame: Arc<crate::large::overview::OverviewFrame>| {
            preview_early.fetch_or(!rows_done.load(Ordering::Relaxed), Ordering::Relaxed);
            for (i, pixel) in frame.bytes.as_chunks::<4>().0.iter().enumerate() {
                let x = (i % frame.width as usize) * frame.factor as usize;
                let y = (i / frame.width as usize) * frame.factor as usize;
                let offset = (y * width as usize + x) * 4;
                assert_eq!(pixel, &expected[offset..offset + 4]);
            }
            true
        })
    };
    let budget = CacheBudget::default();
    let (cache, report) = cache::build_or_open_with_overview(
        (&path, None),
        &cache_root,
        budget,
        || true,
        |stage| {
            if let Stage::Scanning { rows, .. } = stage {
                rows_done.fetch_or(rows > 0, Ordering::Relaxed);
            }
        },
        sink,
    )?;
    assert!(preview_early.load(Ordering::Relaxed));
    assert!(report.preview_publishes >= 2);
    let scan = report.scan.context("应执行冷构建")?;
    assert_eq!(scan.rows, height);
    assert!(scan.owned_row_bytes <= width as usize * 12);
    assert!(!cache.directory.join("adam7.tmp").exists());
    for tile in cache.plan.tiles.iter().filter(|t| t.level == 0) {
        let id = cache.plan.tile_id(0, tile.x, tile.y).unwrap();
        let actual = cache.read_tile(id)?;
        for y in 0..tile.height as usize {
            let at = ((y + 1) * actual.width as usize + 1) * 4;
            let count = tile.width as usize * 4;
            let source = ((tile.y * cache.plan.edge + y as u32) * width + tile.x * cache.plan.edge)
                as usize
                * 4;
            assert_eq!(
                &actual.bytes[at..at + count],
                &expected[source..source + count]
            );
        }
    }
    let published = std::fs::metadata(cache.directory.join("pixels.bin"))?.len()
        + std::fs::metadata(cache.directory.join("index.bin"))?.len();
    let (warm, report) = cache::build_or_open(&path, &cache_root, budget, || true)?;
    assert!(report.cache_hit);
    drop((warm, cache));
    let mut low_budget = budget;
    low_budget.disk_bytes = published;
    let denied_root = dir.join("limited");
    let error = cache::build_or_open(&path, &denied_root, low_budget, || true)
        .err()
        .context("暂存未计入磁盘预算")?;
    assert!(error.is::<OverBudget>());

    let cancelled_root = dir.join("cancelled");
    let keep_going = AtomicBool::new(true);
    let error = cache::build_or_open_with_overview(
        (&path, None),
        &cancelled_root,
        budget,
        || keep_going.load(Ordering::Relaxed),
        |_| {},
        Box::new(|_| {
            keep_going.store(false, Ordering::Relaxed);
            false
        }),
    )
    .err()
    .context("应在粗览后取消")?;
    assert!(error.to_string().contains("已取消"));
    for entry in std::fs::read_dir(&cancelled_root)? {
        assert_eq!(entry?.file_name(), "builder.lock");
    }
    println!(
        "Adam7 缓存 {}×{}，对照 {} 个像素，扫描行缓冲 {} 字节，暂存上限 {staging} 字节",
        size.width,
        size.height,
        u64::from(width) * u64::from(height),
        scan.owned_row_bytes
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
