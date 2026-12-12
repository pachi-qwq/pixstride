//! 连续阅读与查看信息。计时和阅读方向由 UI 线程持有。

use super::*;
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, MB_ICONINFORMATION, SetTimer},
};

pub(crate) const SLIDESHOW_TIMER: usize = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReadingMode {
    #[default]
    Off,
    LeftToRight,
    RightToLeft,
}

#[derive(Default)]
pub(crate) struct ReadingState {
    pub(crate) mode: ReadingMode,
    pub(crate) interval: Option<u32>,
    observed: Option<(u64, Instant)>,
    previous_view: Option<ViewMode>,
}

pub(super) fn set_mode(context: &mut WindowContext, mode: ReadingMode) {
    if context.reader.mode == mode {
        return;
    }
    window::cancel_drag(context);
    let previous = context.reader.mode;
    context.reader.mode = mode;
    let next = match (previous, mode) {
        (ReadingMode::Off, _) => {
            context.reader.previous_view = Some(context.shared.current_snapshot().view_mode);
            ViewMode::FitWidth
        }
        (_, ReadingMode::Off) => context.reader.previous_view.take().unwrap_or(ViewMode::Fit),
        _ => return,
    };
    context.shared.publish(RequestOrigin::KeyInput, |pending| {
        pending.reading_page = mode != ReadingMode::Off;
        pending.snapshot.view_mode = next;
        pending.snapshot.zoom = 1.0;
        pending.snapshot.pan = (0.0, 0.0);
        if pending.reading_page {
            align_reading_page(pending);
        }
    });
}

pub(super) fn set_slideshow(context: &mut WindowContext, hwnd: HWND, interval: Option<u32>) {
    if context.reader.interval.is_some() {
        // SAFETY: 计时器由本 UI 线程在同一 HWND 上建立；停止时不再需要后续 WM_TIMER。
        let _ = unsafe { KillTimer(Some(hwnd), SLIDESHOW_TIMER) };
    }
    context.reader.interval = None;
    context.reader.observed = None;
    let Some(seconds) = interval else { return };
    if context.navigation.current_path.is_none() {
        show_non_modal_error(hwnd, "请先打开图片或漫画压缩包，再启动幻灯片");
        return;
    }
    // SAFETY: 窗口属于当前 UI 线程，使用消息式计时器，无回调和额外指针。
    if unsafe { SetTimer(Some(hwnd), SLIDESHOW_TIMER, 200, None) } == 0 {
        show_error(hwnd, "无法启动幻灯片计时器");
        return;
    }
    context.reader.interval = Some(seconds);
}

pub(super) fn tick(context: &mut WindowContext, loader: &ImageLoader, hwnd: HWND) {
    let Some(interval) = context.reader.interval else {
        return;
    };
    if context.navigation.directory.is_none() && context.navigation.archive.is_none() {
        return;
    }
    let generation = context.navigation.generation;
    let presented = context
        .shared
        .metrics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .presented_generation();
    let snapshot = context.shared.current_snapshot();
    if presented == 0 || generation != presented || snapshot.width == 0 || snapshot.height == 0 {
        context.reader.observed = None;
        return;
    }
    let now = Instant::now();
    if !slide_due(
        &mut context.reader.observed,
        generation,
        now,
        Duration::from_secs(u64::from(interval)),
    ) {
        return;
    }
    let before = context.navigation.generation;
    navigate_once(context, loader, 1);
    if context.navigation.generation == before {
        set_slideshow(context, hwnd, None);
    }
}

fn slide_due(
    observed: &mut Option<(u64, Instant)>,
    generation: u64,
    now: Instant,
    delay: Duration,
) -> bool {
    match *observed {
        Some((last, start)) if last == generation => now.saturating_duration_since(start) >= delay,
        _ => {
            *observed = Some((generation, now));
            false
        }
    }
}

pub(super) fn show_info(context: &WindowContext, hwnd: HWND) {
    let Some(path) = context.navigation.current_path.as_ref() else {
        show_non_modal_error(hwnd, "请先打开图片");
        return;
    };
    let (size, scale) = context.shared.image_geometry(context.navigation.generation);
    let format = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_uppercase();
    let (name, bytes) = if let Some(archive) = &context.navigation.archive {
        let entry = &archive.reader.entries()[archive.index];
        (
            format!("{} · {}", archive.reader.source().display(), entry.name),
            Some(entry.size),
        )
    } else {
        (
            path.display().to_string(),
            std::fs::metadata(path).ok().map(|metadata| metadata.len()),
        )
    };
    let mut text = format!("{name}\n格式：{format}");
    use std::fmt::Write;
    if let Some(bytes) = bytes {
        let _ = write!(text, "\n文件大小：{bytes} 字节");
    }
    if let (Some((width, height)), Some(scale)) = (size, scale) {
        let _ = write!(
            text,
            "\n像素尺寸：{width} × {height}\n显示比例：{:.1}%",
            scale * 100.0
        );
    }
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: owner 有效；文本缓冲在模态调用期间保持有效。
    unsafe {
        MessageBoxW(
            Some(hwnd),
            windows::core::PCWSTR(text.as_ptr()),
            w!("图片信息"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_starts_at_the_top_and_reverses_physical_navigation() -> Result<()> {
        let (shared, _wake) = super::super::tests::test_shared()?;
        shared.resize(600, 500);
        shared.activate_view(0, (400, 1200), ViewOrientation::IDENTITY);
        let mut context = super::super::tests::window_context(Arc::clone(&shared));
        set_mode(&mut context, ReadingMode::RightToLeft);
        let reading = view_transform(&shared.pending()).unwrap();
        assert_eq!(reading.offset.1, 0.0);
        assert_eq!(reading.scale, 1.5);
        shared.scroll_reading(-5000.0);
        assert_eq!(view_transform(&shared.pending()).unwrap().offset.1, -1300.0);
        assert_eq!(
            context.orient_input_action(WindowAction::Next),
            WindowAction::Previous
        );
        assert_eq!(
            context.orient_input_action(WindowAction::NavigateOnce(-1)),
            WindowAction::NavigateOnce(1)
        );
        set_mode(&mut context, ReadingMode::Off);
        assert_eq!(shared.current_snapshot().view_mode, ViewMode::Fit);
        Ok(())
    }

    #[test]
    fn zoom_lock_preserves_the_effective_ratio_when_the_image_size_changes() -> Result<()> {
        let (shared, _wake) = super::super::tests::test_shared()?;
        shared.resize(900, 600);
        shared.activate_view(0, (900, 600), ViewOrientation::IDENTITY);
        shared.zoom_by(2.0);
        shared.pending().lock_zoom = true;
        shared.set_image_generation(1);
        shared.activate_view(1, (450, 300), ViewOrientation::IDENTITY);
        assert_eq!(view_transform(&shared.pending()).unwrap().scale, 2.0);
        assert_eq!(shared.current_snapshot().zoom, 1.0);
        shared.pending().lock_zoom = false;
        shared.set_image_generation(2);
        shared.activate_view(2, (200, 200), ViewOrientation::IDENTITY);
        assert_eq!(view_transform(&shared.pending()).unwrap().scale, 3.0);
        Ok(())
    }

    #[test]
    fn slide_delay_restarts_when_a_new_page_is_presented() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut observed = None;
        assert!(!slide_due(&mut observed, 1, start, second));
        assert!(slide_due(&mut observed, 1, start + second, second));
        assert!(!slide_due(&mut observed, 2, start + second, second));
        assert!(slide_due(&mut observed, 2, start + second * 2, second));
    }
}
