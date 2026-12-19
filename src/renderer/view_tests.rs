//! 回读正式绘制的 Render Target；独立按屏幕像素中心计算双线性采样、预乘混合与屏幕空间棋盘背景。
use super::*;
use crate::image::{
    ComMta,
    animation::{
        AnimationWorker, Phase, Request, RestoreBackground, fixture,
        tests::{next, stop, wait_state},
    },
    gif_tests::{Directory, decode},
    memory::CpuMemory,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: 本线程创建隐藏窗口；Renderer 和所有 GPU 引用先于 guard 析构。
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

#[test]
#[ignore = "Windows Release：回读无图片启动时的实际画布"]
fn release_empty_startup_gpu_pixels() -> Result<()> {
    // SAFETY: 系统 STATIC 类无外部指针；窗口由本线程创建并保持隐藏，且晚于 Renderer 析构。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("empty startup"),
            windows::Win32::UI::WindowsAndMessaging::WS_POPUP,
            0,
            0,
            128,
            96,
            None,
            None,
            None,
            None,
        )
    }?);
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(128, 96);
    let renderer = Renderer::new(window.0, &shared, Instant::now())?;
    renderer.draw_content(&shared.current_snapshot())?;
    let pixels = renderer.target_pixels()?;
    assert_eq!(pixels.len(), 128 * 96 * 4);
    let mut light_pixels = 0;
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let x = index % 128;
        let y = index / 128;
        let gray = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
        assert_eq!(*pixel, [gray, gray, gray, 255], "空窗像素 ({x}, {y})");
        light_pixels += usize::from(gray == crate::checker::CHECKER_LIGHT_BYTE);
    }
    assert!(light_pixels > 0 && light_pixels < pixels.len() / 4);
    println!(
        "EMPTY_STARTUP pixels={} light_pixels={light_pixels}",
        pixels.len() / 4
    );
    Ok(())
}

#[test]
#[ignore = "Windows Release：过期帧取消后保留已取得的 DXGI 准入，工作通知仍优先"]
fn release_frame_admission_survives_stale_selection() -> Result<()> {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{CreateEventW, SetEvent, WaitForSingleObject},
    };
    // SAFETY: 系统 STATIC 类，无外部指针；当前线程拥有 HWND 并在 Renderer 后销毁。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("frame admission"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            128,
            96,
            None,
            None,
            None,
            None,
        )
    }?);
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(128, 96);
    let mut r = Renderer::new(window.0, &shared, Instant::now())?;
    r.resize_resources(128, 96, false, &shared)?;
    // 显式拿走一次真实帧就绪通知；模拟该通知对应的候选在提交前过期。
    // SAFETY: Renderer 保活 DXGI 句柄；测试等待期限不改变正式无限等待策略。
    // 句柄随交换链一起变成 `Option`（设备丢失重建要先释放旧链），这里取出来就是同一条链的句柄。
    let latency = r
        .frame_latency_handle
        .expect("测试前提：正式出帧路径必须持有帧延迟句柄");
    assert_eq!(unsafe { WaitForSingleObject(latency, 5000) }, WAIT_OBJECT_0);
    // SAFETY: 同一存活句柄立即再次探测；未 Present，验证通知确已被消费而非始终置位。
    assert_eq!(
        unsafe { WaitForSingleObject(latency, 0) },
        windows::Win32::Foundation::WAIT_TIMEOUT
    );
    r.frame_available = true;
    shared.set_image_generation(1);
    shared.set_image_generation(2);
    assert!(!shared.can_present_image_generation(1));
    // 无后续通知的确定性替身：新选择不能依赖另一次 DXGI 事件才能提交。
    // SAFETY: 此事件只由本测试使用，直到恢复 Renderer 句柄后才关闭。
    let unsignaled = unsafe { CreateEventW(None, false, false, None) }?;
    let real = r.frame_latency_handle.replace(unsignaled);
    let result = (|| -> Result<()> {
        assert_eq!(r.wait_for_work(&shared, true)?, WaitResult::Work);
        let _ = shared.take_pending();
        assert_eq!(r.wait_for_work(&shared, true)?, WaitResult::FrameReady);
        assert!(r.frame_available);
        r.draw(&shared.current_snapshot(), &shared)?;
        assert!(!r.frame_available, "一次 Present 消费一次准入");
        r.frame_available = true;
        // SAFETY: 唤醒句柄由 _wake 持有；显式工作事件必须优先于已取得的准入。
        unsafe { SetEvent(HANDLE(shared.wake_event() as _)) }?;
        assert_eq!(r.wait_for_work(&shared, false)?, WaitResult::Work);
        Ok(())
    })();
    r.frame_latency_handle = real;
    // SAFETY: Renderer 不再引用替身，当前线程是其唯一所有者。
    unsafe { CloseHandle(unsignaled) }?;
    result?;
    println!(
        "FRAME admission stale_skipped=true next_selection_ready=true work_priority=true idle_polling=false"
    );
    Ok(())
}

