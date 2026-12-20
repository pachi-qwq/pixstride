//! 在 UI 线程协调对开排版、按需解码和翻页。页码以目录或压缩包中的索引为准。

use super::reading::{ActiveSpread, ReadingMode, SpreadLayout, resolve_spread, step_spread};
use super::*;
use crate::image::worker::PageSource;
use crate::view_transform::{SPREAD_GPU_BYTES, spread_size};

impl PendingState {
    pub(super) fn clear_companion(&mut self) {
        self.snapshot.companion_image = None;
        self.companion = None;
        self.companion_rejected = false;
        self.spread_size = None;
    }

    fn align_edge(&mut self, bottom: bool) {
        self.snapshot.pan.1 = 0.0;
        if let Some(view) = view_transform(self) {
            let top = view.offset.1.min(0.0);
            self.snapshot.pan.1 = if bottom { top } else { -top };
        }
    }
}

impl Shared {
    /// 旧代上传失败不能拆散新一对页面。仅通知 UI 重排仍在等待这个纹理的对开。
    pub(crate) fn reject_companion(&self, generation: u64, key: &SourceIdentity) {
        let mut p = self.pending();
        if p.image_generation == generation && p.snapshot.companion_image.as_ref() == Some(key) {
            p.clear_companion();
            p.companion_rejected = true;
            drop(p);
            self.wake_ui();
        }
    }
}

impl WindowContext {
    /// 只有在已显示的页面边缘继续滚动才会翻页。翻页期间丢弃旧页的滚轮余量。
    pub(crate) fn scroll_reading(&mut self, delta: i16) {
        let generation = self.navigation.generation;
        if generation == 0 || self.shared.presented_generation() != generation {
            return;
        }
        if !self.shared.scroll_reading(f64::from(delta) * 0.8) {
            self.reader.edge.reset();
        } else if self.reader.edge.push(delta, Instant::now()) {
            self.action = Some(WindowAction::TurnAtEdge(if delta < 0 { 1 } else { -1 }));
        }
    }
}

pub(super) fn enabled(context: &WindowContext) -> bool {
    context.navigation.tiff.is_none()
        && context.reader.layout != SpreadLayout::Single
        && context.reader.mode != ReadingMode::Off
}

pub(super) fn reset_book(context: &mut WindowContext) {
    context.reader.metrics.clear();
    context.reader.companion = None;
    context.reader.requested_companion = None;
    context.reader.edge.reset();
    context.reader.bottom = false;
    context.shared.pending().clear_companion();
}

fn position(context: &WindowContext) -> Option<(usize, usize)> {
    let nav = &context.navigation;
    if let Some(book) = &nav.archive {
        return Some((
            nav.archive_target.unwrap_or(book.index),
            book.reader.entries().len(),
        ));
    }
    nav.directory
        .as_ref()
        .map(|dir| (dir.selected, dir.files.len()))
}

pub(super) fn single(context: &mut WindowContext) {
    if let Some((index, _)) = position(context) {
        context.reader.metrics.mark_single(index);
    }
}

pub(super) fn page(context: &WindowContext, index: usize, total: usize) -> ActiveSpread {
    let r = &context.reader;
    resolve_spread(
        index,
        total,
        r.layout,
        r.mode == ReadingMode::RightToLeft,
        &r.metrics,
    )
}

pub(super) fn target(context: &WindowContext, delta: isize) -> Option<usize> {
    if !enabled(context) {
        return None;
    }
    let (index, total) = position(context)?;
    let r = &context.reader;
    let current = page(context, index, total);
    // 从书末向前读时，未看过的前页可能是宽图。先打开紧邻的页，确认尺寸再决定配对。
    if delta == -1
        && let Some(previous) = current.primary().checked_sub(1)
        && r.metrics.get(previous).is_none()
    {
        return Some(previous);
    }
    Some(step_spread(
        current,
        delta,
        total,
        r.layout,
        r.mode == ReadingMode::RightToLeft,
        &r.metrics,
    ))
}

