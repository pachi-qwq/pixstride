//! RAW 预览与显影共用同一选择代际，标题只跟随已呈现的内容。

use super::*;
use crate::image::{
    ImageContent,
    raw::{preview_failure, preview_label, tests::write_dual_dng},
};
use std::{path::Path, sync::mpsc};
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

#[test]
fn title_waits_for_full_present_and_counts_one_selection() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    let mut context = tests::window_context(Arc::clone(&shared));
    context.navigation.generation = 2;
    context.navigation.raw_preview_generation = Some(2);
    shared.set_image_generation(2);
    shared.record_image_present(1, false);
    assert!(!presented_title_due(&mut context));
    shared.record_image_present(2, true);
    assert!(presented_title_due(&mut context));
    context.navigation.titled_generation = 2;
    assert!(!presented_title_due(&mut context));
    assert_eq!(
        title_state(&context).as_deref(),
        Some(crate::image::raw::preview_label())
    );
    let selections = shared
        .metrics
        .lock()
        .unwrap()
        .counter(Counter::ImageSelectionPresented);
    shared.record_image_present(2, false);
    assert!(presented_title_due(&mut context));
    assert!(title_state(&context).is_none());
    assert!(!presented_title_due(&mut context));
    assert_eq!(
        shared
            .metrics
            .lock()
            .unwrap()
            .counter(Counter::ImageSelectionPresented),
        selections
    );
    Ok(())
}

pub(crate) struct Frame {
    generation: u64,
    source: SourceIdentity,
    checksum: u32,
    release: mpsc::Sender<()>,
}

/// 只在本探针安装观察器后回读 GPU。放行前 UI 必须仍能识别上一帧。
pub(crate) fn before_present(
    observer: &mpsc::Sender<Frame>,
    generation: u64,
    source: &SourceIdentity,
    pixels: &[u8],
) -> Result<()> {
    let (release, wait) = mpsc::channel();
    let frame = Frame {
        generation,
        source: source.clone(),
        checksum: crc32fast::hash(pixels),
        release,
    };
    if observer.send(frame).is_ok() {
        wait.recv_timeout(Duration::from_secs(10))
            .context("RAW 探针未放行 Present")?;
    }
    Ok(())
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 1024];
    // SAFETY: 主窗口属于当前测试线程，绑定按数组长度限制写入。
    let count = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..count as usize])
}