// `compare` 按屏幕像素中心独立复算一遍应有颜色：图像矩形之外必须逐位等于棋盘，矩形之内按预乘混合给容差。
fn compare(
    actual: &[u8],
    pixels: &[u8],
    size: (u32, u32),
    client: (u32, u32),
    scale: f64,
    offset: (f64, f64),
    cell_px: u32,
) -> CheckerStats {
    // 参考公式不调用 ViewTransform，也不读取 GPU 常量作为预期；scale/offset 由用例表手写给出，
    // 只用于算图像矩形在哪。背景是 `crate::checker` 的 CPU 棋盘：与 `PSChecker` 同公式、同 f32
    // 量化，只取决于屏幕像素坐标与当前显示器的棋盘格宽，因此 `offset` 根本不进背景的期望值。
    let mut stats = CheckerStats::default();
    for y in 0..client.1 {
        for x in 0..client.0 {
            let u = (f64::from(x) + 0.5 - offset.0) / scale;
            let v = (f64::from(y) + 0.5 - offset.1) / scale;
            let mut sample = [0.0; 4];
            let inside = u >= 0.0 && v >= 0.0 && u < f64::from(size.0) && v < f64::from(size.1);
            // 背景按屏幕像素中心取格。图像矩形之外没有任何混合，回读必须与棋盘逐位相同；
            // 兜底清屏色只有暗格，因此亮格出现即证明背景 quad 真的画上了。
            let byte = crate::checker::byte_at_cell(x as f32 + 0.5, y as f32 + 0.5, cell_px);
            if !inside {
                let pixel = &actual[((y * client.0 + x) * 4) as usize..][..4];
                assert_eq!(
                    pixel,
                    &[byte, byte, byte, 255][..],
                    "棋盘背景逐位不符 pixel=({x},{y}) scale={scale} offset={offset:?}",
                );
                stats.background += 1;
                stats.light += usize::from(byte == crate::checker::CHECKER_LIGHT_BYTE);
                continue;
            }
            let tx = u - 0.5;
            let ty = v - 0.5;
            let fx = tx - tx.floor();
            let fy = ty - ty.floor();
            for (dy, wy) in [(0, 1.0 - fy), (1, fy)] {
                for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
                    let sx = (tx.floor() as i64 + dx).clamp(0, i64::from(size.0) - 1) as usize;
                    let sy = (ty.floor() as i64 + dy).clamp(0, i64::from(size.1) - 1) as usize;
                    let p = &pixels[(sy * size.0 as usize + sx) * 4..][..4];
                    for (c, source) in [2, 1, 0, 3].into_iter().enumerate() {
                        sample[c] += f64::from(p[source]) / 255.0 * wx * wy;
                    }
                }
            }
            // 预乘 alpha 与棋盘混合；棋盘三通道相同，Alpha 恒为 1。
            let level = f64::from(byte) / 255.0;
            let pixel = &actual[((y * client.0 + x) * 4) as usize..][..4];
            if sample[3] == 0.0 {
                // 全透明源像素（GIF 画布恢复区、透明 poster）不参与混合，回读必须逐位等于棋盘。
                assert_eq!(
                    pixel,
                    &[byte, byte, byte, 255][..],
                    "透明像素没有露出棋盘 pixel=({x},{y}) scale={scale} offset={offset:?}",
                );
                stats.background += 1;
                stats.light += usize::from(byte == crate::checker::CHECKER_LIGHT_BYTE);
                continue;
            }
            for c in 0..3 {
                let expected = ((sample[c] + level * (1.0 - sample[3])) * 255.0).round() as i32;
                // 8-bit UNORM 量化与硬件双线性系数允许最多两个通道单位；坐标错误不能靠放宽容差通过。
                assert!(
                    (i32::from(pixel[c]) - expected).abs() <= 2,
                    "pixel=({x},{y}) channel={c} actual={pixel:?} expected={expected} sample={sample:?} scale={scale} offset={offset:?}",
                );
            }
            // 背景 alpha 恒为 1，预乘混合后仍然不透明；沿用原来的两通道容差。
            assert!(
                (i32::from(pixel[3]) - 255).abs() <= 2,
                "pixel=({x},{y}) alpha actual={pixel:?} scale={scale} offset={offset:?}",
            );
        }
    }
    stats
}

/// `compare` 顺带统计的棋盘证据：逐位命中的背景像素数，以及其中落在亮格上的数量。
#[derive(Clone, Copy, Default)]
struct CheckerStats {
    background: usize,
    light: usize,
}

impl CheckerStats {
    fn absorb(&mut self, other: Self) {
        self.background += other.background;
        self.light += other.light;
    }
}