pub(super) fn configure(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: HWND,
    action: WindowAction,
) {
    if let WindowAction::ReadingMode(mode) = action {
        reading::set_mode(context, mode);
        if mode == ReadingMode::Off {
            context.reader.layout = SpreadLayout::Single;
        }
    } else {
        if context.reader.mode == ReadingMode::Off {
            reading::set_mode(context, ReadingMode::LeftToRight);
        }
        match action {
            WindowAction::ToggleSpread => context.reader.toggle_spread(),
            WindowAction::ToggleSpreadOffset => context.reader.toggle_offset(),
            WindowAction::ToggleSpreadGap => context.reader.toggle_gap(),
            _ => unreachable!(),
        }
    }
    context.reader.edge.reset();
    context.reader.bottom = false;
    context.reader.companion = None;
    context.reader.requested_companion = None;
    context.shared.publish(RequestOrigin::KeyInput, |p| {
        p.clear_companion();
        p.snapshot.spread_enabled = enabled(context);
        p.snapshot.spread_rtl = context.reader.mode == ReadingMode::RightToLeft;
        p.snapshot.spread_gap_px = context.reader.gap_px;
        if p.reading_page {
            p.align_edge(false);
        }
    });
    context.navigation.titled_generation = 0;
    if enabled(context) {
        request(context, loader);
        sync(context, loader, hwnd);
    } else {
        loader.request_spread(context.navigation.generation, None, Vec::new());
    }
    refresh_presented_title(context, hwnd);
}

// 跳入对开的第二页时先检查前页尺寸。前页可能是横图，此时不能把目标移到前一页。
fn candidate(current: ActiveSpread, index: usize) -> Option<usize> {
    if current.primary() == index {
        current.companion()
    } else {
        Some(current.primary())
    }
}

pub(super) fn request(context: &mut WindowContext, loader: &ImageLoader) {
    if !enabled(context) {
        return;
    }
    let Some((index, total)) = position(context) else {
        return;
    };
    let current = page(context, index, total);
    let other = candidate(current, index);
    context.reader.requested_companion = other;
    let source = |i: usize| {
        let source = if let Some(book) = &context.navigation.archive {
            PageSource::Archive(book.reader.clone(), i)
        } else {
            PageSource::File(context.navigation.directory.as_ref()?.files.get(i)?.clone())
        };
        Some((i, source))
    };
    let preloads = (current.last() + 1..total)
        .take(2)
        .filter_map(source)
        .collect();
    loader.request_spread(
        context.navigation.generation,
        other.and_then(source),
        preloads,
    );
}

pub(super) fn receive(
    context: &mut WindowContext,
    index: usize,
    companion: bool,
    image: Option<Arc<DecodedImage>>,
) {
    if companion && context.reader.requested_companion != Some(index) {
        return;
    }
    let Some(image) = image else {
        context.reader.metrics.mark_single(index);
        return;
    };
    context
        .reader
        .metrics
        .record(index, (image.width, image.height));
    if companion {
        context.reader.companion = Some((index, image));
    } else {
        context.shared.preload_image(image);
    }
}

