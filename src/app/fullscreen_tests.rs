//! 正式 Render Thread/Loader 的全屏联动；只使用生成的小型普通图、GIF 和 Tile PNG。
use super::*;
use crate::{diagnostics::Counter, image::animation::fixture, view_transform::ViewTransform};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Threading::WaitForSingleObject,
    UI::{
        Input::KeyboardAndMouse::{VK_ESCAPE, VK_F11},
        WindowsAndMessaging::*,
    },
};

fn samples(root: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(root)?;
    gif_tests::ordinary_files(root)?;
    let mut frames = fixture::sample();
    for frame in &mut frames {
        frame.delay = 3;
    }
    fixture::write(&root.join("infinite.gif"), [4, 3], &frames, Some(0))?;
    fixture::write(&root.join("finite.gif"), [4, 3], &frames, Some(1))?;
    crate::large::stream::tests::generate(&root.join("large.png"), 20000, 65)?;
    Ok(())
}

fn key(hwnd: HWND, context: &mut WindowContext, loader: &ImageLoader, key: u16) {
    // SAFETY: 当前 UI 线程拥有此 HWND，只同步发送值类型键消息。
    unsafe {
        SendMessageW(
            hwnd,
            WM_KEYDOWN,
            Some(WPARAM(key as usize)),
            Some(LPARAM(1)),
        )
    };
    process_window_action(context, loader, hwnd);
}

fn quiet(context: &mut WindowContext, loader: &ImageLoader, hwnd: HWND) -> Result<()> {
    let at = Instant::now();
    // 有期限的观察窗口，不以 Sleep 推动正式渲染或 GIF 调度。
    tests::pump(context, loader, hwnd, || {
        at.elapsed() >= Duration::from_millis(220)
    })
}

#[test]
fn native_canvas_double_click_maximizes_and_restores_with_menu_attached() -> Result<()> {
    let _dpi = window::fullscreen::tests::Dpi::new();
    let (shared, _wake) = tests::test_shared()?;
    let mut context = tests::window_context(shared);
    let hwnd = window::create_main_window(&mut context)?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: 只查询和向当前线程拥有的隐藏窗口发送值类型消息。
        unsafe {
            assert_ne!(GetClassLongPtrW(hwnd, GCL_STYLE) & CS_DBLCLKS.0 as usize, 0);
            let menu = GetMenu(hwnd);
            assert!(!menu.is_invalid());
            assert!(!IsZoomed(hwnd).as_bool());
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, Some(WPARAM(1)), Some(LPARAM(0)));
            assert!(IsZoomed(hwnd).as_bool());
            assert!(!context.fullscreen.is_fullscreen());
            assert_eq!(GetMenu(hwnd), menu);
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, Some(WPARAM(1)), Some(LPARAM(0)));
            assert!(!IsZoomed(hwnd).as_bool());
            assert!(!context.fullscreen.is_fullscreen());
            assert_eq!(GetMenu(hwnd), menu);
        }
    }));
    // SAFETY: 当前线程销毁其隐藏窗口，回调上下文保持有效直到销毁返回。
    unsafe { DestroyWindow(hwnd) }?;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    Ok(())
}

/// 最小跟踪尺寸要真的写进系统问的 `MINMAXINFO`。
///
/// 这条同时是"消息分支有没有被吞掉"的探针：`WM_GETMINMAXINFO` 若在 match 的模式位上写成
/// 裸标识符而名字没导入成功，它是"匹配任意值"的绑定，会把后面的绘制、DPI、关闭分支全部变成
/// unreachable —— 编译只给警告，运行期表现是窗口不重画。真发一次消息再读回值才判得住。
#[test]
fn minimum_track_size_reaches_the_system() -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{MINMAXINFO, SendMessageW, WM_GETMINMAXINFO};
    let (shared, _wake) = tests::test_shared()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    let hwnd = window::create_main_window(&mut context)?;
    let mut info = MINMAXINFO::default();
    // SAFETY: hwnd 属于当前线程；info 是本函数栈上的结构，系统在本次调用内读写它。
    unsafe {
        SendMessageW(
            hwnd,
            WM_GETMINMAXINFO,
            Some(WPARAM::default()),
            Some(LPARAM(std::ptr::from_mut(&mut info) as isize)),
        );
    }
    let dpi = window::window_dpi(hwnd);
    let expect = |dip: i32| (dip * dpi as i32 + 48) / 96;
    assert_eq!(
        info.ptMinTrackSize.x,
        expect(window::MIN_TRACK_WIDTH_DIP),
        "最小宽度没落到 MINMAXINFO（dpi={dpi}）—— 分支可能被吞或换算写错"
    );
    assert_eq!(
        info.ptMinTrackSize.y,
        expect(window::MIN_TRACK_HEIGHT_DIP),
        "最小高度没落到 MINMAXINFO（dpi={dpi}）"
    );
    // SAFETY: hwnd 由本线程创建且尚未销毁。
    unsafe { DestroyWindow(hwnd) }?;
    Ok(())
}

