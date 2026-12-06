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
    assert_eq!(
        unsafe { WaitForSingleObject(r.frame_latency_handle, 5000) },
        WAIT_OBJECT_0
    );
    // SAFETY: 同一存活句柄立即再次探测；未 Present，验证通知确已被消费而非始终置位。
    assert_eq!(
        unsafe { WaitForSingleObject(r.frame_latency_handle, 0) },
        windows::Win32::Foundation::WAIT_TIMEOUT
    );
    r.frame_available = true;
    shared.set_image_generation(1);
    shared.set_image_generation(2);
    assert!(!shared.can_present_image_generation(1));
    // 无后续通知的确定性替身：新选择不能依赖另一次 DXGI 事件才能提交。
    // SAFETY: 此事件只由本测试使用，直到恢复 Renderer 句柄后才关闭。
    let unsignaled = unsafe { CreateEventW(None, false, false, None) }?;
    let real = std::mem::replace(&mut r.frame_latency_handle, unsignaled);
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
) -> CheckerStats {
    // 参考公式不调用 ViewTransform，也不读取 GPU 常量作为预期；scale/offset 由用例表手写给出。
    // 背景是 `crate::checker` 的 CPU 棋盘：与 `PSChecker` 同公式、同 f32 量化，只取决于视图偏移。
    let background = crate::checker::CheckerAffine::new(offset, client)
        .expect("探针视图必须能给出可精确对齐的棋盘相位");
    let mut stats = CheckerStats::default();
    for y in 0..client.1 {
        for x in 0..client.0 {
            let u = (f64::from(x) + 0.5 - offset.0) / scale;
            let v = (f64::from(y) + 0.5 - offset.1) / scale;
            let mut sample = [0.0; 4];
            let inside = u >= 0.0 && v >= 0.0 && u < f64::from(size.0) && v < f64::from(size.1);
            // 背景按屏幕像素中心取格。图像矩形之外没有任何混合，回读必须与棋盘逐位相同；
            // 兜底清屏色只有暗格，因此亮格出现即证明背景 quad 真的画上了。
            let byte = background.byte_at(x as f32 + 0.5, y as f32 + 0.5);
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
        gif_poster: None,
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
    shared.activate_view(1, (8, 6));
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
        let stats = compare(&actual, &image.pixels, (8, 6), client, scale, offset);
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
    shared.activate_view(2, (4, 3));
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
        for pixel in expected.chunks_exact_mut(4) {
            if pixel == [0, 0, 0, 255] {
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
    // “棋盘确实画上了”由 release_checker_background_gpu_pixels 在远宽于一格的视口里逐像素证明。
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
        gif_poster: None,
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
    shared.activate_view(1, (2, 2));
    let device = r.device.as_raw();
    let chain = r.swap_chain.as_raw();
    let srv = r.image_cache[&image.source].0.as_raw();
    fn is_exclusive(r: &Renderer) -> Result<bool> {
        let mut exclusive = windows::core::BOOL::default();
        // SAFETY: Swap Chain 仍由本线程独占，BOOL 输出在本次同步查询期间可写；无需输出显示器接口。
        unsafe { r.swap_chain.GetFullscreenState(Some(&mut exclusive), None) }?;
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
            );
            checker.absorb(stats);
            checked += u64::from(size.0) * u64::from(size.1);
            r.draw(&s, &shared)?;
            assert_eq!(r.device.as_raw(), device);
            assert_eq!(r.swap_chain.as_raw(), chain);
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

/// 棋盘背景自己的四条硬断言：相位随平移移动、任意缩放下格宽恒为 32 屏幕像素、
/// 同一视图偏移下不同倍率的整幅回读逐字节相同、负相位坐标按 floor 取格。
/// 探针用全透明 2×2 图，使整个视口都必须是纯棋盘，逐位（容差 0）比较，不靠放宽容差过关。
#[test]
#[ignore = "Windows Release：棋盘格宽恒 32 屏幕像素——平移移相、缩放不改格宽、负相位坐标 floor 相位"]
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
        gif_poster: None,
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
    shared.activate_view(1, (2, 2));
    r.resize_resources(client.0, client.1, false, &shared)?;
    let shot = |r: &mut Renderer, zoom: f64, pan: (f64, f64)| -> Result<Vec<u8>> {
        let mut s = shared.current_snapshot();
        (s.width, s.height, s.view_mode, s.zoom, s.pan) =
            (client.0, client.1, ViewMode::NativePixels, zoom, pan);
        r.draw_content(&s)?;
        r.target_pixels()
    };
    // NativePixels 的几何由探针自己的整数边界公式给出，不调用待测 ViewTransform：
    // center = floor((client-image)/2) + image/2 = (100, 60)，offset = center - image*scale/2 + pan。
    let geometry = |zoom: f64, pan: (f64, f64)| -> (f64, (f64, f64)) {
        (zoom, (100.0 - zoom + pan.0, 60.0 - zoom + pan.1))
    };
    let at = |bytes: &[u8], x: u32, y: u32| bytes[((y * client.0 + x) * 4) as usize];
    let (scale, offset) = geometry(1.0, (0.0, 0.0));
    let base = shot(&mut r, 1.0, (0.0, 0.0))?;
    let affine = crate::checker::CheckerAffine::new(offset, client)
        .expect("100% 视图必须给出可精确对齐的棋盘相位");
    let (dark, light) = (
        crate::checker::CHECKER_DARK_BYTE,
        crate::checker::CHECKER_LIGHT_BYTE,
    );
    let mut light_cells = 0usize;
    let mut dark_cells = 0usize;
    for y in 0..client.1 {
        for x in 0..client.0 {
            let want = affine.byte_at(x as f32 + 0.5, y as f32 + 0.5);
            assert_eq!(
                at(&base, x, y),
                want,
                "棋盘逐位不符 pixel=({x},{y}) scale={scale} offset={offset:?}"
            );
            light_cells += usize::from(want == light);
            dark_cells += usize::from(want == dark);
        }
    }
    // 两档灰都出现才说明背景 quad 真的画上去了；只有暗格无法与兜底清屏色区分。
    assert!(
        light_cells > 0 && dark_cells > 0,
        "棋盘只出现一档灰: light={light_cells} dark={dark_cells}"
    );

    // (b) 任意缩放下格宽恒为 32 屏幕像素：100%/150%/200% 各取一张快照。视图偏移 = (100 - zoom + pan)，
    // 所以把 pan 补上 (zoom - 1) 后三档落在同一个视图偏移 (99, 59)：此时整幅回读还必须逐字节相同，
    // 因为缩放已经完全不进棋盘公式。游宽用跨格边界扫描实测，不靠常量自证。
    let runs = |bytes: &[u8], row: u32| -> Vec<usize> {
        let mut lengths = Vec::new();
        let mut current = 1;
        for x in 1..client.0 {
            if at(bytes, x, row) == at(bytes, x - 1, row) {
                current += 1;
            } else {
                lengths.push(current);
                current = 1;
            }
        }
        lengths.push(current);
        lengths
    };
    let column_runs = |bytes: &[u8], column: u32| -> Vec<usize> {
        let mut lengths = Vec::new();
        let mut current = 1;
        for y in 1..client.1 {
            if at(bytes, column, y) == at(bytes, column, y - 1) {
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
    let row_runs = runs(&base, 10);
    let base_column_runs = column_runs(&base, 10);
    let mut measured = Vec::new();
    for (label, zoom, pan) in [
        ("100%", 1.0, (0.0, 0.0)),
        ("150%", 1.5, (0.5, 0.5)),
        ("200%", 2.0, (1.0, 1.0)),
    ] {
        let bytes = if label == "100%" {
            base.clone()
        } else {
            shot(&mut r, zoom, pan)?
        };
        let rows = runs(&bytes, 10);
        let columns = column_runs(&bytes, 10);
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
            "{label} 与 100% 在同一视图偏移下的棋盘回读不再相同（缩放仍然改变格宽）",
        );
        measured.push(format!("{label}:{}x{}", rows[1], columns[1],));
    }

    // (a) 平移一格：整个图案跟着平移 32 屏幕像素，同一屏幕点的格色随之翻转。
    let panned_x = shot(&mut r, 1.0, (32.0, 0.0))?;
    let panned_y = shot(&mut r, 1.0, (0.0, 32.0))?;
    let mut flipped = 0usize;
    for x in 32..client.0 {
        assert_eq!(
            at(&panned_x, x, 10),
            at(&base, x - 32, 10),
            "横向平移后图案没有跟着走 x={x}"
        );
        flipped += usize::from(at(&panned_x, x, 10) != at(&base, x, 10));
    }
    assert!(flipped > 0, "同一屏幕点在平移一格后仍全部同色");
    let mut flipped_y = 0usize;
    for y in 32..client.1 {
        assert_eq!(
            at(&panned_y, 10, y),
            at(&base, 10, y - 32),
            "纵向平移后图案没有跟着走 y={y}"
        );
        flipped_y += usize::from(at(&panned_y, 10, y) != at(&base, 10, y));
    }
    assert!(flipped_y > 0, "同一屏幕点在纵向平移一格后仍全部同色");
    // 200% 下平移一格同样是 32 屏幕像素（旧判据里这要移 64 像素才对齐，因此这条能区分两种语义）。
    let zoom2 = shot(&mut r, 2.0, (0.0, 0.0))?;
    let zoom2_panned = shot(&mut r, 2.0, (32.0, 0.0))?;
    for x in 32..client.0 {
        assert_eq!(
            at(&zoom2_panned, x, 10),
            at(&zoom2, x - 32, 10),
            "200% 横向平移一格后图案没有跟着走 x={x}"
        );
    }

    // (c) 负相位坐标（屏幕像素中心减视图偏移）：GPU 必须按 floor 取格。只有一个轴为负时，截断取整会把
    // 该轴格号少减一、奇偶翻转；两个轴同时为负则各差 1、相加后同相，所以分歧只在单轴负区计数，
    // 全视口仍逐位要求 floor 结果。
    let cell = f64::from(crate::checker::CHECKER_CELL_SCREEN_PX);
    let mut single_axis_negative = 0usize;
    let mut truncation_would_differ = 0usize;
    for y in 0..client.1 {
        for x in 0..client.0 {
            let ix = f64::from(x) + 0.5 - offset.0;
            let iy = f64::from(y) + 0.5 - offset.1;
            let floored = ((ix / cell).floor() + (iy / cell).floor()) % 2.0 != 0.0;
            let truncated = ((ix / cell) as i64 + (iy / cell) as i64) % 2 != 0;
            let one_negative = (ix < 0.0) != (iy < 0.0);
            single_axis_negative += usize::from(one_negative);
            truncation_would_differ += usize::from(one_negative && floored != truncated);
            assert_eq!(
                at(&base, x, y),
                if floored { light } else { dark },
                "负相位坐标像素=({x},{y}) ix={ix} iy={iy}"
            );
        }
    }
    assert!(
        single_axis_negative > 0 && truncation_would_differ > 0,
        "负坐标区没有覆盖到 floor 与截断的分歧: single_axis={single_axis_negative} differ={truncation_would_differ}"
    );
    println!(
        "CHECKER GPU viewport={}x{} exact_pixels={} light_cells={} dark_cells={} cell_screen_px_measured={} row_runs={row_runs:?} column_runs={base_column_runs:?} zoom2_pan32_exact=true phase_flips=({flipped},{flipped_y}) single_axis_negative={single_axis_negative} floor_vs_truncation_differs={truncation_would_differ}",
        client.0,
        client.1,
        client.0 as usize * client.1 as usize,
        light_cells,
        dark_cells,
        measured.join(" "),
    );
    drop(r);
    drop(window);
    Ok(())
}