#[test]
#[ignore = "Windows Release：双页对开逐像素回读与共享纹理预算"]
fn release_spread_gpu_pixels() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let image = |id: u8, width: u32, height: u32| -> Result<Arc<DecodedImage>> {
        let path = dir.0.join(format!("spread-{id}.bmp"));
        std::fs::write(&path, [id])?;
        let mut pixels = vec![0; (width * height * 4) as usize];
        if id < 2 {
            for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = index as u32 % width;
                let y = index as u32 / width;
                let check = if (x / 3 + y / 2).is_multiple_of(2) {
                    64
                } else {
                    192
                };
                pixel.copy_from_slice(&[check, x as u8 + id * 100, y as u8 + 70, 255]);
            }
        }
        Ok(Arc::new(DecodedImage {
            source: SourceIdentity::read(&path)?,
            width,
            height,
            stride: width * 4,
            pixels,
            format: PixelFormat::Bgra8Premultiplied,
            animation_poster: None,
            _charge: None,
        }))
    };
    let first = image(0, 24, 48)?;
    let second = image(1, 16, 24)?;
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(240, 144);
    shared.set_image_generation(1);
    // SAFETY: 系统 STATIC 类不接收外部指针，本线程保持窗口隐藏，Renderer 在窗口之前析构。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("spread"),
            windows::Win32::UI::WindowsAndMessaging::WS_POPUP,
            0,
            0,
            240,
            144,
            None,
            None,
            None,
            None,
        )
    }?);
    let mut r = Renderer::new(window.0, &shared, Instant::now())?;
    // 单页模式先填满 256 MiB，再放入两页。切换模式时即使两页都命中缓存，也必须先淘汰。
    for id in 2..6 {
        r.upload_image(image(id, 4096, 4096)?, false, &shared)?;
    }
    r.upload_image(first.clone(), true, &shared)?;
    r.selection_generation = Some(1);
    r.upload_image(second.clone(), false, &shared)?;
    let primary_srv = r.image_cache[&first.source].0.as_raw();
    let companion_srv = r.image_cache[&second.source].0.as_raw();
    const LIMIT: u64 = 256 * 1024 * 1024;
    assert!(r.gpu_cache_bytes > LIMIT);
    let mut s = shared.current_snapshot();
    s.nearest = true;
    s.spread_enabled = true;
    r.sync_spread_cache(&s, &shared);
    let mut peak = r.gpu_cache_bytes;
    assert!(peak <= LIMIT);
    s.companion_image = Some(second.source.clone());
    r.selection_generation = Some(0);
    r.upload_companion(1, second.clone(), &s, &shared)?;
    assert!(
        r.current_companion.is_none(),
        "主图仍属上一代时不能绑定副页"
    );
    r.upload_companion(0, second.clone(), &s, &shared)?;
    assert!(r.current_companion.is_none(), "过期副页不能绑定");
    r.selection_generation = Some(1);
    r.upload_companion(1, first.clone(), &s, &shared)?;
    assert!(r.current_companion.is_none(), "键与快照不符时不能绑定");
    r.upload_companion(1, second.clone(), &s, &shared)?;
    // 一轮以上的预载让主副页排到最旧的两个位置，两者都不得被淘汰。
    for id in 6..11 {
        r.upload_image(image(id, 4096, 4096)?, false, &shared)?;
        let actual_bytes: u64 = r
            .image_cache
            .values()
            .map(|(_, _, w, h, _)| u64::from(*w) * u64::from(*h) * 4)
            .sum();
        assert_eq!(r.gpu_cache_bytes, actual_bytes);
        peak = peak.max(actual_bytes);
        assert!(peak <= LIMIT);
        assert_eq!(r.image_cache[&first.source].0.as_raw(), primary_srv);
        assert_eq!(r.image_cache[&second.source].0.as_raw(), companion_srv);
    }
    let mut checked = 0usize;
    for rtl in [false, true] {
        s.spread_rtl = rtl;
        // 独立给定显示倍率与左上角，不从 ViewTransform 或着色器常量反推期望。
        // 逻辑高度 48，第一页宽 24，第二页放大一倍后宽 32。最后一组只显示右页。
        for (mode, zoom, pan, gap, rotate, scale, origin) in [
            (ViewMode::Fit, 1.0, (0.0, 0.0), 4, false, 3.0, (30.0, 0.0)),
            (
                ViewMode::FitWidth,
                1.0,
                (0.0, 0.0),
                4,
                false,
                4.0,
                (0.0, -24.0),
            ),
            (
                ViewMode::NativePixels,
                2.0,
                (17.0, -13.0),
                0,
                false,
                2.0,
                (81.0, 11.0),
            ),
            (
                ViewMode::NativePixels,
                2.0,
                (-7.0, 11.0),
                4,
                true,
                2.0,
                (65.0, 23.0),
            ),
            (
                ViewMode::FitWidth,
                2.0,
                (-180.0, 16.0),
                4,
                false,
                8.0,
                (-300.0, -104.0),
            ),
        ] {
            (s.view_mode, s.zoom, s.pan) = (mode, zoom, pan);
            s.spread_gap_px = gap as f32;
            s.orientation = if rotate {
                ViewOrientation::ROTATE_90
            } else {
                ViewOrientation::IDENTITY
            };
            r.draw_content(&s)?;
            let pixels = r.target_pixels()?;
            assert_eq!(pixels.len(), 240 * 144 * 4);
            for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let x = (index % 240) as f64 + 0.5;
                let y = (index / 240) as f64 + 0.5;
                let u = (x - origin.0) / scale;
                let v = (y - origin.1) / scale;
                let (u, v) = if rotate { (v, 48.0 - u) } else { (u, v) };
                let first_x = if rtl { 32.0 + f64::from(gap) } else { 0.0 };
                let second_x = if rtl { 0.0 } else { 24.0 + f64::from(gap) };
                let page = if (first_x..first_x + 24.0).contains(&u) {
                    Some((&first, u - first_x, v))
                } else if (second_x..second_x + 32.0).contains(&u) {
                    Some((&second, (u - second_x) / 2.0, v / 2.0))
                } else {
                    None
                };
                let expected =
                    if let Some((page, tx, ty)) = page.filter(|_| (0.0..48.0).contains(&v)) {
                        let start = (ty as usize * page.width as usize + tx as usize) * 4;
                        let p = &page.pixels[start..start + 4];
                        [p[2], p[1], p[0], p[3]]
                    } else {
                        let b = crate::checker::byte_at_cell(x as f32, y as f32, s.checker_cell_px);
                        [b, b, b, 255]
                    };
                assert_eq!(
                    *pixel, expected,
                    "({x},{y}) {mode:?} zoom={zoom} rtl={rtl} rotate={rotate}"
                );
                checked += 1;
            }
        }
    }
    r.evict_gpu_cache_for(LIMIT);
    assert_eq!(r.image_cache.len(), 2);
    s.companion_image = None;
    r.sync_spread_cache(&s, &shared);
    r.evict_gpu_cache_for(LIMIT);
    assert_eq!(r.image_cache.len(), 1);
    assert_eq!(r.image_cache[&first.source].0.as_raw(), primary_srv);
    // 用仅够容纳主图的额度重现两张大图不能共存的边界。相同的纹理作为副页应被拒，
    // 作为下一页主图却必须成功替换原图，否则用户无法翻过这一页。
    r.gpu_cache_budget = first.pixels.len() as u64;
    s.companion_image = Some(second.source.clone());
    r.upload_companion(1, second.clone(), &s, &shared)?;
    assert!(r.current_companion.is_none());
    assert_eq!(r.current_image.as_ref(), Some(&first.source));
    assert!(!r.image_cache.contains_key(&second.source));
    r.upload_image(second.clone(), true, &shared)?;
    assert_eq!(r.current_image.as_ref(), Some(&second.source));
    assert!(!r.image_cache.contains_key(&first.source));
    s.companion_image = None;
    s.spread_enabled = false;
    r.sync_spread_cache(&s, &shared);
    assert_eq!(r.gpu_cache_budget, ImageBudget::default().gpu_cache_bytes);
    println!("SPREAD pixels={checked} cache_peak_bytes={peak} limit_bytes={LIMIT}");
    Ok(())
}

