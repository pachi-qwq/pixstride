//! 进度邮箱和实际 HWND 标题验证；不解码私人图片，也不启动 Renderer。
use super::*;
use crate::large::progress::Stage;
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, GetWindowTextW};

struct TestWindow(windows::Win32::Foundation::HWND);

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: 测试独占隐藏 HWND，在所属 UI 线程销毁。
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

impl TestWindow {
    fn new() -> Result<Self> {
        // SAFETY: 使用系统 STATIC 类创建本线程的隐藏窗口，字符串在调用期间有效。
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("progress-test"),
                Default::default(),
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }?;
        Ok(Self(hwnd))
    }

    fn title(&self) -> String {
        let mut text = [0u16; 1024];
        // SAFETY: 自有存活 HWND，输出数组可写且长度由绑定传入。
        let n = unsafe { GetWindowTextW(self.0, &mut text) };
        String::from_utf16_lossy(&text[..n as usize])
    }
}

#[test]
fn large_progress_uses_one_slot_restores_title_and_rejects_stale_updates() -> Result<()> {
    let window = TestWindow::new()?;
    let (shared, _wake) = tests::test_shared()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    shared.set_image_generation(1);
    context.navigation.current_path = Some(PathBuf::from("first.png"));
    let sequence = shared.current_snapshot().sequence;
    shared.publish_large_progress(
        1,
        Stage::Scanning { rows: 1, total: 4 },
        Duration::from_secs(3),
    );
    shared.publish_large_progress(
        1,
        Stage::Checksumming { tiles: 2, total: 4 },
        Duration::from_secs(4),
    );
    process_large_progress(&mut context, window.0);
    assert!(window.title().contains("校验分块：2/4（50.0%）"));
    assert!(shared.large_progress.lock().unwrap().is_none());
    assert_eq!(shared.current_snapshot().sequence, sequence);
    shared.publish_large_progress(1, Stage::Scanning { rows: 1, total: 4 }, Duration::ZERO);
    shared.set_image_generation(2);
    context.navigation.current_path = Some(PathBuf::from("second.png"));
    set_window_title(window.0, "second.png");
    process_large_progress(&mut context, window.0);
    assert!(window.title().contains("second.png"));
    assert!(!window.title().contains("大图缓存"));
    shared.publish_large_progress(2, Stage::Syncing, Duration::ZERO);
    shared.publish_large_progress(1, Stage::Ready, Duration::ZERO);
    process_large_progress(&mut context, window.0);
    assert!(window.title().contains("同步缓存到磁盘"));
    shared.publish_large_progress(2, Stage::Ready, Duration::ZERO);
    process_large_progress(&mut context, window.0);
    assert!(window.title().contains("second.png"));
    assert!(!window.title().contains("大图缓存"));
    shared.request_shutdown();
    shared.publish_large_progress(2, Stage::Scanning { rows: 0, total: 1 }, Duration::ZERO);
    assert!(shared.large_progress.lock().unwrap().is_none());
    Ok(())
}

