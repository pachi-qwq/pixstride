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
    let due = context
        .navigation
        .loading_title_due
        .context("翻图未安排加载提示")?;
    navigate(&mut context, &loader, 1);
    stop_navigation(&mut context, &loader);
    assert_eq!(context.navigation.loading_title_due, Some(due));
    refresh_loading_title(&mut context, window.0, due - Duration::from_millis(1));
    assert!(window.title().starts_with("Pixstride — a.jpg | "));
    // 这条断言比对的是界面文字，必须钉住语言：并发跑的文案用例会临时切 locale，
    // 不包这层就会出现"只有全套件一起跑才红"的偶发结果。
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        refresh_loading_title(&mut context, window.0, due);
        assert_eq!(window.title(), "Pixstride — 正在加载：c.bmp | 3 / 3");

        let target = context.navigation.generation;
        shared.record_presented_generation(target);
        refresh_presented_title(&mut context, window.0);
        assert!(window.title().starts_with("Pixstride — c.bmp | "));
        assert!(!window.title().contains("正在加载"));
    });

    navigate(&mut context, &loader, -1);
    let quick_due = context
        .navigation
        .loading_title_due
        .context("翻图未安排加载提示")?;
    crate::i18n::with_locale(crate::i18n::Locale::ZhCn, || {
        shared.record_presented_generation(context.navigation.generation);
        refresh_presented_title(&mut context, window.0);
        refresh_loading_title(&mut context, window.0, quick_due);
        assert!(window.title().starts_with("Pixstride — b.png | "));
        assert!(!window.title().contains("正在加载"));
    });
    release.send(())?;
    Ok(())
}