#[test]
#[ignore = "Windows Release：普通/动画实际 Quad 几何、透明混合与缓存回读"]
fn release_view_transform_gpu_pixels() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("owned-layout.bmp");
    std::fs::write(&path, b"owned-gpu-fixture")?;
    let mut pixels = Vec::new();
    for y in 0..6 {
        for x in 0..8 {
            let a = [64u8, 128, 255][(x + y) % 3];
            pixels.extend_from_slice(&[(x * 7) as u8, (y * 9) as u8, (x + y) as u8 * 5, a]);
        }
    }
    let image = Arc::new(DecodedImage {
        source: SourceIdentity::read(&path)?,
        width: 8,
        height: 6,
        stride: 32,
        format: PixelFormat::Bgra8Premultiplied,
        pixels,
        animation_poster: None,
        _charge: None,
    });
    let (shared, _wake) = crate::app::tests::test_shared()?;
    // SAFETY: STATIC 为系统类，隐藏窗口由当前线程创建，guard 在 Renderer 之后释放。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Pixstride view geometry"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            128,
            96,
            None,
            None,
            None,
            None,
        )
    }?);
    let mut r = Renderer::new(window.0, &shared, Instant::now())?;
    shared.set_image_generation(1);
    r.upload_image(Arc::clone(&image), true, &shared)?;
    r.selection_generation = Some(1);
    shared.activate_view(1, (8, 6), ViewOrientation::IDENTITY);
    let srv = r.image_cache[&image.source].0.as_raw();
    let uploads = shared.metrics_report();
    let mut checked = 0usize;
    let mut checker = CheckerStats::default();
    // 首次绑定使用 Swap Chain 的 HWND 初始尺寸；下一次 ResizeBuffers 才明确指定
    // 本专项的客户区。回读必须按资源真实行宽读取，不能把窗口初始行宽当成测试行宽。
    r.resize_resources(1, 1, false, &shared)?;
    for (client, mode, zoom, pan, scale, offset) in [
        ((64, 48), ViewMode::Fit, 1.0, (0.0, 0.0), 8.0, (0.0, 0.0)),
        (
            (17, 13),
            ViewMode::NativePixels,
            1.0,
            (0.0, 0.0),
            1.0,
            (4.0, 3.0),
        ),
        (
            (17, 13),
            ViewMode::NativePixels,
            2.0,
            (-3.0, 2.0),
            2.0,
            (-3.0, 2.0),
        ),
        (
            (17, 13),
            ViewMode::Fit,
            1.5,
            (3.0, -2.0),
            3.1875,
            (-1.25, -5.0625),
        ),
        (
            (31, 23),
            ViewMode::NativePixels,
            0.5,
            (0.25, -0.75),
            0.5,
            (13.25, 8.75),
        ),
        (
            (17, 13),
            ViewMode::Fit,
            1.0,
            (1e9, -1e9),
            2.125,
            (1e9, -1e9 + 0.125),
        ),
    ] {
        r.resize_resources(client.0, client.1, false, &shared)?;
        let mut s = shared.current_snapshot();
        (s.width, s.height, s.view_mode, s.zoom, s.pan) = (client.0, client.1, mode, zoom, pan);
        r.draw_content(&s)?;
        let actual = r.target_pixels()?;
        assert_eq!(actual.len(), client.0 as usize * client.1 as usize * 4);
        let stats = compare(
            &actual,
            &image.pixels,
            (8, 6),
            client,
            scale,
            offset,
            s.checker_cell_px,
        );
        checker.absorb(stats);
        assert_eq!(r.image_cache[&image.source].0.as_raw(), srv);
        assert_eq!(r.gpu_cache_bytes, 8 * 6 * 4);
        checked += (client.0 * client.1) as usize;
    }
    assert_eq!(
        shared.metrics_report(),
        uploads,
        "仅几何绘制不新增解码、纹理上传或计时器计数"
    );

    let gif = dir.0.join("animated.gif");
    fixture::write(&gif, [4, 3], &fixture::sample(), Some(1))?;
    let poster = Arc::new(decode(&gif)?);
    shared.set_image_generation(2);
    r.upload_image(Arc::clone(&poster), true, &shared)?;
    r.selection_generation = Some(2);
    shared.activate_view(2, (4, 3), ViewOrientation::IDENTITY);
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path: gif,
        selection_generation: 2,
        passes: std::num::NonZeroU32::new(2),
        background: RestoreBackground::Transparent,
    })?;
    r.resize_resources(20, 16, false, &shared)?;
    let mut s = shared.current_snapshot();
    (s.width, s.height, s.view_mode, s.zoom, s.pan) =
        (20, 16, ViewMode::NativePixels, 3.0, (1.0, -2.0));
    for ordinal in 0..10 {
        let frame = next(&worker, key)?;
        r.animation_gpu.upload(
            &r.device,
            &r.context,
            &frame,
            &poster.source,
            r.gpu_cache_bytes,
            r.gpu_cache_budget,
        )?;
        drop(frame);
        r.draw_content(&s)?;
        let mut expected = fixture::oracle()[ordinal % 5].clone();
        for pixel in expected.as_chunks_mut::<4>().0 {
            if *pixel == [0, 0, 0, 255] {
                pixel.fill(0);
            }
        }
        let stats = compare(
            &r.target_pixels()?,
            &expected,
            (4, 3),
            (20, 16),
            3.0,
            (5.0, 1.0),
            s.checker_cell_px,
        );
        checker.absorb(stats);
        assert_eq!(shared.image_generation(), 2);
        assert_eq!(s.pan, (1.0, -2.0));
        checked += 320;
    }
    wait_state(&worker, |s| s.phase == Phase::Completed);
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    assert_eq!(worker.snapshot().credits, 0);
    // 这里不断言两档灰同时出现：多数用例的视口比一格还小，单一色也符合参考公式。
    // 但要知道这一行的判别力有多弱：棋盘锚定到屏幕空间之后，本探针的背景像素实测全落在暗格
    // （checker_light_cells=0），而暗格恰好等于清屏色，所以只看这一行无法区分“画上去了”与
    // “只有 ClearRenderTargetView”。“背景 quad 确实画上了”由三条逐像素证据支撑：
    // `release_checker_background_gpu_pixels`（24000 像素，亮 11968）、
    // `release_gif_poster_gpu`（3007 像素，亮 1496）和门禁内的 `release_fullscreen_gpu_pixels`
    // （亮 11,468,748 / 暗 11,468,562）——最后一条在 12 步门禁里，因此删掉背景绘制会让门禁变红。
    println!(
        "VIEW GPU pixels_checked={checked} ordinary_cases=6 gif_frames=10 native_integer_alignment=true channel_tolerance=2 checker_exact_pixels={} checker_light_cells={} checker_dark_cells={} (not screen/display timing)",
        checker.background,
        checker.light,
        checker.background - checker.light,
    );
    drop(r);
    Ok(())
}