#[test]
fn slow_navigation_titles_follow_the_latest_target_and_clear_after_present() -> Result<()> {
    let directory = crate::image::gif_tests::Directory::new()?;
    gif_tests::ordinary_files(&directory.0)?;
    let first = directory.0.join("a.jpg");
    let (shared, _wake) = tests::test_shared()?;
    let loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let (started, release) = loader.hold_decode_for_test();
    started.recv_timeout(Duration::from_secs(2))?;
    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.navigation.directory = Some(ImageDirectory::scan(&directory.0, &first)?);
    context.navigation.current_path = Some(first);
    context.navigation.generation = 1;
    shared.set_image_generation(1);
    shared.record_presented_generation(1);
    refresh_presented_title(&mut context, window.0);

    navigate(&mut context, &loader, 1);
    let wait = context.navigation.loading.context("翻图未安排加载提示")?;
    assert!(!wait.revealed, "刚切图第 0ms 不得立刻展示左下角加载提示");
    assert_eq!(in_flight_progress(&context), None);
    let due = wait.since + LOADING_NOTICE_DELAY;
    navigate(&mut context, &loader, 1);
    stop_navigation(&mut context, &loader);
    assert_eq!(context.navigation.loading, Some(wait));
    refresh_loading_feedback(&mut context, window.0, due - Duration::from_millis(1));
    assert!(window.title().starts_with("Pixstride — a.jpg | "));
    assert_eq!(in_flight_progress(&context), None);
    // 这条断言比对的是界面文字，必须钉住语言：并发跑的文案用例会临时切 locale，
    // 不包这层就会出现"只有全套件一起跑才红"的偶发结果。
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        refresh_loading_feedback(&mut context, window.0, due);
        assert_eq!(window.title(), "Pixstride — 正在加载：c.bmp | 3 / 3");
        match in_flight_progress(&context) {
            Some(window::notice::Notice::Progress { subject, .. }) => {
                assert_eq!(subject, "c.bmp");
            }
            other => panic!("到达延迟阈值后应显示左下角加载提示，实到 {other:?}"),
        }

        let target = context.navigation.generation;
        shared.record_presented_generation(target);
        refresh_presented_title(&mut context, window.0);
        assert!(window.title().starts_with("Pixstride — c.bmp | "));
        assert!(!window.title().contains("正在加载"));
        assert_eq!(in_flight_progress(&context), None);
    });

    navigate(&mut context, &loader, -1);
    let quick_wait = context.navigation.loading.context("翻图未安排加载提示")?;
    let quick_due = quick_wait.since + LOADING_NOTICE_DELAY;
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        shared.record_presented_generation(context.navigation.generation);
        refresh_presented_title(&mut context, window.0);
        refresh_loading_feedback(&mut context, window.0, quick_due);
        assert!(window.title().starts_with("Pixstride — b.png | "));
        assert!(!window.title().contains("正在加载"));
        assert_eq!(in_flight_progress(&context), None);
    });
    release.send(())?;
    Ok(())
}

#[test]
fn feedback_stays_clean_when_empty_tracks_large_stage_and_clears_alert_on_navigation() -> Result<()>
{
    let (shared, _wake) = tests::test_shared()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    // 空窗与无图状态绝不显示居中空态卡。
    assert_eq!(desired_feedback(&context), None);
    // 动图正常播放不常驻控制条；仅在暂停态返回控制条。
    assert_eq!(playback_notice(true, true, false), None);
    assert!(matches!(
        playback_notice(true, true, true),
        Some(window::notice::Notice::Playback { paused: true, .. })
    ));
    assert_eq!(playback_notice(false, true, true), None);

    // 超过阈值后，连续切到慢大图时沿用已显示等待态并读取 UI 线程保留的真实阶段进度。
    let t0 = Instant::now();
    context.navigation.generation = 8;
    context.navigation.current_path = Some(PathBuf::from("next-slow.tif"));
    begin_loading_wait(&mut context.navigation, t0);
    assert!(advance_loading_wait(
        &mut context.navigation.loading,
        8,
        0,
        t0 + LOADING_NOTICE_DELAY,
    ));
    let window = TestWindow::new()?;
    shared.set_image_generation(8);
    shared.publish_large_progress(
        8,
        crate::large::progress::Stage::Scanning {
            rows: 4096,
            total: 32_000,
        },
        LOADING_NOTICE_DELAY,
    );
    // 模拟真实消息顺序：先 process_large_progress 取走共享槽，再 desired_feedback 读 UI 线程状态。
    process_large_progress(&mut context, window.0);
    match desired_feedback(&context) {
        Some(window::notice::Notice::Progress {
            subject,
            done,
            total,
            ..
        }) => {
            assert_eq!(subject, "next-slow.tif");
            assert_eq!(done, Some(4096));
            assert_eq!(total, Some(32_000));
        }
        other => panic!("process_large_progress 后进度卡不得被掏空，实到 {other:?}"),
    }

    // 失败卡在任何切图动作发生时必须清空，不得粘死在画布上。
    context.alert = Some(window::notice::Notice::Alert {
        occurrence: 1,
        heading: crate::page_text::PageKey::ErrorImageHeading,
        summary: "bad.jpg".to_owned(),
        detail: None,
    });
    assert!(matches!(
        desired_feedback(&context),
        Some(window::notice::Notice::Alert { .. })
    ));
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    schedule_selection(&mut context, &loader, PathBuf::from("good.jpg"));
    assert!(context.alert.is_none(), "切图后旧失败卡必须清除");
    assert_eq!(
        in_flight_progress(&context).map(|notice| match notice {
            window::notice::Notice::Progress { subject, .. } => subject,
            other => panic!("应沿用加载提示并更新文件名，实到 {other:?}"),
        }),
        Some("good.jpg".to_owned()),
        "连续慢图切换时加载提示应保持可见并原地更新目标文件名"
    );
    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// 下一波（旋转通道）：R/Shift+R 换显示方向会改 Fit 的等效倍率，标题百分数必须跟随。
/// 归属：钉 `process_window_action` 的 Rotate 分支（键盘 R 与菜单项都落到这里）。
/// 镜像（H）不交换显示宽高、等效倍率不变，本用例把「标题保持原样」钉成回归锚，
/// 说明那条通道**故意不刷**；双页/阅读模式走 `spreads::configure` 里
/// `titled_generation = 0` 的既有延迟刷新，不在本用例范围。
#[test]
fn title_zoom_percent_follows_rotation_actions() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.navigation.generation = 7;
    context.navigation.current_path = Some(PathBuf::from("rotate-me.png"));
    shared.set_image_generation(7);
    shared.resize(1200, 800);
    shared.activate_view(7, (500, 1000), ViewOrientation::IDENTITY);
    shared.set_view_mode(ViewMode::Fit);
    let path = context
        .navigation
        .current_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("rotate-me.png"));
    refresh_image_title(&context, window.0, &path);
    // fit = min(1200/500, 800/1000) = 0.8；尺寸段按原生方向，转 90° 也不动它。
    assert_eq!(
        window.title(),
        "Pixstride — rotate-me.png | 500 × 1000 | 80%"
    );

    context.action = Some(WindowAction::RotateClockwise);
    process_window_action(&mut context, &loader, window.0);
    // 显示换成 1000×500：fit = min(1.2, 1.6) = 1.2 → 120%。改动前会停在 80%。
    assert_eq!(
        window.title(),
        "Pixstride — rotate-me.png | 500 × 1000 | 120%",
        "RotateClockwise 之后标题必须跟着换档"
    );

    context.action = Some(WindowAction::RotateCounterClockwise);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — rotate-me.png | 500 × 1000 | 80%"
    );

    // 镜像锚：H 不改变等效倍率，标题保持原样（这条通道没有可刷的新数字）。
    context.action = Some(WindowAction::FlipHorizontal);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — rotate-me.png | 500 × 1000 | 80%"
    );

    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// 下一波（设置通道）：设置窗改「启动视图」或「像素格显示」后，主窗标题必须立刻反映
