//! WebP / ICO / TIFF 与"系统缺组件"路径的确定性回归测试。
//!
//! 夹具全部在测试里逐字节生成（ICO、TIFF），或使用仓库内已声明来源的合成 WebP（tests/fixtures，
//! 144 B 与 288 B，Pillow 12.3.0 生成，内容为本项目原创）。不读取任何用户图片，也不打印绝对路径。

use super::orientation_tests::decode;
use super::{ComMta, is_supported_path};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::{fs, io::Write};

/// 每个用例自己的临时目录，落在 PIXSTRIDE_TEST_ROOT 下，退出即删。
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Self> {
        // 命名与独占创建交给全仓共用的 `scratch_root`：裸墙钟在 100ns 粒度下会让
        // 同 tick 起跑的两条用例拿到同一个目录（`create_dir_all` 不报错，直接共享），
        // 一方清理打到另一方的夹具。pid+tick+seq+独占创建的纪律见 `large::stream`。
        Ok(Self(crate::large::stream::tests::scratch_root(&format!(
            "pixstride-formats-{tag}"
        ))))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png_blob(size: u32, seed: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            pixels.extend_from_slice(&[
                ((x * 9 + seed) & 0xff) as u8,
                ((y * 7 + seed) & 0xff) as u8,
                (((x ^ y) * 5 + seed) & 0xff) as u8,
                255,
            ]);
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .expect("PNG 头写入失败")
        .write_image_data(&pixels)
        .expect("PNG 像素写入失败");
    encoded
}

/// 写出含两种尺寸的 ICO：小尺寸放在目录前面，用来证明主帧选择不是简单取第 0 帧。
fn write_ico(path: &Path, small: u32, large: u32) -> Result<()> {
    let entries = [(small, png_blob(small, 11)), (large, png_blob(large, 200))];
    let mut file = fs::File::create(path)?;
    file.write_all(&0u16.to_le_bytes())?; // 保留
    file.write_all(&1u16.to_le_bytes())?; // 类型 1 = 图标
    file.write_all(&(entries.len() as u16).to_le_bytes())?;
    let directory_size = 6 + 16 * entries.len();
    let mut offset = directory_size as u32;
    for (size, blob) in &entries {
        // 256 在目录里写作 0，这是 ICO 的既有约定，不是本测试的自由发挥。
        let dimension = if *size >= 256 { 0u8 } else { *size as u8 };
        file.write_all(&[dimension, dimension, 0, 0])?;
        file.write_all(&1u16.to_le_bytes())?; // 平面数
        file.write_all(&32u16.to_le_bytes())?; // 位深
        file.write_all(&(blob.len() as u32).to_le_bytes())?;
        file.write_all(&offset.to_le_bytes())?;
        offset += blob.len() as u32;
    }
    for (_, blob) in &entries {
        file.write_all(blob)?;
    }
    Ok(())
}

fn tiff_short(value: u16) -> [u8; 2] {
    value.to_le_bytes()
}

fn tiff_long(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}

/// 每页的种子按页码偏移，两页内容必然不同，"取第 0 页"这条断言才有区分度。
fn tiff_seed(page: usize) -> u32 {
    20 + page as u32 * 61
}

/// 写入端与断言端共用同一份像素公式。抄两遍公式迟早各自漂移，那时测试就不再是判据。
fn tiff_pixel(x: u32, y: u32, seed: u32) -> [u8; 3] {
    let red = (x * 11 + y * 3 + seed) & 0xff;
    let green = (x + y * 17 + seed) & 0xff;
    let blue = ((x * 5) ^ (y * 7) ^ seed) & 0xff;
    [red as u8, green as u8, blue as u8]
}

/// 手写小端无压缩 RGB TIFF。`pages` 传多组尺寸逐页串联 IFD，用于验证多页取首页；
/// `write_pixels` 为 false 时只写头部与 IFD、不落像素，用来构造"声明尺寸超限"这一类
/// 必须在分配前被预算挡住的用例——否则会先把上 GB 数据写进磁盘，测试自己就成了压力源。
fn write_tiff(path: &Path, sizes: &[(u32, u32)], write_pixels: bool) -> Result<()> {
    // 每页布局：[IFD(2 + 12*10 + 4) + BitsPerSample 数组 6 B + 像素]。
    const IFD_BYTES: u32 = 2 + 12 * 10 + 4;
    let mut file = fs::File::create(path)?;
    file.write_all(b"II")?;
    file.write_all(&tiff_short(42))?;
    file.write_all(&tiff_long(8))?; // 首页 IFD 紧跟头部

    let mut cursor: u32 = 8;
    for (page, (width, height)) in sizes.iter().enumerate() {
        let samples_at = cursor + IFD_BYTES;
        let data_at = samples_at + 6;
        let data_len = width * height * 3;
        let payload = if write_pixels { data_len } else { 0 };
        let next_ifd = if page + 1 < sizes.len() {
            data_at + payload
        } else {
            0
        };

        file.write_all(&tiff_short(10))?;
        // 标签必须按编号升序，这是 TIFF 规范的要求；StripOffsets 是 273，284 是 PlanarConfiguration。
        let entries: [(u16, u16, u32, u32); 10] = [
            (256, 4, 1, *width),     // ImageWidth
            (257, 4, 1, *height),    // ImageLength
            (258, 3, 3, samples_at), // BitsPerSample，3 个 SHORT 放在外部
            (259, 3, 1, 1),          // Compression = 无压缩
            (262, 3, 1, 2),          // PhotometricInterpretation = RGB
            (273, 4, 1, data_at),    // StripOffsets
            (277, 3, 1, 3),          // SamplesPerPixel
            (278, 4, 1, *height),    // RowsPerStrip
            (279, 4, 1, data_len),   // StripByteCounts
            (284, 3, 1, 1),          // PlanarConfiguration = 交叠
        ];
        for (tag, field_type, count, value) in entries {
            file.write_all(&tiff_short(tag))?;
            file.write_all(&tiff_short(field_type))?;
            file.write_all(&tiff_long(count))?;
            file.write_all(&tiff_long(value))?;
        }
        file.write_all(&tiff_long(next_ifd))?;
        file.write_all(&tiff_short(8))?;
        file.write_all(&tiff_short(8))?;
        file.write_all(&tiff_short(8))?;

        if !write_pixels {
            break;
        }
        // 每页像素按页码偏移，保证两页内容不同，"取第 0 页"这条断言才有区分度。
        let seed = tiff_seed(page);
        for y in 0..*height {
            for x in 0..*width {
                file.write_all(&tiff_pixel(x, y, seed))?;
            }
        }
        cursor = next_ifd;
    }
    Ok(())
}

#[test]
fn new_format_extensions_are_browsable() {
    for extension in [
        "webp", "WEBP", "apng", "APNG", "ico", "ICO", "cur", "tif", "TIFF", "tiff", "avif", "heic",
        "heif",
    ] {
        let path = PathBuf::from(format!("image.{extension}"));
        assert!(is_supported_path(&path), "{extension} 应可浏览");
    }
    // 旧契约与"看得见但不能解码"的边界都要钉住：文本仍然拒绝。
    for extension in ["jpg", "jpeg", "png", "bmp", "gif"] {
        assert!(is_supported_path(&PathBuf::from(format!("a.{extension}"))));
    }
    for extension in ["txt", "exe", "cr2", "pdf"] {
        assert!(
            !is_supported_path(&PathBuf::from(format!("a.{extension}"))),
            "{extension} 不应进入图片目录"
        );
    }
}

#[test]
fn ico_decodes_the_largest_frame_not_the_first() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("ico")?;
    let path = scratch.path("multi.ico");
    // 16 在前、64 在后：若仍取第 0 帧，宽度会是 16，这条断言就能失败。
    write_ico(&path, 16, 64)?;
    let image = decode(&path)?;
    assert_eq!(
        image.width, 64,
        "ICO 应取面积最大的帧，实际 {}",
        image.width
    );
    assert_eq!(image.height, 64);
    assert_eq!(image.pixels.len(), (64 * 64 * 4) as usize);
    // 图标不透明区域必须是满 Alpha，预乘后仍为 255，避免半透明误判成棋盘可透区。
    assert_eq!(image.pixels[3], 255);
    Ok(())
}