/// 只在正式 ready 事件到达时处理加载与标题。超时轮询仅观察探针本身，避免掩盖漏通知。
fn pump_until(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: HWND,
    mut done: impl FnMut(&WindowContext) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(context) {
        anyhow::ensure!(
            Instant::now() < deadline,
            "RAW 窗口超时，代际 {}，标题 {}",
            context.navigation.generation,
            title(hwnd)
        );
        // SAFETY: ImageLoader 在整次等待期间持有事件，当前线程拥有窗口及消息队列。
        let event = unsafe {
            MsgWaitForMultipleObjects(Some(&[loader.ready_handle()]), false, 10, QS_ALLINPUT)
        };
        anyhow::ensure!(event != WAIT_FAILED, "RAW 窗口等待事件失败");
        if event == WAIT_OBJECT_0 {
            process_loader_ready(context, loader, hwnd);
        }
        let mut message = MSG::default();
        // SAFETY: 只分发本线程从系统队列取出的有效消息，主窗口在探针结束后才销毁。
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

fn next_frame(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: HWND,
    frames: &mpsc::Receiver<Frame>,
    content: ImageContent,
) -> Result<Frame> {
    let mut frame = None;
    pump_until(context, loader, hwnd, |_| {
        frame = frames.try_recv().ok();
        frame.is_some()
    })?;
    let frame = frame.unwrap();
    assert_eq!(frame.generation, context.navigation.generation);
    assert_eq!(frame.source.content, content);
    let path = context.navigation.current_path.as_ref().unwrap();
    assert!(frame.source.same_revision(&SourceIdentity::read(path)?));
    Ok(frame)
}

fn presented(context: &WindowContext, preview: bool) -> bool {
    let metrics = context.shared.metrics.lock().unwrap();
    metrics.presented_generation() == context.navigation.generation
        && metrics.presented_raw_preview == preview
        && context.navigation.titled_generation == context.navigation.generation
        && (context.navigation.raw_preview_generation == Some(context.navigation.generation))
            == preview
}

fn replacement(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: HWND,
    frames: &mpsc::Receiver<Frame>,
    path: &Path,
    preview_size: &str,
) -> Result<()> {
    let (copied, release) = loader.hold_copy_for_test();
    schedule_selection(context, loader, path.to_owned());
    let generation = context.navigation.generation;
    let preview = next_frame(context, loader, hwnd, frames, ImageContent::RawPreview)?;
    preview.release.send(())?;
    pump_until(context, loader, hwnd, |ctx| presented(ctx, true))?;
    let shown = title(hwnd);
    assert!(
        shown.contains(preview_label()) && shown.contains(preview_size),
        "{shown}"
    );
    copied.recv_timeout(Duration::from_secs(5))?;
    release.send(())?;
    let full = next_frame(context, loader, hwnd, frames, ImageContent::Static)?;
    assert_eq!(full.generation, generation);
    assert_ne!(preview.checksum, full.checksum, "两次渲染目标像素完全相同");
    // 即使 GPU 已上传同尺寸显影帧，Present 返回前也不能改标题。
    refresh_presented_title(context, hwnd);
    assert!(title(hwnd).contains(preview_label()));
    full.release.send(())?;
    pump_until(context, loader, hwnd, |ctx| presented(ctx, false))?;
    let final_title = title(hwnd);
    assert!(
        !final_title.contains(preview_label()) && final_title.contains("64 × 96"),
        "{final_title}"
    );
    assert!(final_title.contains(path.file_name().unwrap().to_str().unwrap()));
    println!(
        "RAW generation={generation} preview={:08x} full={:08x} {shown} -> {final_title}",
        preview.checksum, full.checksum
    );
    Ok(())
}

#[test]
#[ignore = "Release RAW 窗口验收，需要隔离桌面、D3D11 和 Microsoft Raw Image Extension"]
fn release_raw_viewer() -> Result<()> {
    anyhow::ensure!(
        !cfg!(debug_assertions),
        "请用 release 构建运行 RAW 窗口探针"
    );
    let root =
        PathBuf::from(std::env::var_os("PIXSTRIDE_TEST_ROOT").context("需要 PIXSTRIDE_TEST_ROOT")?)
            .join(format!(
                "raw-viewer-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            ));
    std::fs::create_dir_all(&root)?;
    let small = root.join("small.dng");
    let equal = root.join("equal.dng");
    let late = root.join("late.dng");
    let broken = root.join("broken.dng");
    {
        let _com = crate::image::ComMta::initialize()?;
        write_dual_dng(&small, 24, 16, true)?;
        write_dual_dng(&equal, 96, 64, true)?;
        write_dual_dng(&late, 48, 32, true)?;
        write_dual_dng(&broken, 24, 16, false)?;
    }
    fullscreen_tests::run_viewer_session(|context, loader, hwnd, shared| {
        let (observer, frames) = mpsc::channel();
        *shared.raw_frames.lock().unwrap() = Some(observer);
        replacement(context, loader, hwnd, &frames, &small, "16 × 24")?;
        replacement(context, loader, hwnd, &frames, &equal, "64 × 96")?;

        // 暂停解码直到 GPU 探测结束，再让两条真实消息排队，切图后才交给 UI。
        let (held, start) = loader.hold_decode_for_test();
        held.recv_timeout(Duration::from_secs(5))?;
        let (copied, finish) = loader.hold_copy_for_test();
        schedule_selection(context, loader, late);
        let stale = context.navigation.generation;
        pump_until(context, loader, hwnd, |_| {
            loader.decode_queued_for_test(stale)
        })?;
        start.send(())?;
        copied.recv_timeout(Duration::from_secs(5))?;
        let (idle, resume) = loader.hold_decode_for_test();
        finish.send(())?;
        idle.recv_timeout(Duration::from_secs(5))?;
        let delayed: Vec<_> = std::iter::from_fn(|| loader.try_receive()).collect();
        let [
            LoaderMessage::RawPreview {
                generation: first, ..
            },
            LoaderMessage::Current {
                generation: second,
                result: Ok(_),
                ..
            },
        ] = delayed.as_slice()
        else {
            bail!("应收到前一张图的预览和显影结果");
        };
        assert_eq!((*first, *second), (stale, stale));
        schedule_selection(context, loader, broken.clone());
        let generation = context.navigation.generation;
        let before = title(hwnd);
        process_loader_batch(context, loader, hwnd, delayed);
        assert_eq!(title(hwnd), before);
        assert_ne!(context.navigation.raw_preview_generation, Some(stale));
        assert!(!shared.can_present_image_generation(stale));
        assert!(shared.pending().image_update.is_none());
        resume.send(())?;
        let preview = next_frame(context, loader, hwnd, &frames, ImageContent::RawPreview)?;
        preview.release.send(())?;
        pump_until(context, loader, hwnd, |ctx| {
            presented(ctx, true) && ctx.alert.is_some()
        })?;
        assert!(
            matches!(&context.alert,Some(window::notice::Notice::Alert{summary,..}) if summary==preview_failure())
        );
        let shown = title(hwnd);
        assert!(
            shown.contains("broken.dng")
                && shown.contains("16 × 24")
                && shown.contains(preview_label()),
            "{shown}"
        );
        assert_eq!(context.navigation.generation, generation);
        assert_eq!(context.navigation.current_path.as_ref(), Some(&broken));
        println!(
            "RAW stale={stale} dropped=2 failed={generation} retained={:08x} {shown}",
            preview.checksum
        );
        Ok(())
    })
}

#[test]
#[ignore = "使用 PIXSTRIDE_TEST_ROOT 中的合成 DNG 验证导航，不创建窗口"]
fn pending_step_and_new_selection_reject_delayed_raw_preview() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let root =
        PathBuf::from(std::env::var_os("PIXSTRIDE_TEST_ROOT").context("需要 PIXSTRIDE_TEST_ROOT")?);
    std::fs::create_dir_all(&root)?;
    let file = root.join(format!("pending-{}.dng", std::process::id()));
    write_dual_dng(&file, 24, 16, true)?;
    let (shared, _wake) = tests::test_shared()?;
    let loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    let mut context = tests::window_context(Arc::clone(&shared));
    let previous = PathBuf::from("old.dng");
    context.navigation.current_path = Some(previous.clone());
    context.navigation.preserve_selection();
    schedule_selection(&mut context, &loader, file.clone());
    let generation = context.navigation.generation;
    let deadline = Instant::now() + Duration::from_secs(10);
    let (image, requested_at) = loop {
        anyhow::ensure!(Instant::now() < deadline, "未收到 RAW 预览");
        match loader.try_receive() {
            Some(LoaderMessage::IdentityResolved {
                path,
                requested_at,
                result,
                preloads,
                ..
            }) => {
                loader.request_decode(ResolvedSelection {
                    generation,
                    path,
                    requested_at,
                    identity: result.map_err(anyhow::Error::msg)?,
                    preloads,
                });
            }
            Some(LoaderMessage::RawPreview {
                image,
                requested_at,
                ..
            }) => break (image, requested_at),
            Some(other) => bail!("预览前收到其他消息 {other:?}"),
            None => thread::sleep(Duration::from_millis(1)),
        }
    };
    let preview = || LoaderMessage::RawPreview {
        generation,
        path: file.clone(),
        requested_at,
        image: Arc::clone(&image),
    };
    navigate_once(&mut context, &loader, 1);
    assert_eq!(context.navigation.pending_steps, 1);
    // 这两次预览都必须在访问窗口前被丢弃。相对目录条目避免写入最近目录。
    process_loader_batch(&mut context, &loader, HWND::default(), [preview()]);
    assert_eq!(context.navigation.pending_steps, 1);
    assert_eq!(
        context
            .navigation
            .fallback
            .as_ref()
            .and_then(|s| s.path.as_ref()),
        Some(&previous)
    );
    assert!(shared.pending().image_update.is_none());
    let next = PathBuf::from("next.dng");
    let directory = ImageDirectory {
        files: vec![PathBuf::from("current.dng"), next.clone()],
        selected: 0,
    };
    let order = context.preferences.sort;
    process_loader_batch(
        &mut context,
        &loader,
        HWND::default(),
        [
            LoaderMessage::Directory {
                generation,
                order,
                result: Ok(directory),
            },
            preview(),
        ],
    );
    assert_eq!(context.navigation.pending_steps, 0);
    assert_eq!(context.navigation.generation, generation + 1);
    assert_eq!(context.navigation.current_path.as_ref(), Some(&next));
    assert_eq!(
        context
            .navigation
            .fallback
            .as_ref()
            .and_then(|s| s.path.as_ref()),
        Some(&previous)
    );
    assert!(shared.pending().image_update.is_none());
    assert!(context.navigation.raw_preview_generation.is_none());
    Ok(())
}