#[test]
fn native_settings_menu_dispatches_preferences_and_restores_after_fullscreen() -> Result<()> {
    let _dpi = window::fullscreen::tests::Dpi::new();
    let (shared, _wake) = tests::test_shared()?;
    let loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let mut context = tests::window_context(Arc::clone(&shared));
    let hwnd = window::create_main_window(&mut context)?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: hwnd 在测试线程创建且保持隐藏，两个菜单句柄都由当前窗口持有。
        let (menu, settings_menu) = unsafe {
            let menu = GetMenu(hwnd);
            (menu, GetSubMenu(menu, 1))
        };
        assert!(!settings_menu.is_invalid());
        // 按**动作**找行，不按位置：设置子菜单本轮插了「设置」直达命令，位置推导的索引会全体位移，
        // 那种断言等于把行序当成契约（本轮已被这类位移红过一次）。
        let nearest = unsafe {
            let rows = GetMenuItemCount(Some(settings_menu)).max(0) as u32;
            let ids: Vec<u32> = (0..rows)
                .filter_map(|row| match GetMenuItemID(settings_menu, row as i32) {
                    // GetMenuItemID 对分隔线返回 -1（转成 u32::MAX），跳过。
                    id if id == u32::MAX => None,
                    id => Some(id),
                })
                .collect();
            assert!(
                ids.iter()
                    .any(|id| window::action_for_command(*id)
                        == Some(WindowAction::FileAssociations)),
                "设置子菜单里没有「Windows 默认应用…」"
            );
            let nearest = ids
                .into_iter()
                .find(|id| {
                    window::action_for_command(*id)
                        == Some(WindowAction::TogglePreference(Preference::Nearest))
                })
                .expect("设置子菜单里没有「放大时不平滑（保留像素格）」");
            assert_eq!(
                GetMenuState(settings_menu, nearest, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(nearest as usize)), None);
            nearest
        };
        process_window_action(&mut context, &loader, hwnd);
        assert!(context.preferences.nearest);
        assert!(shared.current_snapshot().nearest);
        // SAFETY: 选择命令完成后模拟再次展开，同一个子菜单在消息处理期间保持有效。
        unsafe {
            SendMessageW(
                hwnd,
                WM_INITMENUPOPUP,
                Some(WPARAM(settings_menu.0 as usize)),
                None,
            );
            assert_eq!(
                GetMenuState(settings_menu, nearest, MF_BYCOMMAND) & MF_CHECKED.0,
                MF_CHECKED.0
            );
        }
        key(hwnd, &mut context, &loader, VK_F11.0);
        assert!(context.fullscreen.is_fullscreen());
        // SAFETY: 只查询当前诊断窗口是否仍关联菜单栏。
        assert!(unsafe { GetMenu(hwnd) }.is_invalid());
        key(hwnd, &mut context, &loader, VK_ESCAPE.0);
        assert!(!context.fullscreen.is_fullscreen());
        // SAFETY: 窗口仍存活，恢复后的菜单必须是进入全屏前的同一实例。
        assert_eq!(unsafe { GetMenu(hwnd) }, menu);
    }));
    // SAFETY: 当前线程销毁自己的诊断窗口，context 在销毁返回前有效。
    unsafe { DestroyWindow(hwnd) }?;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    Ok(())
}

#[test]
fn duplicate_client_size_does_not_publish_work_or_reset_view() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(800, 600);
    shared.activate_view(0, (601, 301), ViewOrientation::IDENTITY);
    shared.zoom_at(3.0, (123.0, 77.0));
    shared.pan_by(27.0, -16.0);
    let before = shared.current_snapshot();
    shared.resize(800, 600);
    let after = shared.current_snapshot();
    assert_eq!(
        (before.sequence, before.zoom, before.pan),
        (after.sequence, after.zoom, after.pan)
    );
    Ok(())
}