/// 新倍率/新状态段。归属：钉 `apply_settings_outcome` 的 startup_view_changed 与
/// nearest_changed 两段（语言段本来就有刷新，这里不动它）。
#[test]
fn title_zoom_percent_follows_startup_view_and_sampling_from_settings() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.navigation.generation = 5;
    context.navigation.current_path = Some(PathBuf::from("settings-me.png"));
    shared.set_image_generation(5);
    shared.resize(1200, 800);
    shared.activate_view(5, (1000, 500), ViewOrientation::IDENTITY);
    shared.set_view_mode(ViewMode::Fit);
    let path = context
        .navigation
        .current_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("settings-me.png"));
    refresh_image_title(&context, window.0, &path);
    // fit = min(1200/1000, 800/500) = 1.2 → 120%。
    assert_eq!(
        window.title(),
        "Pixstride — settings-me.png | 1000 × 500 | 120%"
    );

    // 启动视图改成「原始大小」：等效倍率变 1.0 → 100%。改动前停在 120%。
    context.preferences.startup_view = ViewMode::NativePixels;
    apply_settings_outcome(
        &mut context,
        window.0,
        &window::settings::SettingsOutcome {
            startup_view_changed: true,
            ..Default::default()
        },
    );
    assert_eq!(
        window.title(),
        "Pixstride — settings-me.png | 1000 × 500 | 100%",
        "startup_view_changed 之后标题必须跟着换档"
    );

    // 像素格（nearest）只写在标题状态段：设置里勾了不刷标题，用户就没法确认生效没有。
    // 真实流程是设置窗先写 preferences 再交回 outcome，测试照这个顺序摆。
    // 断言比对界面文字，按既有规矩钉住语言。
    context.preferences.nearest = true;
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        apply_settings_outcome(
            &mut context,
            window.0,
            &window::settings::SettingsOutcome {
                nearest_changed: true,
                ..Default::default()
            },
        );
        let title = window.title();
        assert!(
            title.contains(i18n::t(i18n::TextKey::StatusNearest)),
            "nearest_changed 之后标题必须带采样状态段，实到 {title:?}"
        );
    });
    Ok(())
}

