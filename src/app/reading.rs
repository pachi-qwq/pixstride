//! 连续阅读与查看信息。计时和阅读方向由 UI 线程持有。

use super::*;
use std::collections::{BTreeSet, HashMap};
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

/// 双页的偏移量改变第一组从哪一页开始，阅读方向只改变左右顺序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SpreadLayout {
    #[default]
    Single,
    Double {
        cover_single: bool,
        offset: bool,
    },
}

/// 下标始终按文件顺序计数。即使从右向左读，主图也是较早的一页。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActiveSpread {
    Single(usize),
    Pair {
        primary: usize,
        companion: usize,
        rtl: bool,
    },
}

impl ActiveSpread {
    pub(super) fn primary(self) -> usize {
        match self {
            Self::Single(index) => index,
            Self::Pair { primary, .. } => primary,
        }
    }

    pub(super) fn companion(self) -> Option<usize> {
        match self {
            Self::Single(_) => None,
            Self::Pair { companion, .. } => Some(companion),
        }
    }

    pub(super) fn last(self) -> usize {
        self.companion().unwrap_or_else(|| self.primary())
    }
}

/// 只记录当前书中已取得的显示尺寸。按页号查最近的单页分界，跳转不用遍历此前的所有页。
#[derive(Default)]
pub(super) struct SpreadMetricsCache {
    sizes: HashMap<usize, (u32, u32)>,
    singles: BTreeSet<usize>,
}

impl SpreadMetricsCache {
    pub(super) fn clear(&mut self) {
        self.sizes.clear();
        self.singles.clear();
    }

    pub(super) fn get(&self, index: usize) -> Option<(u32, u32)> {
        self.sizes.get(&index).copied()
    }

    /// 尺寸已按 EXIF 纠正。用整数比较 23/20，恰好等于 1.15 的窄边界仍可拼排。
    pub(super) fn record(&mut self, index: usize, size: (u32, u32)) {
        let previous = self.get(index);
        if previous == Some(size) {
            return;
        }
        self.sizes.insert(index, size);
        if size.0 == 0 || size.1 == 0 || u64::from(size.0) * 20 > u64::from(size.1) * 23 {
            self.mark_single(index);
        } else if previous.is_some() {
            // 首次读到尺寸前，副页可能已因解码失败标为单页。补记主图尺寸时保留这个标记。
            self.singles.remove(&index);
        }
    }

    /// 无法作为副页解码或上传时单独打开，避免下一次翻页越过该页。
    pub(super) fn mark_single(&mut self, index: usize) {
        self.singles.insert(index);
    }
}

/// 找出包含指定页的对开。未知尺寸先按普通页排，等临近页解码后用新尺寸重算。
pub(super) fn resolve_spread(
    index: usize,
    total: usize,
    layout: SpreadLayout,
    rtl: bool,
    metrics: &SpreadMetricsCache,
) -> ActiveSpread {
    let index = index.min(total.saturating_sub(1));
    let SpreadLayout::Double {
        cover_single,
        offset,
    } = layout
    else {
        return ActiveSpread::Single(index);
    };
    let first = usize::from(cover_single ^ offset);
    if index < first || metrics.singles.contains(&index) || total == 0 {
        return ActiveSpread::Single(index);
    }
    // 宽页两边分别配对。宽页前若只剩一张，就让那张单独显示。
    let start = metrics
        .singles
        .range(..index)
        .next_back()
        .map_or(first, |last| last + 1);
    let primary = index - (index - start) % 2;
    let companion = primary + 1;
    if companion >= total || metrics.singles.contains(&companion) {
        ActiveSpread::Single(primary)
    } else {
        ActiveSpread::Pair {
            primary,
            companion,
            rtl,
        }
    }
}

/// 按实际占用页数前进或后退。方向键已在输入处按阅读方向转换，这里不再反转。
pub(super) fn step_spread(
    mut current: ActiveSpread,
    delta: isize,
    total: usize,
    layout: SpreadLayout,
    rtl: bool,
    metrics: &SpreadMetricsCache,
) -> usize {
    for _ in 0..delta.unsigned_abs() {
        let index = if delta > 0 {
            let next = current.last().saturating_add(1);
            if next >= total {
                break;
            }
            next
        } else if let Some(previous) = current.primary().checked_sub(1) {
            previous
        } else {
            break;
        };
        current = resolve_spread(index, total, layout, rtl, metrics);
    }
    current.primary().min(total.saturating_sub(1))
}