#[test]
#[ignore = "Windows Release：自有 HWND 全屏/恢复后的真实 Swap Chain 和独立像素参考"]
fn release_fullscreen_gpu_pixels() -> Result<()> {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::{Input::KeyboardAndMouse::VK_F11, WindowsAndMessaging::*},
    };
    let _dpi = crate::window::fullscreen::tests::Dpi::new();
    let dir = Directory::new()?;
    let path = dir.0.join("fullscreen-pixels.bmp");
    std::fs::write(&path, b"owned-pixel-reference")?;
    let pixels = vec![0, 0, 128, 128, 0, 255, 0, 255, 255, 0, 0, 255, 0, 0, 0, 0];
    let image = Arc::new(DecodedImage {
        source: SourceIdentity::read(&path)?,
        width: 2,
        height: 2,
        stride: 8,
        format: PixelFormat::Bgra8Premultiplied,
        pixels,
        animation_poster: None,
        _charge: None,
    });
    let (shared, _wake) = crate::app::tests::test_shared()?;
    let mut context = crate::app::tests::window_context(Arc::clone(&shared));
    let hwnd = crate::window::create_main_window(&mut context)?;
    let window = Window(hwnd);
    // SAFETY: 本线程的自有 HWND；不激活，窗口尺寸变化由正式窗口过程发布。
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            100,
            100,
            480,
            320,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }?;
    let mut r = Renderer::new(hwnd, &shared, Instant::now())?;
    // 首次获取真实 Back Buffer 后，后续 ResizeBuffers 才明确指定客户区。
    r.resize_resources(1, 1, false, &shared)?;
    shared.set_image_generation(1);
    r.upload_image(Arc::clone(&image), true, &shared)?;
    r.selection_generation = Some(1);
    shared.activate_view(1, (2, 2), ViewOrientation::IDENTITY);
    let device = r.device.as_raw();
    // 交换链字段随设备丢失重建变成 `Option`；下面比的是"同一条链的指针没变"，
    // 取出引用与原断言逐字等价，没有放宽任何判据。
    let chain = r
        .swap_chain
        .as_ref()
        .expect("测试前提：正式出帧路径必须持有 Swap Chain")
        .as_raw();
    let srv = r.image_cache[&image.source].0.as_raw();
    fn is_exclusive(r: &Renderer) -> Result<bool> {
        let mut exclusive = windows::core::BOOL::default();
        // SAFETY: Swap Chain 仍由本线程独占，BOOL 输出在本次同步查询期间可写；无需输出显示器接口。
        unsafe {
            r.swap_chain
                .as_ref()
                .context("测试前提：正式出帧路径必须持有 Swap Chain")?
                .GetFullscreenState(Some(&mut exclusive), None)
        }?;
        Ok(exclusive.as_bool())
    }
    assert!(!is_exclusive(&r)?);
    // SAFETY: 只向自有 HWND 注入系统 Alt+Enter；Factory 已禁止 DXGI 自动模式切换，不修改显示配置。
    unsafe {
        SendMessageW(
            hwnd,
            WM_SYSKEYDOWN,
            Some(WPARAM(0x0d)),
            Some(LPARAM(1 | (1 << 29))),
        )
    };
    let mut message = MSG::default();
    // SAFETY: 分发本测试线程的消息以检验实际关联，不依赖 Sleep 或只检查调用返回值。
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
    assert!(!context.fullscreen.is_fullscreen());
    assert!(!is_exclusive(&r)?);
    let mut checked = 0u64;
    let mut checker = CheckerStats::default();
    for mode in [ViewMode::Fit, ViewMode::NativePixels] {
        shared.set_view_mode(mode);
        shared.zoom_at(
            if mode == ViewMode::Fit { 1.2 } else { 16.0 },
            (180.0, 130.0),
        );
        shared.pan_by(13.0, -7.0);
        for _ in 0..4 {
            let s = shared.current_snapshot();
            let size = (s.width, s.height);
            r.resize_resources(size.0, size.1, true, &shared)?;
            r.draw_content(&s)?;
            // 独立原图中心/整数边界公式，不调用待测 ViewTransform。
            let base = if mode == ViewMode::Fit {
                (size.0 as f64 / 2.0).min(size.1 as f64 / 2.0)
            } else {
                1.0
            };
            let scale = base * s.zoom;
            let center = if mode == ViewMode::Fit {
                (size.0 as f64 / 2.0, size.1 as f64 / 2.0)
            } else {
                (
                    ((size.0 as f64 - 2.0) / 2.0).floor() + 1.0,
                    ((size.1 as f64 - 2.0) / 2.0).floor() + 1.0,
                )
            };
            let stats = compare(
                &r.target_pixels()?,
                &image.pixels,
                (2, 2),
                size,
                scale,
                (center.0 - scale + s.pan.0, center.1 - scale + s.pan.1),
                s.checker_cell_px,
            );
            checker.absorb(stats);
            checked += u64::from(size.0) * u64::from(size.1);
            r.draw(&s, &shared)?;
            assert_eq!(r.device.as_raw(), device);
            assert_eq!(
                r.swap_chain
                    .as_ref()
                    .expect("测试前提：正式出帧路径必须持有 Swap Chain")
                    .as_raw(),
                chain
            );
            assert!(!is_exclusive(&r)?);
            assert_eq!(r.image_cache[&image.source].0.as_raw(), srv);
            assert_eq!(r.gpu_cache_bytes, 16);
            assert_eq!(shared.image_generation(), 1);
            // SAFETY: 本线程同步切换自有 HWND；无跨线程 COM 或额外纹理。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_KEYDOWN,
                    Some(WPARAM(VK_F11.0 as usize)),
                    Some(LPARAM(1)),
                )
            };
        }
        assert!(!context.fullscreen.is_fullscreen());
    }
    println!(
        "FULLSCREEN GPU pixels_checked={checked} cases=8 tolerance=2 checker_exact_pixels={} checker_light_cells={} checker_dark_cells={} device_swap_chain_srv_reused=true dxgi_exclusive=false alt_enter_ignored=true static_payload=16 bytes",
        checker.background,
        checker.light,
        checker.background - checker.light,
    );
    drop(r);
    drop(window);
    Ok(())
}