/// 主图可能由 GPU 缓存直接提供，也可能晚于副页解码完成。两条路径都在首次呈现后决定排版。
pub(super) fn sync(context: &mut WindowContext, loader: &ImageLoader, hwnd: HWND) {
    let generation = context.navigation.generation;
    if (!enabled(context) && !context.reader.bottom)
        || generation == 0
        || context.shared.presented_generation() != generation
    {
        return;
    }
    let Some((index, total)) = position(context) else {
        return;
    };
    let Some(size) = context.shared.image_geometry(generation).0 else {
        return;
    };
    context.reader.metrics.record(index, size);
    let budget = ImageBudget::default();
    if size.0.max(size.1) > budget.max_dimension
        || u64::from(size.0) * u64::from(size.1) > budget.max_decoded_bytes / 4
    {
        context.reader.metrics.mark_single(index);
    }
    let rejected = std::mem::take(&mut context.shared.pending().companion_rejected);
    if rejected {
        context.reader.metrics.mark_single(index + 1);
        context.navigation.titled_generation = 0;
    }
    let current = page(context, index, total);
    let other = candidate(current, index);
    if context.reader.requested_companion != other {
        context.reader.companion = None;
        request(context, loader);
    }
    if current.primary() != index {
        if context.reader.metrics.get(current.primary()).is_some() {
            let bottom = context.reader.bottom;
            navigate_to(context, loader, current.primary());
            context.reader.bottom = bottom;
        }
        return;
    }
    let bottom = context.reader.bottom;
    if other.is_none() {
        if bottom || rejected {
            context
                .shared
                .publish(RequestOrigin::Paint, |p| p.align_edge(bottom));
            context.reader.bottom = false;
        }
        return;
    }
    let Some((second, image)) = context.reader.companion.take() else {
        return;
    };
    if Some(second) != other {
        return;
    }
    let pixels = u64::from(size.0) * u64::from(size.1);
    if pixels
        .saturating_mul(4)
        .saturating_add(image.pixels.len() as u64)
        > SPREAD_GPU_BYTES
    {
        context.reader.metrics.mark_single(second);
        request(context, loader);
        context.shared.wake_ui();
        return;
    }
    let dimensions = spread_size(size, (image.width, image.height), context.reader.gap_px);
    context.shared.publish(RequestOrigin::Paint, |p| {
        p.spread_size = Some(dimensions);
        p.snapshot.companion_image = Some(image.source.clone());
        p.companion = Some((generation, image));
        p.align_edge(bottom);
    });
    context.reader.bottom = false;
    context.navigation.titled_generation = 0;
    refresh_presented_title(context, hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_from_an_unread_tail_checks_the_adjacent_page_before_pairing() -> Result<()> {
        let (shared, _wake) = super::super::tests::test_shared()?;
        let mut context = super::super::tests::window_context(shared);
        context.navigation.directory = Some(ImageDirectory {
            selected: 5,
            files: (0..6)
                .map(|index| PathBuf::from(format!("{index}.png")))
                .collect(),
        });
        reading::set_mode(&mut context, ReadingMode::RightToLeft);
        context.reader.toggle_spread();
        assert_eq!(target(&context, -1), Some(4));
        context.reader.metrics.record(4, (200, 100));
        assert_eq!(target(&context, -1), Some(4));
        context.reader.metrics.record(4, (100, 200));
        assert_eq!(target(&context, -1), Some(3));
        Ok(())
    }

    #[test]
    fn wheel_counts_only_after_arrival_and_uses_combined_height() -> Result<()> {
        let (shared, _wake) = super::super::tests::test_shared()?;
        let mut context = super::super::tests::window_context(shared.clone());
        context.navigation.generation = 1;
        shared.set_image_generation(1);
        shared.resize(600, 500);
        shared.activate_view(1, (400, 1200), ViewOrientation::IDENTITY);
        shared.record_presented_generation(1);
        reading::set_mode(&mut context, ReadingMode::RightToLeft);
        {
            let mut p = shared.pending();
            p.spread_size = Some((800, 1200));
            p.align_edge(false);
        }
        context.scroll_reading(-1200);
        assert_eq!(view_transform(&shared.pending()).unwrap().offset.1, -400.0);
        context.scroll_reading(-120);
        assert!(context.action.is_none());
        context.scroll_reading(-120);
        assert_eq!(context.action.take(), Some(WindowAction::TurnAtEdge(1)));
        shared.pending().align_edge(true);
        assert_eq!(view_transform(&shared.pending()).unwrap().offset.1, -400.0);
        context.navigation.generation = 2;
        context.scroll_reading(-240);
        assert!(context.action.is_none());
        Ok(())
    }
}
