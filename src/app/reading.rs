//! 连续阅读与查看信息。计时和阅读方向由 UI 线程持有。

use super::*;
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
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
        show_non_modal_error(
            hwnd,
            crate::page_text::p(crate::page_text::PageKey::SlideshowNeedImage),
        );
        return;
    }
    // SAFETY: 窗口属于当前 UI 线程，使用消息式计时器，无回调和额外指针。
    if unsafe { SetTimer(Some(hwnd), SLIDESHOW_TIMER, 200, None) } == 0 {
        show_error(
            hwnd,
            crate::page_text::p(crate::page_text::PageKey::SlideshowTimerFailed),
        );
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

/// 从当前导航与渲染状态拼出「图片信息」的目标快照。
///
/// 没有正在显示的图片时返回 `None`（调用方给标题栏提示，不弹空窗口）。压缩包成员用的是
/// **解盘后的临时文件路径**：`src/image/archive.rs` 会把选中成员完整解到临时目录，
/// 所以 EXIF 读取与普通文件走同一条路，不需要新的读成员通路。
pub(super) fn info_target(context: &WindowContext) -> Option<crate::window::info::InfoTarget> {
    let path = context.navigation.current_path.as_ref()?;
    let (size, scale) = context.shared.image_geometry(context.navigation.generation);
    let format_label = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_uppercase();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    if let Some(archive) = &context.navigation.archive {
        let entry = &archive.reader.entries()[archive.index];
        // 压缩包成员的展示名取包内条目文件名，避免露出暂存序号文件（如 0.png）。
        let archive_file_name = entry
            .name
            .rsplit(['/', '\\'])
            .next()
            .filter(|part| !part.is_empty())
            .unwrap_or(&entry.name)
            .to_owned();
        return Some(crate::window::info::InfoTarget {
            generation: context.navigation.generation,
            file_name: archive_file_name,
            location: archive.reader.source().display().to_string(),
            archive_member: Some(entry.name.clone()),
            source_path: path.clone(),
            width: size.map_or(0, |(width, _)| width),
            height: size.map_or(0, |(_, height)| height),
            zoom_percent: scale.map_or(0, |scale| (scale * 100.0).round() as u32),
            // 成员大小取中央目录的解压后长度，不是临时文件大小（两者对 Deflate 必然不同）。
            file_size: Some(entry.size),
            format_label,
        });
    }
    Some(crate::window::info::InfoTarget {
        generation: context.navigation.generation,
        location: path
            .parent()
            .map(|parent| parent.display().to_string())
            .unwrap_or_default(),
        archive_member: None,
        source_path: path.clone(),
        width: size.map_or(0, |(width, _)| width),
        height: size.map_or(0, |(_, height)| height),
        zoom_percent: scale.map_or(0, |scale| (scale * 100.0).round() as u32),
        file_size: std::fs::metadata(path).ok().map(|metadata| metadata.len()),
        format_label,
        file_name,
    })
}

pub(super) fn show_info(context: &mut WindowContext, hwnd: HWND) {
    let Some(target) = info_target(context) else {
        show_non_modal_error(hwnd, crate::i18n::t(crate::i18n::TextKey::ErrorNoImage));
        return;
    };
    context.shared.animation_dialog(true);
    let opened = crate::window::info::show(
        hwnd,
        context.info_window,
        &target,
        context.preferences.info_file_default,
    );
    super::end_dialog(context, hwnd);
    match opened {
        Ok(handle) => context.info_window = handle,
        Err(error) => show_error(
            hwnd,
            &crate::page_text::formatted(
                crate::page_text::PageKey::ErrorInfoOpen,
                &[&format!("{error:#}")],
            ),
        ),
    }
}

/// 图片换了（或标题刷新了）之后，把新的代际与数据交给已打开的信息窗口；
/// 删空目录导致无图时明确清空信息窗口，避免旧信息和在途 EXIF 残留。
pub(super) fn sync_info(context: &WindowContext) {
    if context.info_window.is_none() {
        return;
    }
    match info_target(context) {
        Some(target) => crate::window::info::update(
            context.info_window,
            &target,
            context.preferences.info_file_default,
        ),
        None => crate::window::info::clear(context.info_window, context.navigation.generation),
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