/// 棋盘背景自己的四条硬断言：任意缩放下格宽恒为 32 屏幕像素、平移后整幅回读逐字节相同、
/// 三档缩放（视图偏移互不相同）的整幅回读逐字节相同、resize 后格子仍以客户区左上为原点。
/// 探针用全透明 2×2 图，使整个视口都必须是纯棋盘，逐位（容差 0）比较，不靠放宽容差过关。
///
/// 这里断言的是"棋盘不跟视图"：平移一格之后同一屏幕点必须仍是同一格色。P08-F 之前这条正好相反
/// （要求格色翻转），语义反转必须由断言反转体现，不留旧语义。
#[test]
#[ignore = "Windows Release：棋盘格宽恒 32 屏幕像素——平移不改相位、缩放不改格宽、resize 后原点稳定"]
fn release_checker_background_gpu_pixels() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("checker-bg.bmp");
    std::fs::write(&path, b"checker-background-probe")?;
    let image = Arc::new(DecodedImage {
        source: SourceIdentity::read(&path)?,
        width: 2,
        height: 2,
        stride: 8,
        format: PixelFormat::Bgra8Premultiplied,
        // 预乘全透明：图像矩形之内也必须露出棋盘，透明像素下面不是纯色这一点在这里逐位验证。
        pixels: vec![0u8; 16],
        animation_poster: None,
        _charge: None,
    });
    let (shared, _wake) = crate::app::tests::test_shared()?;
    let client = (200, 120);
    // SAFETY: STATIC 为系统类，隐藏窗口由当前线程创建，guard 在 Renderer 之后释放。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Pixstride checker background"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            client.0 as i32,
            client.1 as i32,
            None,
            None,
            None,
            None,
        )
    }?);
    let mut r = Renderer::new(window.0, &shared, Instant::now())?;
    // 首次绑定使用 Swap Chain 的 HWND 初始尺寸，之后才明确指定探针客户区。
    r.resize_resources(1, 1, false, &shared)?;
    shared.set_image_generation(1);
    r.upload_image(Arc::clone(&image), true, &shared)?;
    r.selection_generation = Some(1);
    shared.activate_view(1, (2, 2), ViewOrientation::IDENTITY);
    r.resize_resources(client.0, client.1, false, &shared)?;
    let shot =
        |r: &mut Renderer, client: (u32, u32), zoom: f64, pan: (f64, f64)| -> Result<Vec<u8>> {
            r.resize_resources(client.0, client.1, false, &shared)?;
            let mut s = shared.current_snapshot();
            (s.width, s.height, s.view_mode, s.zoom, s.pan) =
                (client.0, client.1, ViewMode::NativePixels, zoom, pan);
            r.draw_content(&s)?;
            r.target_pixels()
        };
    // 棋盘公式里没有视图量：期望格色只由屏幕像素坐标给出，探针因此既不调用 ViewTransform，
    // 也不需要知道视图偏移。NativePixels 下的偏移本是 (100 - zoom + pan.x, 60 - zoom + pan.y)，
    // 下面三档缩放与四种平移给出互不相同的偏移，而回读必须完全一致——这就是"不跟视图"的
    // 可证伪形式。
    // 一次取回完整 BGRA 四字节，而不是只看一个通道：只比 R 会让"红通道恰好等于暗格灰、但 B/G 或
    // Alpha 画错了"的输出蒙混过关，而清屏色与暗格在单通道上本来就分不开。
    let px = |bytes: &[u8], width: u32, x: u32, y: u32| {
        let offset = ((y * width + x) * 4) as usize;
        [
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]
    };
    // 期望值同样是四字节：棋盘不透明且自身不参与混合，所以 Alpha 必须是 255。
    let want = |x: u32, y: u32| -> [u8; 4] {
        let level = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
        [level, level, level, 255]
    };
    let base = shot(&mut r, client, 1.0, (0.0, 0.0))?;
    let (dark, light) = (
        crate::checker::CHECKER_DARK_BYTE,
        crate::checker::CHECKER_LIGHT_BYTE,
    );
    let mut light_cells = 0usize;
    let mut dark_cells = 0usize;
    for y in 0..client.1 {
        for x in 0..client.0 {
            assert_eq!(
                px(&base, client.0, x, y),
                want(x, y),
                "棋盘 BGRA 逐位不符 pixel=({x},{y})",
            );
            light_cells += usize::from(want(x, y)[0] == light);
            dark_cells += usize::from(want(x, y)[0] == dark);
        }
    }
    // 两档灰都出现才说明背景 quad 真的画上去了；只有暗格无法与清屏色区分。
    assert!(
        light_cells > 0 && dark_cells > 0,
        "棋盘只出现一档灰: light={light_cells} dark={dark_cells}"
    );
    // 四字节期望本身也要钉住：三通道同灰、Alpha 必须不透明，且两档灰必须真的不同，
    // 否则上面那条"BGRA 逐位"会因为期望值退化而变成空判据。
    assert_eq!(want(0, 0), [dark, dark, dark, 255]);
    assert_eq!(want(32, 0), [light, light, light, 255]);
    assert_ne!(want(0, 0), want(32, 0));

    // (b) 任意缩放下格宽恒为 32 屏幕像素：100%/150%/200% 各取一张快照，pan 一律 0，因此三档的
    // 视图偏移互不相同（(99,59)、(98.5,58.5)、(98,58)）。缩放与视图偏移都不进棋盘公式，
    // 所以整幅回读必须逐字节相同。游宽用跨格边界扫描实测，不靠常量自证。
    let runs = |bytes: &[u8], width: u32, row: u32| -> Vec<usize> {
        let mut lengths = Vec::new();
        let mut current = 1;
        for x in 1..width {
            if px(bytes, width, x, row) == px(bytes, width, x - 1, row) {
                current += 1;
            } else {
                lengths.push(current);
                current = 1;
            }
        }
        lengths.push(current);
        lengths
    };
    let column_runs = |bytes: &[u8], width: u32, height: u32, column: u32| -> Vec<usize> {
        let mut lengths = Vec::new();
        let mut current = 1;
        for y in 1..height {
            if px(bytes, width, column, y) == px(bytes, width, column, y - 1) {
                current += 1;
            } else {
                lengths.push(current);
                current = 1;
            }
        }
        lengths.push(current);
        lengths
    };
    let cell_px = 32usize;
    let row_runs = runs(&base, client.0, 10);
    let base_column_runs = column_runs(&base, client.0, client.1, 10);
    // 原点稳定性：第一格必须正好从客户区 x=0 起算，即首个游程就是完整的一格。
    assert_eq!(
        row_runs[0], cell_px,
        "第一格没有锚在客户区左上角: {row_runs:?}"
    );
    let mut measured = Vec::new();
    for (label, zoom) in [("100%", 1.0), ("150%", 1.5), ("200%", 2.0)] {
        let bytes = if label == "100%" {
            base.clone()
        } else {
            shot(&mut r, client, zoom, (0.0, 0.0))?
        };
        let rows = runs(&bytes, client.0, 10);
        let columns = column_runs(&bytes, client.0, client.1, 10);
        for lengths in [&rows, &columns] {
            let interior = &lengths[1..lengths.len() - 1];
            assert!(
                !interior.is_empty() && interior.iter().all(|&n| n == cell_px),
                "{label} 格宽不是 {cell_px} 屏幕像素: {lengths:?}"
            );
            assert!(
                lengths[0] <= cell_px && *lengths.last().unwrap() <= cell_px,
                "{label} 视口边缘出现超长格: {lengths:?}"
            );
        }
        let differing = base
            .iter()
            .zip(bytes.iter())
            .filter(|(actual, expected)| actual != expected)
            .count();
        assert_eq!(
            differing, 0,
            "{label} 与 100% 的棋盘回读不再相同（缩放仍然改变格宽或相位）",
        );
        measured.push(format!("{label}:{}x{}", rows[1], columns[1],));
    }

    // (c) 平移不变性（P08-G 反转后的判据）：任意平移之后同一屏幕点的格色必须完全不变，
    // 也就是整幅回读逐字节相同。四种平移量里 (32,0) 与 (0,32) 是整周期，(37,-11) 不是，
    // (1000,-987.5) 既大又非整周期——“相位跟平移走”的上一版读法在四条上都会立刻变红。
    let mut pan_labels = Vec::new();
    for (label, pan) in [
        ("横移一格", (32.0, 0.0)),
        ("纵移一格", (0.0, 32.0)),
        ("非整周期", (37.0, -11.0)),
        ("远距", (1000.0, -987.5)),
    ] {
        let panned = shot(&mut r, client, 1.0, pan)?;
        let differing = panned
            .iter()
            .zip(base.iter())
            .filter(|(actual, expected)| actual != expected)
            .count();
        assert_eq!(
            differing, 0,
            "{label} pan={pan:?} 之后同一屏幕点格色变了（棋盘仍跟视图跑）"
        );
        pan_labels.push(label);
    }
    // 判别力自证：base 自己错开一格的图案必须与 base 不同，否则上面四条“逐字节相同”是空断言。
    let shift_is_distinguishable = (32..client.0)
        .any(|x| px(&base, client.0, x, 10) != px(&base, client.0, x - 32, 10))
        && (32..client.1).any(|y| px(&base, client.0, 10, y) != px(&base, client.0, 10, y - 32));
    assert!(
        shift_is_distinguishable,
        "视口里没有可分辨的格边界，平移不变性等于没有断言"
    );
    // 200% 下平移一格同样必须逐字节不变。图像空间的旧读法要移 64 屏幕像素才对得上，
    // “相位跟平移”的读法则根本对不上，所以这条同时区分三种语义。
    let zoom2_panned = shot(&mut r, client, 2.0, (32.0, 0.0))?;
    let zoom2_differs = zoom2_panned
        .iter()
        .zip(base.iter())
        .filter(|(actual, expected)| actual != expected)
        .count();
    assert_eq!(zoom2_differs, 0, "200% 平移一格后棋盘回读改变");

    // (d) resize：格子锚在客户区左上角，所以改变视口之后，重叠区域必须逐字节不变，
    // 游程边界也仍留在原处（(b) 里已经断言首个游程就是完整一格）。顺带带上一个非零 pan。
    let resized = (164, 100);
    let small = shot(&mut r, resized, 1.0, (37.0, -11.0))?;
    let mut overlap_differs = 0usize;
    for y in 0..resized.1 {
        for x in 0..resized.0 {
            overlap_differs +=
                usize::from(px(&small, resized.0, x, y) != px(&base, client.0, x, y));
        }
    }
    assert_eq!(
        overlap_differs, 0,
        "resize 到 {resized:?} 之后客户区左上的格子原点漂移了"
    );
    let small_runs = runs(&small, resized.0, 10);
    assert_eq!(
        &small_runs[..small_runs.len() - 1],
        &row_runs[..small_runs.len() - 1],
        "resize 后格边界没有留在原处: {small_runs:?} vs {row_runs:?}"
    );
    // 原 (c) 段“负相位坐标按 floor 取格”在这里删除：屏幕像素中心恒为非负，GPU 路径已经不可能
    // 出现负坐标，这条判据失去可观测对象（P08-F 时代 offset 会让相位坐标变负）。公式本身的
    // 完备性留在 `checker::tests::negative_coordinates_keep_floor_semantics`。
    // (e) 自适应格宽验证：模拟 4K @ 175% 屏对应的 60 px 格宽，确认 GPU 回读与 CPU 参考
    // `byte_at_cell(..., 60)` 逐位一致且横纵游程确为 60 物理像素（缩放平移仍不改格宽与相位）。
    let cell_4k = crate::checker::cell_px_for_screen(3840, 2160, 168);
    assert_eq!(cell_4k, 60);
    shared.set_checker_cell_px(cell_4k);
    let shot_4k = shot(&mut r, client, 1.5, (23.0, -17.0))?;
    for y in 0..client.1 {
        for x in 0..client.0 {
            let expected = crate::checker::byte_at_cell(x as f32 + 0.5, y as f32 + 0.5, cell_4k);
            assert_eq!(
                px(&shot_4k, client.0, x, y),
                [expected, expected, expected, 255],
                "4K 格宽 {cell_4k}px 下棋盘像素不符 pixel=({x},{y})"
            );
        }
    }
    let runs_4k = runs(&shot_4k, client.0, 10);
    assert_eq!(runs_4k[0], cell_4k as usize);
    let shot_4k_panned = shot(&mut r, client, 2.0, (91.0, 44.0))?;
    assert_eq!(
        shot_4k, shot_4k_panned,
        "自适应格宽 {cell_4k}px 下平移/缩放不应改变棋盘像素"
    );

    println!(
        "CHECKER GPU viewport={}x{} exact_pixels={} light_cells={} dark_cells={} cell_screen_px_measured={} row_runs={row_runs:?} column_runs={base_column_runs:?} pan_invariant=[{}] zoom2_pan32_identical=true resize_overlap_identical=true resize_runs={small_runs:?} adaptive_4k_cell_px={cell_4k} adaptive_4k_runs={runs_4k:?}",
        client.0,
        client.1,
        client.0 as usize * client.1 as usize,
        light_cells,
        dark_cells,
        measured.join(" "),
        pan_labels.join(","),
    );
    drop(r);
    drop(window);
    Ok(())
}