#[test]
fn tiff_single_page_pixels_survive_the_bgra_contract() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("tiff1")?;
    let path = scratch.path("one.tif");
    write_tiff(&path, &[(5, 4)], true)?;
    let image = decode(&path)?;
    assert_eq!((image.width, image.height), (5, 4));
    assert_eq!(image.stride, 5 * 4);
    // 生成公式的第一像素 RGB = (seed, seed, seed)，seed = 20；输出契约是 BGRA 预乘。
    assert_eq!(
        &image.pixels[..4],
        &[20, 20, 20, 255],
        "TIFF 首像素与写入不符"
    );
    // 行末像素应落在正确的行偏移上，stride 或行序错了会在这里露出来。
    let (x, y) = (4u32, 3u32);
    let index = (y * image.stride + x * 4) as usize;
    let [expect_r, expect_g, expect_b] = tiff_pixel(x, y, tiff_seed(0));
    assert_eq!(
        &image.pixels[index..index + 3],
        &[expect_b, expect_g, expect_r],
        "TIFF 右下角像素错位"
    );
    Ok(())
}

#[test]
fn multipage_tiff_uses_the_first_page() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("tifftwo")?;
    let path = scratch.path("two.tif");
    // 第 0 页比第 1 页小，若实现改成"取最大页"，这条就会红。
    write_tiff(&path, &[(4, 3), (9, 2)], true)?;
    let image = decode(&path)?;
    assert_eq!(
        (image.width, image.height),
        (4, 3),
        "多页 TIFF 应取首页，实际 {:?}",
        (image.width, image.height)
    );
    Ok(())
}