#[test]
#[ignore = "Windows Release：保留供负责人 F11/Esc/GIF/Tile 人工验收的生成样本"]
fn release_prepare_fullscreen_samples() -> Result<()> {
    let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
        .map(PathBuf::from)
        .context("设置仓库外 PIXSTRIDE_TEST_ROOT")?
        .join("fullscreen-gui");
    samples(&root)?;
    println!("Fullscreen GUI samples retained at {}", root.display());
    Ok(())
}

#[test]
#[ignore = "Windows Release：正式渲染线程的全屏 Resize、静态/GIF/Tile、暂停与资源释放"]
fn release_fullscreen_viewer() -> Result<()> {
    let _dpi = window::fullscreen::tests::Dpi::new();
    let dir = crate::image::gif_tests::Directory::new()?;
    samples(&dir.0)?;
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    shared.set_ui_ready_event(loader.ready_handle());
    let animation = loader.take_animation();
    let mut context = tests::window_context(Arc::clone(&shared));
    let hwnd = window::create_main_window(&mut context)?;
    window::show_main_window(hwnd);
    let rs = Arc::clone(&shared);
    let raw = hwnd.0 as isize;
    let render = thread::spawn(move || renderer::render_thread_with_animation(raw, rs, animation));
    let count = |c| shared.metrics.lock().unwrap().counter(c);
    let n = |m| shared.metrics.lock().unwrap().sample_count(m);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        request_open(&mut context, &loader, hwnd, dir.0.join("a.jpg"))?;
        tests::pump(&mut context, &loader, hwnd, || {
            shared.metrics.lock().unwrap().presented_generation() == 1
        })?;
        quiet(&mut context, &loader, hwnd)?;
        let uploads = n(Metric::ImageTextureUpload);
        let decodes = n(Metric::WicCopyPixels);
        let mut transitions = 0;
        for mode in [ViewMode::Fit, ViewMode::NativePixels] {
            shared.set_view_mode(mode);
            shared.zoom_at(2.0, (130.0, 100.0));
            shared.pan_by(13.0, -17.0);
            // a.jpg 的最终尺寸从正式已接受视图确认，后续检查使用相同尺寸。
            let image_size = shared.pending().view_image.unwrap().source;
            let observed = |s: RenderSnapshot| {
                ViewTransform::new(image_size, (s.width, s.height), s.view_mode, s.zoom, s.pan)
                    .unwrap()
                    .client_to_image((s.width as f64 / 2.0, s.height as f64 / 2.0))
            };
            let before = shared.current_snapshot();
            let expected = observed(before);
            for _ in 0..6 {
                let presents = n(Metric::Present);
                let resizes = n(Metric::Resize);
                key(hwnd, &mut context, &loader, VK_F11.0);
                transitions += 1;
                tests::pump(&mut context, &loader, hwnd, || {
                    n(Metric::Resize) > resizes && n(Metric::Present) > presents
                })?;
                let point = observed(shared.current_snapshot());
                assert!((point.0 - expected.0).abs() < 1e-7 && (point.1 - expected.1).abs() < 1e-7);
                assert_eq!(shared.image_generation(), 1);
                assert_eq!(n(Metric::WicCopyPixels), decodes);
                assert_eq!(n(Metric::ImageTextureUpload), uploads);
            }
            assert!(!context.fullscreen.is_fullscreen());
        }
        quiet(&mut context, &loader, hwnd)?;
        let idle = (n(Metric::Present), count(Counter::AnimationRenderWake));
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(
            idle,
            (n(Metric::Present), count(Counter::AnimationRenderWake))
        );
        schedule_selection(&mut context, &loader, dir.0.join("infinite.gif"));
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPresented) >= 5
        })?;
        let generation = shared.image_generation();
        let sessions = count(Counter::AnimationStarted);
        shared.set_view_mode(ViewMode::NativePixels);
        shared.zoom_at(4.0, (123.0, 77.0));
        for _ in 0..8 {
            let presents = count(Counter::AnimationPresented);
            key(hwnd, &mut context, &loader, VK_F11.0);
            tests::pump(&mut context, &loader, hwnd, || {
                count(Counter::AnimationPresented) > presents
            })?;
            assert_eq!(shared.image_generation(), generation);
            assert_eq!(count(Counter::AnimationStarted), sessions);
        }
        key(hwnd, &mut context, &loader, 0x20);
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPaused) > 0
        })?;
        key(hwnd, &mut context, &loader, VK_F11.0);
        // SAFETY: 最小化/恢复当前诊断 HWND，验证用户主动暂停不会被恢复操作覆盖。
        let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        assert!(shared.animation_control().2.user_paused);
        // SAFETY: 只恢复自有窗口；实际 WM_SIZE 沿正式路径发布。
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        shared.animation_dialog(true);
        shared.animation_dialog(false);
        key(hwnd, &mut context, &loader, VK_ESCAPE.0);
        quiet(&mut context, &loader, hwnd)?;
        let paused = n(Metric::Present);
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(n(Metric::Present), paused);
        assert!(shared.animation_control().2.user_paused);
        assert_eq!(count(Counter::AnimationStarted), sessions);
        key(hwnd, &mut context, &loader, 0x20);
        let presents = count(Counter::AnimationPresented);
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPresented) > presents
        })?;
        let finished = count(Counter::AnimationCompleted);
        schedule_selection(&mut context, &loader, dir.0.join("finite.gif"));
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationCompleted) > finished
        })?;
        let sessions = count(Counter::AnimationStarted);
        key(hwnd, &mut context, &loader, VK_F11.0);
        key(hwnd, &mut context, &loader, VK_ESCAPE.0);
        quiet(&mut context, &loader, hwnd)?;
        let stable = n(Metric::Present);
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(n(Metric::Present), stable);
        assert_eq!(count(Counter::AnimationStarted), sessions);
        key(hwnd, &mut context, &loader, VK_F11.0);
        for name in ["b.png", "large.png", "large.png", "c.bmp", "a.jpg"] {
            schedule_selection(&mut context, &loader, dir.0.join(name));
            let generation = shared.image_generation();
            tests::pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
            if name == "large.png" {
                process_large_progress(&mut context, hwnd);
                let mut title = [0u16; 1024];
                // SAFETY: 测试仍拥有正式 HWND，title 数组在同步调用期间可写。
                let length = unsafe { GetWindowTextW(hwnd, &mut title) };
                let title = String::from_utf16_lossy(&title[..length as usize]);
                assert!(title.contains("large.png"));
                assert!(
                    !title.contains("大图缓存"),
                    "预览已接受后仍显示构建进度：{title}"
                );
            }
            assert!(context.fullscreen.is_fullscreen());
        }
        assert!(count(Counter::GpuCurrentHit) > 0);
        let started = count(Counter::AnimationStarted);
        let presented = count(Counter::AnimationPresented);
        schedule_selection(&mut context, &loader, dir.0.join("infinite.gif"));
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationStarted) > started
                && count(Counter::AnimationPresented) > presented
        })?;
        assert!(context.fullscreen.is_fullscreen());
        println!(
            "FULLSCREEN viewer static_transitions={transitions} gif_transitions=8 decode_reupload=0 idle_extra_present=0 pause_resume=true finite_ended_stable=true static_gif_tile_navigation=true"
        );
        Ok(())
    }));
    let stopped = Instant::now();
    // SAFETY: 正式 WM_CLOSE 只请求停止，Render/Worker 退出后才销毁 HWND。
    unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
    loader.request_stop();
    let rr = render
        .join()
        .map_err(|_| anyhow!("全屏 Render Thread panic"))?;
    loader.join()?;
    if let Some(done) = shared.animation_done_handle() {
        // SAFETY: Shared 持有完成事件；测试期限不代表 WIC 可以被强制中断。
        assert_eq!(unsafe { WaitForSingleObject(done, 5000) }, WAIT_OBJECT_0);
    }
    shared.report_animation_completion();
    shared.join_completed_animation()?;
    // SAFETY: 所有 HWND 使用者已退出；Box/事件在 DestroyWindow 之后释放。
    unsafe { DestroyWindow(hwnd) }?;
    println!(
        "FULLSCREEN viewer shutdown_us={}\n{}",
        stopped.elapsed().as_micros(),
        shared.metrics_report()
    );
    match result {
        Ok(r) => r?,
        Err(p) => std::panic::resume_unwind(p),
    }
    rr
}