/// 只替换主窗口查询到的 DPI。其余走正式消息、控件、渲染快照和后缓冲，不向桌面提交帧。
#[test]
#[ignore = "Windows D3D11 隐藏主窗口，合成 DPI 往返并回读棋盘像素"]
fn hidden_dpi_round_trip_updates_alert_and_checker_pixels() -> Result<()> {
    use crate::{
        page_text::PageKey,
        window::{self, font, notice},
    };
    use windows::Win32::{
        Foundation::{LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromWindow,
        },
        UI::{Input::KeyboardAndMouse::VK_F11, WindowsAndMessaging::*},
    };

    let _dpi = window::fullscreen::tests::Dpi::new();
    let (shared, _wake) = crate::app::tests::test_shared()?;
    let mut context = crate::app::tests::window_context(Arc::clone(&shared));
    let window = Window(window::create_main_window(&mut context)?);
    let hwnd = window.0;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 本线程拥有隐藏窗口，系统只写入已填好长度的显示器信息。
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info).ok()?;
    }
    let screen = info.rcMonitor;
    let alert = notice::Notice::Alert {
        occurrence: 1,
        heading: PageKey::ErrorImageHeading,
        summary: "bad.png".to_owned(),
        detail: None,
    };
    context.notices.sync(hwnd, Some(&alert))?;
    let mut renderer = Renderer::new(hwnd, &shared, Instant::now())?;
    let mut initial = None;
    for fullscreen in [false, true] {
        if fullscreen {
            // SAFETY: 只对隐藏窗口发 F11，全屏定位不激活窗口。
            unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_F11.0 as usize)), None) };
            assert!(context.fullscreen.is_fullscreen());
        }
        for dpi in [96u32, 168, 96] {
            let px = |dip: i32| (dip * dpi as i32 + 48) / 96;
            let suggested = RECT {
                left: screen.left,
                top: screen.top,
                right: screen.left + px(760),
                bottom: screen.top + px(480),
            };
            // 模拟旧屏幕标识，只有窗口重新查询输出才会再次设置变化标志。
            shared.update_monitor(0);
            assert!(shared.take_output_change());
            window::send_test_dpi(hwnd, dpi, suggested);
            assert!(shared.take_output_change());
            let snapshot = shared.current_snapshot();
            let mut bounds = RECT::default();
            let mut client = RECT::default();
            let mut origin = POINT::default();
            let mut card = RECT::default();
            let heading = context
                .notices
                .control_hwnd(notice::ID_TEXT_HEADING)
                .context("缺少错误标题")?;
            // SAFETY: owner、卡片和标题均由当前线程持有，矩形和原点在调用期间可写。
            let handle = unsafe {
                assert!(!IsWindowVisible(hwnd).as_bool());
                GetWindowRect(hwnd, &mut bounds)?;
                GetClientRect(hwnd, &mut client)?;
                ClientToScreen(hwnd, &mut origin).ok()?;
                GetWindowRect(context.notices.card_hwnd(), &mut card)?;
                SendMessageW(heading, WM_GETFONT, None, None).0
            };
            assert_eq!(bounds, if fullscreen { screen } else { suggested });
            let (width, height) = (client.right as u32, client.bottom as u32);
            assert_eq!((snapshot.width, snapshot.height), (width, height));
            assert_eq!(card.left - origin.x, px(14));
            assert_eq!(origin.y + client.bottom - card.bottom, px(14));
            assert!(card.top >= origin.y && card.right <= origin.x + client.right);
            let title = font::font_descriptor(HFONT(handle as *mut _)).context("标题没有字体")?;
            assert_eq!(title.lfHeight, font::message_font(dpi).lfHeight);
            let cell = crate::checker::cell_px_for_screen(
                (screen.right - screen.left) as u32,
                (screen.bottom - screen.top) as u32,
                dpi,
            );
            assert_eq!(snapshot.checker_cell_px, cell);
            if dpi == 96 {
                let metrics = (
                    title.lfHeight,
                    cell,
                    card.right - card.left,
                    card.bottom - card.top,
                );
                assert_eq!(*initial.get_or_insert(metrics), metrics);
            }
            if (renderer.width, renderer.height) != (width, height) {
                renderer.resize_resources(width, height, false, &shared)?;
            }
            renderer.draw_content(&snapshot)?;
            let pixels = renderer.target_pixels()?;
            assert_eq!(pixels.len(), width as usize * height as usize * 4);
            // 沿两轴检查完整格宽和每个边界，两档格色与 Alpha 都要求逐字节相等。
            for (x, y) in (0..width)
                .map(|x| (x, 0))
                .chain((0..height).map(|y| (0, y)))
            {
                let gray = crate::checker::byte_at_cell(x as f32 + 0.5, y as f32 + 0.5, cell);
                let offset = ((y * width + x) * 4) as usize;
                assert_eq!(
                    &pixels[offset..offset + 4],
                    &[gray, gray, gray, 255],
                    "dpi={dpi} ({x},{y})"
                );
            }
            println!(
                "fullscreen={fullscreen} dpi={dpi} client={width}x{height} font={} cell={cell} samples={}",
                title.lfHeight,
                width + height
            );
        }
    }
    // 已收起的同一次错误不能因换屏重新出现。
    let dismiss = context
        .notices
        .control_hwnd(notice::ID_DISMISS)
        .context("缺少关闭按钮")?;
    // SAFETY: 按钮和主窗口均属于当前线程，消息不经过鼠标或焦点。
    unsafe {
        SendMessageW(
            hwnd,
            WM_COMMAND,
            Some(WPARAM(notice::ID_DISMISS as usize)),
            Some(LPARAM(dismiss.0 as isize)),
        )
    };
    assert!(context.notices.card_hwnd().is_invalid());
    window::send_test_dpi(hwnd, 168, screen);
    assert!(context.notices.card_hwnd().is_invalid());
    // 同一张图的下一次错误仍须显示，避免把整类提示都屏蔽掉。
    let mut next = alert;
    if let notice::Notice::Alert { occurrence, .. } = &mut next {
        *occurrence += 1;
    }
    context.notices.sync(hwnd, Some(&next))?;
    assert!(!context.notices.card_hwnd().is_invalid());
    assert_eq!(renderer.present_calls, 0);
    Ok(())
}