/// 只在无法继续滚动时收集滚轮增量。换向或离开边缘后重新计数。
#[derive(Default)]
pub(crate) struct EdgeTurnAccumulator {
    units: i32,
    last: Option<Instant>,
}

impl EdgeTurnAccumulator {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn push(&mut self, delta: i16, now: Instant) -> bool {
        if delta == 0 {
            return false;
        }
        let delta = i32::from(delta);
        if self.units.signum() != delta.signum()
            || self.last.is_some_and(|last| {
                now.saturating_duration_since(last) > Duration::from_millis(500)
            })
        {
            self.reset();
        }
        self.units += delta;
        self.last = Some(now);
        // 一格标准滚轮为 120。触摸板的小增量累计到两格才翻一次。
        if self.units.abs() >= 240 {
            self.reset();
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(crate) struct ReadingState {
    pub(crate) mode: ReadingMode,
    pub(crate) layout: SpreadLayout,
    pub(crate) gap_px: f32,
    pub(super) metrics: SpreadMetricsCache,
    pub(crate) edge: EdgeTurnAccumulator,
    /// 正等待解码的副页位置。窗口线程收到结果后还要核对当前书和主图代际。
    pub(super) requested_companion: Option<usize>,
    pub(super) companion: Option<(usize, Arc<DecodedImage>)>,
    pub(super) bottom: bool,
    pub(crate) interval: Option<u32>,
    observed: Option<(u64, Instant)>,
    previous_view: Option<ViewMode>,
}

impl ReadingState {
    pub(super) fn toggle_spread(&mut self) {
        self.layout = match self.layout {
            SpreadLayout::Single => SpreadLayout::Double {
                cover_single: true,
                offset: false,
            },
            SpreadLayout::Double { .. } => SpreadLayout::Single,
        };
    }

    pub(super) fn toggle_offset(&mut self) {
        if self.layout == SpreadLayout::Single {
            self.toggle_spread();
        }
        if let SpreadLayout::Double { offset, .. } = &mut self.layout {
            *offset = !*offset;
        }
    }

    pub(super) fn toggle_gap(&mut self) {
        if self.layout == SpreadLayout::Single {
            self.toggle_spread();
        }
        self.gap_px = if self.gap_px == 0.0 { 4.0 } else { 0.0 };
    }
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

    const DOUBLE: SpreadLayout = SpreadLayout::Double {
        cover_single: true,
        offset: false,
    };

    #[test]
    fn cover_and_tail_are_single_and_rtl_only_changes_screen_order() {
        let metrics = SpreadMetricsCache::default();
        for rtl in [false, true] {
            let at = |index, total| resolve_spread(index, total, DOUBLE, rtl, &metrics);
            assert_eq!(at(0, 0), ActiveSpread::Single(0));
            assert_eq!(at(1, 1), ActiveSpread::Single(0));
            assert_eq!(at(0, 6), ActiveSpread::Single(0));
            assert_eq!(at(5, 6), ActiveSpread::Single(5));
            let pair = ActiveSpread::Pair {
                primary: 3,
                companion: 4,
                rtl,
            };
            assert_eq!(at(3, 5), pair);
            assert_eq!(at(4, 5), pair);
            assert_eq!(step_spread(pair, -1, 5, DOUBLE, rtl, &metrics), 1);
            assert_eq!(step_spread(pair, 1, 5, DOUBLE, rtl, &metrics), 3);
            assert_eq!(step_spread(pair, 1, 6, DOUBLE, rtl, &metrics), 5);
            assert_eq!(step_spread(pair, -8, 6, DOUBLE, rtl, &metrics), 0);
            assert_eq!(
                resolve_spread(4, 5, SpreadLayout::Single, rtl, &metrics),
                ActiveSpread::Single(4)
            );
        }
    }

    #[test]
    fn offset_pairs_the_first_two_pages_and_gap_only_changes_spacing() {
        let mut reader = ReadingState::default();
        assert_eq!(reader.gap_px, 0.0);
        reader.toggle_offset();
        let first = |layout| resolve_spread(0, 3, layout, false, &SpreadMetricsCache::default());
        let pair = ActiveSpread::Pair {
            primary: 0,
            companion: 1,
            rtl: false,
        };
        assert_eq!(first(reader.layout), pair);
        assert_eq!(
            first(SpreadLayout::Double {
                cover_single: false,
                offset: false
            }),
            pair
        );
        reader.toggle_gap();
        assert_eq!(reader.gap_px, 4.0);
        assert_eq!(first(reader.layout), pair);
        reader.toggle_offset();
        assert_eq!(first(reader.layout), ActiveSpread::Single(0));
        reader.toggle_spread();
        assert_eq!(reader.layout, SpreadLayout::Single);
        reader.toggle_gap();
        assert_eq!(reader.layout, DOUBLE);
        assert_eq!(reader.gap_px, 0.0);
    }

    #[test]
    fn dimensions_discovered_late_repair_pairs_on_each_side_of_a_wide_page() {
        let mut metrics = SpreadMetricsCache::default();
        assert_eq!(metrics.get(498), None);
        assert_eq!(
            resolve_spread(498, 500, DOUBLE, false, &metrics).primary(),
            497
        );
        metrics.record(497, (115, 100));
        metrics.record(498, (116, 100));
        assert_eq!(metrics.get(498), Some((116, 100)));
        assert_eq!(
            resolve_spread(497, 501, DOUBLE, false, &metrics),
            ActiveSpread::Single(497)
        );
        assert_eq!(
            resolve_spread(498, 501, DOUBLE, false, &metrics),
            ActiveSpread::Single(498)
        );
        assert_eq!(
            resolve_spread(500, 501, DOUBLE, false, &metrics).primary(),
            499
        );
        metrics.record(498, (100, 116));
        assert_eq!(
            resolve_spread(497, 501, DOUBLE, false, &metrics).companion(),
            Some(498)
        );
        metrics.mark_single(1);
        metrics.record(1, (200, 300));
        assert_eq!(
            resolve_spread(1, 3, DOUBLE, false, &metrics),
            ActiveSpread::Single(1)
        );
        metrics.clear();
        assert_eq!(metrics.get(498), None);
        assert_eq!(
            resolve_spread(1, 3, DOUBLE, false, &metrics).companion(),
            Some(2)
        );
    }

    #[test]
    fn every_wide_page_pattern_can_be_read_in_both_directions_without_skipping() {
        // 穷举短书，先按文件顺序把相邻窄页分组，再让随机跳转和双向翻页逐项核对。
        const TOTAL: usize = 8;
        for mask in 0..1 << TOTAL {
            let mut metrics = SpreadMetricsCache::default();
            let wide = |i: usize| mask & (1 << i) != 0;
            for i in 0..TOTAL {
                metrics.record(i, if wide(i) { (1800, 1000) } else { (800, 1200) });
            }
            for offset in [false, true] {
                let layout = SpreadLayout::Double {
                    cover_single: true,
                    offset,
                };
                for rtl in [false, true] {
                    let mut expected = Vec::new();
                    let mut index = 0;
                    while index < TOTAL {
                        let paired = (index != 0 || offset)
                            && !wide(index)
                            && index + 1 < TOTAL
                            && !wide(index + 1);
                        let last = index + usize::from(paired);
                        expected.push((index, last));
                        index = last + 1;
                    }
                    for (position, &(first, last)) in expected.iter().enumerate() {
                        for page in first..=last {
                            let spread = resolve_spread(page, TOTAL, layout, rtl, &metrics);
                            assert_eq!((spread.primary(), spread.last()), (first, last));
                            let step =
                                |delta| step_spread(spread, delta, TOTAL, layout, rtl, &metrics);
                            assert_eq!(step(-1), expected[position.saturating_sub(1)].0);
                            assert_eq!(step(1), expected[(position + 1).min(expected.len() - 1)].0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn edge_turn_requires_two_notches_at_the_same_edge_in_one_gesture() {
        let mut edge = EdgeTurnAccumulator::default();
        let now = Instant::now();
        for delta in [-120, -40, -40, -39, 0] {
            assert!(!edge.push(delta, now));
        }
        assert!(edge.push(-1, now));
        assert!(!edge.push(-120, now));
        assert!(!edge.push(120, now));
        let later = now + Duration::from_millis(501);
        assert!(!edge.push(120, later));
        edge.reset();
        assert!(!edge.push(120, later));
        assert!(edge.push(120, later));
        assert!(edge.push(-480, later));
        assert!(!edge.push(-120, later));
    }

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