#[test]
fn webp_fixtures_decode_and_keep_transparency() -> Result<()> {
    let _com = ComMta::initialize()?;
    let lossy = PathBuf::from("tests/fixtures/formats-webp-lossy-32.webp");
    let lossless = PathBuf::from("tests/fixtures/formats-webp-lossless-alpha-16.webp");
    assert!(lossy.exists(), "缺少合成 WebP 夹具");
    assert!(lossless.exists(), "缺少合成 WebP 透明夹具");

    let opaque = decode(&lossy)?;
    assert_eq!((opaque.width, opaque.height), (32, 32));
    assert_eq!(
        opaque.pixels.iter().skip(3).step_by(4).copied().min(),
        Some(255),
        "有损 WebP 应全程不透明"
    );

    let alpha = decode(&lossless)?;
    assert_eq!((alpha.width, alpha.height), (16, 16));
    let transparent = alpha
        .pixels
        .iter()
        .skip(3)
        .step_by(4)
        .filter(|value| **value == 0)
        .count();
    assert!(
        transparent > 0,
        "无损 WebP 的透明条没有落到 alpha 0，棋盘透区语义无法验证"
    );
    // 预乘契约：alpha 0 的像素三通道必须也是 0，否则混合会把底色算进去。
    for chunk in alpha.pixels.chunks_exact(4) {
        if chunk[3] == 0 {
            assert_eq!(&chunk[..3], &[0, 0, 0], "预乘 Alpha 不一致");
        }
    }
    Ok(())
}

/// 内置 WebP 解码必须在**分配之前**拒绝超预算的图，且拒绝类型可辨（`BudgetRejection`），
/// 而不是先把整幅位图撑出来再报错。这条也是变异判据：绕过 `checked_layout` 它就红。
///
/// 拒绝走一个小 helper 而不是 `expect_err`：变异体解码成功时，`expect_err` 会把整幅
/// `DecodedImage`（32×32×4 = 4096 字节加 Debug 嵌套）打进失败输出，把真正要说的那句话
/// 淹掉。这里只报尺寸与阶段名。
#[test]
fn builtin_webp_budget_rejection_happens_before_allocation() -> Result<()> {
    let _com = ComMta::initialize()?;
    let lossy = PathBuf::from("tests/fixtures/formats-webp-lossy-32.webp");
    let identity = super::SourceIdentity::read(&lossy)?;

    // 只报可读摘要的拒绝断言。
    let reject = |budget: super::ImageBudget, label: &str| {
        let stages = std::cell::RefCell::new(Vec::new());
        let result = super::decode_wic(
            &lossy,
            &identity,
            budget,
            |metric, _| stages.borrow_mut().push(metric),
            || true,
        );
        let stages = stages.into_inner();
        match result {
            Err(error) => {
                assert!(
                    error.is::<super::BudgetRejection>(),
                    "{label}：应是 BudgetRejection，实际 {error:#}"
                );
                (format!("{error:#}"), stages)
            }
            Ok(image) => panic!(
                "{label}：必须被拒，却解码成功 {}×{} stride={} pixels={} 字节，阶段 {stages:?}",
                image.width,
                image.height,
                image.stride,
                image.pixels.len()
            ),
        }
    };

    // 两条拒绝路径（边长、解码字节数）共用同一个内置函数，所以结构判据要在两边都成立；
    // 只在一边断言的话，"另一条路径提前分配了像素"这类缺陷测不出来。
    let cases = [
        (
            super::ImageBudget {
                max_dimension: 16,
                ..super::ImageBudget::default()
            },
            "max_dimension=16",
            "超过单张纹理边长上限",
        ),
        (
            super::ImageBudget {
                max_decoded_bytes: 4,
                ..super::ImageBudget::default()
            },
            "max_decoded_bytes=4",
            "超过当前单图 CPU 预算",
        ),
    ];
    for (budget, label, needle) in cases {
        let (text, stages) = reject(budget, label);
        assert!(
            text.contains(needle),
            "{label}：文案应点名「{needle}」，实际 {text}"
        );

        // 拒绝必须发生在像素分配之前：阶段里不许出现分配/取像素。
        assert!(
            !stages.iter().any(|metric| matches!(
                metric,
                crate::diagnostics::Metric::PixelAllocation
                    | crate::diagnostics::Metric::WicCopyPixels
            )),
            "{label}：拒绝前不该发生像素分配，实际阶段 {stages:?}"
        );

        // 总耗时恰好一条：外层 decode_wic_reserved 已经计了 ImageDecodeTotal，内置函数再计
        // 一次会让同一次解码留下两个"总耗时"样本（这个重复正是变异检验当场暴露出来的）。
        let totals = stages
            .iter()
            .filter(|metric| matches!(metric, crate::diagnostics::Metric::ImageDecodeTotal))
            .count();
        assert_eq!(
            totals, 1,
            "{label}：一次解码应恰好记一条 ImageDecodeTotal，实际 {totals} 条，阶段 {stages:?}"
        );
    }
    Ok(())
}