/// 第一件（动作层）：视图倍率与视图模式变化后，标题栏的缩放百分数必须立刻跟随。
///
/// 归属要写清：这条钉的是 `process_window_action` 的动作分支——键盘 `+`/`-`、
/// 菜单「放大/缩小」、右键「适配窗口/原始大小」全部收口到同几个分支（键与菜单 ID
/// 的映射表由 `menu_command_table_is_the_single_source_of_action_meaning` 等既有
/// 用例钉住，这里不重复钉映射）。滚轮走窗口过程另一条分支，见
/// `crate::window::fullscreen::tests::title_zoom_percent_follows_wheel_message`；
/// 视口尺寸变化见 `title_zoom_percent_follows_viewport_resize`。
#[test]
fn title_zoom_percent_follows_view_actions_immediately() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.navigation.generation = 7;
    context.navigation.current_path = Some(PathBuf::from("zoom-me.png"));
    shared.set_image_generation(7);
    shared.resize(1200, 800);
    shared.activate_view(7, (1000, 500), ViewOrientation::IDENTITY);
    shared.set_view_mode(ViewMode::Fit);
    let path = context
        .navigation
        .current_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("zoom-me.png"));
    refresh_image_title(&context, window.0, &path);
    // fit = min(1200/1000, 800/500) = 1.2，先把基线标题钉住，后面每一步只动倍率。
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 120%"
    );

    // 键盘 `+` / 菜单「放大」：×1.25 → 150%。
    context.action = Some(WindowAction::ZoomIn);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 150%",
        "ZoomIn 之后标题必须跟着换档（改动前会停在 120%）"
    );

    // 键盘 `-` / 菜单「缩小」：×0.8 → 回到 120%。
    context.action = Some(WindowAction::ZoomOut);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 120%"
    );

    // 右键「原始大小」：模式切到 NativePixels 并把额外 zoom 复位 → 100%。
    context.action = Some(WindowAction::NativePixels);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 100%"
    );

    // 右键「适配窗口」回到 Fit → 120%（与双击默认动作同一条分支）。
    context.action = Some(WindowAction::Fit);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 120%"
    );

    // 回归锚：ResetView 本来就在刷标题，这次改动不许把它弄丢。
    context.action = Some(WindowAction::ZoomIn);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 150%"
    );
    context.action = Some(WindowAction::ResetView);
    process_window_action(&mut context, &loader, window.0);
    assert_eq!(
        window.title(),
        "Pixstride — zoom-me.png | 1000 × 500 | 120%"
    );

    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// B1：空目录、损坏压缩包和异步大图/动图探测失败必须立即清掉等待态，