fn owned_tile_entries(cache_root: &std::path::Path) -> Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(cache_root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cache-") {
            continue;
        }
        anyhow::ensure!(
            entry.file_type()?.is_dir(),
            "缓存条目应为普通目录：{}",
            path.display()
        );
        let owner = std::fs::read(path.join("owner"))?;
        anyhow::ensure!(
            owner == b"PXSTILE1",
            "缓存归属标记不匹配：{}",
            path.display()
        );
        for member in std::fs::read_dir(&path)? {
            let member = member?;
            let member_name = member.file_name().to_string_lossy().into_owned();
            anyhow::ensure!(
                matches!(member_name.as_str(), "owner" | "index.bin" | "pixels.bin")
                    && member.file_type()?.is_file(),
                "缓存条目包含未知成员：{}",
                member.path().display()
            );
        }
        entries.push(path);
    }
    entries.sort();
    Ok(entries)
}

fn run_a1_viewer_session<F>(initial: &std::path::Path, check: F) -> Result<()>
where
    F: FnOnce(&mut WindowContext, &ImageLoader, HWND, &Arc<Shared>) -> Result<()>,
{
    run_viewer_session(|context, loader, hwnd, shared| {
        request_open(context, loader, hwnd, initial.to_path_buf())?;
        check(context, loader, hwnd, shared)
    })
}