/// P6 收尾审阅 F1：`.webp` 拦截点必须认容器 magic 而不是只认扩展名。顶着 `.webp` 的 PNG
/// 字节流按 development.md 的政策"按内容解码"，走 WIC 内容嗅探路径解出来；修复前它被
/// 内置解码直接拒签，让本来能看的图退化成报错——这条就是钉住那个回退。
#[test]
fn mislabeled_webp_falls_back_to_content_sniffing() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("liar")?;
    // 最小合法 PNG：69 字节、1×1 不透明红，三段 CRC 由 zlib.crc32 现算——本机与 CI 的
    // WIC 都自带 PNG 解码器（无扩展依赖），回落必然可解。
    let png: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xF7, 0x03, 0x41, 0x43, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let liar = scratch.path("liar.webp");
    fs::write(&liar, &png)?;
    let decoded = decode(&liar).expect("错名 PNG 必须按内容解出来，而不是被 .webp 拦截点拒签");
    assert_eq!(
        (decoded.width, decoded.height),
        (1, 1),
        "解出的必须是那张 1×1"
    );
    // 回落成立的反证：真 RIFF/WEBP 容器仍走内置路径（无 WIC 对象），由
    // all_ten_webp_fixtures_decode_without_touching_wic 钉住；这里只验"错名不再误杀"。
    Ok(())
}

#[test]
fn undecodable_or_missing_codec_files_report_readable_chinese() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("bad")?;
    // 扩展名可浏览但内容不是任何 WIC 认识的容器：必须报错而不是 panic，也不能猜是缺组件。
    let fake_avif = scratch.path("broken.avif");
    fs::write(&fake_avif, b"not a real avif file at all")?;
    let error = decode(&fake_avif).expect_err("损坏的 AVIF 必须解码失败");
    let text = format!("{error:#}");
    assert!(text.contains("HRESULT"), "错误信息应保留原始码：{text}");
    assert!(
        text.chars()
            .any(|ch| ch as u32 >= 0x4e00 && ch as u32 <= 0x9fff),
        "错误信息应含中文说明：{text}"
    );

    // 空文件与只有一半的 WebP 同样只能失败，不能返回半张图。
    let empty = scratch.path("empty.webp");
    fs::write(&empty, b"")?;
    assert!(decode(&empty).is_err(), "空文件不应解码成功");
    let truncated = scratch.path("trunc.webp");
    fs::write(&truncated, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
    assert!(decode(&truncated).is_err(), "截断 WebP 不应解码成功");
    Ok(())
}

#[test]
fn declared_oversize_tiff_is_rejected_without_allocating() -> Result<()> {
    let _com = ComMta::initialize()?;
    let scratch = Scratch::new("huge")?;
    let path = scratch.path("huge.tif");
    // 只声明超大尺寸、不写像素：预算必须在分配前挡住，不能先分配 2.3 GB。
    write_tiff(&path, &[(20000, 20000)], false)?;
    let error = decode(&path).expect_err("超过 16384 边长的 TIFF 必须被拒");
    let text = format!("{error:#}");
    assert!(
        text.contains("预算") || text.contains("尺寸") || text.contains("HRESULT"),
        "超大 TIFF 的提示应能指向原因：{text}"
    );
    Ok(())
}

/// 同 tick 起跑的用例各得独占目录：32 线程栅栏同刻放行调 `Scratch::new`，路径两两不同。
/// 判据先于修复演示过——本用例配旧裸墙钟公式（`create_dir_all`）会撞出共享目录（变异记录见提交说明）。
#[test]
fn scratch_dirs_are_exclusive_under_one_clock_tick() {
    const THREADS: usize = 32;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                Scratch::new("race").map(|scratch| scratch.0.clone())
            })
        })
        .collect();
    let paths: Vec<PathBuf> = handles
        .into_iter()
        .map(|h| h.join().unwrap().unwrap())
        .collect();
    let distinct: std::collections::HashSet<&PathBuf> = paths.iter().collect();
    assert_eq!(
        distinct.len(),
        paths.len(),
        "{} 个同刻申请的 Scratch 里出现共享目录",
        paths.len()
    );
}