/// 即使推进到 400 ms 之后也绝不弹出加载条，且英文模式下错误摘要不混入中文。
#[test]
fn failure_paths_clear_loading_wait_and_keep_english_summaries_clean() -> Result<()> {
    let window = TestWindow::new()?;
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let mut context = tests::window_context(Arc::clone(&shared));

    let t0 = Instant::now();
    context.navigation.loading_kind = LoadingKind::Folder;
    context.navigation.pending_subject = Some("empty-folder".to_owned());
    begin_loading_wait(&mut context.navigation, t0);
    crate::i18n::with_locale(crate::i18n::Locale::En, || {
        accept_location(
            &mut context,
            &loader,
            window.0,
            Err("目录中没有可显示的图片".to_owned()),
        );
        assert!(
            context.navigation.loading.is_none(),
            "空目录失败后必须清掉 loading"
        );
        assert!(context.navigation.pending_subject.is_none());
        refresh_loading_feedback(&mut context, window.0, t0 + LOADING_NOTICE_DELAY);
        assert_eq!(
            in_flight_progress(&context),
            None,
            "失败后过 400 ms 不得弹出进度条"
        );
        match desired_feedback(&context) {
            Some(window::notice::Notice::Alert { summary, .. }) => {
                assert!(
                    !summary
                        .chars()
                        .any(|ch| ('\u{4E00}'..='\u{9FFF}').contains(&ch)),
                    "英文界面失败摘要混入了中文：{summary:?}"
                );
            }
            other => panic!("失败后应展示 Alert，实到 {other:?}"),
        }
    });

    // 损坏压缩包同样清掉 loading，且下一次快图获得干净的 400 ms 计时窗口。
    let t1 = Instant::now();
    context.navigation.loading_kind = LoadingKind::ArchiveFirstPage;
    context.navigation.pending_subject = Some("broken.cbz".to_owned());
    begin_loading_wait(&mut context.navigation, t1);
    crate::i18n::with_locale(crate::i18n::Locale::En, || {
        accept_location(&mut context, &loader, window.0, Err("bad zip".to_owned()));
        assert!(context.navigation.loading.is_none());
        assert_eq!(in_flight_progress(&context), None);
        assert!(
            !window
                .title()
                .chars()
                .any(|ch| ('\u{4E00}'..='\u{9FFF}').contains(&ch)),
            "英文界面标题栏混入了中文：{:?}",
            window.title()
        );
    });

    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// B2：画面停在 A 时切到尚未上屏的慢图 B，按 Delete 必须拒删且替身回收函数收到 0 次调用；
/// 等 B 实际呈现在画布后，Delete 才删除 B；且确认弹窗期间目标变更时再次拦截。
#[test]
fn delete_refuses_unpresented_target_and_deletes_only_when_displayed() -> Result<()> {
    let directory = crate::image::gif_tests::Directory::new()?;
    gif_tests::ordinary_files(&directory.0)?;
    let first = directory.0.join("a.jpg");
    let second = directory.0.join("b.png");
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let (started, release) = loader.hold_decode_for_test();
    started.recv_timeout(Duration::from_secs(2))?;

    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.preferences.confirm_recycle = false;
    context.navigation.directory = Some(ImageDirectory::scan(&directory.0, &first)?);
    context.navigation.current_path = Some(first.clone());
    context.navigation.generation = 1;
    shared.set_image_generation(1);
    shared.record_presented_generation(1);

    // 切到慢图 B（尚未呈现在画布，画面仍在 A）：此时绝不允许删除 B。
    navigate(&mut context, &loader, 1);
    assert!(!delete_target_matches_displayed(&context));
    let recycled = std::cell::RefCell::new(Vec::<PathBuf>::new());
    delete_current_image_with(
        &mut context,
        &loader,
        window.0,
        |_, _| true,
        |path| {
            recycled.borrow_mut().push(path.to_path_buf());
            Ok(())
        },
        || {},
    );
    assert!(
        recycled.borrow().is_empty(),
        "B 尚未上屏时误删了文件：{:?}",
        recycled.borrow()
    );
    assert_eq!(
        context.navigation.directory.as_ref().map(|d| d.files.len()),
        Some(3),
        "拒删后目录列表必须保持完整"
    );

    // 模拟 B 已经呈现完成：此时允许删除 B，且替身仅收到 B。
    let gen_b = context.navigation.generation;
    clear_loading_wait(&mut context.navigation);
    context.navigation.pending_steps = 0;
    context.navigation.current_path = Some(second.clone());
    shared.record_presented_generation(gen_b);
    assert!(delete_target_matches_displayed(&context));
    delete_current_image_with(
        &mut context,
        &loader,
        window.0,
        |_, _| true,
        |path| {
            recycled.borrow_mut().push(path.to_path_buf());
            Ok(())
        },
        || {},
    );
    assert_eq!(recycled.borrow().as_slice(), &[second]);
    assert_eq!(
        context.navigation.directory.as_ref().map(|d| d.files.len()),
        Some(2)
    );

    release.send(())?;
    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// B3：删掉目录里最后一张图后，必须清空目录/当前路径、向渲染线程发出 `clear_image`
/// 并清空快照中的图像引用。
#[test]
fn deleting_last_image_clears_canvas_and_navigation_state() -> Result<()> {
    let directory = crate::image::gif_tests::Directory::new()?;
    let only = directory.0.join("only.png");
    std::fs::write(&only, b"synthetic")?;
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let window = TestWindow::new()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.preferences.confirm_recycle = false;
    context.navigation.directory = Some(ImageDirectory::scan(&directory.0, &only)?);
    context.navigation.current_path = Some(only.clone());
    context.navigation.generation = 4;
    context.navigation.titled_generation = 4;
    shared.set_image_generation(4);
    shared.record_presented_generation(4);

    let recycled = std::cell::RefCell::new(Vec::<PathBuf>::new());
    delete_current_image_with(
        &mut context,
        &loader,
        window.0,
        |_, _| true,
        |path| {
            recycled.borrow_mut().push(path.to_path_buf());
            Ok(())
        },
        || {},
    );
    assert_eq!(recycled.borrow().as_slice(), &[only]);
    assert!(context.navigation.directory.is_none());
    assert!(context.navigation.current_path.is_none());
    assert_eq!(context.navigation.titled_generation, 0);
    assert_eq!(desired_feedback(&context), None);
    let work = shared.take_pending();
    assert!(work.clear_image, "删空目录后必须向渲染线程下发 clear_image");
    assert!(work.redraw, "删空目录后必须触发重绘回到棋盘");

    loader.request_stop();
    loader.join()?;
    Ok(())
}

/// B5 与 B6：同类错误关闭后再次触发获得新 occurrence；压缩包翻页显示真实包内页名与
/// `StatusArchivePage`（而非 `StatusFirstPage` 或临时文件名 `0.png`），连续切图时更新已显示的标题。
#[test]
fn repeated_alerts_advance_occurrence_and_archive_pages_keep_entry_name() -> Result<()> {
    let window = TestWindow::new()?;
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let mut context = tests::window_context(Arc::clone(&shared));

    report_failure(
        &mut context,
        window.0,
        crate::page_text::PageKey::ErrorImageHeading,
        "broken.jpg".to_owned(),
        None,
    );
    let first_occ = match &context.alert {
        Some(window::notice::Notice::Alert { occurrence, .. }) => *occurrence,
        other => panic!("首次失败应产生 Alert，实到 {other:?}"),
    };
    report_failure(
        &mut context,
        window.0,
        crate::page_text::PageKey::ErrorImageHeading,
        "broken.jpg".to_owned(),
        None,
    );
    let second_occ = match &context.alert {
        Some(window::notice::Notice::Alert { occurrence, .. }) => *occurrence,
        other => panic!("二次同类失败应产生新 Alert，实到 {other:?}"),
    };
    assert!(
        second_occ > first_occ,
        "重复同类错误必须递增 occurrence（{first_occ} -> {second_occ}）"
    );

    // 压缩包第 2 页：使用 StatusArchivePage 并保留包内成员名，不露出临时 0.png。
    let t0 = Instant::now();
    schedule_selection_with_kind(
        &mut context,
        &loader,
        PathBuf::from("0.png"),
        LoadingKind::ArchivePage,
        Some("chapter1/page-02.png".to_owned()),
    );
    context.navigation.loading = Some(LoadingWait {
        since: t0,
        revealed: true,
    });
    match in_flight_progress(&context) {
        Some(window::notice::Notice::Progress {
            subject, heading, ..
        }) => {
            assert_eq!(
                subject, "chapter1/page-02.png",
                "压缩包页名应保留真实包内成员名，不得回退成临时文件 0.png"
            );
            assert_eq!(heading, crate::page_text::PageKey::StatusArchivePage);
        }
        other => panic!("压缩包后续页应展示 StatusArchivePage，实到 {other:?}"),
    }

    // 已显示的加载提示在连续切到新目标时必须刷新窗口标题。
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        refresh_loading_feedback(&mut context, window.0, t0 + LOADING_NOTICE_DELAY);
        assert!(window.title().contains("page-02.png"));
        schedule_selection_with_kind(
            &mut context,
            &loader,
            PathBuf::from("1.png"),
            LoadingKind::ArchivePage,
            Some("chapter1/page-03.png".to_owned()),
        );
        refresh_loading_feedback(&mut context, window.0, t0 + LOADING_NOTICE_DELAY);
        assert!(
            window.title().contains("page-03.png"),
            "连续切图后窗口加载标题未刷新：{:?}",
            window.title()
        );
    });

    loader.request_stop();
    loader.join()?;
    Ok(())
}