pub(super) fn run_viewer_session<F>(check: F) -> Result<()>
where
    F: FnOnce(&mut WindowContext, &ImageLoader, HWND, &Arc<Shared>) -> Result<()>,
{
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    shared.set_ui_ready_event(loader.ready_handle());
    let animation = loader.take_animation();
    let mut context = tests::window_context(Arc::clone(&shared));
    let hwnd = window::create_main_window(&mut context)?;
    window::show_main_window(hwnd);
    let rs = Arc::clone(&shared);
    let raw = hwnd.0 as isize;
    let render = thread::spawn(move || renderer::render_thread_with_animation(raw, rs, animation));
    let result = catch_unwind(AssertUnwindSafe(|| {
        check(&mut context, &loader, hwnd, &shared)
    }));
    // SAFETY: 正式 WM_CLOSE 只请求停止，Render/Worker 退出后才销毁 HWND。
    unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
    loader.request_stop();
    let render_result = render
        .join()
        .map_err(|_| anyhow!("窗口探针 Render Thread panic"))?;
    loader.join()?;
    if let Some(done) = shared.animation_done_handle() {
        // SAFETY: Shared 持有完成事件，等待动画线程在销毁窗口前退出。
        assert_eq!(unsafe { WaitForSingleObject(done, 5000) }, WAIT_OBJECT_0);
    }
    shared.report_animation_completion();
    shared.join_completed_animation()?;
    // SAFETY: 所有使用 HWND 的线程均已 join。
    unsafe { DestroyWindow(hwnd) }?;
    // SAFETY: 本步骤主窗口已销毁，注销同类以便同进程后续步骤重新创建干净窗口。
    if let Ok(module) = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) } {
        let _ = unsafe {
            UnregisterClassW(
                windows::core::w!("PixstrideStageAWindow"),
                Some(windows::Win32::Foundation::HINSTANCE(module.0)),
            )
        };
    }
    match result {
        Ok(r) => r?,
        Err(p) => std::panic::resume_unwind(p),
    }
    render_result
}

/// 在独立隔离目录与真实 HWND/D3D11 上无人值守复现 A1 全部十项恢复与导航场景。
#[test]
#[ignore = "A1 Release 无人值守真窗口恢复验收；需要独立 PIXSTRIDE_TEST_ROOT 与空 PIXSTRIDE_TILE_CACHE"]
fn release_a1_unattended_viewer_recovery() -> Result<()> {
    let _dpi = window::fullscreen::tests::Dpi::new();
    let test_root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
        .map(PathBuf::from)
        .context("设置仓库外 PIXSTRIDE_TEST_ROOT")?;
    let cache_root = std::env::var_os("PIXSTRIDE_TILE_CACHE")
        .map(PathBuf::from)
        .context("设置独立 PIXSTRIDE_TILE_CACHE")?;
    std::fs::create_dir_all(&cache_root)?;
    anyhow::ensure!(
        std::fs::read_dir(&cache_root)?.next().is_none(),
        "A1 无人值守验收要求空的 PIXSTRIDE_TILE_CACHE：{}",
        cache_root.display()
    );
    let samples_dir = test_root.join("a1-unattended-samples");
    samples(&samples_dir)?;
    let large = samples_dir.join("large.png");
    let other = samples_dir.join("large-copy.png");
    std::fs::copy(&large, &other)?;

    let check_large = |ctx: &mut WindowContext,
                       loader: &ImageLoader,
                       hwnd: HWND,
                       shared: &Arc<Shared>|
     -> Result<()> {
        let n = |m| shared.metrics.lock().unwrap().sample_count(m);
        tests::pump(ctx, loader, hwnd, || {
            n(Metric::LargePreview) >= 1 && n(Metric::TileViewport) >= 1
        })?;
        let before = n(Metric::TileViewport);
        shared.set_view_mode(ViewMode::NativePixels);
        tests::pump(ctx, loader, hwnd, || n(Metric::TileViewport) > before)?;
        let before = n(Metric::TileViewport);
        shared.zoom_at(1.5, (160.0, 90.0));
        shared.pan_by(1200.0, 0.0);
        tests::pump(ctx, loader, hwnd, || n(Metric::TileViewport) > before)?;
        let before = n(Metric::TileViewport);
        shared.set_view_mode(ViewMode::Fit);
        tests::pump(ctx, loader, hwnd, || n(Metric::TileViewport) > before)?;
        Ok(())
    };

    println!("A1 STEP 01-cold");
    run_a1_viewer_session(&large, check_large)?;
    let entries = owned_tile_entries(&cache_root)?;
    anyhow::ensure!(entries.len() == 1, "冷构建后应恰好有一条归属缓存");
    let target = entries[0].clone();

    println!("A1 STEP 02-warm");
    run_a1_viewer_session(&large, check_large)?;
    anyhow::ensure!(owned_tile_entries(&cache_root)? == vec![target.clone()]);

    println!("A1 STEP 03-other-after-missing-pixels");
    std::fs::remove_file(target.join("pixels.bin"))?;
    run_a1_viewer_session(&other, check_large)?;
    anyhow::ensure!(!target.exists(), "缺失 pixels.bin 的归属旧条目未被回收");
    let after_other = owned_tile_entries(&cache_root)?;
    anyhow::ensure!(after_other.len() == 1, "回收残缺条目后应只保留副本缓存");

    println!("A1 STEP 04-reopen-original");
    run_a1_viewer_session(&large, check_large)?;
    anyhow::ensure!(target.exists(), "原图应能重新构建缓存");
    anyhow::ensure!(owned_tile_entries(&cache_root)?.len() == 2);

    println!("A1 STEP 05-bad-index-rebuild");
    std::fs::write(target.join("index.bin"), b"BADINDEX")?;
    run_a1_viewer_session(&large, check_large)?;
    anyhow::ensure!(
        std::fs::read(target.join("index.bin"))? != b"BADINDEX",
        "损坏索引未完成重建"
    );

    println!("A1 STEP 06-recovered-warm");
    run_a1_viewer_session(&large, check_large)?;

    println!("A1 STEP 07-ordinary-and-gif");
    run_a1_viewer_session(&samples_dir.join("a.jpg"), |ctx, loader, hwnd, shared| {
        let count = |c| shared.metrics.lock().unwrap().counter(c);
        tests::pump(ctx, loader, hwnd, || {
            shared.metrics.lock().unwrap().presented_generation() == 1
        })?;
        for name in ["b.png", "c.bmp", "a.jpg"] {
            schedule_selection(ctx, loader, samples_dir.join(name));
            let generation = shared.image_generation();
            tests::pump(ctx, loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
        }
        schedule_selection(ctx, loader, samples_dir.join("infinite.gif"));
        tests::pump(ctx, loader, hwnd, || {
            count(Counter::AnimationPresented) >= 3
        })?;
        key(hwnd, ctx, loader, 0x20);
        tests::pump(ctx, loader, hwnd, || count(Counter::AnimationPaused) > 0)?;
        let before = count(Counter::AnimationPresented);
        key(hwnd, ctx, loader, 0x20);
        tests::pump(ctx, loader, hwnd, || {
            count(Counter::AnimationPresented) > before
        })?;
        Ok(())
    })?;

    let mut payload = 0u64;
    for entry in owned_tile_entries(&cache_root)? {
        payload = payload
            .checked_add(std::fs::metadata(entry.join("index.bin"))?.len())
            .and_then(|v| v.checked_add(std::fs::metadata(entry.join("pixels.bin")).ok()?.len()))
            .context("受管理缓存字节数统计溢出")?;
    }
    anyhow::ensure!(payload > 0 && payload <= 2 * 1024 * 1024 * 1024);
    println!(
        "A1 UNATTENDED_VIEWER_RECOVERY status=passed steps=10 managed_payload_bytes={payload}"
    );
    Ok(())
}

/// 只发送窗口键消息，等对应代际 Present 后再检查标题、显示尺寸和目录位置。
#[test]
#[ignore = "需要隔离桌面、真实 HWND 和 D3D11，多页 TIFF 翻页与跨文件验收"]
fn release_multipage_tiff_window_navigation() -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_LEFT, VK_RIGHT};

    let _dpi = window::fullscreen::tests::Dpi::new();
    let root = crate::large::stream::tests::root("tiff-window");
    let before = root.join("01-before.png");
    let book = root.join("02-pages.tif");
    let after = root.join("03-after.png");
    crate::large::stream::tests::generate(&before, 81, 57)?;
    crate::image::formats_tests::write_oriented_tiff(
        &book,
        &[(96, 64), (114, 72), (128, 88), (146, 92)],
        true,
        6,
    )?;
    crate::large::stream::tests::generate(&after, 103, 79)?;

    let result = run_a1_viewer_session(&book, |ctx, loader, hwnd, shared| {
        // 目录扫描与首帧呈现可互换先后，必须等正式扫描完成，不能注入目录。
        let deadline = Instant::now() + Duration::from_secs(10);
        while ctx.navigation.directory.is_none() {
            anyhow::ensure!(Instant::now() < deadline, "等待 TIFF 所在目录超时");
            let tick = Instant::now();
            tests::pump(ctx, loader, hwnd, || {
                tick.elapsed() >= Duration::from_millis(10)
            })?;
        }
        // 方向 6 交换宽高。四页的页数与目录中三个文件的数量不同。
        for (input, path, page, size, position) in [
            (None, &book, Some(1), (64, 96), "1 / 4"),
            (Some(VK_RIGHT), &book, Some(2), (72, 114), "2 / 4"),
            (Some(VK_END), &book, Some(4), (92, 146), "4 / 4"),
            (Some(VK_HOME), &book, Some(1), (64, 96), "1 / 4"),
            (Some(VK_END), &book, Some(4), (92, 146), "4 / 4"),
            (Some(VK_RIGHT), &after, None, (103, 79), "3 / 3"),
            (Some(VK_LEFT), &book, Some(1), (64, 96), "1 / 4"),
            (Some(VK_LEFT), &before, None, (81, 57), "1 / 3"),
        ] {
            if let Some(vk) = input {
                let old = ctx.navigation.generation;
                key(hwnd, ctx, loader, vk.0);
                // SAFETY: 当前线程持有测试窗口，松键消息只携带对应的虚拟键和值类型标志。
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_KEYUP,
                        Some(WPARAM(vk.0 as usize)),
                        Some(LPARAM(0xc0000001u32 as isize)),
                    )
                };
                process_window_action(ctx, loader, hwnd);
                anyhow::ensure!(
                    ctx.navigation.generation != old,
                    "按键 {vk:?} 未切换到 {position}"
                );
            }
            let generation = ctx.navigation.generation;
            tests::pump(ctx, loader, hwnd, || {
                shared.presented_generation() == generation
            })?;
            refresh_presented_title(ctx, hwnd);
            assert_eq!(ctx.navigation.current_path.as_ref(), Some(path));
            assert_eq!(ctx.navigation.directory.as_ref().unwrap().current(), path);
            assert_eq!(ctx.navigation.tiff.map(|p| p.index + 1), page);
            assert_eq!(shared.image_geometry(generation).0, Some(size));
            let mut text = [0u16; 512];
            // SAFETY: hwnd 仍归本线程所有，text 在同步读取标题期间独占可写。
            let length = unsafe { GetWindowTextW(hwnd, &mut text) };
            let title = String::from_utf16(&text[..length as usize])?;
            assert!(
                title.contains(path.file_name().unwrap().to_str().unwrap()),
                "{title}"
            );
            assert!(title.split(" | ").any(|field| field == position), "{title}");
            println!("TIFF generation={generation} {title}");
        }
        Ok(())
    });
    std::fs::remove_dir_all(root)?;
    result
}
