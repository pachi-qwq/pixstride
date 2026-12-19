//! 创建应用状态、启动渲染线程并运行 Win32 消息循环。

pub(crate) mod reading;
mod spreads;

#[cfg(test)]
#[path = "app/apng_tests.rs"]
mod apng_tests;

#[cfg(test)]
#[path = "app/cache_progress_tests.rs"]
mod cache_progress_tests;

#[cfg(test)]
#[path = "app/fullscreen_tests.rs"]
mod fullscreen_tests;
#[cfg(test)]
#[path = "app/gif_tests.rs"]
mod gif_tests;
#[cfg(test)]
#[path = "app/interaction_tests.rs"]
mod interaction_tests;
#[cfg(test)]
#[path = "app/playback_tests.rs"]
mod playback_tests;
#[cfg(test)]
pub(crate) mod raw_tests;
#[cfg(test)]
#[path = "app/view_tests.rs"]
mod view_tests;
#[cfg(test)]
#[path = "app/webp_tests.rs"]
mod webp_tests;

use std::{
    collections::VecDeque,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, GetCurrentThreadId, INFINITE, SetEvent},
    UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
    UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    UI::WindowsAndMessaging::{
        DestroyWindow, DispatchMessageW, IsDialogMessageW, IsWindow, MSG,
        MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WM_QUIT,
    },
    UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SetWindowTextW},
};
use windows::core::w;

const IMAGE_WORKER_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// 真正慢于此阈值仍未上屏时，才显示标题栏与左下角紧凑加载提示；常规本地图与缓存命中全程零出现。
const LOADING_NOTICE_DELAY: Duration = Duration::from_millis(400);

use crate::{
    diagnostics::{self, Counter, ImageTaskTrace, Metric, Metrics},
    i18n::{self, LanguageChoice},
    image::{
        DecodedImage, ImageBudget, SourceIdentity,
        navigation::{
            FolderDirection, ImageDirectory, RecentDirectories, SortKey, SortOrder, absolute_path,
        },
        worker::{ImageLoader, LoaderMessage, LocateImage, LocatedImage},
    },
    renderer,
    settings::{Preference, Preferences},
    view_transform::{MAX_ZOOM, MIN_ZOOM, ViewTransform},
    window,
};

#[derive(Clone)]
pub(crate) struct RenderSnapshot {
    /// 双页仍由两个纹理组成。只有主图已经显示、副页也解码成功时才发布副页键。
    pub(crate) companion_image: Option<SourceIdentity>,
    pub(crate) spread_enabled: bool,
    pub(crate) spread_rtl: bool,
    pub(crate) spread_gap_px: f32,
    pub(crate) sequence: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) requested_at: Instant,
    pub(crate) request_origin: RequestOrigin,
    pub(crate) view_mode: ViewMode,
    pub(crate) zoom: f64,
    pub(crate) pan: (f64, f64),
    /// 显示方向（R / Shift+R / H）。只影响几何与 UV，不改文件、不改解码像素。
    /// 起点与复位值是当前像素源的**原生方向**（`Viewed::base`）：静态路径恒为恒等，
    /// 瓦片路径是源图的 EXIF 方向，于是 `user ∘ base` 而不是 `base ∘ user`——顺序写反会画错，
    /// 见 `app::interaction_tests::user_keys_compose_over_the_native_direction_not_under_it`。
    pub(crate) orientation: ViewOrientation,
    /// 放大取样模式：false = 双线性（默认，与历史行为逐字节一致），true = 最近邻，用于逐像素查看。
    /// 这是显示偏好，**不随切图复位**：连续对比多张图的像素时不该被切图打断。
    pub(crate) nearest: bool,
    /// 当前显示器分辨率与 DPI 选定的棋盘格宽（屏幕物理像素），仅随显示器/DPI 变化，与图片缩放平移无关。
    pub(crate) checker_cell_px: u32,
}

pub(crate) use crate::view_transform::{ViewMode, ViewOrientation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestOrigin {
    InitialWindowSize,
    KeyInput,
    Resize,
    Minimize,
    Restore,
    Paint,
    ImageReady,
}

/// 暂停期间的单帧步进方向（`.` 前进、`,` 后退）。**只是意图，不带帧号**：
/// 到底第几帧仍然只由 `image::animation` 的有界流水线决定，UI 不另存一份帧序号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameStep {
    Forward,
    Backward,
}

/// 已接受图片的像素源：选择代际、纹理尺寸，以及该纹理的**原生方向**（视图复位的落点）。
///
/// 两条接受路径给出的两个字段口径不同，这是刻意的不对称，读代码时最容易看漏：
///
/// * 静态路径（`renderer::d3d11` 的解码上屏与 GPU 命中）的 `source` 是**已经烘焙过 EXIF 方向**的
///   像素尺寸——`apply_orientation_bgra` 已经把方向写进像素，纹理里没有方向可再施加，所以它的
///   `base` 恒为 `IDENTITY`。
/// * 瓦片路径（`renderer::tiles`）的 `source` 是金字塔的**原生（解码序）**尺寸，像素一个字没动，
///   方向必须由 `base` 带进视图。
///
/// 传反了会怎样：给静态路径配一个非恒等 base，等于把同一张图转两次；给瓦片路径传显示尺寸当
/// source，Fit/100% 的适配矩形会比瓦片网格多出/少掉一档，缩放锚点跟着错位。
/// `app::interaction_tests::the_two_accept_paths_keep_their_documented_asymmetry` 按这条断言钉住。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Viewed {
    generation: u64,
    source: (u32, u32),
    base: ViewOrientation,
}

struct PendingState {
    animation_control: AnimationControl,
    // 单槽邮箱：只保留最新一次按键方向，Render Thread 取走即清空。
    // 连按不会累积出无界待办，也不会让同一按键被后续帧重复消费。
    animation_step: Option<FrameStep>,
    snapshot: RenderSnapshot,
    lock_zoom: bool,
    reading_page: bool,
    // 保留主图的原始尺寸给信息窗口，视图操作则使用拼合后的逻辑尺寸。
    spread_size: Option<(u32, u32)>,
    companion: Option<(u64, Arc<DecodedImage>)>,
    companion_rejected: bool,
    // 只描述已接受图片的像素源（尺寸与原生方向），不是目标选择；GIF 换帧不改变它。
    view_image: Option<Viewed>,
    // Ctrl+C 的取源。这里**只存 Weak**：CPU 缓存与渲染线程才是像素的持有者，
    // UI 多攥一份强引用会让已被淘汰的缓冲继续占着预算，而内存 accounting 看不见那一份。
    displayed: Option<Weak<DecodedImage>>,
    // 最小化的零客户区不能覆盖 Resize 保持观察位置所需的最后有效尺寸。
    last_viewport: (u32, u32),
    image_generation: u64,
    // UI 设置同方向长按的首个选择代际；松键、反向、失焦或打开文件时清除。
    progress_floor: Option<u64>,
    // 已接受图片的最大选择代际，是同一个 Generation 的水位，不独立递增。
    accepted_image_generation: u64,
    redraw: bool,
    shutdown: bool,
    shutdown_started: Option<Instant>,
    // 选择代际、共享像素所有权、CPU 命中标记；最后一项只用于诊断，不是另一套版本号。
    image_update: Option<(u64, Arc<DecodedImage>, bool)>,
    large_request: Option<crate::large::worker::Request>,
    /// 明确要求渲染线程解除当前显示图片并重画空棋盘（例如删空目录后）。
    clear_image: bool,
    #[cfg(test)]
    clear_gpu_cache: bool,
    gpu_probe: Option<ResolvedSelection>,
    preload_uploads: VecDeque<Arc<DecodedImage>>,
    cancel_preloads: bool,
}

/// 用户意图与对话框暂停独立；最小化由窗口尺寸推导，失焦不暂停动画。
#[derive(Clone, Copy, Default)]
pub(crate) struct AnimationControl {
    pub(crate) user_paused: bool,
    pub(crate) dialog: bool,
    pub(crate) available: bool,
}

/// 一次从 UI 状态中取出的有界渲染工作批次。
pub(crate) struct PendingRenderWork {
    pub(crate) companion: Option<(u64, Arc<DecodedImage>)>,
    pub(crate) snapshot: RenderSnapshot,
    pub(crate) redraw: bool,
    pub(crate) shutdown: bool,
    pub(crate) image: Option<(u64, Arc<DecodedImage>, bool)>,
    pub(crate) large_request: Option<crate::large::worker::Request>,
    pub(crate) clear_image: bool,
    #[cfg(test)]
    pub(crate) clear_gpu_cache: bool,
    pub(crate) gpu_probe: Option<ResolvedSelection>,
    pub(crate) preloads: Vec<Arc<DecodedImage>>,
    pub(crate) cancel_preloads: bool,
}

/// UI 与 Render Thread 共享的有界状态。
///
/// 互斥锁中只保存最新快照和几个标志，不保存逐条输入消息。Windows auto-reset event 仅负责唤醒；
/// 多次输入在渲染线程读取前会自然合并成最新状态。`wake_event` 以整数保存，避免把 COM 或 HWND
/// 包装器跨线程传递；事件句柄在渲染线程退出并 join 后才由 UI 线程关闭。
pub(crate) struct Shared {
    pending: Mutex<PendingState>,
    wake_event: isize,
    metrics: Mutex<Metrics>,
    fatal_error: Mutex<Option<String>>,
    gpu_probe_reply: Mutex<Option<GpuProbeReply>>,
    // 构建进度独立使用单槽，不能覆盖缓存命中/错误答复；后台只唤醒 UI，不触发绘制。
    large_progress: Mutex<Option<(u64, crate::large::progress::Stage, Duration)>>,
    // 构建期粗览预览的字节单槽：与 Reply::PreviewGrow 信号配套，新快照直接覆盖旧值；
    // Builder 线程写，Render Thread 读像素；UI 只在不碰文件与像素的前提下读它的**原生几何**
    // （冷建期的缩放需要"这张图多大"，见 `register_preview_source`）。
    // 代际不匹配时读写两侧都视为空。
    overview: Mutex<Option<(u64, Arc<crate::large::overview::OverviewFrame>)>>,
    ui_ready_event: Mutex<isize>,
    #[cfg(test)]
    pub(crate) raw_frames: Mutex<Option<std::sync::mpsc::Sender<raw_tests::Frame>>>,
    animation_completion: Mutex<Option<crate::image::animation::Completion>>,
    retired_animation_worker: Mutex<Option<crate::image::animation::AnimationWorker>>,
    /// GPU 纹理缓存是否至少装过一张图片。只由 Render Thread 在写入 `image_cache` 后置真，
    /// UI 只读：冷启动首图据此跳过必然未命中的 GPU 探测往返。
    gpu_cache_ever_warm: AtomicBool,
    // UI 只比较 HMONITOR 的数值。渲染线程收到变更通知后自行查询显示器，不持有旧句柄。
    output_monitor: std::sync::atomic::AtomicIsize,
    output_changed: AtomicBool,
    /// 启动后要做的那一次过期缓存清理。UI 线程在启动时按当前偏好装填，
    /// 大图 I/O 线程在 `run()` 开头**取走一次**（`take`，不是 `clone`）后执行。
    ///
    /// 放在这里而不是新开一个线程：清理是纯文件 I/O，大图线程本来就是干这个的，
    /// 而且它启动时正好空闲。单槽 + take 保证一个进程生命周期里最多清一次，
    /// 不会每次开大图都重新扫一遍缓存根目录。
    startup_cache_purge: Mutex<Option<crate::large::worker::CachePurgePlan>>,
}

/// 后台已校验的选择请求；只携带源修订和路径，不跨线程传递任何 COM 对象。
pub(crate) struct ResolvedSelection {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) identity: SourceIdentity,
    pub(crate) requested_at: Instant,
    pub(crate) preloads: Vec<PathBuf>,
}

/// 渲染线程只返回缓存判断，不把 GPU 接口交给 UI；单槽邮箱允许过期答复被较新的答复覆盖。
pub(crate) enum GpuProbeReply {
    AnimationError {
        generation: u64,
        message: String,
    },
    Hit {
        generation: u64,
        path: PathBuf,
    },
    Miss(ResolvedSelection),
    LargeError {
        generation: u64,
        message: String,
        /// 「缓存超过上限、拒绝构建」时那份结构化事实；其余大图失败为 `None`。
        /// 只有它是 `Some`，UI 才可能弹首开对话框——对话框要的数字（该把本次上限
        /// 提到多少 GiB、建议哪块盘）全在这里，不从 `message` 里 parse。
        /// 由 `large::worker::Reply::Error` 原样转发，见 `renderer/tiles.rs`。
        over_budget: Option<Arc<crate::large::cache::OverBudget>>,
    },
}

impl Shared {
    /// 不传 HWND；UI 消费最新阶段，切图和关闭后拒收旧构建通知。
    pub(crate) fn publish_large_progress(
        &self,
        generation: u64,
        stage: crate::large::progress::Stage,
        elapsed: Duration,
    ) {
        {
            let pending = self.pending();
            if pending.shutdown || pending.image_generation != generation {
                return;
            }
            *self
                .large_progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((generation, stage, elapsed));
        }
        let event = *self
            .ui_ready_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if event != 0 {
            // SAFETY: UI 的 ready event 在渲染线程结束前存活；Tile Worker 停止锁禁止退出后发布通知。
            let _ = unsafe { SetEvent(HANDLE(event as _)) };
        }
    }

    /// Builder 线程发布粗览预览快照：代际过期（取消/换图/关闭）时静默丢弃，不阻塞构建。
    /// 只覆盖单槽内容，不唤醒 UI；渲染线程由配套的 Reply::PreviewGrow 唤醒后读取。
    pub(crate) fn publish_overview(
        &self,
        generation: u64,
        frame: Arc<crate::large::overview::OverviewFrame>,
    ) {
        if !self.is_image_generation_current(generation) {
            return;
        }
        *self
            .overview
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((generation, frame));
    }

    /// 读取指定代际的最新粗览帧；代际已切换则返回 None 并拒绝旧帧。
    /// Render Thread 取像素去上传，UI 只在 `register_preview_source` 里取它的原生几何。
    pub(crate) fn read_overview(
        &self,
        generation: u64,
    ) -> Option<Arc<crate::large::overview::OverviewFrame>> {
        if !self.is_image_generation_current(generation) {
            return None;
        }
        let slot = self
            .overview
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.as_ref()
            .filter(|(slot_generation, _)| *slot_generation == generation)
            .map(|(_, frame)| Arc::clone(frame))
    }

    /// 预览槽回收：Ready 接管、构建失败、取消或换图后由 Render Thread 调用，释放最后一帧像素。
    pub(crate) fn clear_overview(&self) {
        *self
            .overview
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// 观察者保活完成事件，UI 等待期间 Render Thread 可以先退出并释放控制器。
    pub(crate) fn set_animation_completion(&self, completion: crate::image::animation::Completion) {
        *self
            .animation_completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(completion);
        let event = *self
            .ui_ready_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if event != 0 {
            // SAFETY: UI 的 ImageLoader ready event 在渲染线程退出前保持存活。
            let _ = unsafe { SetEvent(HANDLE(event as _)) };
        }
    }
    fn animation_done_handle(&self) -> Option<HANDLE> {
        self.animation_completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|c| c.handle())
    }
    /// 完成事件之后记录最终回收量；与 Render Thread 退出前的在途快照区分。
    fn report_animation_completion(&self) {
        if let Some(completion) = self
            .animation_completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let (usage, state) = completion.resources();
            println!(
                "Animation Worker completed: animation_bytes={} shared_cpu_bytes={} credits={} queued={} phase={:?} shared_cpu_peak={} animation_peak={}",
                usage.animation,
                usage.total,
                state.credits,
                state.queued,
                state.phase,
                usage.peak,
                usage.animation_peak
            );
            print!("{}", completion.report());
        }
    }
    /// Render 退出时只交还控制器；它不携带 COM/GPU/HWND，UI 根据完成事件决定何时 join。
    pub(crate) fn retire_animation_worker(&self, worker: crate::image::animation::AnimationWorker) {
        *self
            .retired_animation_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(worker);
    }
    fn join_completed_animation(&self) -> Result<bool> {
        let mut slot = self
            .retired_animation_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(worker) = slot.as_mut()
            && !worker.join_completed()?
        {
            return Ok(false);
        }
        slot.take();
        Ok(true)
    }
    /// Render Thread 在同一锁下读取选择与播放意图；长按进度和关闭均禁止启动 Session。
    pub(crate) fn animation_control(&self) -> (u64, bool, AnimationControl) {
        let p = self.pending();
        (
            p.image_generation,
            !p.shutdown && p.progress_floor.is_none(),
            p.animation_control,
        )
    }
    /// 标记 Space 是否有活动播放目标；有限结束及新选择会关闭入口。
    pub(crate) fn animation_available(&self, generation: u64, value: bool) {
        let mut pending = self.pending();
        if pending.image_generation == generation && !pending.shutdown {
            pending.animation_control.available = value;
            if !value {
                pending.animation_step = None;
            }
        }
    }
    /// UI 只改变手动播放意图，Render Thread 决定何时暂停生产与计时。
    pub(crate) fn toggle_animation_pause(&self) {
        let mut p = self.pending();
        if p.animation_control.available && !p.shutdown {
            p.animation_control.user_paused = !p.animation_control.user_paused;
            // 恢复播放就作废还没消费的步进意图，否则它会在下一次暂停时突然跳一帧。
            // 变异检验：这段清空与 `take_animation_step` 里的暂停判定**互为冗余**——
            // 单独去掉任一处测不出来（另一处正好遮住），两处一起去掉才会让
            // `frame_step_intent_is_a_single_slot_mailbox` 变红。已按此实测记录。
            if !p.animation_control.user_paused {
                p.animation_step = None;
            }
            drop(p);
            self.wake_render_thread();
        }
    }
    /// 模态文件对话框使用独立的临时暂停原因，取消对话框不改变手动暂停。
    pub(crate) fn animation_dialog(&self, value: bool) {
        self.pending().animation_control.dialog = value;
        self.wake_render_thread();
    }

    /// UI 线程此刻是否被一个模态框占着（跳转框、设置窗、恢复默认与清缓存的确认框、
    /// 首开超限询问本身）。
    ///
    /// 全仓每一处模态都用 `animation_dialog(true)` … `end_dialog` 括起来，所以这一个 bool
    /// 就是完整答案。刻意不另开一个「弹窗进行中」状态：两处状态早晚会漂移，而漂移的后果是
    /// 在一个已经有人在看你窗口的时刻再压一层模态。
    pub(crate) fn dialog_active(&self) -> bool {
        self.pending().animation_control.dialog
    }
    fn pending(&self) -> MutexGuard<'_, PendingState> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn metrics_report(&self) -> String {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report()
    }

    pub(crate) fn take_pending(&self) -> PendingRenderWork {
        // 批次交接处先把视图对齐到"这一帧要画的那张像素源"，再把快照交出去（见方法注释）。
        self.reconcile_preview_view();
        let mut pending = self.pending();
        let redraw = std::mem::take(&mut pending.redraw);
        PendingRenderWork {
            snapshot: pending.snapshot.clone(),
            companion: pending.companion.take(),
            redraw,
            shutdown: pending.shutdown,
            image: pending.image_update.take(),
            large_request: pending.large_request.take(),
            clear_image: std::mem::take(&mut pending.clear_image),
            #[cfg(test)]
            clear_gpu_cache: std::mem::take(&mut pending.clear_gpu_cache),
            gpu_probe: pending.gpu_probe.take(),
            preloads: pending.preload_uploads.drain(..).collect(),
            cancel_preloads: std::mem::take(&mut pending.cancel_preloads),
        }
    }

    pub(crate) fn current_snapshot(&self) -> RenderSnapshot {
        self.pending().snapshot.clone()
    }

    /// 发布 UI 的最新选择代际，并清除尚未消费的旧像素和缓存探测。
    pub(crate) fn set_image_generation(&self, generation: u64) {
        self.set_navigation_generation(generation, None);
    }

    /// 长按进度使用同一选择代际的下界，不增加另一套版本计数；最新目标仍由 UI 独占。
    pub(crate) fn set_navigation_generation(&self, generation: u64, progress_floor: Option<u64>) {
        let mut pending = self.pending();
        pending.image_generation = generation;
        pending.clear_companion();
        pending.animation_control.user_paused = false;
        pending.animation_control.available = false;
        pending.animation_step = None;
        pending.progress_floor = progress_floor;
        if pending
            .image_update
            .as_ref()
            .is_some_and(|(candidate, _, _)| !candidate_allowed(&pending, *candidate))
        {
            pending.image_update = None;
        }
        pending.gpu_probe = None;
        pending.large_request = None;
        drop(pending);
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_target_generation(generation);
        self.wake_render_thread();
    }

    /// 松键、反向或失焦时立即停止旧进度；当前最新目标继续加载。
    pub(crate) fn end_navigation_progress(&self) {
        let mut pending = self.pending();
        let changed = pending.progress_floor.take().is_some();
        if pending
            .image_update
            .as_ref()
            .is_some_and(|(generation, _, _)| *generation != pending.image_generation)
        {
            pending.image_update = None;
        }
        drop(pending);
        if changed {
            self.wake_render_thread();
        }
    }

    /// 当前显示器分辨率或 DPI 变化时更新棋盘格宽；数值未变时不触发重绘。
    pub(crate) fn set_checker_cell_px(&self, cell_px: u32) {
        let clamped = cell_px.clamp(
            crate::checker::CHECKER_MIN_CELL_PX,
            crate::checker::CHECKER_MAX_CELL_PX,
        );
        let changed = {
            let mut pending = self.pending();
            if pending.shutdown || pending.snapshot.checker_cell_px == clamped {
                false
            } else {
                pending.snapshot.checker_cell_px = clamped;
                pending.snapshot.sequence = pending.snapshot.sequence.wrapping_add(1);
                pending.snapshot.requested_at = Instant::now();
                pending.snapshot.request_origin = RequestOrigin::Paint;
                pending.redraw = true;
                true
            }
        };
        if changed {
            self.wake_render_thread();
        }
    }

    /// 删空目录等明确回到无图态时调用：清掉所有在途/已接受图片与动画状态，
    /// 通知渲染线程立刻清空当前展示引用并重绘空棋盘。
    pub(crate) fn clear_image(&self) {
        {
            let mut pending = self.pending();
            if pending.shutdown {
                return;
            }
            pending.view_image = None;
            pending.clear_companion();
            pending.displayed = None;
            pending.image_update = None;
            pending.large_request = None;
            pending.gpu_probe = None;
            pending.preload_uploads.clear();
            pending.cancel_preloads = true;
            pending.progress_floor = None;
            pending.animation_control = AnimationControl::default();
            pending.animation_step = None;
            pending.clear_image = true;
            pending.snapshot.sequence = pending.snapshot.sequence.wrapping_add(1);
            pending.snapshot.requested_at = Instant::now();
            pending.snapshot.request_origin = RequestOrigin::Paint;
            pending.redraw = true;
        }
        *self
            .large_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.clear_overview();
        self.wake_render_thread();
    }

    /// 读取最近一次已成功 Present 的选择代际，供删除目标一致性核对与加载态收敛使用。
    pub(crate) fn presented_generation(&self) -> u64 {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .presented_generation()
    }

    /// 新候选不能覆盖已接受的更新代际，长按进度也必须落在当前方向的有效区间。
    pub(crate) fn can_present_image_generation(&self, generation: u64) -> bool {
        let pending = self.pending();
        candidate_allowed(&pending, generation) && generation >= pending.accepted_image_generation
    }

    /// GPU 命中激活前原子认领代际，防止稍后到达的旧解码覆盖已接受的新纹理。
    pub(crate) fn claim_image_generation(&self, generation: u64) -> bool {
        let mut pending = self.pending();
        if !candidate_allowed(&pending, generation)
            || generation < pending.accepted_image_generation
        {
            return false;
        }
        pending.accepted_image_generation = generation;
        true
    }

    /// Renderer 接受新图片后同步最终尺寸并重置额外视图；GPU 命中与解码共用此入口。
    /// 返回同一锁下的最新几何，避免上传期间的输入或 Resize 被旧批次覆盖。
    /// 仅真实图片选择改变时重置；动画输出从不调用此方法。
    ///
    /// `base` 是这份像素源的**原生方向**，它同时是复位值与"像素里还剩多少方向没施加"的声明：
    /// 静态路径传 `IDENTITY`（像素已烘焙），瓦片路径传索引里的 EXIF 方向。传错不会崩，但用户
    /// 会看到一张歪图，所以 `Viewed` 的注释把这条不对称写在了类型上。
    pub(crate) fn activate_view(
        &self,
        generation: u64,
        size: (u32, u32),
        base: ViewOrientation,
    ) -> Option<RenderSnapshot> {
        let mut p = self.pending();
        if size.0 == 0
            || size.1 == 0
            || !candidate_allowed(&p, generation)
            || generation < p.accepted_image_generation
        {
            return None;
        }
        let viewed = Viewed {
            generation,
            source: size,
            base,
        };
        if p.view_image != Some(viewed) {
            let locked_scale = p
                .lock_zoom
                .then(|| view_transform(&p))
                .flatten()
                .map(|view| view.scale);
            p.view_image = Some(viewed);
            p.snapshot.zoom = 1.0;
            p.snapshot.pan = (0.0, 0.0);
            // 新选择一律回到像素源的**原生方向**，和额外的 Zoom/Pan 复位同一条规则。
            // 恒等仍是静态路径的复位落点（它的 base 恒为 IDENTITY），所以普通图片行为逐字不变；
            // 带 EXIF 的超大 JPEG 因此一打开就是正着的，而不是先歪一下再等用户按键。
            p.snapshot.orientation = base;
            if let (Some(scale), Some(new_view)) = (locked_scale, view_transform(&p)) {
                p.snapshot.zoom = (scale / new_view.scale).clamp(MIN_ZOOM, MAX_ZOOM);
            }
            if p.reading_page {
                align_reading_page(&mut p);
            }
        }
        Some(p.snapshot.clone())
    }

    #[cfg(test)]
    pub(crate) fn record_presented_generation(&self, generation: u64) {
        self.record_image_present(generation, false);
    }

    /// 同一代际的显影帧也要唤醒 UI。选择次数和松键延迟只记首次成功的 Present。
    pub(crate) fn record_image_present(&self, generation: u64, raw_preview: bool) {
        let progress = self.pending().image_generation != generation;
        let mut metrics = self
            .metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        metrics.presented_raw_preview = raw_preview;
        if metrics.presented_generation() != generation {
            metrics.record_presented_generation(generation);
            if progress {
                metrics.increment(Counter::NavigationProgressPresented);
            }
        }
        drop(metrics);
        if !progress {
            let event = *self
                .ui_ready_event
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if event != 0 {
                // SAFETY: UI 在渲染线程退出后才释放借出的通知事件。
                let _ = unsafe { SetEvent(HANDLE(event as _)) };
            }
        }
    }

    /// 在 UI 线程收到真实 WM_KEYUP 时记录该时刻的目标，关联松键后的最终更新。
    pub(crate) fn record_navigation_release_at(&self, at: Instant) {
        let generation = self.pending().image_generation;
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_navigation_release(generation, at);
    }

    /// 短暂持锁检查候选结果是否仍属于 UI 的最新选择。
    pub(crate) fn is_image_generation_current(&self, generation: u64) -> bool {
        let p = self.pending();
        !p.shutdown && p.image_generation == generation
    }

    /// 复用已有选择版本；后台大图构建取消不另建代际体系。
    pub(crate) fn image_generation(&self) -> u64 {
        self.pending().image_generation
    }

    /// 发布当前源的大图请求；视图在实际接受预览时统一重置，不在 UI 线程读取 PNG 或缓存。
    pub(crate) fn request_large(&self, request: crate::large::worker::Request) {
        {
            let mut p = self.pending();
            if p.shutdown || p.image_generation != request.generation {
                return;
            }
            p.snapshot.sequence = p.snapshot.sequence.wrapping_add(1);
            p.large_request = Some(request);
        }
        self.wake_render_thread();
    }

    /// 键盘阶梯缩放：以视口中心为锚点，不依赖光标位置。与鼠标滚轮的锚点缩放共用同一条几何。
    pub(crate) fn zoom_centered(&self, factor: f64) {
        let snapshot = self.current_snapshot();
        self.zoom_at(
            factor,
            (
                f64::from(snapshot.width) * 0.5,
                f64::from(snapshot.height) * 0.5,
            ),
        );
    }

    /// GIF 是否被用户暂停。只读状态，播放控制仍由 `toggle_animation_pause` 唯一负责。
    pub(crate) fn animation_paused(&self) -> bool {
        self.pending().animation_control.user_paused
    }

    /// 当前视图正在显示的图片（世代与**像素源尺寸**）。还没上图时返回 `None`。
    ///
    /// 像素源尺寸按 `Viewed` 的口径：静态路径是烘焙后的显示尺寸、瓦片路径是原生尺寸。
    /// 要给用户看的那个尺寸用 `viewed_display_size`；这条只给用例读，生产路径不显示像素源尺寸。
    #[cfg(test)]
    pub(crate) fn viewed_image(&self) -> Option<(u64, (u32, u32))> {
        self.pending()
            .view_image
            .map(|viewed| (viewed.generation, viewed.source))
    }

    /// 当前图片在**原生方向**下的显示尺寸，即用户刚打开图片、还没按 R/H 时看到的宽高。
    ///
    /// 标题栏用它：静态路径的像素已烘焙，所以它就是纹理尺寸（与历史逐字一致）；瓦片路径按索引
    /// 里的 EXIF 方向换算，于是同一个 EXIF 6 的文件，两条路径报出同一个尺寸。用户按键**不**改它
    /// ——那是"这张图本身多大"，不是"现在屏幕横竖"。还没上图时返回 `None`。
    #[cfg(test)]
    pub(crate) fn viewed_display_size(&self) -> Option<(u32, u32)> {
        let viewed = self.pending().view_image?;
        Some(viewed.base.display_size(viewed.source))
    }

    /// Ctrl+C 的取源：升级 Weak 得到当前显示的那张解码图。拿不到就返回 `None`
    /// （还没图、或缓存已把这份像素淘汰），由调用方给可读提示，绝不静默复制上一张。
    pub(crate) fn displayed_image(&self) -> Option<Arc<DecodedImage>> {
        self.pending().displayed.as_ref().and_then(Weak::upgrade)
    }

    /// 冷建期把**已经在屏幕上的粗览**登记成当前视图的像素源；信箱为空时什么都不做。
    ///
    /// 为什么需要它：缩放要把光标下的画面点当不动点，所以必须先知道"这张图多大"，`zoom_at`
    /// 因此只认 `view_image`。而大图路径过去只在瓦片金字塔 `Reply::Ready` 时才登记像素源，
    /// 于是十几秒的冷建期里滚轮请求被那道门槛整条丢掉——粗览带明明正在生长、平移照常跟手
    /// （`pan_by` 不需要像素源尺寸），用户却"图出来了但放大不了"。
    ///
    /// 粗览帧自带的 `StreamSize` 与 Ready 分支交出去的是同一口径（原生尺寸 + 原生方向），
    /// 所以这里复用同一个 `activate_view`：不新增"预览模式"状态，也不给缩放另开一条几何来源。
    /// 一个刻意的后果：登记之后 Ready 那次同世代同几何的 `activate_view` 不再复位视图，
    /// 用户在构建期放大的那一档会活到瓦片接管，而不是建完弹回 Fit（那等于白等十几秒）。
    ///
    /// 只读信箱与既有状态，不读文件、不碰像素、不上 GPU；普通图片与已建完的大图走不到这里
    /// （信箱在 Ready/换图/取消时被清空），缩放路径与历史逐字一致。
    ///
    /// 两个调用点各守一条线程：`zoom_at` 覆盖滚轮先于任何交接到达的那一步，`reconcile_preview_view`
    /// 在渲染批次交接处把视图与像素源对齐，使粗览第一帧就属于这张图。
    fn register_preview_source(&self) {
        let generation = self.image_generation();
        let Some(frame) = self.read_overview(generation) else {
            return;
        };
        self.activate_view(
            generation,
            (frame.source.width, frame.source.height),
            frame.source.orientation(),
        );
    }

    /// 渲染批次交接时，把视图登记到已经在屏幕上的构建期粗览上；无需登记时只比一次代际。
    ///
    /// 缺陷现场：切图只走 `set_navigation_generation`，它按设计不复位视图，而大图路径过去只在
    /// `Reply::Ready` 才 `activate_view`。于是整个冷建期里，渐进粗览都按**上一张图**的缩放、平移
    /// 和方向绘制（竖拍的超大 JPEG 一直歪到建完），`reset_view` 也因为读不到这张图的 `Viewed`
    /// 而把方向复位成恒等。`set_navigation_generation` 自己补不了：那一刻还没有任何原生几何可读。
    ///
    /// 为什么挂在 `take_pending` 而不是别处：
    /// - `publish_overview`：Builder 写信箱只说明"字节已经存在"，而这里交出的正是渲染线程接下来
    ///   要画的那份快照。放在交接处，"信箱里有当前代际的帧"与"视图属于它"由同一次读取闭合；写进
    ///   `publish_overview` 会把这两件事拆到两条线程上各说一半。
    /// - `Scene::pump` 的 `Reply::PreviewGrow` 分支：那一轮 `take_pending` 已经过去，本帧照旧画
    ///   上一张图的视图，要再等下一次唤醒才纠偏；而且这条路径必须先有 Device，回归只能靠忽略态
    ///   探针量，进不了快速回归。
    ///
    /// 幂等：登记成功后 `view_image.generation` 就等于当前代际，后续每批只剩一次整数比较，粗览
    /// 生长的每一帧都不会复位用户已经缩放或旋转过的那一档（与 Ready 分支同一条规则，也正是
    /// `Shared::register_preview_source` 要保住的东西）。普通图片与暖缓存走到这里也立刻返回——
    /// 信箱在 Ready/换图/取消/失败时被清空，读不到帧就不动任何状态。
    fn reconcile_preview_view(&self) {
        let stale = {
            let pending = self.pending();
            pending
                .view_image
                .is_none_or(|viewed| viewed.generation != pending.image_generation)
        };
        if stale {
            self.register_preview_source();
        }
    }

    /// 锚点使用客户区物理像素；只做数学和状态发布，不读取文件或重新解码。
    /// 传入当前显示方向，因此旋转后的滚轮缩放仍以光标处的画面为不动点。
    /// 冷建期先按粗览的原生几何补上像素源，否则这一刻还没有任何可算的图像尺寸。
    pub(crate) fn zoom_at(&self, factor: f64, point: (f64, f64)) {
        self.register_preview_source();
        self.publish(RequestOrigin::Paint, |p| {
            if let Some(viewed) = p.view_image {
                let geometry = crate::view_transform::ViewGeometry::new(
                    p.spread_size.unwrap_or(viewed.source),
                    (p.snapshot.width, p.snapshot.height),
                    p.snapshot.view_mode,
                    p.snapshot.orientation,
                );
                if let Some((zoom, pan)) = crate::view_transform::zoom_at_oriented(
                    geometry,
                    p.snapshot.zoom,
                    p.snapshot.pan,
                    factor,
                    point,
                ) {
                    p.snapshot.zoom = zoom;
                    p.snapshot.pan = pan;
                }
            }
        });
    }

    /// R / Shift+R：在显示空间再转 90°。这是纯显示变换——不写文件、不重新解码，
    /// 像素与 GPU 纹理原样不动，只换 UV 的读法；Fit/100% 的适配矩形由 ViewTransform 换宽高。
    ///
    /// 交换轴的那一步由渲染层把 `swaps_axes()` 交给 shader 的 `swap_uv` 完成；
    /// 方向本身在这里唯一决定，菜单与快捷键共用同一个入口，不存在第二条旋转路径。
    pub(crate) fn rotate_view(&self, clockwise: bool) {
        self.publish(RequestOrigin::KeyInput, |pending| {
            pending.snapshot.orientation = if clockwise {
                pending.snapshot.orientation.rotated_cw()
            } else {
                pending.snapshot.orientation.rotated_ccw()
            };
        });
    }

    /// H：沿当前画面的竖直轴镜像。已经旋转过的画面按屏幕左右翻转，而不是按原图翻回一次。
    pub(crate) fn flip_view(&self) {
        self.publish(RequestOrigin::KeyInput, |pending| {
            pending.snapshot.orientation = pending.snapshot.orientation.flipped_horizontal();
        });
    }

    /// N：在双线性与最近邻之间切换。默认仍是双线性，只有显式切换才换采样器对象。
    /// 返回切换后的值，调用方用它刷新标题栏——N 是静默切换，没有画面差异可看。
    pub(crate) fn toggle_sampling(&self) -> bool {
        let next = {
            let mut pending = self.pending();
            pending.snapshot.nearest = !pending.snapshot.nearest;
            pending.snapshot.sequence = pending.snapshot.sequence.wrapping_add(1);
            pending.snapshot.requested_at = Instant::now();
            pending.snapshot.request_origin = RequestOrigin::KeyInput;
            pending.redraw = true;
            pending.snapshot.nearest
        };
        self.wake_render_thread();
        next
    }

    /// 暂停状态下的单帧步进：`.` 前进一帧，`,` 后退一帧。
    ///
    /// 未暂停时步进先把播放接管为暂停——Space 仍然只负责切换暂停，两条意图互不覆盖。
    /// 这里只放一个"最新意图"单槽：不保存帧号、不排队、不新建线程。
    pub(crate) fn step_frame(&self, step: FrameStep) {
        {
            let mut pending = self.pending();
            if pending.shutdown || !pending.animation_control.available {
                return;
            }
            pending.animation_control.user_paused = true;
            // 单槽覆盖：连按只保留最新方向，不会累积出无界待办。
            pending.animation_step = Some(step);
        }
        self.wake_render_thread();
    }

    /// Render Thread 取走本次步进意图；取走即清空。仍处于暂停才给出，
    /// 恢复播放后残留意图自动作废。
    pub(crate) fn take_animation_step(&self) -> Option<FrameStep> {
        let mut pending = self.pending();
        if pending.shutdown || !pending.animation_control.user_paused {
            return None;
        }
        pending.animation_step.take()
    }

    /// 0：把视图整体复位到"适应窗口"，包含方向；最近邻是显示偏好，不在此列。
    ///
    /// 方向复位到**原生方向**而不是恒等：竖拍的超大 JPEG（EXIF 6/8）按 0 之后仍然是竖的，
    /// 只是回到"没被用户转过"的那一档。静态路径的原生方向恒为恒等（像素已烘焙），所以这条
    /// 对普通图片与历史逐字相同。
    pub(crate) fn reset_view(&self) {
        self.publish(RequestOrigin::KeyInput, |pending| {
            pending.snapshot.view_mode = if pending.reading_page {
                ViewMode::FitWidth
            } else {
                ViewMode::Fit
            };
            pending.snapshot.zoom = 1.0;
            pending.snapshot.pan = (0.0, 0.0);
            pending.snapshot.orientation = pending
                .view_image
                .map_or(ViewOrientation::IDENTITY, |viewed| viewed.base);
            if pending.reading_page {
                align_reading_page(pending);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn zoom_by(&self, factor: f64) {
        let s = self.current_snapshot();
        self.zoom_at(
            factor,
            (f64::from(s.width) * 0.5, f64::from(s.height) * 0.5),
        );
    }
    /// Pan 的单位与鼠标拖动相同，始终是客户区物理像素。
    pub(crate) fn pan_by(&self, x: f64, y: f64) {
        self.publish(RequestOrigin::Paint, |p| {
            if let Some(pan) = crate::view_transform::translated_pan(p.snapshot.pan, (x, y)) {
                p.snapshot.pan = pan;
            }
        });
    }

    /// Render Thread 把一张新图片放进 GPU 缓存后调用；单向、只增不减，无需回收路径。
    pub(crate) fn mark_gpu_cache_warm(&self) {
        self.gpu_cache_ever_warm.store(true, Ordering::Release);
    }

    /// GPU 缓存是否可能命中。为假时探测必然返回 Miss，UI 可以直接入队解码。
    /// 唯一写者是 Render Thread，因此这里读到过期值（并发预加载刚置真）只会退化成一次多余解码，
    /// 不会让 GPU 里已有的图片被漏用：`upload_image` 仍会在缓存命中时短路。
    pub(crate) fn gpu_cache_ever_warm(&self) -> bool {
        self.gpu_cache_ever_warm.load(Ordering::Acquire)
    }

    /// 向渲染线程发布最新一次已校验的选择；此处不读文件、不访问 GPU。
    pub(crate) fn request_gpu_probe(&self, selection: ResolvedSelection) {
        {
            let mut pending = self.pending();
            if pending.shutdown || pending.image_generation != selection.generation {
                return;
            }
            pending.gpu_probe = Some(selection);
        }
        diagnostics::cold_start_mark("probe_requested");
        self.wake_render_thread();
    }

    /// 安装 ImageLoader 借出的通知事件；UI 保证先 join 渲染线程，再释放该事件。
    pub(crate) fn set_ui_ready_event(&self, event: HANDLE) {
        *self
            .ui_ready_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = event.0 as isize;
    }

    /// 覆盖单槽答复并唤醒 UI，后续仍由 UI 按 Generation 拒收过期答复。
    pub(crate) fn publish_gpu_probe_reply(&self, reply: GpuProbeReply) {
        *self
            .gpu_probe_reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reply);
        self.wake_ui();
    }

    /// 恢复可能持有旧图。检查代际与写入单槽在同一次持锁期间完成。
    pub(crate) fn publish_recovery_miss(&self, selection: ResolvedSelection) {
        let pending = self.pending();
        if pending.shutdown || pending.image_generation != selection.generation {
            return;
        }
        *self
            .gpu_probe_reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(GpuProbeReply::Miss(selection));
        drop(pending);
        self.wake_ui();
    }

    fn wake_ui(&self) {
        let event = *self
            .ui_ready_event
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if event != 0 {
            // SAFETY: 该事件由 ImageLoader 持有；它在 UI 消息循环结束后才关闭，渲染线程只用它唤醒 UI 处理探测结果。
            let _ = unsafe { SetEvent(HANDLE(event as _)) };
        }
    }

    /// 消费最近一次 GPU 缓存探测答复；没有答复时返回 None。
    pub(crate) fn take_gpu_probe_reply(&self) -> Option<GpuProbeReply> {
        self.gpu_probe_reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    pub(crate) fn wake_event(&self) -> isize {
        self.wake_event
    }

    fn publish(
        &self,
        origin: RequestOrigin,
        update: impl FnOnce(&mut PendingState),
    ) -> std::time::Duration {
        let started = Instant::now();
        {
            let mut pending = self.pending();
            if pending.shutdown {
                return started.elapsed();
            }
            update(&mut pending);
            pending.snapshot.sequence = pending.snapshot.sequence.wrapping_add(1);
            pending.snapshot.requested_at = Instant::now();
            pending.snapshot.request_origin = origin;
            pending.redraw = true;
        }

        // SAFETY: `wake_event` 是窗口创建前生成的 auto-reset event。UI 作用域会在渲染线程 join 后才关闭它。
        // SAFETY: SetEvent 可跨线程调用；当前 UI 线程只传入仍由 WakeEvent 持有的有效句柄。
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(HANDLE(self.wake_event as _));
        }
        started.elapsed()
    }

    pub(crate) fn resize(&self, width: u32, height: u32) {
        let origin = {
            let pending = self.pending();
            // 样式刷新可能重复报告相同客户区；不制造无意义的唤醒或 GIF 几何更新。
            if (pending.snapshot.width, pending.snapshot.height) == (width, height) {
                return;
            }
            if width == 0 || height == 0 {
                RequestOrigin::Minimize
            } else if pending.snapshot.width == 0 || pending.snapshot.height == 0 {
                if pending.snapshot.sequence == 0 {
                    RequestOrigin::InitialWindowSize
                } else {
                    RequestOrigin::Restore
                }
            } else {
                RequestOrigin::Resize
            }
        };
        self.publish(origin, |pending| {
            if width > 0 && height > 0 {
                if let Some(viewed) = pending.view_image
                    && let Some(pan) = crate::view_transform::resized_pan_oriented(
                        pending.spread_size.unwrap_or(viewed.source),
                        pending.last_viewport,
                        (width, height),
                        pending.snapshot.view_mode,
                        pending.snapshot.zoom,
                        pending.snapshot.pan,
                        pending.snapshot.orientation,
                    )
                {
                    pending.snapshot.pan = pan;
                }
                pending.last_viewport = (width, height);
            }
            pending.snapshot.width = width;
            pending.snapshot.height = height;
        });
    }

    pub(crate) fn update_monitor(&self, monitor: isize) {
        if self.output_monitor.swap(monitor, Ordering::Relaxed) != monitor {
            self.invalidate_output();
        }
    }

    pub(crate) fn invalidate_output(&self) {
        // 高精度图片绘制前才会读取标志。刷新请求仍在等待处理时，后续通知无需再发布一帧。
        if !self.output_changed.swap(true, Ordering::AcqRel) {
            self.redraw();
        }
    }

    pub(crate) fn take_output_change(&self) -> bool {
        self.output_changed.swap(false, Ordering::Acquire)
    }

    pub(crate) fn redraw(&self) {
        self.publish(RequestOrigin::Paint, |_| {});
    }

    /// 仅唤醒 Render Thread 继续处理有界的后台 GPU 上传，不请求重绘。
    pub(crate) fn wake_render_thread(&self) {
        // SAFETY: 事件由 UI 生命周期持有，且一定在 Render Thread join 后才关闭。
        unsafe {
            let _ = SetEvent(HANDLE(self.wake_event as _));
        }
    }

    /// 发布解码结果；`cpu_cache_hit` 仅用于区分到 Present 返回的测量路径。
    pub(crate) fn set_image(
        &self,
        generation: u64,
        image: Arc<DecodedImage>,
        requested_at: Instant,
        cpu_cache_hit: bool,
    ) {
        {
            let mut pending = self.pending();
            if !candidate_allowed(&pending, generation)
                || generation < pending.accepted_image_generation
            {
                return;
            }
            pending.accepted_image_generation = generation;
            // 记下"现在屏幕上该是哪张图"给 Ctrl+C 用。这里是唯一的写入点，且只在接受
            // 该代际之后写，所以过期解码不可能把旧画面塞进剪贴板。
            pending.displayed = Some(Arc::downgrade(&image));
            pending.snapshot.sequence = pending.snapshot.sequence.wrapping_add(1);
            pending.snapshot.requested_at = requested_at;
            pending.snapshot.request_origin = RequestOrigin::ImageReady;
            pending.clear_image = false;
            pending.image_update = Some((generation, image, cpu_cache_hit));
            pending.redraw = true;
        }
        // SAFETY: 事件句柄由 UI 生命周期持有，并且只会在渲染线程 join 后关闭。
        unsafe {
            let _ = SetEvent(HANDLE(self.wake_event as _));
        }
    }

    pub(crate) fn preload_image(&self, image: Arc<DecodedImage>) {
        {
            let mut pending = self.pending();
            if pending.shutdown {
                return;
            }
            if !pending
                .preload_uploads
                .iter()
                .any(|existing| existing.source == image.source)
            {
                if pending.preload_uploads.len() == 2 {
                    pending.preload_uploads.pop_front();
                }
                pending.preload_uploads.push_back(image);
            }
        }
        // 预加载只唤醒渲染线程处理资源，不要求提交一帧。
        // SAFETY: 与工作事件的其他调用相同，句柄由 UI 外层持有到渲染线程 join 后。
        unsafe {
            let _ = SetEvent(HANDLE(self.wake_event as _));
        }
    }

    /// 新选择到来时丢弃渲染线程尚未上传的预加载项，并立即唤醒它处理取消标记。
    pub(crate) fn cancel_pending_preloads(&self) {
        {
            let mut pending = self.pending();
            if pending.shutdown {
                return;
            }
            pending.preload_uploads.clear();
            pending.cancel_preloads = true;
        }
        // SAFETY: wake_event 在渲染线程 join 前保持有效；此通知只用于让线程读取取消标记。
        unsafe {
            let _ = SetEvent(HANDLE(self.wake_event as _));
        }
    }

    fn image_geometry(&self, generation: u64) -> (Option<(u32, u32)>, Option<f64>) {
        let pending = self.pending();
        let Some(image) = pending
            .view_image
            .filter(|image| image.generation == generation)
        else {
            return (None, None);
        };
        (
            Some(image.base.display_size(image.source)),
            view_transform(&pending).map(|view| view.scale),
        )
    }

    /// 返回滚动前是否已在目标边缘。刚好到达边缘的那一步不计入翻页阻尼。
    pub(crate) fn scroll_reading(&self, delta: f64) -> bool {
        let mut at_edge = false;
        self.publish(RequestOrigin::KeyInput, |pending| {
            let (Some(view), Some(image)) = (view_transform(pending), pending.view_image) else {
                return;
            };
            let viewport = f64::from(pending.last_viewport.1);
            let size = pending.spread_size.unwrap_or(image.source);
            let image_height =
                f64::from(pending.snapshot.orientation.display_size(size).1) * view.scale;
            at_edge = image_height <= viewport
                || if delta > 0.0 {
                    view.offset.1 >= -0.01
                } else {
                    view.offset.1 <= viewport - image_height + 0.01
                };
            if image_height > viewport {
                let top = (view.offset.1 + delta).clamp(viewport - image_height, 0.0);
                pending.snapshot.pan.1 += top - view.offset.1;
            }
        });
        at_edge
    }

    pub(crate) fn zoom_locked(&self) -> bool {
        self.pending().lock_zoom
    }

    pub(crate) fn set_view_mode(&self, mode: ViewMode) {
        self.publish(RequestOrigin::Paint, |pending| {
            pending.snapshot.view_mode = mode;
            pending.snapshot.zoom = 1.0;
            pending.snapshot.pan = (0.0, 0.0);
        });
    }

    /// 设备移除和关闭同时唤醒时，渲染线程先检查关闭，不取走其他待处理工作。
    pub(crate) fn shutdown_requested(&self) -> bool {
        self.pending().shutdown
    }

    pub(crate) fn request_shutdown(&self) {
        {
            let mut pending = self.pending();
            if pending.shutdown {
                return;
            }
            pending.shutdown = true;
            pending.shutdown_started = Some(Instant::now());
        }

        // SAFETY: 与 publish 相同，事件由外层 UI 生命周期持有，join 前不会关闭。
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(HANDLE(self.wake_event as _));
        }
    }

    pub(crate) fn record(&self, metric: Metric, elapsed: std::time::Duration) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(metric, elapsed);
    }

    /// 保存一条有界请求诊断，退出时再输出，避免 Worker 在关键路径写控制台。
    pub(crate) fn record_image_task(&self, trace: ImageTaskTrace) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_image_task(trace);
    }

    /// 大图长尾信息只进入有界诊断缓冲，不在绘制路径同步写控制台。
    pub(crate) fn record_tile_view(&self, trace: String) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_tile_view(trace);
    }

    pub(crate) fn increment(&self, counter: Counter) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .increment(counter);
    }

    /// 读取单个计数器。`src/renderer` 下的用例与探针据此核对取证计数——它们拿不到
    /// `metrics` 字段（那是 `app` 模块私有），只走这条只读入口。生产构建编译不出去。
    #[cfg(test)]
    pub(crate) fn counter(&self, counter: Counter) -> u64 {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .counter(counter)
    }

    /// 读取某个计时边界已经记到几个样本。加它的理由与上面 `counter` 完全相同：
    /// 掉卡循环探针要判断"重建之后有没有再出一帧"，看的就是 `Metric::Present` 的样本数，
    /// 而它同样不该伸手进 `metrics`。生产构建编译不出去。
    #[cfg(test)]
    pub(crate) fn metric_samples(&self, metric: Metric) -> usize {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sample_count(metric)
    }

    pub(crate) fn set_cpu_cache_bytes(&self, cpu: u64) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_cpu_cache_bytes(cpu);
    }

    pub(crate) fn set_gpu_cache_bytes(&self, gpu: u64) {
        self.metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_gpu_cache_bytes(gpu);
    }

    pub(crate) fn record_shutdown(&self) {
        let started = self.pending().shutdown_started;
        if let Some(started) = started {
            self.record(Metric::Shutdown, started.elapsed());
        }
    }

    pub(crate) fn set_fatal_error(&self, error: String) {
        *self
            .fatal_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
    }

    /// 装填启动后那一次过期缓存清理。只由 UI 线程在启动路径上调用一次。
    pub(crate) fn arm_startup_cache_purge(&self, plan: crate::large::worker::CachePurgePlan) {
        *self
            .startup_cache_purge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(plan);
    }

    /// 取走启动清理计划。取走即清空，所以一个进程生命周期里最多执行一次。
    pub(crate) fn take_startup_cache_purge(&self) -> Option<crate::large::worker::CachePurgePlan> {
        self.startup_cache_purge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    fn fatal_error(&self) -> Option<String> {
        self.fatal_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn candidate_allowed(pending: &PendingState, generation: u64) -> bool {
    !pending.shutdown
        && generation <= pending.image_generation
        && (generation == pending.image_generation
            || pending
                .progress_floor
                .is_some_and(|floor| generation >= floor))
}

pub(crate) struct WindowContext {
    pub(crate) shared: Arc<Shared>,
    pub(crate) fullscreen: window::fullscreen::State,
    pub(crate) preferences: Preferences,
    pub(crate) reader: reading::ReadingState,
    pub(crate) input: window::input_bindings::InputBindings,
    /// 同一时刻只允许一个非模态窗口（图片信息）。这里存它的句柄，消息泵据此把键盘消息
    /// 先交给对话框管理器处理，否则 Tab 键会在主窗口和它之间乱跳。
    pub(crate) info_window: Option<HWND>,
    /// 画布上的反馈层（空态 / 进度 / 播放 / 失败），由 `sync_feedback` 统一决定该显示哪一块。
    pub(crate) notices: window::notice::Notices,
    /// 待发的一次性失败卡。放进上下文而不是直接画，是为了让"显示反馈"只有一个入口，
    /// 不会出现某条错误路径忘了刷卡片、或者卡片每帧重弹。
    pub(crate) alert: Option<window::notice::Notice>,
    pub(crate) close_started: bool,
    pub(crate) drag_position: Option<(i32, i32)>,
    pub(crate) action: Option<WindowAction>,
    navigation: UiNavigation,
}

// Debug + PartialEq 是为了让"虚拟键 → 动作"这张表有确定性测试可写。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowAction {
    ToggleAnimation,
    Open,
    /// 设置：从菜单条、Alt+S 或画布上的入口打开**同一个**设置窗口。
    /// 打开设置窗，并停在指定那一页。菜单与快捷键走 `Tab::General`；
    /// 首开超限询问里的「打开设置」直接带 `Tab::LargeCache`，免得用户在四页里找额度在哪。
    OpenSettings(window::settings::Tab),
    FileAssociations,
    SetExplorerOpenCommand(bool),
    TogglePreference(Preference),
    ConfigureInput,
    SortBy(SortKey),
    ReverseSort,
    Folder(FolderDirection),
    RecentFolders,
    JumpToImage,
    SetViewMode(ViewMode),
    ToggleZoomLock,
    ImageInfo,
    Slideshow(Option<u32>),
    SlideshowTick,
    ReadingMode(reading::ReadingMode),
    ToggleSpread,
    ToggleSpreadOffset,
    ToggleSpreadGap,
    TurnAtEdge(isize),
    NavigateOnce(isize),
    ContinueNavigation(isize),
    /// 拖放进来的单个路径：目录直接浏览，图片直接打开。
    OpenPath(PathBuf),
    Previous,
    Next,
    /// 目录首张与末张（Home / End）。
    First,
    Last,
    /// 翻十张（PageUp / PageDown）。
    PagePrevious,
    PageNext,
    Fit,
    NativePixels,
    /// 阶梯缩放（+ / -）与视图重置（0）。
    ZoomIn,
    ZoomOut,
    ResetView,
    /// Ctrl+C：把当前显示的画面以 CF_BITMAP + CF_DIB + "PNG" 三格式放进剪贴板。
    /// 不写文件、不动缓存内容。
    CopyImage,
    /// N：切换放大取样模式（双线性 ↔ 最近邻）。
    ToggleSampling,
    /// `.` / `,`：暂停时前进 / 后退一帧。
    FrameStepForward,
    FrameStepBackward,
    /// Delete：把当前图片**移入回收站**（不是永久删除），并把浏览位置交给下一张。
    DeleteImage,
    /// H：沿显示空间竖直轴镜像。只改视图，不写文件。
    FlipHorizontal,
    /// R / Shift+R：在显示空间再转 90°。同样只改视图——文件、解码像素与 GPU 纹理都不动，
    /// 换的是 UV 的读法（`swap_uv`）与 Fit/100% 矩形的宽高。
    RotateClockwise,
    RotateCounterClockwise,
    NavigationReleased {
        direction: isize,
        at: Instant,
    },
    StopNavigation,
}

fn view_transform(pending: &PendingState) -> Option<ViewTransform> {
    let snapshot = &pending.snapshot;
    ViewTransform::oriented(
        pending.spread_size.unwrap_or(pending.view_image?.source),
        pending.last_viewport,
        snapshot.view_mode,
        snapshot.zoom,
        snapshot.pan,
        snapshot.orientation,
    )
}

fn align_reading_page(pending: &mut PendingState) {
    if let Some(view) = view_transform(pending) {
        pending.snapshot.pan.1 -= view.offset.1.min(0.0);
    }
}

impl WindowContext {
    /// 仅测试：把导航上下文设成「第 generation 代已经落到 path 这张图」，供窗口模块的
    /// 标题用例使用——`WM_MOUSEWHEEL` / `WM_SIZE` 分支要从这里读当前路径与代际。
    /// 生产构建不编译此函数，也不改任何判分逻辑。
    #[cfg(test)]
    pub(crate) fn set_image_navigation_for_test(
        &mut self,
        generation: u64,
        path: &std::path::Path,
    ) {
        self.navigation.generation = generation;
        self.navigation.current_path = Some(path.to_path_buf());
    }

    pub(crate) fn orient_input_action(&self, action: WindowAction) -> WindowAction {
        if self.reader.mode != reading::ReadingMode::RightToLeft {
            return action;
        }
        match action {
            WindowAction::Next => WindowAction::Previous,
            WindowAction::Previous => WindowAction::Next,
            WindowAction::NavigateOnce(delta) => WindowAction::NavigateOnce(-delta),
            _ => action,
        }
    }

    /// UI 在 WM_KEYUP 回调内立即关闭进度窗口，再交给消息循环更新 Worker 与松键诊断。
    pub(crate) fn navigation_key_released(&mut self, direction: isize, at: Instant) {
        if self.navigation.direction == Some(direction) {
            self.shared.end_navigation_progress();
            self.action = Some(WindowAction::NavigationReleased { direction, at });
        }
    }
}

/// 待出图阶段的等待状态：未越过 `LOADING_NOTICE_DELAY` 前 `revealed = false`，界面零提示；
/// 越过阈值后 `revealed = true`，标题栏与左下角同步显示加载进度；连续切慢图期间沿用首次
/// `since` 与 `revealed`，原地换文件名不闪烁；目标上屏、报错或取消时立刻清空。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoadingWait {
    since: Instant,
    revealed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LoadingKind {
    #[default]
    Image,
    ArchiveFirstPage,
    ArchivePage,
    Folder,
}

#[derive(Default)]
struct UiNavigation {
    generation: u64,
    current_path: Option<PathBuf>,
    directory: Option<ImageDirectory>,
    recent: RecentDirectories,
    pending_steps: i32,
    requested_at: Option<Instant>,
    fallback: Option<PreviousSelection>,
    raw_preview_generation: Option<u64>,
    archive: Option<ArchiveSelection>,
    archive_target: Option<usize>,
    tiff: Option<crate::image::tiff::Page>,
    tiff_target: Option<crate::image::tiff::Turn>,
    directory_order: Option<SortOrder>,
    titled_generation: u64,
    /// 最近一次写入「正在加载」标题栏对应的代际；已展示加载条期间再次切图靠它触发标题刷新。
    loading_titled_generation: u64,
    loading: Option<LoadingWait>,
    /// 本次加载任务来源，用于区分首次读压缩包首帧、包内翻页、普通读图与目录定位。
    loading_kind: LoadingKind,
    /// 压缩包翻页或跨目录尚未换下 `current_path` 时，加载条优先显示此目标名。
    pending_subject: Option<String>,
    /// UI 线程持有的当前代际大图构建阶段，避免 `process_large_progress` 取走共享槽后进度卡读空。
    large_stage: Option<(u64, crate::large::progress::Stage)>,
    /// 每次独立失败提示的单调序号，供 `Notice::Alert` 区分同一错误文案的先后两次触发。
    alert_sequence: u64,
    /// 已经为「缓存超过磁盘上限」问过用户的那一次：`(代际, 路径)`。
    /// 一次超限构建可能连着回多条失败答复，不记这一笔就会连环弹框；换图或重新打开同一张
    /// （新代际）都会再问。判定在 `window::large_prompt::ask_enabled_and_not_spent`。
    large_prompted: Option<(u64, PathBuf)>,
    direction: Option<isize>,
    progress_floor: Option<u64>,
}

fn begin_loading_wait(navigation: &mut UiNavigation, now: Instant) {
    navigation.loading.get_or_insert(LoadingWait {
        since: now,
        revealed: false,
    });
}

fn clear_loading_wait(navigation: &mut UiNavigation) {
    navigation.loading = None;
    navigation.loading_kind = LoadingKind::Image;
    navigation.loading_titled_generation = 0;
    navigation.pending_subject = None;
    navigation.large_stage = None;
}

fn loading_wait_timeout_ms(loading: Option<LoadingWait>, now: Instant) -> Option<u32> {
    let wait = loading?;
    if wait.revealed {
        return None;
    }
    let due = wait.since + LOADING_NOTICE_DELAY;
    Some(
        due.saturating_duration_since(now)
            .as_millis()
            .clamp(1, u32::MAX as u128) as u32,
    )
}

fn loading_subject(navigation: &UiNavigation) -> String {
    if let Some(subject) = navigation.pending_subject.as_ref() {
        return subject.clone();
    }
    // 压缩包解包完成后 `current_path` 是临时序号文件（如 0.png），这里回退读取压缩包条目原名。
    if let Some(archive) = navigation.archive.as_ref() {
        let index = navigation.archive_target.unwrap_or(archive.index);
        if let Some(entry) = archive.reader.entries().get(index) {
            return entry.name.clone();
        }
    }
    navigation
        .current_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

struct PreviousSelection {
    tiff: Option<crate::image::tiff::Page>,
    path: Option<PathBuf>,
    directory: Option<ImageDirectory>,
    archive: Option<ArchiveSelection>,
}

struct ArchiveSelection {
    reader: crate::image::archive::ArchiveReader,
    index: usize,
    // Worker 及动画在打开文件期间依赖该路径继续有效。
    _page: crate::image::archive::StagedPage,
}

impl UiNavigation {
    fn preserve_selection(&mut self) {
        if self.fallback.is_none() {
            self.fallback = Some(PreviousSelection {
                tiff: self.tiff_target.map(|t| t.previous).or(self.tiff),
                path: self.current_path.take(),
                directory: self.directory.take(),
                archive: self.archive.take(),
            });
        }
        self.tiff = None;
        self.tiff_target = None;
        self.archive_target = None;
    }
}

/// UI 独占的渲染唤醒事件；所有发布者停止且 Render Thread join 后才释放句柄。
pub(crate) struct WakeEvent(HANDLE);

impl Drop for WakeEvent {
    fn drop(&mut self) {
        // SAFETY: WakeEvent 独占 CreateEventW 返回的句柄。它只会在渲染线程 join 后析构，届时已无等待者使用句柄。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct CompletionEvent(HANDLE);

impl CompletionEvent {
    fn new() -> Result<Self> {
        // SAFETY: 创建无名称 manual-reset event；UI 线程持有句柄，并在渲染线程 join 后才关闭。
        let event =
            unsafe { CreateEventW(None, true, false, None) }.context("创建渲染线程完成事件失败")?;
        Ok(Self(event))
    }
}

impl Drop for CompletionEvent {
    fn drop(&mut self) {
        // SAFETY: 完成事件由 CompletionEvent 独占；析构前渲染线程已 join，不再访问该句柄。
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct CompletionSignal {
    event_value: isize,
    ui_thread_id: u32,
}

impl Drop for CompletionSignal {
    fn drop(&mut self) {
        // SAFETY: UI 线程持有完成事件，且 join 返回前不会关闭；此 guard 只在渲染线程退出时置位。
        let signaled = unsafe { SetEvent(HANDLE(self.event_value as _)) }.is_ok();
        if !signaled {
            // SAFETY: UI 线程 ID 在创建窗口后取得，线程队列已存在；WM_QUIT 是完成事件失效时的退出兜底。
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    self.ui_thread_id,
                    WM_QUIT,
                    Default::default(),
                    Default::default(),
                )
            };
        }
    }
}

fn run_render_worker(shared: &Shared, render: impl FnOnce() -> Result<()>) {
    match catch_unwind(AssertUnwindSafe(render)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            shared.set_fatal_error(format!("渲染线程失败：{error:#}"));
            shared.request_shutdown();
        }
        Err(_) => {
            shared.set_fatal_error("渲染线程发生 panic；资源已在栈展开时释放".to_owned());
            shared.request_shutdown();
        }
    }
    shared.record_shutdown();
}

/// 把语言选项落到文案层。启动时与设置页改动共用这一条解析，避免出现「设置里选了 English
/// 但下次启动又回到中文」这种两处解释不一致的情况。
fn apply_language(choice: LanguageChoice) {
    i18n::set_locale(match choice {
        LanguageChoice::System => i18n::system_locale(),
        LanguageChoice::ZhCn => i18n::Locale::ZhCn,
        LanguageChoice::En => i18n::Locale::En,
    });
}

/// 设置窗口关闭后，把窗口里的改动落到主窗口上：
/// 1. 语言换了 → 重解析文案、重建菜单条、重发标题；
/// 2. 启动视图 / 取样偏好换了 → 立刻发布新的渲染快照。
fn apply_settings_outcome(
    context: &mut WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    outcome: &window::settings::SettingsOutcome,
) {
    if outcome.language_changed {
        apply_language(context.preferences.language);
        if let Err(error) = window::rebuild_menu(context, hwnd) {
            show_non_modal_error(
                hwnd,
                &crate::page_text::formatted(
                    crate::page_text::PageKey::ErrorMenuRebuild,
                    &[&format!("{error:#}")],
                ),
            );
        }
        if let Some(path) = context.navigation.current_path.clone() {
            refresh_image_title(context, hwnd, &path);
        }
    }
    if outcome.startup_view_changed {
        window::cancel_drag(context);
        context
            .shared
            .set_view_mode(context.preferences.startup_view);
        // 换启动视图就是换等效倍率，与 F/1 键同一条规矩：不重刷标题就停在旧数字上。
        if let Some(path) = context.navigation.current_path.clone() {
            refresh_image_title(context, hwnd, &path);
        }
    }
    if outcome.nearest_changed {
        let nearest = context.preferences.nearest;
        context
            .shared
            .publish(RequestOrigin::KeyInput, move |pending| {
                pending.snapshot.nearest = nearest;
            });
        // 采样档位只写在标题状态段（N 键就是这么要求的）：设置里改完不刷，用户无从确认。
        if let Some(path) = context.navigation.current_path.clone() {
            refresh_image_title(context, hwnd, &path);
        }
    }
    if outcome.info_file_default_changed {
        reading::sync_info(context);
    }
}

fn playback_notice(
    has_image: bool,
    has_animation: bool,
    paused: bool,
) -> Option<window::notice::Notice> {
    if has_image && has_animation && paused {
        // 帧号与总帧数故意留 0：`image::animation` 的有界流水线才是帧序号的唯一真值，
        // UI 里再存一份就会在步进与连播之间漂移。notice 层收到 0 时不画读数。
        return Some(window::notice::Notice::Playback {
            paused: true,
            frame: 0,
            frames: 0,
        });
    }
    None
}

/// 客户区左下角此刻该显示哪一块反馈。三类互斥，优先级固定：
/// 失败提示 > 超阈值仍在等待的加载进度 > 动图暂停态控制条 > 无（画布保持干净）。
///
/// 无图启动与动图正常播放时均返回 `None`，绝不铺居中空态白卡或常驻播放条遮挡画面。
fn desired_feedback(context: &WindowContext) -> Option<window::notice::Notice> {
    if let Some(alert) = context.alert.clone() {
        return Some(alert);
    }
    if let Some(progress) = in_flight_progress(context) {
        return Some(progress);
    }
    playback_notice(
        context.navigation.current_path.is_some(),
        context.shared.animation_done_handle().is_some(),
        context.shared.animation_paused(),
    )
}

/// 真正达到延迟阈值仍在等待的读取/大图构建进度。
/// 只有在 `loading` 已 `revealed == true` 时才会返回，彻底杜绝快图 0ms 弹出再瞬间消失。
fn in_flight_progress(context: &WindowContext) -> Option<window::notice::Notice> {
    use crate::large::progress::Stage;
    use crate::page_text::PageKey as K;
    use crate::window::notice::Notice;
    if !context.navigation.loading.is_some_and(|wait| wait.revealed) {
        return None;
    }
    let generation = context.navigation.generation;
    let building = context
        .navigation
        .large_stage
        .filter(|(known, stage)| *known == generation && !matches!(stage, Stage::Ready))
        .map(|(_, stage)| stage);
    let subject = loading_subject(&context.navigation);
    if let Some(stage) = building {
        let (heading, done, total, unit) = match stage {
            Stage::Scanning { rows, total } => {
                (K::StatusScanning, Some(rows), Some(total), K::UnitRows)
            }
            Stage::Checksumming { tiles, total } => (
                K::StatusVerifying,
                Some(tiles.min(u32::MAX as usize) as u32),
                Some(total.min(u32::MAX as usize) as u32),
                K::UnitTiles,
            ),
            Stage::Syncing => (K::StatusSyncing, None, None, K::UnitImages),
            Stage::Reserving | Stage::Checking => (K::StatusWaitingDisk, None, None, K::UnitImages),
            Stage::Publishing | Stage::Preview => (K::StatusReadingData, None, None, K::UnitImages),
            Stage::Ready => return None,
        };
        return Some(Notice::Progress {
            heading,
            subject,
            done,
            total,
            unit,
        });
    }
    let heading = match context.navigation.loading_kind {
        LoadingKind::ArchiveFirstPage => K::StatusFirstPage,
        LoadingKind::ArchivePage => K::StatusArchivePage,
        LoadingKind::Image | LoadingKind::Folder => K::StatusOpening,
    };
    Some(Notice::Progress {
        heading,
        subject,
        done: None,
        total: None,
        unit: K::UnitImages,
    })
}

/// 把反馈层刷成 `desired_feedback` 算出的样子。**所有状态变更点都只调这一个函数**，
/// 这样不会出现"标题更新了、卡片还留着上一次"的两处真相。
fn sync_feedback(context: &mut WindowContext, hwnd: windows::Win32::Foundation::HWND) {
    // 信息窗口是非模态的，用户随时能关。句柄失效后必须清掉，否则 `info::show` 会试图
    // 向一个已销毁的窗口发消息，"重新打开信息窗口"也会变成没反应。
    if let Some(dialog) = context.info_window {
        // SAFETY: IsWindow 只做句柄有效性判断，不解引用任何内存。
        if !unsafe { IsWindow(Some(dialog)) }.as_bool() {
            context.info_window = None;
        }
    }
    let want = desired_feedback(context);
    if let Err(error) = context.notices.sync(hwnd, want.as_ref()) {
        // 反馈层自己坏了不能再盖住它本来要报的错，只留 stderr。
        eprintln!("画布反馈层更新失败：{error:#}");
    }
}

/// 模态对话框结束后的统一收尾：恢复动画时钟，并把键盘焦点明确还给画布。
///
/// 这两件事必须成对发生。只恢复动画会出现"对话框关了但焦点还在里面的按钮上，方向键不翻图"；
/// 只设焦点会出现"对话框还开着，动画在背后继续跑"。所有对话框出口都走这里，
/// 漏一处就是一个只有某条路径才复现的焦点 bug。
fn end_dialog(context: &WindowContext, hwnd: windows::Win32::Foundation::HWND) {
    context.shared.animation_dialog(false);
    window::focus_canvas(hwnd);
}

pub(crate) fn run() -> Result<()> {
    // 冷启动探针在这里登记进程锚点；未配置 PIXSTRIDE_COLD_START_PROBE 时等价于 Instant::now()。
    let process_started = diagnostics::cold_start_begin(
        std::env::var_os(diagnostics::COLD_START_ENV).map(PathBuf::from),
    );
    diagnostics::cold_start_mark("process_start");
    let preferences = Preferences::load();
    // SAFETY: 本进程在创建任何 HWND 前设置 Per-Monitor DPI Awareness，后续不会再次更改进程级 DPI 模式。
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            .context("设置 Per-Monitor DPI Awareness V2 失败")?;
    }

    let wake_handle =
        // SAFETY: 空安全属性使用系统默认 ACL；无名称 auto-reset event 由 WakeEvent 在渲染线程 join 后关闭。
        unsafe { CreateEventW(None, false, false, None) }.context("创建渲染唤醒事件失败")?;
    let wake_event = WakeEvent(wake_handle);
    let completion_event = CompletionEvent::new()?;

    let initial_snapshot = RenderSnapshot {
        companion_image: None,
        spread_enabled: false,
        spread_rtl: false,
        spread_gap_px: 0.0,
        sequence: 0,
        width: 0,
        height: 0,
        requested_at: process_started,
        request_origin: RequestOrigin::InitialWindowSize,
        view_mode: preferences.startup_view,
        zoom: 1.0,
        pan: (0.0, 0.0),
        orientation: ViewOrientation::IDENTITY,
        nearest: preferences.nearest,
        checker_cell_px: crate::checker::CHECKER_CELL_SCREEN_PX,
    };
    let shared = Arc::new(Shared {
        pending: Mutex::new(PendingState {
            animation_control: AnimationControl::default(),
            animation_step: None,
            snapshot: initial_snapshot,
            lock_zoom: false,
            reading_page: false,
            spread_size: None,
            companion: None,
            companion_rejected: false,
            view_image: None,
            displayed: None,
            last_viewport: (0, 0),
            image_generation: 0,
            progress_floor: None,
            accepted_image_generation: 0,
            redraw: true,
            shutdown: false,
            shutdown_started: None,
            image_update: None,
            large_request: None,
            clear_image: false,
            #[cfg(test)]
            clear_gpu_cache: false,
            gpu_probe: None,
            preload_uploads: VecDeque::new(),
            cancel_preloads: false,
        }),
        wake_event: wake_event.0.0 as isize,
        metrics: Mutex::new(Metrics::default()),
        fatal_error: Mutex::new(None),
        gpu_probe_reply: Mutex::new(None),
        large_progress: Mutex::new(None),
        overview: Mutex::new(None),
        ui_ready_event: Mutex::new(0),
        #[cfg(test)]
        raw_frames: Mutex::new(None),
        animation_completion: Mutex::new(None),
        retired_animation_worker: Mutex::new(None),
        gpu_cache_ever_warm: AtomicBool::new(false),
        output_monitor: Default::default(),
        output_changed: AtomicBool::new(true),
        startup_cache_purge: Mutex::new(None),
    });

    // 必须在渲染线程起来（也就是大图 I/O 线程被创建）之前装填：那条线程一启动就会
    // 把计划 take 走，装填晚了就等于这次启动不清理。
    if let Some(plan) = crate::large::worker::startup_purge_plan(&preferences) {
        shared.arm_startup_cache_purge(plan);
    }

    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    shared.set_ui_ready_event(loader.ready_handle());
    // 语言必须在建窗口之前定下来：窗口标题和菜单条标签都会直接读取当前语言。
    apply_language(preferences.language);
    let mut context = Box::new(WindowContext {
        shared: Arc::clone(&shared),
        close_started: false,
        drag_position: None,
        fullscreen: Default::default(),
        preferences,
        reader: Default::default(),
        input: window::input_bindings::InputBindings::load(),
        info_window: None,
        notices: Default::default(),
        alert: None,
        action: None,
        navigation: UiNavigation {
            recent: RecentDirectories::load(),
            ..Default::default()
        },
    });
    let hwnd = window::create_main_window(&mut context).context("创建 Win32 主窗口失败")?;
    // 在渲染线程起跑前按当前显示器分辨率与 DPI 定好棋盘格宽，首帧即用正确尺寸。
    window::sync_checker_cell_px(hwnd, &shared);
    let startup_elapsed = process_started.elapsed();
    shared.record(Metric::Startup, startup_elapsed);
    diagnostics::cold_start_mark("window_created");
    println!(
        "Startup to CreateWindowExW return: {} us",
        startup_elapsed.as_micros()
    );

    let render_shared = Arc::clone(&shared);
    let animation_worker = loader.take_animation();
    let raw_hwnd = hwnd.0 as isize;
    // SAFETY: 此 ID 属于当前 UI 线程；创建窗口后其消息队列已建立，并在 render thread 退出前保持存活。
    let ui_thread_id = unsafe { GetCurrentThreadId() };
    let completion_event_value = completion_event.0.0 as isize;
    let mut render_thread = Some(
        match thread::Builder::new()
            .name("pixstride-render".to_owned())
            .spawn(move || {
                let _completion_signal = CompletionSignal {
                    event_value: completion_event_value,
                    ui_thread_id,
                };
                run_render_worker(&render_shared, || {
                    renderer::render_thread_with_animation(
                        raw_hwnd,
                        Arc::clone(&render_shared),
                        animation_worker,
                    )
                });
            }) {
            Ok(thread) => thread,
            Err(error) => {
                context.close_started = true;
                // SAFETY: HWND 由当前 UI 线程创建，渲染线程尚未启动；Box 在销毁消息完成前仍然存活。
                if let Err(destroy_error) = unsafe { DestroyWindow(hwnd) } {
                    // 销毁失败时窗口过程仍可能读取 GWLP_USERDATA，故保留 Box 直到进程退出，避免悬空指针。
                    let _ = Box::into_raw(context);
                    return Err(error).context(format!(
                        "创建渲染线程失败，且销毁 HWND 也失败：{destroy_error}"
                    ));
                }
                return Err(error).context("创建渲染线程失败");
            }
        },
    );

    diagnostics::cold_start_mark("render_spawned");
    window::show_main_window(hwnd);
    diagnostics::cold_start_mark("window_shown");

    let initial_argument = std::env::args_os().nth(1).map(PathBuf::from);
    let mut startup_argument_error = None;
    let has_extra_arguments = std::env::args_os().nth(2).is_some();
    if has_extra_arguments {
        startup_argument_error =
            Some(crate::page_text::p(crate::page_text::PageKey::ErrorStartupArgument).to_owned());
    }
    if let Some(path) = initial_argument.filter(|_| !has_extra_arguments) {
        let opened = request_open_target(&mut context, &loader, hwnd, path);
        diagnostics::cold_start_mark("open_requested");
        if let Err(error) = opened {
            startup_argument_error = Some(crate::page_text::formatted(
                crate::page_text::PageKey::ErrorCommandLineOpen,
                &[&format!("{error:#}")],
            ));
        }
    }
    if let Some(error) = startup_argument_error {
        show_error(hwnd, &error);
    }

    let mut message = MSG::default();
    let mut loop_error = None;
    let mut render_done = false;
    let mut loader_done = false;
    let mut identity_done = false;
    let mut animation_done = false;
    let mut loader_stop_sent = false;
    let mut loader_shutdown_started = None;
    let mut render_join_error = None;

    while !render_done
        || !loader_done
        || !identity_done
        || (!animation_done && shared.animation_done_handle().is_some())
    {
        #[derive(Clone, Copy)]
        enum WaitTarget {
            Render,
            LoaderReady,
            LoaderDone,
            IdentityDone,
            AnimationDone,
        }
        let mut handles = Vec::with_capacity(4);
        let mut targets = Vec::with_capacity(4);
        if !render_done {
            handles.push(completion_event.0);
            targets.push(WaitTarget::Render);
        }
        handles.push(loader.ready_handle());
        targets.push(WaitTarget::LoaderReady);
        if !loader_done {
            handles.push(loader.completed_handle());
            targets.push(WaitTarget::LoaderDone);
        }
        if !identity_done {
            handles.push(loader.identity_completed_handle());
            targets.push(WaitTarget::IdentityDone);
        }
        if !animation_done && let Some(handle) = shared.animation_done_handle() {
            handles.push(handle);
            targets.push(WaitTarget::AnimationDone);
        }
        let timeout = loader_shutdown_started
            .map(remaining_worker_shutdown_ms)
            .or_else(|| loading_wait_timeout_ms(context.navigation.loading, Instant::now()))
            .unwrap_or(INFINITE);
        // SAFETY: 事件句柄在所属线程停止前保持有效；超时仅用于刷新加载提示或结束关闭宽限期。
        let result =
            unsafe { MsgWaitForMultipleObjects(Some(&handles), false, timeout, QS_ALLINPUT) };
        let signaled_target = if result.0 < WAIT_OBJECT_0.0 + handles.len() as u32 {
            Some((result.0 - WAIT_OBJECT_0.0) as usize)
        } else {
            None
        };
        match signaled_target.and_then(|index| targets.get(index).copied()) {
            Some(WaitTarget::AnimationDone) => {
                animation_done = true;
                shared.report_animation_completion();
                if let Err(error) = shared.join_completed_animation() {
                    loop_error = Some(error);
                }
                if let Some(at) = shared.pending().shutdown_started {
                    shared.record(Metric::AnimationWorkerShutdown, at.elapsed());
                }
            }
            Some(WaitTarget::Render) => {
                if let Some(thread) = render_thread.take() {
                    render_join_error = thread.join().err();
                } else {
                    loop_error = Some(anyhow!("渲染线程完成事件触发时找不到线程句柄"));
                }
                render_done = true;
                context.close_started = true;
            }
            Some(WaitTarget::LoaderReady) => {
                process_loader_ready(&mut context, &loader, hwnd);
            }
            Some(WaitTarget::LoaderDone) => {
                loader_done = true;
                if !context.close_started {
                    loop_error = Some(anyhow!("解码线程提前退出"));
                    context.close_started = true;
                    shared.request_shutdown();
                }
            }
            Some(WaitTarget::IdentityDone) => {
                identity_done = true;
                if !context.close_started {
                    loop_error = Some(anyhow!("文件身份线程提前退出"));
                    context.close_started = true;
                    shared.request_shutdown();
                }
            }
            None if result == WAIT_EVENT(WAIT_OBJECT_0.0 + handles.len() as u32) => {
                // SAFETY: UI 线程独占消息队列；取出的消息仅在本线程翻译和分发。
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if message.message == WM_QUIT {
                        context.close_started = true;
                        shared.request_shutdown();
                        continue;
                    }
                    // 非模态窗口（图片信息）的消息要先过对话框管理器，否则 Tab / 方向键 /
                    // 默认按钮都不生效——User32 只在模态循环里替我们做这件事。
                    // 消息已被它消费时直接进下一轮，不能再 Translate/Dispatch 一次。
                    if let Some(dialog) = context.info_window {
                        // SAFETY: dialog 由本线程创建且仍在世（销毁时会被置回 None）；
                        // message 是刚从本线程队列取出的消息。
                        if unsafe { IsDialogMessageW(dialog, &message) }.as_bool() {
                            continue;
                        }
                    }
                    // SAFETY: 消息已从当前线程队列取出；Translate/Dispatch 与窗口线程归属一致。
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    process_window_action(&mut context, &loader, hwnd);
                }
                // 一轮消息处理完之后刷一次反馈层：动作可能改了图片、暂停态或失败卡，
                // 而 sync 是幂等的，同一状态反复调用不会重建行。
                sync_feedback(&mut context, hwnd);
            }
            None if result == WAIT_TIMEOUT
                && loader_shutdown_started.is_some()
                && (!loader_done
                    || !identity_done
                    || (!animation_done && shared.animation_done_handle().is_some())) =>
            {
                eprintln!(
                    "Image workers did not stop within {} ms; detaching them until process exit",
                    IMAGE_WORKER_SHUTDOWN_GRACE.as_millis()
                );
                loader.detach_for_process_exit();
                loader_done = true;
                identity_done = true;
                animation_done = true;
            }
            None if result == WAIT_FAILED => {
                loop_error = Some(
                    anyhow!(windows::core::Error::from_thread())
                        .context("等待窗口、解码结果或工作线程完成失败"),
                );
                context.close_started = true;
                shared.request_shutdown();
            }
            _ => {}
        }

        if !context.close_started {
            refresh_loading_feedback(&mut context, hwnd, Instant::now());
        }

        if context.close_started && !loader_stop_sent {
            loader.request_stop();
            loader_stop_sent = true;
            loader_shutdown_started = Some(Instant::now());
        }
    }

    if !context.close_started {
        context.close_started = true;
    }
    if !loader_stop_sent {
        loader.request_stop();
    }
    if let Err(error) = loader.join() {
        loop_error.get_or_insert_with(|| error.context("等待图片后台线程退出失败"));
    }
    if let Err(error) = shared.join_completed_animation() {
        loop_error.get_or_insert(error);
    }
    // SAFETY: Render Thread 已 join；WIC Worker 已 join，或已分离且从未持有 HWND/WindowContext；HWND 仍由 UI 线程拥有。
    let destroy_result = unsafe { DestroyWindow(hwnd) };

    let report = shared.metrics_report();
    print!("{report}");

    if let Err(destroy_error) = destroy_result {
        let _ = Box::into_raw(context);
        return Err(destroy_error).context("工作线程退出后销毁 Win32 主窗口失败");
    }
    if render_join_error.is_some() {
        return Err(anyhow!("渲染线程发生未处理的 panic；窗口资源已完成清理"));
    }
    if let Some(error) = loop_error {
        return Err(error);
    }
    if let Some(error) = shared.fatal_error() {
        return Err(anyhow!(error));
    }
    Ok(())
}

fn remaining_worker_shutdown_ms(started: Instant) -> u32 {
    IMAGE_WORKER_SHUTDOWN_GRACE
        .saturating_sub(started.elapsed())
        .as_millis()
        .min(u32::MAX as u128) as u32
}

fn request_open(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    path: PathBuf,
) -> Result<()> {
    if crate::image::archive::is_archive_path(&path) {
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned());
        locate_image(
            context,
            loader,
            LocateImage::OpenArchive(absolute_path(&path)?),
            name,
        );
        set_window_title(hwnd, i18n::t(i18n::TextKey::StatusOpeningArchive));
        return Ok(());
    }
    if !crate::image::is_supported_path(&path) {
        bail!(
            "{}",
            crate::page_text::formatted(
                crate::page_text::PageKey::ErrorUnsupportedFormat,
                &[&path.display().to_string()],
            )
        );
    }
    let path = absolute_path(&path)?;
    spreads::reset_book(context);
    window::cancel_drag(context);
    stop_navigation(context, loader);
    context.navigation.generation = context.navigation.generation.wrapping_add(1).max(1);
    context.navigation.preserve_selection();
    let requested_at = Instant::now();
    context.alert = None;
    context.navigation.archive = None;
    context.navigation.directory = None;
    context.navigation.directory_order = None;
    context.navigation.current_path = Some(path.clone());
    context.navigation.pending_steps = 0;
    context.navigation.loading_kind = LoadingKind::Image;
    context.navigation.pending_subject = None;
    context.navigation.large_stage = None;
    begin_loading_wait(&mut context.navigation, requested_at);
    context.navigation.requested_at = Some(requested_at);
    context
        .shared
        .set_image_generation(context.navigation.generation);
    context.shared.cancel_pending_preloads();
    loader.request_open(
        context.navigation.generation,
        path.clone(),
        context.navigation.requested_at.unwrap_or_else(Instant::now),
        context.preferences.sort,
    );
    set_window_title(
        hwnd,
        &crate::page_text::formatted(
            crate::page_text::PageKey::TitleOpening,
            &[&path.display().to_string()],
        ),
    );
    Ok(())
}

fn process_window_action(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    let Some(action) = context.action.take() else {
        return;
    };
    match action {
        // 设置：菜单条、Alt+S、画布入口三条路都落到同一个窗口。窗口内改主题/语言即刻自绘，
        // 主窗口的菜单与标题在窗口关闭后按返回结果刷新（模态期间主循环本就不在跑）。
        WindowAction::OpenSettings(tab) => {
            window::cancel_drag(context);
            stop_navigation(context, loader);
            context.shared.animation_dialog(true);
            let outcome = window::settings::show(hwnd, &mut context.preferences, tab);
            end_dialog(context, hwnd);
            match outcome {
                Ok(outcome) => {
                    let open_bindings = outcome.open_input_dialog;
                    apply_settings_outcome(context, hwnd, &outcome);
                    if open_bindings {
                        // 键鼠对话框在设置窗口之后再开，避免两层模态嵌套。
                        context.action = Some(WindowAction::ConfigureInput);
                    }
                }
                Err(error) => show_error(
                    hwnd,
                    &crate::page_text::formatted(
                        crate::page_text::PageKey::ErrorSettingsOpen,
                        &[&format!("{error:#}")],
                    ),
                ),
            }
        }
        WindowAction::ToggleAnimation => {
            context.shared.toggle_animation_pause();
            // 暂停状态要立刻反映到标题栏，否则用户只能靠画面静止来判断。
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::ConfigureInput => {
            window::cancel_drag(context);
            stop_navigation(context, loader);
            context.shared.animation_dialog(true);
            let choice = window::input_bindings::edit(hwnd, context.input);
            end_dialog(context, hwnd);
            match choice {
                Ok(Some(input)) => context.input = input,
                Ok(None) => {}
                Err(error) => show_error(
                    hwnd,
                    &crate::page_text::formatted(
                        crate::page_text::PageKey::ErrorInputSettings,
                        &[&format!("{error:#}")],
                    ),
                ),
            }
        }
        WindowAction::SortBy(key) => set_sort(
            context,
            loader,
            hwnd,
            SortOrder {
                key,
                ..context.preferences.sort
            },
        ),
        WindowAction::ReverseSort => set_sort(
            context,
            loader,
            hwnd,
            SortOrder {
                reverse: !context.preferences.sort.reverse,
                ..context.preferences.sort
            },
        ),
        WindowAction::Folder(direction) => change_folder(context, loader, hwnd, direction),
        WindowAction::RecentFolders => choose_recent_folder(context, loader, hwnd),
        WindowAction::JumpToImage => choose_browse_target(context, loader, hwnd),
        WindowAction::SetViewMode(mode) => {
            window::cancel_drag(context);
            context.shared.set_view_mode(mode);
            if let Some(path) = context.navigation.current_path.as_ref() {
                refresh_image_title(context, hwnd, path);
            }
        }
        WindowAction::ToggleZoomLock => {
            let mut pending = context.shared.pending();
            pending.lock_zoom = !pending.lock_zoom;
        }
        WindowAction::ImageInfo => reading::show_info(context, hwnd),
        WindowAction::Slideshow(interval) => reading::set_slideshow(context, hwnd, interval),
        WindowAction::SlideshowTick => reading::tick(context, loader, hwnd),
        WindowAction::ReadingMode(_)
        | WindowAction::ToggleSpread
        | WindowAction::ToggleSpreadOffset
        | WindowAction::ToggleSpreadGap => {
            spreads::configure(context, loader, hwnd, action);
        }
        WindowAction::TurnAtEdge(delta) => {
            let generation = context.navigation.generation;
            navigate_once(context, loader, delta);
            context.reader.bottom = delta < 0 && generation != context.navigation.generation;
        }
        WindowAction::NavigateOnce(delta) => navigate_manually(context, loader, hwnd, delta, true),
        WindowAction::ContinueNavigation(delta) => {
            if delta.unsigned_abs() == 1 {
                navigate(context, loader, delta);
            } else {
                navigate_once(context, loader, delta);
            }
        }
        WindowAction::FileAssociations => {
            if let Err(error) = window::open_association_settings(hwnd) {
                show_error(
                    hwnd,
                    &i18n::formatted(i18n::TextKey::ErrorOpenSettings, &[&format!("{error:#}")]),
                );
            }
        }
        WindowAction::SetExplorerOpenCommand(enabled) => {
            match window::set_explorer_open_command(enabled) {
                Ok(()) => {
                    // 文案要说清"去哪里用得着这个入口"，否则用户只会看到"已添加"而不知道下一步。
                    let message = if enabled {
                        crate::page_text::p(crate::page_text::PageKey::SettingsExplorerAdded)
                    } else {
                        crate::page_text::p(crate::page_text::PageKey::SettingsExplorerRemoved)
                    };
                    let wide = i18n::WideString::new(message);
                    let title = i18n::WideString::new(i18n::t(i18n::TextKey::ErrorTitle));
                    // SAFETY: hwnd 属于当前 UI 线程；两个 WideString 缓冲活到 MessageBoxW 返回。
                    unsafe {
                        MessageBoxW(
                            Some(hwnd),
                            wide.pcwstr(),
                            title.pcwstr(),
                            MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION,
                        );
                    }
                }
                Err(error) => show_error(
                    hwnd,
                    &crate::page_text::formatted(
                        crate::page_text::PageKey::ErrorExplorerUpdate,
                        &[&format!("{error:#}")],
                    ),
                ),
            }
        }
        WindowAction::TogglePreference(preference) => {
            if let Err(error) = context.preferences.toggle(preference) {
                show_error(hwnd, &format!("{error:#}"));
                return;
            }
            match preference {
                Preference::NativePixels => {
                    window::cancel_drag(context);
                    context
                        .shared
                        .set_view_mode(context.preferences.startup_view);
                }
                Preference::Nearest => {
                    context.shared.publish(RequestOrigin::KeyInput, |pending| {
                        pending.snapshot.nearest = context.preferences.nearest;
                    });
                }
                Preference::RememberWindow | Preference::ConfirmRecycle => {}
            }
            if let Some(path) = context.navigation.current_path.as_ref() {
                refresh_image_title(context, hwnd, path);
            }
        }
        WindowAction::Open => {
            window::cancel_drag(context);
            stop_navigation(context, loader);
            context.shared.animation_dialog(true);
            let chosen = choose_image(hwnd);
            end_dialog(context, hwnd);
            match chosen {
                Ok(Some(path)) => {
                    if let Err(error) = request_open(context, loader, hwnd, path) {
                        show_error(
                            hwnd,
                            &crate::page_text::formatted(
                                crate::page_text::PageKey::ErrorOpenFile,
                                &[&format!("{error:#}")],
                            ),
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => show_error(
                    hwnd,
                    &i18n::formatted(i18n::TextKey::ErrorOpenPicker, &[&format!("{error:#}")]),
                ),
            }
        }
        WindowAction::Previous => navigate_manually(context, loader, hwnd, -1, false),
        WindowAction::Next => navigate_manually(context, loader, hwnd, 1, false),
        WindowAction::Fit => {
            window::cancel_drag(context);
            context.shared.set_view_mode(ViewMode::Fit);
            // 换模式直接改等效倍率（Fit 的基座是适配比），不重刷标题就停在上一档数字上。
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::NativePixels => {
            window::cancel_drag(context);
            context.shared.set_view_mode(ViewMode::NativePixels);
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::ZoomIn => {
            window::cancel_drag(context);
            context.shared.zoom_centered(1.25);
            // 标题栏那个百分数就是这里的倍率；键盘 `+`、菜单「放大」与滚轮必须同一时刻可见。
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::ZoomOut => {
            window::cancel_drag(context);
            context.shared.zoom_centered(0.8);
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::ResetView => {
            window::cancel_drag(context);
            context.shared.reset_view();
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::FlipHorizontal => {
            window::cancel_drag(context);
            context.shared.flip_view();
        }
        WindowAction::RotateClockwise | WindowAction::RotateCounterClockwise => {
            // 与镜像同处理：拖动中先取消拖动，转的是显示方向，不动解码与文件。
            window::cancel_drag(context);
            context
                .shared
                .rotate_view(matches!(action, WindowAction::RotateClockwise));
            // 与镜像不同，转 90° 交换显示宽高，Fit 的等效倍率随之改变——标题必须跟上。
            // （镜像不交换宽高、倍率不变，那条分支没有可刷的新数字，故意不刷。）
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::DeleteImage => {
            window::cancel_drag(context);
            delete_current_image(context, loader, hwnd);
        }
        WindowAction::FrameStepForward | WindowAction::FrameStepBackward => {
            window::cancel_drag(context);
            context
                .shared
                .step_frame(if matches!(action, WindowAction::FrameStepForward) {
                    FrameStep::Forward
                } else {
                    FrameStep::Backward
                });
            // 正常播放期间直接逐帧步进会把动画接管为暂停，标题栏必须与控制条同步显示暂停状态。
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::ToggleSampling => {
            window::cancel_drag(context);
            context.shared.toggle_sampling();
            // 模式只写在标题栏上：不重刷标题，用户就没法确认自己按到了哪一档。
            if let Some(path) = context.navigation.current_path.clone() {
                refresh_image_title(context, hwnd, &path);
            }
        }
        WindowAction::CopyImage => {
            window::cancel_drag(context);
            // 复制的是"当前显示的这张解码图"，不是屏幕像素：棋盘背景、缩放与镜像都不参与，
            // 因为用户复制走的是图片本身，而不是截图。取不到就明确报错，绝不静默留一份旧的。
            match context.shared.displayed_image() {
                None => show_error(
                    hwnd,
                    crate::page_text::p(crate::page_text::PageKey::ErrorNothingToCopyLong),
                ),
                Some(image) => {
                    let dib = crate::image::build_dib(&image);
                    // PNG 编码失败不拖累整体：降级为 CF_BITMAP + CF_DIB 两格式继续复制。
                    let png = crate::image::build_png(&image).ok();
                    if let Err(error) = window::copy_image_to_clipboard(hwnd, &dib, png.as_deref())
                    {
                        show_error(
                            hwnd,
                            &i18n::formatted(
                                i18n::TextKey::ErrorClipboard,
                                &[&format!("{error:#}")],
                            ),
                        );
                    }
                }
            }
        }
        WindowAction::First => navigate_to(context, loader, 0),
        WindowAction::Last => navigate_to(context, loader, usize::MAX),
        WindowAction::PagePrevious => navigate_manually(context, loader, hwnd, -10, true),
        WindowAction::PageNext => navigate_manually(context, loader, hwnd, 10, true),
        WindowAction::OpenPath(path) => {
            if let Err(error) = request_open_target(context, loader, hwnd, path) {
                show_non_modal_error(hwnd, &format!("{error:#}"));
            }
        }
        WindowAction::NavigationReleased { direction, at } => {
            if context.navigation.direction == Some(direction) {
                stop_navigation(context, loader);
                context.shared.record_navigation_release_at(at);
            }
        }
        WindowAction::StopNavigation => stop_navigation(context, loader),
    }
}

/// 拖放目标：目录取浏览顺序里的第一张，文件走既有打开路径。
fn request_open_target(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    path: PathBuf,
) -> Result<()> {
    if path.is_dir() {
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned());
        locate_image(
            context,
            loader,
            LocateImage::FirstInFolder(absolute_path(&path)?, context.preferences.sort),
            name,
        );
        set_window_title(hwnd, i18n::t(i18n::TextKey::StatusScanningFolder));
        return Ok(());
    }
    request_open(context, loader, hwnd, path)
}

fn locate_image(
    context: &mut WindowContext,
    loader: &ImageLoader,
    request: LocateImage,
    subject: Option<String>,
) {
    window::cancel_drag(context);
    stop_navigation(context, loader);
    context.alert = None;
    let loading_kind = match &request {
        LocateImage::OpenArchive(_) => LoadingKind::ArchiveFirstPage,
        LocateImage::ArchivePage(_, _) => LoadingKind::ArchivePage,
        LocateImage::FirstInFolder(_, _) | LocateImage::AdjacentFolder(_, _, _) => {
            LoadingKind::Folder
        }
    };
    context.reader.bottom = false;
    context.reader.edge.reset();
    let navigation = &mut context.navigation;
    navigation.generation = navigation.generation.wrapping_add(1).max(1);
    navigation.loading_kind = loading_kind;
    navigation.pending_subject = subject;
    navigation.large_stage = None;
    begin_loading_wait(navigation, Instant::now());
    navigation.pending_steps = 0;
    context.shared.set_image_generation(navigation.generation);
    context.shared.cancel_pending_preloads();
    loader.locate(navigation.generation, request);
}

fn select_archive_page(context: &mut WindowContext, loader: &ImageLoader, index: usize) {
    let Some(archive) = context.navigation.archive.as_ref() else {
        return;
    };
    let index = index.min(archive.reader.entries().len() - 1);
    let target = context.navigation.archive_target.unwrap_or(archive.index);
    if index != target {
        let reader = archive.reader.clone();
        let entry_name = archive.reader.entries()[index].name.clone();
        context.navigation.archive_target = Some(index);
        locate_image(
            context,
            loader,
            LocateImage::ArchivePage(reader, index),
            Some(entry_name),
        );
    }
}

fn set_sort(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    order: SortOrder,
) {
    if let Err(error) = context.preferences.set_sort(order) {
        show_error(
            hwnd,
            &crate::page_text::formatted(
                crate::page_text::PageKey::ErrorSortSave,
                &[&format!("{error:#}")],
            ),
        );
        return;
    }
    stop_navigation(context, loader);
    rescan_if_order_changed(context, loader);
}

fn rescan_if_order_changed(context: &WindowContext, loader: &ImageLoader) {
    if context.navigation.archive.is_none()
        && context.navigation.archive_target.is_none()
        && context.navigation.directory_order != Some(context.preferences.sort)
        && let Some(path) = context.navigation.current_path.as_ref()
    {
        loader.rescan(
            context.navigation.generation,
            path.clone(),
            context.preferences.sort,
        );
    }
}

fn change_folder(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    direction: FolderDirection,
) {
    let source = context
        .navigation
        .archive
        .as_ref()
        .map(|archive| archive.reader.source())
        .or(context.navigation.current_path.as_deref());
    let Some(folder) = source
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_owned)
    else {
        show_non_modal_error(hwnd, i18n::t(i18n::TextKey::ErrorNoImage));
        return;
    };
    locate_image(
        context,
        loader,
        LocateImage::AdjacentFolder(folder, direction, context.preferences.sort),
        None,
    );
}

fn choose_recent_folder(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    let paths = context.navigation.recent.entries().to_vec();
    let labels: Vec<String> = paths
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    // 主行用"最短唯一后缀"区分重名目录（定稿 §11），完整路径放次要行与详情块。
    let mains = window::choice::fold_recent_rows(&refs);
    let current_folder = context
        .navigation
        .current_path
        .as_ref()
        .and_then(|path| path.parent())
        .map(|parent| parent.display().to_string());
    let entries: Vec<window::choice::ChoiceEntry> = mains
        .iter()
        .zip(&labels)
        .map(|(main, full)| window::choice::ChoiceEntry {
            main: main.clone(),
            hint: Some(full.clone()),
            full: full.clone(),
            current: current_folder.as_deref() == Some(full.as_str()),
        })
        .collect();
    let request = window::choice::ChoiceList {
        title: i18n::t(i18n::TextKey::RecentTitle),
        list_label: crate::page_text::p(crate::page_text::PageKey::RecentListLabel),
        entries: &entries,
        initial: 0,
        search: false,
        empty: entries.is_empty().then(|| {
            (
                crate::page_text::p(crate::page_text::PageKey::RecentNone),
                crate::page_text::p(crate::page_text::PageKey::RecentNoneHint),
            )
        }),
        count_template: crate::page_text::PageKey::RecentTotal,
    };
    if let Some(index) = choose_list(context, hwnd, &request)
        && let Err(error) = request_open_target(context, loader, hwnd, paths[index].clone())
    {
        show_error(
            hwnd,
            &crate::page_text::formatted(
                crate::page_text::PageKey::ErrorFolderOpen,
                &[&format!("{error:#}")],
            ),
        );
    }
}

/// 推算双模式跳转「按路径打开」的默认起始目录：
/// 优先当前打开的目录或压缩包所在目录，其次最近浏览目录，最后回退到 `%USERPROFILE%\Pictures`。
fn jump_initial_dir(context: &WindowContext) -> Option<PathBuf> {
    if let Some(directory) = &context.navigation.directory
        && let Some(parent) = directory
            .files
            .get(directory.selected)
            .or_else(|| directory.files.first())
            .and_then(|path| path.parent())
    {
        return Some(parent.to_path_buf());
    }
    if let Some(archive) = &context.navigation.archive
        && let Some(parent) = archive.reader.source().parent()
    {
        return Some(parent.to_path_buf());
    }
    if let Some(parent) = context
        .navigation
        .current_path
        .as_deref()
        .and_then(std::path::Path::parent)
    {
        return Some(parent.to_path_buf());
    }
    if let Some(recent) = context
        .navigation
        .recent
        .entries()
        .iter()
        .find(|path| path.is_dir())
    {
        return Some(recent.clone());
    }
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Pictures"))
        .filter(|dir| dir.is_dir())
}

fn choose_browse_target(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    let (labels, initial): (Vec<String>, usize) = if let Some(page) = context.navigation.tiff {
        (
            (1..=page.total)
                .map(|i| format!("TIFF  {i} / {}", page.total))
                .collect(),
            page.index as usize,
        )
    } else if let Some(archive) = &context.navigation.archive {
        (
            archive
                .reader
                .entries()
                .iter()
                .map(|entry| entry.name.clone())
                .collect(),
            archive.index,
        )
    } else if let Some(directory) = &context.navigation.directory {
        (
            directory
                .files
                .iter()
                .map(|path| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect(),
            directory.selected,
        )
    } else {
        (Vec::new(), 0)
    };
    // 压缩包成员可能带包内目录（`第01卷/封面.jpg`），主行只写文件名、目录留在次要行，
    // 完整路径进详情块；普通目录的条目没有层级，主行即文件名。
    let archive = context.navigation.archive.is_some();
    let entries: Vec<window::choice::ChoiceEntry> = labels
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let (main, hint) = if archive {
                match name.rsplit_once(['/', '\\']) {
                    Some((head, tail)) => (tail.to_owned(), Some(format!("{head}/"))),
                    None => (name.clone(), None),
                }
            } else {
                (name.clone(), None)
            };
            window::choice::ChoiceEntry {
                main,
                hint,
                full: name.clone(),
                current: index == initial,
            }
        })
        .collect();
    let request = window::choice::ChoiceList {
        title: i18n::t(if archive {
            i18n::TextKey::JumpArchiveTitle
        } else {
            i18n::TextKey::JumpTitle
        }),
        list_label: crate::page_text::p(crate::page_text::PageKey::JumpListLabel),
        entries: &entries,
        initial,
        search: true,
        // 空文件夹给出"这个文件夹没有图片"这一支；筛不出结果时列表自己会显示"没有匹配的图片"。
        empty: if entries.is_empty() {
            Some((
                crate::page_text::p(crate::page_text::PageKey::JumpFolderEmpty),
                crate::page_text::p(crate::page_text::PageKey::JumpOpenOtherFolder),
            ))
        } else {
            None
        },
        count_template: crate::page_text::PageKey::JumpTotal,
    };
    let initial_dir = jump_initial_dir(context);
    context.shared.animation_dialog(true);
    let chosen = window::choice::choose_jump(
        hwnd,
        &request,
        initial_dir.as_deref(),
        &mut context.preferences,
    );
    end_dialog(context, hwnd);
    match chosen {
        Ok(Some(window::choice::JumpSelection::CurrentEntry(index))) => {
            navigate_to(context, loader, index);
        }
        Ok(Some(window::choice::JumpSelection::OpenPath(path))) => {
            let error_key = if path.is_dir() {
                crate::page_text::PageKey::ErrorFolderOpen
            } else {
                crate::page_text::PageKey::ErrorOpenFile
            };
            if let Err(error) = request_open_target(context, loader, hwnd, path) {
                show_error(
                    hwnd,
                    &crate::page_text::formatted(error_key, &[&format!("{error:#}")]),
                );
            }
        }
        Ok(None) => {}
        Err(error) => show_error(
            hwnd,
            &crate::page_text::formatted(
                crate::page_text::PageKey::ErrorChoiceOpen,
                &[&format!("{error:#}")],
            ),
        ),
    }
}

/// 打开一个列表对话框。动画在模态期间暂停，与其他对话框同一条路径。
/// 空集合且调用方没给空态文案时，写一次标题栏提示而不是弹一个空窗口。
fn choose_list(
    context: &WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    request: &window::choice::ChoiceList<'_>,
) -> Option<usize> {
    if request.entries.is_empty() && request.empty.is_none() {
        show_non_modal_error(hwnd, i18n::t(i18n::TextKey::ErrorEmptyChoice));
        return None;
    }
    context.shared.animation_dialog(true);
    let chosen = window::choice::choose(hwnd, request);
    end_dialog(context, hwnd);
    match chosen {
        Ok(index) => index,
        Err(error) => {
            show_error(
                hwnd,
                &crate::page_text::formatted(
                    crate::page_text::PageKey::ErrorChoiceOpen,
                    &[&format!("{error:#}")],
                ),
            );
            None
        }
    }
}

/// 跳到目录内的绝对位置（Home / End）。越界由 `jump_to` 钳制；位置没变就不重复调度。
fn navigate_to(context: &mut WindowContext, loader: &ImageLoader, index: usize) {
    if let Some(page) = context.navigation.tiff {
        if let Some(turn) = page.target(context.navigation.tiff_target, index)
            && let Some(path) = context.navigation.current_path.clone()
        {
            stop_navigation(context, loader);
            context.navigation.tiff_target = Some(turn);
            schedule_selection_with_kind(context, loader, path, LoadingKind::Image, None);
        }
        return;
    }
    if context.navigation.archive.is_some() {
        select_archive_page(context, loader, index);
        return;
    }
    window::cancel_drag(context);
    stop_navigation(context, loader);
    let Some(directory) = context.navigation.directory.as_mut() else {
        return;
    };
    if !directory.jump_to(index) {
        return;
    }
    let path = directory.current().to_owned();
    schedule_selection(context, loader, path);
}

/// 组装标题栏文本：文件名 | 宽x高 | 缩放% | 序号/总数 | 状态。
///
/// 纯函数是为了让这条格式有确定性测试；无边框全屏时标题不可见但照常写入，
/// 这样退出全屏不需要额外重建状态。缺失的信息直接省略该段，不留空占位。
fn window_title(
    file_name: &str,
    size: (u32, u32),
    zoom: f64,
    position: Option<(usize, usize)>,
    state: Option<&str>,
    paired_rtl: Option<bool>,
) -> String {
    let mut parts = vec![file_name.to_string()];
    // 还没上图（尺寸为 0）时不写假数据，只保留文件名与缩放。
    if size.0 > 0 && size.1 > 0 {
        parts.push(format!("{} × {}", size.0, size.1));
    }
    parts.push(format!("{:.0}%", zoom * 100.0));
    if let Some((index, total)) = position {
        // 斜杠两侧留空格并按定稿用等宽数字排版，快速翻图时序号不会左右跳动。
        parts.push(match paired_rtl {
            Some(true) => format!("{}–{index} / {total}", index + 1),
            Some(false) => format!("{index}–{} / {total}", index + 1),
            None => format!("{index} / {total}"),
        });
    }
    if let Some(state) = state.filter(|text| !text.is_empty()) {
        parts.push(state.to_string());
    }
    parts.join(" | ")
}

/// 标题栏的状态段：先给有时限的瞬时状态（大图构建进度优先，其次 GIF 已暂停），
/// 仅在开启像素格显示（不平滑）时追加状态标签；默认平滑模式不占用标题栏。
///
/// 只读现有状态，不新增计时或通知；构建完成（Ready）后不再占用标题。
fn title_state(context: &WindowContext) -> Option<String> {
    if context.navigation.raw_preview_generation == Some(context.navigation.generation) {
        return Some(crate::image::raw::preview_label().into());
    }
    let transient = context
        .navigation
        .large_stage
        .filter(|(generation, stage)| {
            *generation == context.navigation.generation
                && !matches!(stage, crate::large::progress::Stage::Ready)
        })
        .map(|(_, stage)| stage.description())
        .or_else(|| {
            context
                .shared
                .animation_paused()
                .then(|| i18n::t(i18n::TextKey::StatusPaused).to_string())
        });
    let nearest = context
        .shared
        .current_snapshot()
        .nearest
        .then(|| i18n::t(i18n::TextKey::StatusNearest));
    match (transient, nearest) {
        (Some(transient), Some(nearest)) => Some(format!("{transient} · {nearest}")),
        (Some(transient), None) => Some(transient),
        (None, Some(nearest)) => Some(nearest.to_string()),
        (None, None) => None,
    }
}

/// 同尺寸预览与显影帧只能通过成功呈现的内容区分。解码已返回时，GPU 仍可能在画预览。
fn presented_title_due(context: &mut WindowContext) -> bool {
    let generation = context.navigation.generation;
    let metrics = context
        .shared
        .metrics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if generation == 0 || generation != metrics.presented_generation() {
        return false;
    }
    if context.navigation.raw_preview_generation == Some(generation)
        && !metrics.presented_raw_preview
    {
        context.navigation.raw_preview_generation = None;
        return true;
    }
    context.navigation.titled_generation != generation
}

fn refresh_presented_title(context: &mut WindowContext, hwnd: windows::Win32::Foundation::HWND) {
    if !presented_title_due(context) {
        return;
    }
    let generation = context.navigation.generation;
    if let Some(path) = context.navigation.current_path.clone() {
        // 显影可能先于预览的 Present 失败，保留失败提示直到下一次选择。
        if context.navigation.raw_preview_generation != Some(generation) {
            context.alert = None;
        }
        clear_loading_wait(&mut context.navigation);
        refresh_image_title(context, hwnd, &path);
        context.navigation.tiff_target = None;
        context.navigation.titled_generation = generation;
    }
}

fn advance_loading_wait(
    loading: &mut Option<LoadingWait>,
    generation: u64,
    presented: u64,
    now: Instant,
) -> bool {
    let Some(wait) = loading.as_mut() else {
        return false;
    };
    if generation != 0 && presented == generation {
        *loading = None;
        return true;
    }
    if wait.revealed || now.saturating_duration_since(wait.since) < LOADING_NOTICE_DELAY {
        return false;
    }
    wait.revealed = true;
    true
}

fn loading_title_location(context: &WindowContext) -> Option<(String, Option<(usize, usize)>)> {
    if let Some(archive) = context.navigation.archive.as_ref() {
        let index = context.navigation.archive_target.unwrap_or(archive.index);
        if let Some(entry) = archive.reader.entries().get(index) {
            let book = archive
                .reader
                .source()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            return Some((
                format!("{} · {book}", entry.name),
                Some((index + 1, archive.reader.entries().len())),
            ));
        }
    }
    if let Some(subject) = context
        .navigation
        .pending_subject
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        return Some((subject.to_owned(), None));
    }
    context
        .navigation
        .current_path
        .as_ref()
        .map(|path| image_title_location(context, path))
}

fn refresh_loading_feedback(
    context: &mut WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    now: Instant,
) {
    let presented = context.shared.presented_generation();
    let changed = advance_loading_wait(
        &mut context.navigation.loading,
        context.navigation.generation,
        presented,
        now,
    );
    let revealed = context.navigation.loading.is_some_and(|wait| wait.revealed);
    // 已显示加载条期间连续切图时，`advance_loading_wait` 会因 `revealed == true` 返回 false；
    // 只要目标代际前进，就必须同步刷新标题栏与画布提示，不让标题停在旧文件。
    let target_title_stale = revealed
        && context.navigation.generation != 0
        && context.navigation.loading_titled_generation != context.navigation.generation;
    if !changed && !target_title_stale {
        return;
    }
    if context.navigation.loading.is_none() {
        clear_loading_wait(&mut context.navigation);
        sync_feedback(context, hwnd);
        return;
    }
    if let Some((display_name, position)) = loading_title_location(context) {
        // 序号没有到达时只报文件名，不能编一个 "3 / 0" 出来。
        let counter = position
            .map(|(index, count)| format!("{index} / {count}"))
            .unwrap_or_default();
        set_window_title(
            hwnd,
            &i18n::formatted(i18n::TextKey::StatusLoading, &[&display_name, &counter]),
        );
        context.navigation.loading_titled_generation = context.navigation.generation;
    }
    sync_feedback(context, hwnd);
}

fn image_title_location(
    context: &WindowContext,
    path: &std::path::Path,
) -> (String, Option<(usize, usize)>) {
    if let Some(archive) = context.navigation.archive.as_ref() {
        let entry = &archive.reader.entries()[archive.index];
        let book = archive
            .reader
            .source()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        (
            format!("{} · {book}", entry.name),
            Some((archive.index + 1, archive.reader.entries().len())),
        )
    } else {
        let position = context
            .navigation
            .tiff
            .map(|page| page.position())
            .or_else(|| {
                context
                    .navigation
                    .directory
                    .as_ref()
                    .and_then(ImageDirectory::position)
            });
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        (name, position)
    }
}

/// 窗口过程侧的唯一入口：**有**当前图片才刷标题，没图（路径为空）一律不动。
/// `navigation` 字段不外泄给 `window.rs`，标题的组装规则也只留在这一个模块里。
pub(crate) fn refresh_title_if_image(
    context: &WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
) {
    if let Some(path) = context.navigation.current_path.as_ref() {
        refresh_image_title(context, hwnd, path);
    }
}

/// 用当前视图与导航状态刷新标题；拿不到尺寸或目录时退回文件名。
fn refresh_image_title(
    context: &WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    path: &std::path::Path,
) {
    let (size, zoom) = context.shared.image_geometry(context.navigation.generation);
    let (file_name, position) = image_title_location(context, path);
    let zoom = zoom.unwrap_or(1.0);
    let size = size.unwrap_or((0, 0));
    let state = title_state(context);
    let snapshot = context.shared.current_snapshot();
    let paired = snapshot
        .companion_image
        .is_some()
        .then_some(snapshot.spread_rtl);
    set_window_title(
        hwnd,
        &window_title(&file_name, size, zoom, position, state.as_deref(), paired),
    );
    // 信息窗口是非模态的，翻图时它必须跟着换页：同一处收口，标题与信息不会各走各的时机。
    reading::sync_info(context);
}

/// 删除点的静默动作，三件事钉死在这一个具名函数里：**代际失效 → 取消预载队列 → 取消动画
/// 会话**。`delete_current_image` 的 quiesce 闭包只做参数转发，写不出漏掉其中一件的静默。
/// 为什么收进函数而不是留在闭包（P7 收口）：执行器 `recycle_with_quiesce` 的注入用例钉得住
/// "静默先于尝试"的**顺序**，钉不住闭包**内容**——删掉其中一行没有任何用例会红；现在默认
/// 套件用真实 `Shared` 与计数回调逐件判在（见 `quiesce_delete_target_*` 用例）。
fn quiesce_delete_target(
    shared: &Shared,
    generation: u64,
    progress_floor: Option<u64>,
    cancel_animation: impl FnOnce(),
) {
    shared.set_navigation_generation(generation, progress_floor);
    shared.cancel_pending_preloads();
    cancel_animation();
}

/// Delete：把当前图片**移入回收站**，然后把浏览位置交给下一张（删的是最后一张就交给上一张）。
///
/// 顺序很关键，写死在这里：**先摘列表 → 静默旧源的活句柄 → 再删文件 → 最后调度新目标**。
/// 摘列表先行的原因同旧版：中途目录重扫不得把用户自己的 Delete 报成"图片已被删除、改名"。
///
/// "静默先行"是 P7 人工验收换来的硬要求：正在播放的动画会话（GIF/WebP/APNG 的 File
/// 句柄与 WIC 解码器）和大图构建都持有源文件，WIC 内部句柄甚至没有 DELETE 共享位
/// （`wic_probe_tests` 实测同卷 rename 报 ERROR_SHARING_VIOLATION）。不先让会话作废，
/// shell 当场失败。执行序由 `window::recycle_with_quiesce` 固定，调用点写不出漏掉静默
/// 的顺序；失败时按有限次重试（会话释放只需毫秒级），错误文案带上尝试次数。
///
/// 删除失败时把条目**放回原位并重新调度该图**：会话刚被静默，不重排的话画面会永远
/// 停在旧帧上。回收站语义由 `window::recycle_file` 里的 `FOF_ALLOWUNDO` 保证。
/// 核对当前选中的目录项是否就是屏幕上已经呈现的同一张图。
/// 防止用户看着 A、向右切到慢图 B 尚未上屏时按 Delete 误把 B 移入回收站。
fn delete_target_matches_displayed(context: &WindowContext) -> bool {
    let Some(directory) = context
        .navigation
        .directory
        .as_ref()
        .filter(|dir| !dir.files.is_empty())
    else {
        return false;
    };
    let generation = context.navigation.generation;
    generation != 0
        && context.navigation.pending_steps == 0
        && context.navigation.loading.is_none()
        && context.navigation.archive.is_none()
        && context.navigation.archive_target.is_none()
        && context.navigation.current_path.as_deref() == Some(directory.current())
        && context.shared.presented_generation() == generation
}

fn delete_current_image(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    const RECYCLE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(25);
    delete_current_image_with(
        context,
        loader,
        hwnd,
        window::confirm_recycle,
        window::recycle_file,
        || std::thread::sleep(RECYCLE_RETRY_DELAY),
    );
}

fn delete_current_image_with(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    confirm: impl FnOnce(windows::Win32::Foundation::HWND, &std::path::Path) -> bool,
    recycle: impl Fn(&std::path::Path) -> Result<()>,
    sleep: impl Fn(),
) {
    // 重试预算：20 次 × 25ms，最坏 ~0.5 秒。Delete 是破坏性按键、罕见路径，
    // 短暂无响应换"真的能进回收站"是合算的；超时则报错，文件保证还在原处。
    if context.navigation.archive.is_some() || context.navigation.archive_target.is_some() {
        return show_non_modal_error(hwnd, i18n::t(i18n::TextKey::ErrorArchiveReadOnly));
    }
    let Some(selected_path) = context
        .navigation
        .directory
        .as_ref()
        .filter(|dir| !dir.files.is_empty())
        .map(|dir| dir.current().to_owned())
    else {
        return show_error(hwnd, i18n::t(i18n::TextKey::ErrorNoFolder));
    };
    // 必须核对实际呈现代际与选中目标一致：正在切向新图且尚未上屏时禁止破坏性删除，
    // 同时绝不阻断继续切图。
    if !delete_target_matches_displayed(context) {
        return show_non_modal_error(
            hwnd,
            crate::page_text::p(crate::page_text::PageKey::ErrorDeleteWhileLoading),
        );
    }
    const RECYCLE_ATTEMPTS: u32 = 20;
    if context.preferences.confirm_recycle {
        context.shared.animation_dialog(true);
        let confirmed = confirm(hwnd, &selected_path);
        end_dialog(context, hwnd);
        if !confirmed {
            return;
        }
        // 模态确认期间目标如果已变化，不再执行删除，避免删掉与确认框路径不同的文件。
        if !delete_target_matches_displayed(context)
            || context
                .navigation
                .directory
                .as_ref()
                .map(ImageDirectory::current)
                != Some(selected_path.as_path())
        {
            return show_non_modal_error(
                hwnd,
                crate::page_text::p(crate::page_text::PageKey::ErrorDeleteWhileLoading),
            );
        }
    }
    // 先只在目录上做决定，避免后续对 context 的可变借用与目录借用打架。
    let planned = match context.navigation.directory.as_mut() {
        None => None,
        Some(directory) => {
            let index = directory.selected;
            directory.remove_selected().map(|removed| {
                let next = (!removed.became_empty).then(|| directory.current().to_owned());
                (index, removed, next)
            })
        }
    };
    let Some((index, removed, next)) = planned else {
        return show_error(hwnd, i18n::t(i18n::TextKey::ErrorNoFolder));
    };
    // 静默旧源：代际失效（解码 Worker、预载、大图扫描/构建）+ 动画会话取消。
    // 代际先赋回再进闭包：闭包只负责"通知"，顺序仍由执行器保证在首次尝试之前。
    let generation = context.navigation.generation.wrapping_add(1).max(1);
    let progress_floor = context.navigation.progress_floor;
    context.navigation.generation = generation;
    let path = removed.path;
    let outcome = window::recycle_with_quiesce(
        &|| {
            quiesce_delete_target(&context.shared, generation, progress_floor, || {
                loader.cancel_animation()
            })
        },
        &|| recycle(&path),
        &sleep,
        RECYCLE_ATTEMPTS,
    );
    match outcome {
        Ok(_attempts) => {
            spreads::reset_book(context);
            // 目标已经换了，长按进度与旧目标的待办必须一并作废。
            stop_navigation(context, loader);
            context.navigation.pending_steps = 0;
            match next {
                Some(next) => schedule_selection(context, loader, next),
                None => {
                    // 目录被删空：同时清空渲染线程的当前图像引用、画布反馈和已打开的信息窗，
                    // 确保后续重绘、缩放或调尺寸一律回到干净棋盘且无旧信息残留。
                    context.alert = None;
                    context.navigation.directory = None;
                    context.navigation.current_path = None;
                    context.navigation.requested_at = None;
                    context.navigation.titled_generation = 0;
                    clear_loading_wait(&mut context.navigation);
                    context.shared.clear_image();
                    reading::set_slideshow(context, hwnd, None);
                    reading::sync_info(context);
                    set_window_title(
                        hwnd,
                        crate::page_text::p(crate::page_text::PageKey::TitleFolderEmptied),
                    );
                    sync_feedback(context, hwnd);
                }
            }
        }
        Err((attempts, error)) => {
            // 放回原位并恢复选中，列表与磁盘保持一致。
            if let Some(directory) = context.navigation.directory.as_mut() {
                directory.files.insert(index, path.clone());
                directory.selected = index;
            }
            // 带上 shell 的真实错误码与尝试次数：只说"失败"用户没法行动。
            show_error(
                hwnd,
                &crate::page_text::formatted(
                    crate::page_text::PageKey::ErrorRecycleBusy,
                    &[
                        &attempts.to_string(),
                        &path.display().to_string(),
                        &format!("{error:#}"),
                    ],
                ),
            );
            // 会话已被静默；重新调度这张图，否则动画永远停在旧帧。
            schedule_selection(context, loader, path);
        }
    }
}

fn navigate(context: &mut WindowContext, loader: &ImageLoader, delta: isize) {
    let delta = if let Some(page) = context.navigation.tiff {
        if let Some(index) = page.step(context.navigation.tiff_target, delta) {
            navigate_to(context, loader, index);
            return;
        }
        // 翻页键在目录中默认跳十张，从 TIFF 首尾离开时只进相邻文件。
        delta.signum()
    } else {
        delta
    };
    if let Some(index) = spreads::target(context, delta) {
        navigate_to(context, loader, index);
        return;
    }
    if let Some(archive) = context.navigation.archive.as_ref() {
        let target = context.navigation.archive_target.unwrap_or(archive.index);
        select_archive_page(context, loader, target.saturating_add_signed(delta));
        return;
    }
    if context.navigation.directory.is_none() && context.navigation.current_path.is_none() {
        return;
    }
    if context.navigation.direction != Some(delta) {
        stop_navigation(context, loader);
        context.navigation.direction = Some(delta);
        context.navigation.progress_floor =
            Some(context.navigation.generation.wrapping_add(1).max(1));
    }
    if let Some(directory) = context.navigation.directory.as_mut() {
        let moved = if delta.unsigned_abs() == 1 {
            directory.step(delta)
        } else {
            directory.jump_to(directory.selected.saturating_add_signed(delta))
        };
        if moved {
            let path = directory.current().to_owned();
            schedule_selection(context, loader, path);
        }
    } else {
        context.navigation.pending_steps = context
            .navigation
            .pending_steps
            .saturating_add(delta as i32)
            .clamp(-10_000, 10_000);
    }
}

fn navigate_manually(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    delta: isize,
    once: bool,
) {
    if delta == 0 {
        return;
    }
    if context.navigation.tiff.is_some() {
        navigate_once(context, loader, delta);
        return;
    }
    let forward = delta > 0;
    let (index, count, archive) = if let Some(archive) = context.navigation.archive.as_ref() {
        let target = context.navigation.archive_target.unwrap_or(archive.index);
        (target, archive.reader.entries().len(), true)
    } else if let Some(directory) = context.navigation.directory.as_ref() {
        (directory.selected, directory.files.len(), false)
    } else {
        (0, 0, false)
    };
    let at_edge = count != 0
        && if forward {
            spreads::page(context, index, count).last() == count - 1
        } else {
            index == 0
        };
    if !at_edge {
        if once {
            navigate_once(context, loader, delta);
        } else {
            navigate(context, loader, delta);
        }
        return;
    }
    if archive && count == 1 {
        return;
    }
    window::cancel_drag(context);
    stop_navigation(context, loader);
    context.shared.animation_dialog(true);
    let choice =
        window::boundary::ask(hwnd, &mut context.preferences, forward, count > 1, !archive);
    end_dialog(context, hwnd);
    match choice {
        Ok(Some(window::boundary::Choice::Wrap)) => {
            navigate_to(context, loader, if forward { 0 } else { usize::MAX });
        }
        Ok(Some(window::boundary::Choice::Folder)) => {
            let direction = if forward {
                FolderDirection::Next
            } else {
                FolderDirection::Previous
            };
            change_folder(context, loader, hwnd, direction);
        }
        Ok(None) => {}
        Err(error) => show_error(
            hwnd,
            &i18n::formatted(i18n::TextKey::ErrorBoundaryDialog, &[&format!("{error:#}")]),
        ),
    }
}

fn navigate_once(context: &mut WindowContext, loader: &ImageLoader, delta: isize) {
    navigate(context, loader, delta);
    stop_navigation(context, loader);
}

fn stop_navigation(context: &mut WindowContext, loader: &ImageLoader) {
    context.navigation.direction = None;
    context.navigation.progress_floor = None;
    context.shared.end_navigation_progress();
    loader.end_navigation_progress();
}

fn schedule_selection(context: &mut WindowContext, loader: &ImageLoader, path: PathBuf) {
    context.navigation.tiff = None;
    context.navigation.tiff_target = None;
    schedule_selection_with_kind(context, loader, path, LoadingKind::Image, None);
}

fn schedule_selection_with_kind(
    context: &mut WindowContext,
    loader: &ImageLoader,
    path: PathBuf,
    loading_kind: LoadingKind,
    subject: Option<String>,
) {
    if loading_kind != LoadingKind::ArchivePage {
        context.reader.bottom = false;
    }
    context.reader.edge.reset();
    context.reader.companion = None;
    context.reader.requested_companion = None;
    window::cancel_drag(context);
    context.alert = None;
    if context.navigation.current_path.as_ref() != Some(&path) {
        context.shared.increment(Counter::NavigationTargetChanged);
    }
    context.navigation.generation = context.navigation.generation.wrapping_add(1).max(1);
    context.shared.cancel_pending_preloads();
    context.navigation.current_path = Some(path.clone());
    context.navigation.loading_kind = loading_kind;
    context.navigation.pending_subject = subject;
    context.navigation.large_stage = None;
    let requested_at = Instant::now();
    context.navigation.requested_at = Some(requested_at);
    // 连按可以换掉目标，提示仍按第一次等待计时；已经显示加载条时原地换文件名不闪烁。
    begin_loading_wait(&mut context.navigation, requested_at);
    context.shared.set_navigation_generation(
        context.navigation.generation,
        context.navigation.progress_floor,
    );
    let preloads = context
        .navigation
        .directory
        .as_ref()
        .filter(|_| context.navigation.tiff.is_none() && !spreads::enabled(context))
        .map(ImageDirectory::neighbors)
        .unwrap_or_default();
    loader.request_page_identity(
        context.navigation.generation,
        path,
        requested_at,
        preloads,
        context.navigation.progress_floor,
        context.navigation.tiff_target.map_or(0, |turn| turn.index),
    );
    spreads::request(context, loader);
    if context.navigation.directory.is_some() {
        rescan_if_order_changed(context, loader);
    }
}

fn process_large_progress(context: &mut WindowContext, hwnd: windows::Win32::Foundation::HWND) {
    let progress = context
        .shared
        .large_progress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some((generation, stage, elapsed)) = progress
        && !context.close_started
        && context.shared.is_image_generation_current(generation)
    {
        if stage == crate::large::progress::Stage::Ready {
            context.navigation.large_stage = None;
            if let Some(path) = context.navigation.current_path.as_ref() {
                refresh_image_title(context, hwnd, path.as_ref());
            }
        } else {
            // 把最新阶段留在 UI 线程状态中，保证紧随其后的 `sync_feedback` 能读到真实计数。
            context.navigation.large_stage = Some((generation, stage));
            if elapsed >= LOADING_NOTICE_DELAY {
                let now = Instant::now();
                let wait = context.navigation.loading.get_or_insert(LoadingWait {
                    since: now.checked_sub(elapsed).unwrap_or(now),
                    revealed: true,
                });
                wait.revealed = true;
            }
            if context.navigation.loading.is_some_and(|wait| wait.revealed)
                && let Some(path) = context.navigation.current_path.as_ref()
            {
                set_window_title(
                    hwnd,
                    &crate::page_text::formatted(
                        crate::page_text::PageKey::TitleLargeProgress,
                        &[
                            &path.file_name().unwrap_or_default().to_string_lossy(),
                            &stage.description(),
                            &format!("{:.1}", elapsed.as_secs_f64()),
                        ],
                    ),
                );
            }
        }
    }
}

fn process_gpu_probe_reply(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    process_large_progress(context, hwnd);
    let Some(reply) = context.shared.take_gpu_probe_reply() else {
        return;
    };
    match reply {
        GpuProbeReply::AnimationError {
            generation,
            message,
        } => {
            if context.shared.is_image_generation_current(generation) {
                let subject = loading_subject(&context.navigation);
                clear_loading_wait(&mut context.navigation);
                let summary = if subject.is_empty() {
                    crate::page_text::p(crate::page_text::PageKey::ErrorImageUploadFailed)
                        .to_owned()
                } else {
                    format!(
                        "{subject} · {}",
                        crate::page_text::p(crate::page_text::PageKey::ErrorImageUploadFailed)
                    )
                };
                report_failure(
                    context,
                    hwnd,
                    crate::page_text::PageKey::ErrorImageHeading,
                    summary,
                    Some(message),
                );
            }
        }
        GpuProbeReply::Hit { generation, path } => {
            if generation == context.navigation.generation
                && context.navigation.current_path.as_deref() == Some(path.as_path())
            {
                context.navigation.fallback = None;
                loader.request_preloads(
                    generation,
                    context
                        .navigation
                        .directory
                        .as_ref()
                        .filter(|_| context.navigation.tiff.is_none() && !spreads::enabled(context))
                        .map(ImageDirectory::neighbors)
                        .unwrap_or_default(),
                );
            }
        }
        GpuProbeReply::LargeError {
            generation,
            message,
            over_budget,
        } => {
            if context.shared.is_image_generation_current(generation) {
                // 超限这一档先问一次再收尾。返回 true 表示询问流程接管了这次答复：
                // 用户要么同意为这张图抬高本次上限（立刻重发同一个代际），要么去了设置，
                // 这两种情况下都不该记一次失败、复位导航、再压一张「构建失败」的卡片上去
                // ——`restore_navigation` 会 bump 代际，而 `request_large` 要求代际与请求一致，
                // 先复位就等于把「按推荐建立」自己判死的请求静默丢掉。
                let handled = over_budget
                    .as_ref()
                    .is_some_and(|facts| ask_about_over_budget(context, hwnd, generation, facts));
                if handled {
                    return;
                }
                let subject = loading_subject(&context.navigation);
                context.shared.increment(Counter::ImageLoadFailed);
                restore_navigation(context, hwnd);
                let summary = if subject.is_empty() {
                    crate::page_text::p(crate::page_text::PageKey::ErrorLargeImageFailed).to_owned()
                } else {
                    format!(
                        "{subject} · {}",
                        crate::page_text::p(crate::page_text::PageKey::ErrorLargeImageFailed)
                    )
                };
                // 超限这一档的详情**在显示这一刻**按当前语言重拼，不用 `message`：
                // `message` 是 I/O 线程在构建失败那一刻就格式化好的字符串，
                // 它与用户看到卡片之间可能隔着一次语言切换，于是英文界面上留着
                // 一句中文（或反过来）。结构化事实没有这个问题——它只带字节数、
                // 盘符与介质，句子由 `page_text` 现场拼。取不到事实（不是超限的失败）
                // 才回落到 `message`，那条路的行为与改动前一字不差。
                let detail = over_budget
                    .as_ref()
                    .map_or(message, |facts| crate::page_text::over_budget_text(facts));
                report_failure(
                    context,
                    hwnd,
                    crate::page_text::PageKey::ErrorLargeImageFailed,
                    summary,
                    Some(detail),
                );
            }
        }
        GpuProbeReply::Miss(selection) => {
            if selection.generation == context.navigation.generation
                && context.navigation.current_path.as_deref() == Some(selection.path.as_path())
            {
                diagnostics::cold_start_mark("probe_miss_ui");
                loader.request_decode(selection);
            }
        }
    }
}

/// 首次遇到「缓存超过磁盘上限」时那一次询问，以及三条支路的收尾。
///
/// 返回 `true` = 这次答复已由询问接管，调用方不得再按失败收尾；返回 `false` = 没弹或用户
/// 选了「这次不用」，调用方照常走失败卡片。
///
/// 四种不弹的情形都交回 `false`，行为与改动前一字不差：用户关过询问、UI 线程此刻被别的
/// 模态占着、这张图（同一代际同一路径）已经问过、以及需要量提不出可用档位或对话框创建失败。
/// 后两种尤其重要——**弹不出对话框绝不能当成「用户同意」或「用户拒绝」**，否则同样的超限
/// 之后会一直静默。
fn ask_about_over_budget(
    context: &mut WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    generation: u64,
    facts: &crate::large::cache::OverBudget,
) -> bool {
    use crate::window::large_prompt::{self, Choice};

    // 路径取当前那张图：答复里的代际已经过 `is_image_generation_current` 校验，
    // 但路径必须自己核对——用户在构建期间翻走了图，这张询问就没有意义。
    let Some(path) = context.navigation.current_path.clone() else {
        return false;
    };
    let Some(raise) = large_prompt::raise_gib(facts.needed_bytes) else {
        return false;
    };
    let prompted = context
        .navigation
        .large_prompted
        .as_ref()
        .map(|(seen, seen_path)| (*seen, seen_path.as_path()));
    if !large_prompt::ask_enabled_and_not_spent(
        context.preferences.ask_before_large_cache,
        context.shared.dialog_active(),
        prompted,
        generation,
        &path,
    ) {
        return false;
    }
    // 问过就记账，与用户选了什么无关：一次超限构建可能连着回多条答复，
    // 同一张图同一代际不追第二次，也不该重发第二个构建任务。
    context.navigation.large_prompted = Some((generation, path.clone()));
    if !context.preferences.ask_before_large_cache {
        // 用户关掉了询问。这一档的语义是「别打断我，按你建议的来」，
        // 所以直接按推荐上限建，而不是把每张超限图都变成一次静默失败。
        // 前提是那一卷确实装得下（留 1.25 倍余量），装不下就交回失败卡片：
        // 那种情况下建到一半失败比先说清楚更糟。
        if !large_prompt::auto_build_fits(facts) {
            return false;
        }
        let started = std::time::Instant::now();
        begin_loading_wait(&mut context.navigation, started);
        context.shared.request_large(crate::large::worker::Request {
            page: context.navigation.tiff,
            generation,
            path,
            started,
            settings: crate::large::worker::CacheSettings::from_preferences(&context.preferences)
                .for_this_build(raise),
        });
        return true;
    }
    context.shared.animation_dialog(true);
    let outcome = large_prompt::show(hwnd, facts, raise);
    end_dialog(context, hwnd);
    let Some(outcome) = outcome else {
        return false;
    };
    if outcome.dont_ask {
        // 只有勾了「以后不再询问」才落盘。落盘失败不影响本次选择，但必须说出来，
        // 否则用户会以为这个开关没生效，下次又被问一遍。
        if let Err(error) = context.preferences.set_ask_before_large_cache(false) {
            show_error(
                hwnd,
                &crate::page_text::formatted(
                    crate::page_text::PageKey::ErrorPreferenceSaveFailed,
                    &[&format!("{error:#}")],
                ),
            );
        }
    }
    match outcome.choice {
        Choice::Build { gib } => {
            // 重发同一个代际、同一张图，只把**本次**上限抬到够用的整数 GiB；
            // `large_cache_gib` 一个字都不写，所以这张图建完，下一张超限图照旧会问。
            let started = std::time::Instant::now();
            begin_loading_wait(&mut context.navigation, started);
            context.shared.request_large(crate::large::worker::Request {
                page: context.navigation.tiff,
                generation,
                path,
                started,
                settings: crate::large::worker::CacheSettings::from_preferences(
                    &context.preferences,
                )
                .for_this_build(gib),
            });
            true
        }
        Choice::OpenSettings => {
            // 交回消息泵开窗：这里已经在一次模态结束的位置上，直接再开一层模态会让
            // 「设置窗 → 关闭 → 回到主窗」的焦点次序变得不可预期。
            context.action = Some(WindowAction::OpenSettings(
                crate::window::settings::Tab::LargeCache,
            ));
            true
        }
        // 「这次不用」与 Esc 同义：不改任何东西，让调用方按失败卡片收尾。
        Choice::Skip => false,
    }
}

fn process_loader_ready(context: &mut WindowContext, loader: &ImageLoader, hwnd: HWND) {
    process_loader_messages(context, loader, hwnd);
    process_gpu_probe_reply(context, loader, hwnd);
    spreads::sync(context, loader, hwnd);
    refresh_presented_title(context, hwnd);
    sync_feedback(context, hwnd);
}

fn process_loader_messages(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) {
    process_loader_batch(
        context,
        loader,
        hwnd,
        std::iter::from_fn(|| loader.try_receive()),
    );
}

fn process_loader_batch(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: HWND,
    messages: impl IntoIterator<Item = LoaderMessage>,
) {
    for message in messages {
        match message {
            LoaderMessage::IdentityResolved {
                generation,
                path,
                requested_at,
                preloads,
                result,
            } => {
                if generation != context.navigation.generation
                    || context.navigation.current_path.as_deref() != Some(path.as_path())
                {
                    continue;
                }
                match result {
                    Ok(identity) => {
                        if context.navigation.archive.is_none() {
                            context.navigation.tiff = identity.tiff_page();
                            if context.navigation.tiff.is_none() {
                                context.navigation.tiff_target = None;
                            }
                            if context.navigation.tiff.is_some() {
                                spreads::reset_book(context);
                            }
                        }
                        diagnostics::cold_start_mark("identity_resolved");
                        let selection = ResolvedSelection {
                            generation,
                            path,
                            identity,
                            requested_at,
                            preloads,
                        };
                        if context.shared.gpu_cache_ever_warm() {
                            context.shared.request_gpu_probe(selection);
                        } else {
                            // 冷启动首图：GPU 缓存从没装过图片，探测一定回 Miss。
                            // 直接入队解码，让解码与 Device 创建并行；后续图片仍走探测命中快路。
                            diagnostics::cold_start_mark("probe_skipped_cold");
                            loader.request_decode(selection);
                        }
                    }
                    Err(error) => {
                        let subject = loading_subject(&context.navigation);
                        context.shared.increment(Counter::ImageLoadFailed);
                        restore_navigation(context, hwnd);
                        // 标题与摘要严格跟随当前界面语言，原始诊断错误链留在可展开的「错误详情」里。
                        let summary = localized_image_failure_summary(&subject);
                        report_failure(
                            context,
                            hwnd,
                            crate::page_text::PageKey::ErrorImageHeading,
                            summary,
                            Some(error),
                        );
                    }
                }
            }
            LoaderMessage::RawPreview {
                generation,
                path,
                requested_at,
                image,
            } => {
                if context.navigation.generation == generation
                    && context.navigation.pending_steps == 0
                    && context.navigation.current_path.as_deref() == Some(path.as_path())
                {
                    context.navigation.raw_preview_generation = Some(generation);
                    context.navigation.fallback = None;
                    context
                        .shared
                        .set_image(generation, image, requested_at, false);
                    refresh_image_title(context, hwnd, &path);
                }
            }
            LoaderMessage::Current {
                generation,
                path,
                requested_at,
                result,
                raw_mismatch,
            } => {
                let target = generation == context.navigation.generation
                    && context.navigation.current_path.as_deref() == Some(path.as_path());
                let progress = !target
                    && context.navigation.direction.is_some()
                    && context.shared.can_present_image_generation(generation);
                if !target && !progress {
                    continue;
                }
                match result {
                    Ok((image, cpu_cache_hit)) => {
                        if context.navigation.pending_steps != 0 {
                            continue;
                        }
                        diagnostics::cold_start_mark("decode_returned");
                        if target {
                            context.navigation.fallback = None;
                        }
                        context
                            .shared
                            .set_image(generation, image, requested_at, cpu_cache_hit);
                    }
                    Err(error) => {
                        if !target {
                            continue;
                        }
                        if context.navigation.pending_steps != 0 {
                            continue;
                        }
                        let subject = loading_subject(&context.navigation);
                        context.shared.increment(Counter::ImageLoadFailed);
                        let summary =
                            if context.navigation.raw_preview_generation == Some(generation) {
                                clear_loading_wait(&mut context.navigation);
                                context.navigation.titled_generation = 0;
                                crate::image::raw::preview_failure().to_owned()
                            } else {
                                restore_navigation(context, hwnd);
                                match raw_mismatch {
                                    Some(mismatch) => format!("{subject} · {mismatch}"),
                                    None => localized_image_failure_summary(&subject),
                                }
                            };
                        report_failure(
                            context,
                            hwnd,
                            crate::page_text::PageKey::ErrorImageHeading,
                            summary,
                            raw_mismatch.is_none().then_some(error),
                        );
                    }
                }
            }
            LoaderMessage::Large {
                generation,
                path,
                requested_at,
            } => {
                if context.shared.is_image_generation_current(generation) {
                    diagnostics::cold_start_mark("large_route");
                    spreads::single(context);
                    context.navigation.fallback = None;
                    begin_loading_wait(&mut context.navigation, requested_at);
                    context.shared.request_large(crate::large::worker::Request {
                        page: context.navigation.tiff,
                        generation,
                        path,
                        started: requested_at,
                        // 在发布请求这一刻抄一份设置快照：用户在设置页改了缓存位置或上限，
                        // 下一张大图就按新值建，不用重启。
                        settings: crate::large::worker::CacheSettings::from_preferences(
                            &context.preferences,
                        ),
                    });
                }
            }
            LoaderMessage::Located { generation, result } => {
                if generation == context.navigation.generation && !context.close_started {
                    accept_location(context, loader, hwnd, result);
                }
            }
            LoaderMessage::Directory {
                generation,
                order,
                result,
            } => {
                if generation != context.navigation.generation || order != context.preferences.sort
                {
                    rescan_if_order_changed(context, loader);
                    continue;
                }
                match result {
                    Ok(directory) => {
                        let reordered =
                            spreads::enabled(context) && context.navigation.directory.is_some();
                        spreads::reset_book(context);
                        if let Some(parent) = directory.current().parent() {
                            let _ = context.navigation.recent.record(parent);
                        }
                        context.navigation.directory_order = Some(order);
                        context.navigation.directory = Some(directory);
                        let steps = std::mem::take(&mut context.navigation.pending_steps);
                        // 排序改变后，同一页码可能指向另一文件。重新选择以隔离旧顺序的副页回执。
                        if steps != 0 || reordered {
                            let Some(directory) = context.navigation.directory.as_mut() else {
                                continue;
                            };
                            for _ in 0..steps.unsigned_abs() {
                                if !directory.step(steps.signum() as isize) {
                                    break;
                                }
                            }
                            let path = directory.current().to_owned();
                            schedule_selection(context, loader, path);
                            continue;
                        }
                        spreads::request(context, loader);
                        if let Some(directory) = context.navigation.directory.as_ref() {
                            if context.navigation.tiff.is_none() && !spreads::enabled(context) {
                                loader.request_preloads(generation, directory.neighbors());
                            }
                            if context.navigation.titled_generation == generation {
                                refresh_image_title(context, hwnd, directory.current());
                            }
                        }
                    }
                    Err(error) => {
                        reading::set_slideshow(context, hwnd, None);
                        report_failure(
                            context,
                            hwnd,
                            crate::page_text::PageKey::ErrorFolderHeading,
                            crate::page_text::p(crate::page_text::PageKey::ErrorFolderHeading)
                                .to_owned(),
                            Some(error),
                        );
                    }
                }
            }
            LoaderMessage::SpreadPage {
                generation,
                index,
                companion,
                image,
            } => {
                if generation == context.navigation.generation && spreads::enabled(context) {
                    spreads::receive(context, index, companion, image);
                }
            }
            LoaderMessage::Preloaded { generation, image } => {
                if generation == context.navigation.generation {
                    context.shared.preload_image(image);
                }
            }
            LoaderMessage::Fatal(error) => {
                show_error(hwnd, &error);
                context.close_started = true;
                context.shared.request_shutdown();
            }
        }
    }
}

fn localized_image_failure_summary(subject: &str) -> String {
    if subject.is_empty() {
        crate::page_text::p(crate::page_text::PageKey::ErrorImageHeading).to_owned()
    } else {
        crate::page_text::formatted(crate::page_text::PageKey::ErrorImageSummary, &[subject])
    }
}

fn accept_location(
    context: &mut WindowContext,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
    result: std::result::Result<LocatedImage, String>,
) {
    let loading_kind = context.navigation.loading_kind;
    let subject = loading_subject(&context.navigation);
    context.navigation.archive_target = None;
    match result {
        Ok(LocatedImage::File(path)) => {
            if let Err(error) = request_open(context, loader, hwnd, path) {
                clear_loading_wait(&mut context.navigation);
                let summary = localized_image_failure_summary(&subject);
                report_failure(
                    context,
                    hwnd,
                    crate::page_text::PageKey::ErrorImageHeading,
                    summary,
                    Some(format!("{error:#}")),
                );
            }
        }
        Ok(LocatedImage::Archive {
            reader,
            index,
            page,
        }) => {
            if loading_kind == LoadingKind::ArchiveFirstPage {
                spreads::reset_book(context);
            }
            if let Some(folder) = reader.source().parent() {
                let _ = context.navigation.recent.record(folder);
            }
            let entry_name = reader.entries().get(index).map(|entry| entry.name.clone());
            context.navigation.preserve_selection();
            context.navigation.directory = None;
            let path = page.path().to_owned();
            context.navigation.archive = Some(ArchiveSelection {
                reader,
                index,
                _page: page,
            });
            // 解包完成后进入图片解码：保留压缩包首帧/包内页的真实阶段与包内原名，
            // 避免把临时序号文件（如 0.png）或错误的「正在读取第一页」显示给用户。
            let stage_kind = if loading_kind == LoadingKind::ArchiveFirstPage {
                LoadingKind::ArchiveFirstPage
            } else {
                LoadingKind::ArchivePage
            };
            schedule_selection_with_kind(context, loader, path, stage_kind, entry_name);
        }
        Err(error) => {
            // 失败出口必须彻底清理等待态、待显示文件名与大图阶段，
            // 否则超时后仍会弹出「正在打开图片」进度条并波及下一次快图打开。
            clear_loading_wait(&mut context.navigation);
            reading::set_slideshow(context, hwnd, None);
            let (heading, summary) = match loading_kind {
                LoadingKind::ArchiveFirstPage | LoadingKind::ArchivePage => {
                    let base =
                        crate::page_text::p(crate::page_text::PageKey::ErrorArchiveOpenFailed);
                    let line = if subject.is_empty() {
                        base.to_owned()
                    } else {
                        format!("{subject} · {base}")
                    };
                    (crate::page_text::PageKey::ErrorArchiveOpenFailed, line)
                }
                LoadingKind::Folder => {
                    let base = crate::page_text::p(crate::page_text::PageKey::EmptyFolderHeading);
                    let line = if subject.is_empty() {
                        base.to_owned()
                    } else {
                        format!("{subject} · {base}")
                    };
                    (crate::page_text::PageKey::ErrorFolderHeading, line)
                }
                LoadingKind::Image => (
                    crate::page_text::PageKey::ErrorImageHeading,
                    localized_image_failure_summary(&subject),
                ),
            };
            report_failure(context, hwnd, heading, summary, Some(error));
        }
    }
}

/// 报一次**可以继续浏览**的失败：标题栏保留当前语言摘要（读屏与远程协助看得见），同时在画布上挂
/// 一张失败卡（说明哪一步失败、详情按需展开、动作可以继续）。
///
/// 每次调用递增单调 `alert_sequence`，保证关闭一次失败卡后，后续独立发生的同类失败仍可再次提示。
fn report_failure(
    context: &mut WindowContext,
    hwnd: windows::Win32::Foundation::HWND,
    heading: crate::page_text::PageKey,
    summary: String,
    detail: Option<String>,
) {
    show_non_modal_error(hwnd, &summary);
    context.navigation.alert_sequence = context.navigation.alert_sequence.wrapping_add(1).max(1);
    context.alert = Some(window::notice::Notice::Alert {
        occurrence: context.navigation.alert_sequence,
        heading,
        summary,
        detail,
    });
    sync_feedback(context, hwnd);
}

fn show_non_modal_error(hwnd: windows::Win32::Foundation::HWND, message: &str) {
    eprintln!("{message}");
    set_window_title(hwnd, message);
}

fn restore_navigation(context: &mut WindowContext, hwnd: windows::Win32::Foundation::HWND) {
    clear_loading_wait(&mut context.navigation);
    if let Some(turn) = context.navigation.tiff_target.take() {
        context.navigation.tiff = Some(turn.previous);
    }
    if let Some(PreviousSelection {
        tiff,
        path,
        directory,
        archive,
    }) = context.navigation.fallback.take()
    {
        context.navigation.generation = context.navigation.generation.wrapping_add(1).max(1);
        context
            .shared
            .set_image_generation(context.navigation.generation);
        context.navigation.current_path = path.clone();
        context.navigation.directory = directory;
        context.navigation.archive = archive;
        context.navigation.tiff = tiff;
        context.navigation.archive_target = None;
        context.navigation.pending_steps = 0;
        context.navigation.requested_at = None;
        if let Some(path) = path {
            refresh_image_title(context, hwnd, path.as_ref());
        } else {
            set_window_title(hwnd, "Pixstride");
        }
    }
}

fn choose_image(hwnd: windows::Win32::Foundation::HWND) -> Result<Option<PathBuf>> {
    let patterns = crate::image::openable_extensions()
        .map(|extension| format!("*.{extension}"))
        .collect::<Vec<_>>()
        .join(";");
    let filter_text = format!(
        "{}\0{patterns}\0{}\0*.*\0\0",
        crate::page_text::p(crate::page_text::PageKey::PickerImagesAndArchives),
        crate::page_text::p(crate::page_text::PageKey::PickerAllFiles),
    );
    let filter: Vec<u16> = filter_text.encode_utf16().collect();
    let mut file = vec![0u16; 32_768];
    let title = i18n::WideString::new(crate::page_text::p(crate::page_text::PageKey::PickerTitle));
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.pcwstr(),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: `dialog`、filter 和 file 均在模态对话框调用期间保持可写且有效；调用发生于 HWND 所属 UI 线程。
    if unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        let length = file
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(file.len());
        return Ok(Some(PathBuf::from(OsString::from_wide(&file[..length]))));
    }
    // SAFETY: 上一次 GetOpenFileNameW 已返回；该无参数 API 只读取当前线程的 Common Dialog 错误状态。
    let error = unsafe { CommDlgExtendedError() };
    if error.0 == 0 {
        Ok(None)
    } else {
        bail!("Windows Common Dialog 错误码：0x{:08X}", error.0)
    }
}

fn show_error(hwnd: windows::Win32::Foundation::HWND, message: &str) {
    // 同步在 stderr 也写一行：人工验收时控制台日志能留下错误原文与 shell 错误码，
    // 不再像 P7 这轮一样只能靠用户回忆弹窗内容来定位问题。
    eprintln!("Pixstride 错误：{message}");
    let text: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    // SAFETY: 两个 UTF-16 字符串在同步 MessageBoxW 调用期间保持有效，owner HWND 仍由 UI 线程拥有。
    unsafe {
        let _ = MessageBoxW(
            Some(hwnd),
            windows::core::PCWSTR(text.as_ptr()),
            w!("Pixstride"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn set_window_title(hwnd: windows::Win32::Foundation::HWND, title: &str) {
    let text: Vec<u16> = format!("Pixstride — {title}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: UTF-16 标题在同步调用期间保持有效，HWND 属于当前 UI 线程。
    unsafe {
        let _ = SetWindowTextW(hwnd, windows::core::PCWSTR(text.as_ptr()));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        CompletionEvent, CompletionSignal, Metrics, PendingState, RenderSnapshot, Shared,
        ViewOrientation, WakeEvent, run_render_worker, title_state, window_title,
    };
    use anyhow::{Context, Result};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex, atomic::AtomicBool},
        time::{Duration, Instant},
    };
    use windows::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{CreateEventW, GetCurrentThreadId, WaitForSingleObject},
    };

    /// 标题栏是"文件名 | 宽 × 高 | 缩放% | 序号 / 总数 | 状态"的纯函数，格式必须稳定可测。
    /// 尺寸与序号两侧留空格按定稿 §10 的实测串（`764 × 508`、`1 / 5`）来，不是随手加的装饰。
    #[test]
    fn window_title_composes_the_daily_useful_fields() {
        for (rtl, expected) in [(false, "2–3 / 180"), (true, "3–2 / 180")] {
            assert_eq!(
                window_title("page.png", (0, 0), 1.0, Some((2, 180)), None, Some(rtl)),
                format!("page.png | 100% | {expected}")
            );
        }
        assert_eq!(
            window_title("cat.png", (2400, 1600), 1.0, Some((3, 42)), None, None),
            "cat.png | 2400 × 1600 | 100% | 3 / 42"
        );
        // 非整倍缩放取整显示，不出现 33.33333% 这种噪声。
        assert_eq!(
            window_title("a.bmp", (800, 600), 0.3333, Some((1, 9)), None, None),
            "a.bmp | 800 × 600 | 33% | 1 / 9"
        );
        // 状态段用于 GIF 暂停与大图构建进度。
        assert_eq!(
            window_title("x.gif", (10, 10), 2.0, None, Some("已暂停"), None),
            "x.gif | 10 × 10 | 200% | 已暂停"
        );
        // 还没上图时不写假尺寸；空状态也不留孤立分隔符。
        assert_eq!(
            window_title(" loading.png", (0, 0), 1.0, None, Some(""), None),
            " loading.png | 100%"
        );
        assert_eq!(
            window_title("build.png", (0, 0), 1.0, None, Some("构建 42%"), None),
            "build.png | 100% | 构建 42%"
        );
    }

    /// 标题栏状态段在默认平滑模式下不追加任何后缀；仅当开启像素格模式时才追加 `StatusNearest`，
    /// 并能与 `StatusPaused` 正确拼接。
    #[test]
    fn title_state_omits_default_sampling_and_appends_crisp_pixels_only_when_nearest() -> Result<()>
    {
        use crate::i18n::{Locale, TextKey, t, with_locale};

        let (shared, _wake) = test_shared()?;
        let context = window_context(Arc::clone(&shared));
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                shared.pending().snapshot.nearest = false;
                shared.pending().animation_control.user_paused = false;
                assert_eq!(
                    title_state(&context),
                    None,
                    "{locale:?} 默认模式不应出现状态后缀"
                );

                shared.pending().animation_control.user_paused = true;
                assert_eq!(
                    title_state(&context),
                    Some(t(TextKey::StatusPaused).to_owned()),
                    "{locale:?} 默认平滑 + 暂停只显示暂停状态"
                );

                shared.pending().snapshot.nearest = true;
                assert_eq!(
                    title_state(&context),
                    Some(format!(
                        "{} · {}",
                        t(TextKey::StatusPaused),
                        t(TextKey::StatusNearest)
                    )),
                    "{locale:?} 像素格 + 暂停应拼接两段状态"
                );

                shared.pending().animation_control.user_paused = false;
                assert_eq!(
                    title_state(&context),
                    Some(t(TextKey::StatusNearest).to_owned()),
                    "{locale:?} 仅像素格模式应显示像素格标签"
                );
            });
        }
        Ok(())
    }

    /// 专项窗口仍使用正式 WindowContext；调用方必须在 Box 释放前销毁 HWND。
    pub(crate) fn window_context(shared: Arc<Shared>) -> Box<super::WindowContext> {
        Box::new(super::WindowContext {
            shared,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            close_started: false,
            drag_position: None,
            action: None,
            navigation: Default::default(),
        })
    }

    pub(crate) fn test_shared() -> Result<(Arc<Shared>, WakeEvent)> {
        // SAFETY: 测试独占此无名称 auto-reset event，并在同步状态断言结束后关闭；没有工作线程等待它。
        let event = WakeEvent(unsafe { CreateEventW(None, false, false, None)? });
        let shared = Arc::new(Shared {
            pending: Mutex::new(PendingState {
                animation_control: super::AnimationControl::default(),
                animation_step: None,
                snapshot: RenderSnapshot {
                    companion_image: None,
                    spread_enabled: false,
                    spread_rtl: false,
                    spread_gap_px: 0.0,
                    sequence: 0,
                    width: 0,
                    height: 0,
                    requested_at: Instant::now(),
                    request_origin: super::RequestOrigin::InitialWindowSize,
                    view_mode: super::ViewMode::Fit,
                    zoom: 1.0,
                    pan: (0.0, 0.0),
                    orientation: super::ViewOrientation::IDENTITY,
                    nearest: false,
                    checker_cell_px: crate::checker::CHECKER_CELL_SCREEN_PX,
                },
                lock_zoom: false,
                reading_page: false,
                spread_size: None,
                companion: None,
                companion_rejected: false,
                view_image: None,
                displayed: None,
                last_viewport: (0, 0),
                image_generation: 0,
                progress_floor: None,
                accepted_image_generation: 0,
                redraw: false,
                shutdown: false,
                shutdown_started: None,
                image_update: None,
                large_request: None,
                clear_image: false,
                clear_gpu_cache: false,
                gpu_probe: None,
                preload_uploads: VecDeque::new(),
                cancel_preloads: false,
            }),
            wake_event: event.0.0 as isize,
            metrics: Mutex::new(Metrics::default()),
            fatal_error: Mutex::new(None),
            gpu_probe_reply: Mutex::new(None),
            large_progress: Mutex::new(None),
            overview: Mutex::new(None),
            ui_ready_event: Mutex::new(0),
            raw_frames: Mutex::new(None),
            animation_completion: Mutex::new(None),
            retired_animation_worker: Mutex::new(None),
            gpu_cache_ever_warm: AtomicBool::new(false),
            output_monitor: Default::default(),
            output_changed: AtomicBool::new(true),
            startup_cache_purge: Mutex::new(None),
        });
        Ok((shared, event))
    }

    #[test]
    fn display_changes_request_one_redraw_until_the_renderer_checks_output() -> Result<()> {
        let (shared, _event) = test_shared()?;
        assert!(shared.take_output_change());
        let before = shared.current_snapshot().sequence;
        shared.invalidate_output();
        shared.invalidate_output();
        assert_eq!(shared.current_snapshot().sequence, before + 1);
        assert!(shared.take_output_change());
        assert!(!shared.take_output_change());
        shared.invalidate_output();
        assert_eq!(shared.current_snapshot().sequence, before + 2);
        Ok(())
    }

    #[test]
    fn large_source_reset_and_center_zoom_do_not_reuse_an_old_pan() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.resize(1000, 600);
        shared.activate_view(0, (400, 200), ViewOrientation::IDENTITY);
        shared.set_image_generation(4);
        shared.pan_by(10.0, 20.0);
        shared.zoom_by(2.0);
        assert_eq!(shared.current_snapshot().pan, (20.0, 40.0));
        shared.request_large(crate::large::worker::Request {
            page: None,
            generation: 3,
            path: "old.png".into(),
            started: Instant::now(),
            settings: Default::default(),
        });
        assert!(shared.take_pending().large_request.is_none());
        shared.request_large(crate::large::worker::Request {
            page: None,
            generation: 4,
            path: "new.png".into(),
            started: Instant::now(),
            settings: Default::default(),
        });
        // 请求尚未就绪时保留旧画面；接受新预览的同一入口才重置普通图/Tile 的视图。
        assert_eq!(shared.current_snapshot().pan, (20.0, 40.0));
        shared.activate_view(4, (20000, 65), ViewOrientation::IDENTITY);
        assert_eq!(shared.current_snapshot().pan, (0.0, 0.0));
        assert_eq!(shared.current_snapshot().zoom, 1.0);
        shared.set_image_generation(5);
        assert!(shared.take_pending().large_request.is_none());
        Ok(())
    }

    #[test]
    fn render_worker_panic_sets_shutdown_and_signals_ui_completion() -> Result<()> {
        let (shared, _wake_event) = test_shared()?;
        let completion = CompletionEvent::new()?;
        let signal = CompletionSignal {
            event_value: completion.0.0 as isize,
            // SAFETY: 测试当前线程同时模拟消息循环所有者，且其消息队列在测试期间存活。
            ui_thread_id: unsafe { GetCurrentThreadId() },
        };

        run_render_worker(&shared, || panic!("模拟渲染线程 panic"));
        drop(signal);

        // SAFETY: 测试独占完成事件，WaitForSingleObject 只等待已由 guard 置位的有效句柄，超时为零不会阻塞。
        assert_eq!(
            unsafe { WaitForSingleObject(completion.0, 0) },
            WAIT_OBJECT_0
        );
        let work = shared.take_pending();
        assert!(work.shutdown);
        assert_eq!(
            shared.fatal_error().as_deref(),
            Some("渲染线程发生 panic；资源已在栈展开时释放")
        );
        assert!(
            shared
                .metrics_report()
                .contains("关闭请求到渲染线程退出: n=1")
        );
        Ok(())
    }

    #[test]
    fn rapid_updates_keep_latest_snapshot_instead_of_queueing_old_states() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.redraw();
        shared.resize(1200, 800);
        shared.set_view_mode(super::ViewMode::NativePixels);

        let work = shared.take_pending();
        assert_eq!(work.snapshot.sequence, 3);
        assert_eq!(work.snapshot.view_mode, super::ViewMode::NativePixels);
        assert_eq!(work.snapshot.request_origin, super::RequestOrigin::Paint);
        assert_eq!((work.snapshot.width, work.snapshot.height), (1200, 800));
        assert!(work.redraw);
        assert!(!work.shutdown);
        Ok(())
    }

    #[test]
    fn resize_origin_distinguishes_initial_size_minimize_and_restore() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.resize(800, 600);
        assert_eq!(
            shared.current_snapshot().request_origin,
            super::RequestOrigin::InitialWindowSize
        );

        shared.resize(900, 650);
        assert_eq!(
            shared.current_snapshot().request_origin,
            super::RequestOrigin::Resize
        );

        shared.resize(0, 0);
        assert_eq!(
            shared.current_snapshot().request_origin,
            super::RequestOrigin::Minimize
        );

        shared.resize(900, 650);
        assert_eq!(
            shared.current_snapshot().request_origin,
            super::RequestOrigin::Restore
        );
        Ok(())
    }

    #[test]
    fn shutdown_is_terminal_for_later_state_updates() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.request_shutdown();
        shared.resize(1200, 800);
        let work = shared.take_pending();
        assert_eq!(work.snapshot.sequence, 0);
        assert_eq!((work.snapshot.width, work.snapshot.height), (0, 0));
        assert!(!work.redraw);
        assert!(work.shutdown);
        Ok(())
    }

    #[test]
    fn cancel_preloads_wakes_renderer_without_requesting_redraw() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.cancel_pending_preloads();

        let work = shared.take_pending();
        assert!(!work.redraw);
        assert!(!work.shutdown);
        assert!(work.preloads.is_empty());
        assert!(work.cancel_preloads);
        assert!(!shared.take_pending().cancel_preloads);
        Ok(())
    }

    /// quiesce 闭包的接线自证（P7 收口新增，零剪贴板/零回收站副作用）：一次
    /// `quiesce_delete_target` 必须**同时**推进代际、清空并标记预载取消、调用动画取消。
    /// 执行器的注入用例只钉顺序、钉不住闭包内容，这三件缺任何一件默认套件都必须红——
    /// 变异检验 M-B4a 注释掉 `cancel_animation()` 行、M-B4b 注释掉
    /// `cancel_pending_preloads()` 行，本用例分别变红（不依赖 dead_code 警告）。
    #[test]
    fn quiesce_delete_target_wires_all_three_silence_steps() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.set_navigation_generation(6, None);
        let image = Arc::new(crate::image::DecodedImage {
            source: crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?,
            width: 1,
            height: 1,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 4,
            pixels: vec![0; 4],
            animation_poster: None,
            _charge: None,
        });
        shared.preload_image(image);
        let cancels = std::cell::Cell::new(0u32);

        super::quiesce_delete_target(&shared, 9, Some(7), || cancels.set(cancels.get() + 1));

        assert_eq!(shared.pending().image_generation, 9, "代际必须推进到新值");
        let work = shared.take_pending();
        assert!(work.preloads.is_empty(), "预载队列必须被清空");
        assert!(work.cancel_preloads, "预载取消标记必须落下");
        assert_eq!(cancels.get(), 1, "动画取消必须恰好调用一次");
        Ok(())
    }

    #[test]
    fn hold_progress_is_monotonic_and_does_not_change_the_target() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.set_navigation_generation(8, Some(3));
        assert!(shared.claim_image_generation(4));
        assert_eq!(shared.pending().image_generation, 8);
        assert!(!shared.can_present_image_generation(3));
        assert!(shared.claim_image_generation(7));
        assert!(!shared.claim_image_generation(6));
        assert!(!shared.claim_image_generation(9));
        assert!(shared.can_present_image_generation(8));
        Ok(())
    }

    #[test]
    fn release_reverse_and_newer_gpu_hit_reject_old_progress() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.set_navigation_generation(8, Some(3));
        shared.end_navigation_progress();
        assert!(!shared.can_present_image_generation(7));
        assert!(shared.can_present_image_generation(8));
        shared.set_navigation_generation(10, Some(9));
        assert!(!shared.can_present_image_generation(8));
        assert!(shared.claim_image_generation(10));
        assert!(!shared.claim_image_generation(9));
        shared.request_shutdown();
        assert!(!shared.can_present_image_generation(10));
        Ok(())
    }

    #[test]
    fn release_discards_pending_progress_but_keeps_the_final_target() -> Result<()> {
        let (shared, _event) = test_shared()?;
        let image = Arc::new(crate::image::DecodedImage {
            source: crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?,
            width: 1,
            height: 1,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 4,
            pixels: vec![0; 4],
            animation_poster: None,
            _charge: None,
        });
        shared.set_navigation_generation(8, Some(3));
        shared.set_image(5, Arc::clone(&image), Instant::now(), false);
        assert!(shared.pending().image_update.is_some());
        shared.end_navigation_progress();
        assert!(shared.take_pending().image.is_none());
        shared.set_image(8, image, Instant::now(), false);
        shared.end_navigation_progress();
        assert_eq!(shared.take_pending().image.unwrap().0, 8);
        Ok(())
    }

    /// 视口归零只该压住"提交帧"，不该把最新目标弄丢。`src/window.rs` 收到
    /// `WM_SIZE`+`SIZE_MINIMIZED` 时调用 `shared.resize(0, 0)`，`src/renderer/d3d11.rs` 以非零视口
    /// 为提交帧的前提；本例钉住这条契约的另一半：归零期间代际水位、可呈现判定、像素单槽和视图
    /// 激活入口全部保持原样，因此窗口恢复可见后同一目标仍然照常走到 `Present`。
    #[test]
    fn minimized_viewport_suppresses_frames_without_stranding_the_target() -> Result<()> {
        let (shared, _event) = test_shared()?;
        shared.resize(1200, 800);
        shared.set_image_generation(7);
        let image = Arc::new(crate::image::DecodedImage {
            source: crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?,
            width: 64,
            height: 64,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 256,
            pixels: vec![0; 64 * 256],
            animation_poster: None,
            _charge: None,
        });
        // 与窗口过程处理最小化时完全相同的一次发布：客户区归零。
        shared.resize(0, 0);
        let minimized = shared.current_snapshot();
        assert_eq!(
            (minimized.width, minimized.height),
            (0, 0),
            "最小化必须把视口归零，渲染线程据此不再提交帧"
        );
        assert!(shared.can_present_image_generation(7));
        assert!(shared.claim_image_generation(7));
        shared.set_image(7, Arc::clone(&image), Instant::now(), false);
        assert_eq!(
            shared.take_pending().image.map(|(g, _, _)| g),
            Some(7),
            "归零视口不得丢弃已发布的目标像素"
        );
        // 恢复可见：同一个目标仍是渲染线程愿意接受的选择，视图激活入口照旧放行。
        shared.resize(1200, 800);
        let restored = shared.current_snapshot();
        assert_eq!((restored.width, restored.height), (1200, 800));
        assert!(shared.can_present_image_generation(7));
        assert!(
            shared
                .activate_view(7, (64, 64), ViewOrientation::IDENTITY)
                .is_some()
        );
        assert_eq!(shared.viewed_image(), Some((7, (64, 64))));
        Ok(())
    }

    #[test]
    fn navigation_reversal_and_opposite_key_release_keep_the_latest_direction() -> Result<()> {
        use crate::image::{ImageBudget, navigation::ImageDirectory, worker::ImageLoader};
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        // 只验证状态转换；不消费身份线程返回的不存在文件错误，不需要创建 HWND 或 GPU。
        let files: Vec<_> = (0..3)
            .map(|index| std::path::PathBuf::from(format!("navigation-{index}.bmp")))
            .collect();
        let mut context = super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation {
                generation: 10,
                current_path: Some(files[0].clone()),
                directory: Some(ImageDirectory { files, selected: 0 }),
                ..Default::default()
            },
        };
        super::navigate(&mut context, &loader, 1);
        super::navigate(&mut context, &loader, 1);
        assert_eq!(context.navigation.generation, 12);
        assert_eq!(context.navigation.progress_floor, Some(11));
        assert!(shared.can_present_image_generation(11));
        super::navigate(&mut context, &loader, -1);
        assert_eq!(context.navigation.generation, 13);
        assert_eq!(context.navigation.progress_floor, Some(13));
        assert!(!shared.can_present_image_generation(12));
        context.navigation_key_released(1, Instant::now());
        assert!(
            context.action.is_none(),
            "先前方向的松键不得结束新的反向导航"
        );
        assert_eq!(context.navigation.direction, Some(-1));
        context.navigation_key_released(-1, Instant::now());
        assert!(shared.pending().progress_floor.is_none());
        super::process_window_action(&mut context, &loader, Default::default());
        assert!(context.navigation.direction.is_none());
        assert!(shared.can_present_image_generation(13));
        loader.request_stop();
        loader.join()?;
        Ok(())
    }

    #[test]
    fn budget_rejection_skips_repeated_wic_work_but_rechecks_a_changed_file() -> Result<()> {
        use crate::image::{
            ImageBudget, SourceIdentity,
            worker::{ImageLoader, LoaderMessage},
        };
        use std::io::Write;
        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("pixstride-rejection-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let path = root.join("small.bmp");
        let mut bmp = vec![0u8; 62];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&62u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&32u16.to_le_bytes());
        std::fs::write(&path, bmp)?;
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(
            ImageBudget {
                max_decoded_bytes: 4,
                ..ImageBudget::default()
            },
            Arc::clone(&shared),
        )?;
        let result = (|| -> Result<()> {
            for generation in 1..=3 {
                if generation == 3 {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&path)?
                        .write_all(&[0])?;
                }
                shared.set_image_generation(generation);
                loader.request_identity(generation, path.clone(), Instant::now(), Vec::new(), None);
                loader.request_decode(super::ResolvedSelection {
                    generation,
                    path: path.clone(),
                    identity: SourceIdentity::read(&path)?,
                    requested_at: Instant::now(),
                    preloads: Vec::new(),
                });
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    if Instant::now() > deadline {
                        anyhow::bail!("预算拒绝测试超时");
                    }
                    // SAFETY: loader 在循环及其后台线程结束前独占事件，等待不会关闭或转移句柄。
                    unsafe {
                        let _ = WaitForSingleObject(loader.ready_handle(), 100);
                    }
                    let mut finished = false;
                    while let Some(message) = loader.try_receive() {
                        if let LoaderMessage::Current {
                            generation: received,
                            result,
                            ..
                        } = message
                        {
                            assert_eq!(received, generation);
                            assert!(result.unwrap_err().contains("超过当前单图 CPU 预算"));
                            finished = true;
                        }
                    }
                    if finished {
                        break;
                    }
                }
            }
            assert_eq!(
                shared
                    .metrics
                    .lock()
                    .unwrap()
                    .counter(crate::diagnostics::Counter::BudgetRejectionHit),
                1
            );
            assert!(shared.metrics_report().contains("WIC GetFrame: n=2"));
            Ok(())
        })();
        loader.request_stop();
        loader.join()?;
        std::fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn worker_shutdown_timeout_reaches_zero_after_grace_period() {
        let started = Instant::now() - Duration::from_secs(3);
        assert_eq!(super::remaining_worker_shutdown_ms(started), 0);
    }

    #[test]
    fn stale_gpu_probe_is_replaced_and_cannot_publish_a_later_image() -> Result<()> {
        let (shared, _event) = test_shared()?;
        let identity = crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?;
        let make_selection = |generation| super::ResolvedSelection {
            generation,
            path: identity.path.clone(),
            identity: identity.clone(),
            requested_at: Instant::now(),
            preloads: Vec::new(),
        };
        shared.set_image_generation(1);
        shared.request_gpu_probe(make_selection(1));
        shared.set_image_generation(2);
        shared.request_gpu_probe(make_selection(1));
        assert!(shared.take_pending().gpu_probe.is_none());
        shared.request_gpu_probe(make_selection(2));
        assert_eq!(shared.take_pending().gpu_probe.unwrap().generation, 2);
        let image = Arc::new(crate::image::DecodedImage {
            source: identity,
            width: 1,
            height: 1,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 4,
            pixels: vec![0; 4],
            animation_poster: None,
            _charge: None,
        });
        shared.set_image(1, Arc::clone(&image), Instant::now(), false);
        assert!(shared.take_pending().image.is_none());
        shared.set_image(2, image, Instant::now(), false);
        assert_eq!(shared.take_pending().image.unwrap().0, 2);
        Ok(())
    }

    /// 阶段 3 · 任务 1 的结案断言。
    ///
    /// 渲染线程在 GPU 探测快路径里遇到 `claim_image_generation` 返回 false 时直接 `continue`
    /// （`src/renderer/d3d11.rs`），连带跳过本帧的 resize 检查、`tiles.pump`、`needs_render`
    /// 合并、动画泵与一个预加载槽。这条分支会不会吞帧，不靠"探针里计数为 0"结案，而靠下面这条
    /// 不变量：**只要 `image_generation` 单调不减，探测代际就不可能被拒**。
    ///
    /// 推理（同一份 `PendingState` 的三个判据）：能走到认领那一步，说明
    /// `is_image_generation_current` 已成立，即 `selection.generation == image_generation`；
    /// 而 `accepted_image_generation` 只在 `claim_image_generation` 与 `set_image` 里写，两处
    /// 都先要求 `generation <= image_generation`（`candidate_allowed`），且写入后
    /// `image_generation` 不会变小，故 `accepted <= image_generation` 恒成立；拒绝条件
    /// `generation < accepted` 与之矛盾。生产里代际只由三处
    /// `navigation.generation.wrapping_add(1).max(1)` 推进，全部不减（u64 回绕除外）。
    ///
    /// 这条不变量之外还留了运行时取证：`renderer::d3d11::claim_probe_generation` 会数三个计数器
    /// ——`GPU 探测快路径代际认领尝试`（分母）、`GPU 探测代际认领被拒（拒绝分支被走到）`、
    /// `GPU 探测代际认领被拒且本帧仍需渲染`——都印在探针退出时的指标报告里。后两个一旦非零，
    /// 就是这条单调性被后来的改动破坏了；分母非零而它们为零，才说明这条快路径仍然安全。
    #[test]
    fn monotonic_generations_make_the_probe_claim_unrejectable() -> Result<()> {
        let (shared, _event) = test_shared()?;
        let identity = crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?;
        let image = Arc::new(crate::image::DecodedImage {
            source: identity,
            width: 1,
            height: 1,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 4,
            pixels: vec![0; 4],
            animation_poster: None,
            _charge: None,
        });
        // 正向：按生产节奏推进代际，并交替走两条会写 accepted 的路径（探测认领 / 解码发布）。
        let mut claimed = 0usize;
        let mut published = 0usize;
        for generation in 1..=64u64 {
            shared.set_image_generation(generation);
            assert!(
                shared.is_image_generation_current(generation),
                "第 {generation} 代际刚发布就被判为过期"
            );
            if generation % 2 == 0 {
                assert!(
                    shared.claim_image_generation(generation),
                    "第 {generation} 代际的探测认领被拒：accepted 跑到了当前代际之前，单调性已破"
                );
                claimed += 1;
            } else {
                shared.set_image(generation, Arc::clone(&image), Instant::now(), false);
                assert_eq!(
                    shared.take_pending().image.map(|(seen, _, _)| seen),
                    Some(generation),
                    "第 {generation} 代际的解码结果被丢弃：set_image 看到的 accepted 已越界"
                );
                published += 1;
            }
            assert!(shared.can_present_image_generation(generation));
        }
        // 两条路径都必须真的被走到，否则上面那一串断言只是在原地空转。
        assert_eq!((claimed, published), (32, 32));

        // 否证对照：只有人为让 image_generation 倒退，探测认领才会失败。
        // 这不是生产的形状，它存在的意义是证明正向那 64 次绿不是恒真。
        shared.set_image_generation(200);
        assert!(shared.claim_image_generation(200));
        shared.set_image_generation(150);
        assert!(shared.is_image_generation_current(150));
        assert!(
            !shared.claim_image_generation(150),
            "代际倒退后仍能认领，说明这条判据根本没承重，正向那 64 次断言是空转出来的"
        );
        Ok(())
    }

    /// 观察循环的前置条件修复：探针窗口被外部最小化时按不抢焦点的方式恢复显示。
    ///
    /// 桌面"显示桌面"（Win+D）、任务栏右键最小化一类的动作会让窗口收到 `WM_SIZE` +
    /// `SIZE_MINIMIZED`，`src/window.rs` 据此把客户区报成 0×0，渲染线程随即不再提交帧
    /// （`src/renderer/d3d11.rs` 的 `needs_render` 与 `draw` 都以非零视口为前提）。对不可见的
    /// 窗口不画是正确行为，恢复可见后同一目标会照常 Present；但观察循环等的是 `Present`，
    /// 于是把环境的动作报成"应用卡死"。量具只能量自己看得见的东西，所以这里由量具自己把
    /// 前提补回来：恢复用 `SW_SHOWNOACTIVATE`，与正式启动路径一样不激活窗口，不抢用户焦点。
    ///
    /// 返回 `true` 表示本次调用确实恢复了一个被最小化的窗口。
    fn restore_minimized_probe_window(hwnd: windows::Win32::Foundation::HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_SHOWNOACTIVATE, ShowWindow};
        // SAFETY: 只查询并改变当前测试线程自有 HWND 的显示状态，不触碰其他进程的窗口；
        // `SW_SHOWNOACTIVATE` 只恢复显示而不激活，前台窗口与用户焦点保持不变。
        if !unsafe { IsIconic(hwnd).as_bool() } {
            return false;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        eprintln!("探针窗口被外部最小化，观察循环已按不激活的方式恢复其可见，继续本轮观察");
        true
    }

    pub(super) fn pump(
        context: &mut super::WindowContext,
        loader: &crate::image::worker::ImageLoader,
        hwnd: windows::Win32::Foundation::HWND,
        until: impl Fn() -> bool,
    ) -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !until() {
            if Instant::now() >= deadline {
                anyhow::bail!("诊断等待超时");
            }
            // 每轮先补回"窗口可见"这一观察前提，再等事件；本循环已经按 20 ms 取整，检查成本可忽略。
            restore_minimized_probe_window(hwnd);
            // SAFETY: 当前测试持有 ImageLoader，等待的事件在测试收尾 join 后才关闭；20 ms 超时只用于检查诊断期限。
            unsafe {
                let _ = WaitForSingleObject(loader.ready_handle(), 20);
            }
            let mut message = MSG::default();
            // SAFETY: 测试线程拥有 HWND 并独占其消息队列；只分发当前线程取出的有效消息。
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            super::process_loader_messages(context, loader, hwnd);
            super::process_gpu_probe_reply(context, loader, hwnd);
        }
        Ok(())
    }

    /// 通过注入慢 CopyPixels 工作模拟长按，验证持续进度、反向和松键；不声称完成实际键盘或视觉验收。
    #[test]
    #[ignore = "需要 HWND 和 D3D11，显式运行 Release 长按诊断"]
    fn release_hold_navigation_probe() -> Result<()> {
        hold_navigation_probe(false, false)
    }

    #[test]
    #[ignore = "Release GIF 长按进度、反向与松键诊断，需要 HWND 和 D3D11"]
    fn release_gif_hold_navigation_probe() -> Result<()> {
        hold_navigation_probe(true, false)
    }

    #[test]
    #[ignore = "Windows Release：全屏普通图长按、反向、KeyUp 与关闭"]
    fn release_fullscreen_hold_navigation() -> Result<()> {
        hold_navigation_probe(false, true)
    }

    #[test]
    #[ignore = "Windows Release：全屏 GIF 长按、反向、KeyUp 与关闭"]
    fn release_fullscreen_gif_hold_navigation() -> Result<()> {
        hold_navigation_probe(true, true)
    }

    /// 长按途中桌面把探针窗口最小化（Win+D、任务栏右键、"显示桌面"滑动），最终目标是否还能上图。
    ///
    /// 最小化让窗口过程收到 `WM_SIZE`+`SIZE_MINIMIZED` 并把视口归零，渲染线程据此不再提交帧——
    /// 对看不见的窗口不画是对的，恢复可见后同一目标会照常 Present。但观察循环等的是 `Present`，
    /// 于是把环境的动作报成应用卡死。本诊断用同步注入的最小化把这条现场钉死：旧实现在这里必然
    /// 等到 `pump` 的 10 秒期限（实测注入 1/1 复现，报错与门禁里 1/10 的偶发失败同一指纹），
    /// 修复后由观察循环自己按不激活的方式恢复可见。
    #[test]
    #[ignore = "Release 外部最小化存活诊断，需要 HWND、D3D11 与仓库外 PIXSTRIDE_TEST_ROOT"]
    fn release_minimized_window_liveness_probe() -> Result<()> {
        use crate::{
            diagnostics::Counter,
            image::{ImageBudget, worker::ImageLoader},
            window,
        };
        use windows::Win32::{
            Foundation::WPARAM,
            UI::{
                Input::KeyboardAndMouse::VK_RIGHT,
                WindowsAndMessaging::{
                    DestroyWindow, GetForegroundWindow, IsIconic, SW_MINIMIZE, SendMessageW,
                    ShowWindow, WM_KEYUP,
                },
            },
        };

        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .context("设置 PIXSTRIDE_TEST_ROOT 指向仓库外诊断目录")?
            .join(format!("minimize-probe-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        // 64×64 单色 BMP，手写文件头即可被 WIC 读出，不需要 COM 编码，也不读任何用户文件。
        let write_bmp = |seed: u8| -> Result<std::path::PathBuf> {
            let size = 54 + 64 * 64 * 4;
            let mut bmp = vec![seed; size];
            bmp[..54].fill(0);
            bmp[..2].copy_from_slice(b"BM");
            bmp[2..6].copy_from_slice(&(size as u32).to_le_bytes());
            bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
            bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
            bmp[18..22].copy_from_slice(&64i32.to_le_bytes());
            bmp[22..26].copy_from_slice(&64i32.to_le_bytes());
            bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
            bmp[28..30].copy_from_slice(&32u16.to_le_bytes());
            let path = root.join(format!("{seed}.bmp"));
            std::fs::write(&path, bmp)?;
            Ok(path)
        };
        let first = write_bmp(0)?;
        let neighbour = write_bmp(2)?;
        // 目标必须是一张从未解码过的新文件，否则 GPU 命中直接绕过 WIC，解码闸门也就永远不会被触发。
        let slow = root.join("slow.bmp");
        std::fs::copy(&first, &slow)?;

        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = window_context(Arc::clone(&shared));
        let hwnd = window::create_main_window(&mut context)?;
        window::show_main_window(hwnd);
        let render_shared = Arc::clone(&shared);
        let raw_hwnd = hwnd.0 as isize;
        let render_thread =
            std::thread::spawn(move || crate::renderer::render_thread(raw_hwnd, render_shared));
        let count = |counter| shared.metrics.lock().unwrap().counter(counter);
        let result = (|| -> Result<()> {
            super::request_open(&mut context, &loader, hwnd, first.clone())?;
            pump(&mut context, &loader, hwnd, || {
                count(Counter::ImageSelectionPresented) > 0
            })?;
            // 目录固定成三张，目标夹在中间，长按方向与既有探针保持一致。
            context.navigation.directory = Some(crate::image::navigation::ImageDirectory {
                files: vec![first.clone(), slow.clone(), neighbour.clone()],
                selected: 1,
            });
            // 把当前解码停在 CopyPixels 内，模拟"目标已定、像素还在路上"的长按瞬间。
            let (copy_started, copy_release) = loader.hold_copy_for_test();
            context.navigation.direction = Some(1);
            context.navigation.progress_floor = Some(context.navigation.generation + 1);
            super::schedule_selection(&mut context, &loader, slow.clone());
            let target = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                copy_started.try_recv().is_ok()
            })?;
            // 环境动作：桌面"显示桌面"。`ShowWindow` 在同一线程内同步走完 `WM_SIZE`，不靠时序运气。
            // SAFETY: 只查询并改变当前测试线程自有 HWND 的显示状态，不触碰其他进程的窗口，
            // 也不接收或解引用任何指针。
            assert!(
                unsafe { !IsIconic(hwnd) }.as_bool(),
                "注入前探针窗口本应可见"
            );
            let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            // SAFETY: 同上，只读自有 HWND 的显示状态。
            assert!(
                unsafe { IsIconic(hwnd) }.as_bool(),
                "注入的最小化没有生效，本诊断没有复现现场"
            );
            assert_eq!(
                (
                    shared.current_snapshot().width,
                    shared.current_snapshot().height
                ),
                (0, 0),
                "窗口过程没有把视口归零，渲染线程的提交前提没有被改变"
            );
            copy_release.send(())?;
            // 松键走真实路径：WM_KEYUP → navigation_key_released → WindowAction::NavigationReleased。
            // SAFETY: 只向本测试线程自有的 HWND 同步发送键盘消息，wParam 是真实虚拟键码。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_KEYUP,
                    Some(WPARAM(usize::from(VK_RIGHT.0))),
                    Some(windows::Win32::Foundation::LPARAM(0xC000_0001)),
                );
            }
            super::process_window_action(&mut context, &loader, hwnd);
            assert_eq!(context.navigation.direction, None, "松键没有结束长按方向");
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == target
            })?;
            // SAFETY: 只读自有 HWND 的显示状态与系统当前前台窗口，用于断言恢复动作确实生效且没有
            // 抢焦点；两个调用都不接收指针，返回的 HWND 只与本测试自有 HWND 比较。
            let (restored, foreground) = unsafe { (IsIconic(hwnd), GetForegroundWindow()) };
            assert!(
                !restored.as_bool(),
                "观察循环没有把被外部最小化的探针窗口恢复成可见"
            );
            assert_ne!(
                foreground, hwnd,
                "恢复可见时抢占了前台焦点，量具在用户桌面上不该有这样的副作用"
            );
            assert_eq!(
                shared.viewed_image(),
                Some((target, (64, 64))),
                "最小化后最终目标没有真正上图"
            );
            assert_eq!(context.navigation.current_path.as_ref(), Some(&slow));
            Ok(())
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = render_thread
            .join()
            .map_err(|_| anyhow::anyhow!("最小化诊断渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: 渲染线程与两个 Worker 已退出，HWND 仍由当前测试线程持有，WindowContext 尚未释放。
        unsafe {
            DestroyWindow(hwnd)?;
        }
        // 窗口类是进程级资源；注销它，同一进程里后续建窗的诊断才能重新注册。
        window::unregister_main_window_class()?;
        println!("{}", shared.metrics_report());
        result?;
        render_result?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn hold_navigation_probe(gif: bool, fullscreen: bool) -> Result<()> {
        use crate::{
            diagnostics::Counter,
            image::{ImageBudget, worker::ImageLoader},
            window,
        };
        // 仅诊断构建可禁用进度区间，复现此前“所有过期结果丢弃”的策略作为同负载参照。
        let strict_reference = std::env::var_os("PIXSTRIDE_TEST_STRICT_GENERATION").is_some();
        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .context("设置 PIXSTRIDE_TEST_ROOT 指向仓库外诊断目录")?
            .join(format!("hold-probe-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let extension = if gif { "gif" } else { "bmp" };
        for index in 0..40u8 {
            if gif {
                std::fs::write(
                    root.join(format!("{index:02}.gif")),
                    crate::image::gif_tests::generated([64, 64], [0, 0, 64, 64], true, true, false),
                )?;
                continue;
            }
            let size = 54 + 64 * 64 * 4;
            let mut bmp = vec![index.saturating_mul(5); size];
            bmp[..54].fill(0);
            bmp[..2].copy_from_slice(b"BM");
            bmp[2..6].copy_from_slice(&(size as u32).to_le_bytes());
            bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
            bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
            bmp[18..22].copy_from_slice(&64i32.to_le_bytes());
            bmp[22..26].copy_from_slice(&64i32.to_le_bytes());
            bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
            bmp[28..30].copy_from_slice(&32u16.to_le_bytes());
            std::fs::write(root.join(format!("{index:02}.bmp")), bmp)?;
        }
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = Box::new(super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation::default(),
        });
        let hwnd = window::create_main_window(&mut context)?;
        window::show_main_window(hwnd);
        if fullscreen {
            // SAFETY: 当前 UI 线程自有 HWND；仅在专项中复用正式 F11 消息路径。
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN,
                    Some(windows::Win32::Foundation::WPARAM(0x7a)),
                    Some(windows::Win32::Foundation::LPARAM(1)),
                );
            }
            assert!(context.fullscreen.is_fullscreen());
        }
        let render_shared = Arc::clone(&shared);
        let raw_hwnd = hwnd.0 as isize;
        let animation = if gif { loader.take_animation() } else { None };
        let render_thread = std::thread::spawn(move || {
            crate::renderer::render_thread_with_animation(raw_hwnd, render_shared, animation)
        });
        let count = |counter| shared.metrics.lock().unwrap().counter(counter);
        let result = (|| -> Result<()> {
            super::request_open(
                &mut context,
                &loader,
                hwnd,
                root.join(format!("00.{extension}")),
            )?;
            pump(&mut context, &loader, hwnd, || {
                count(Counter::ImageSelectionPresented) > 0
            })?;
            if gif {
                pump(&mut context, &loader, hwnd, || {
                    count(Counter::AnimationStarted) > 0
                })?;
            }
            loader.set_copy_delay_for_test(Duration::from_millis(80));
            for direction in [1, -1] {
                let starts = count(Counter::AnimationStarted);
                context.navigation.direction = Some(direction);
                context.navigation.progress_floor =
                    (!strict_reference).then_some(context.navigation.generation + 1);
                let progress_before = count(Counter::NavigationProgressPresented);
                for index in 1..=30 {
                    let file_index = if direction == 1 { index } else { 39 - index };
                    let target = root.join(format!("{file_index:02}.{extension}"));
                    super::schedule_selection(&mut context, &loader, target.clone());
                    let deadline = Instant::now() + Duration::from_millis(20);
                    pump(&mut context, &loader, hwnd, || Instant::now() >= deadline)?;
                    assert_eq!(
                        context.navigation.current_path.as_ref(),
                        Some(&target),
                        "进度帧不得修改目标路径"
                    );
                }
                if strict_reference {
                    assert_eq!(count(Counter::NavigationProgressPresented), progress_before);
                } else {
                    assert!(
                        count(Counter::NavigationProgressPresented) > progress_before,
                        "慢解码期间必须显示同方向进度，不能把所有已完成画面丢弃"
                    );
                }
                let target_generation = context.navigation.generation;
                if gif {
                    assert_eq!(
                        count(Counter::AnimationStarted),
                        starts,
                        "长按进度期间不得反复激活动画"
                    );
                }
                context.navigation_key_released(direction, Instant::now());
                super::process_window_action(&mut context, &loader, hwnd);
                assert!(shared.pending().progress_floor.is_none());
                assert!(!shared.can_present_image_generation(target_generation - 1));
                pump(&mut context, &loader, hwnd, || {
                    shared.metrics.lock().unwrap().presented_generation() == target_generation
                })?;
                assert_eq!(context.navigation.generation, target_generation);
                if gif {
                    pump(&mut context, &loader, hwnd, || {
                        count(Counter::AnimationStarted) > starts
                    })?;
                }
            }
            Ok(())
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = render_thread
            .join()
            .map_err(|_| anyhow::anyhow!("诊断渲染线程 panic"))?;
        loader.join()?;
        if let Some(done) = shared.animation_done_handle() {
            // SAFETY: Shared 的 Completion 保活事件；本诊断只等待自制 GIF 的正常清理。
            anyhow::ensure!(
                unsafe { WaitForSingleObject(done, 5000) } == WAIT_OBJECT_0,
                "长按诊断动画清理超时"
            );
            assert!(shared.join_completed_animation()?);
        }
        // SAFETY: 两个后台文件线程与渲染线程均已退出，当前 UI 线程仍拥有 HWND 和 WindowContext。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd)?;
        }
        println!(
            "strict_generation_reference={strict_reference}\n{}",
            shared.metrics_report()
        );
        std::fs::remove_dir_all(root)?;
        result?;
        render_result
    }

    /// 使用自行生成的 BMP 和真实 D3D11 验证命中路径；不替代桌面人工验收或显示延迟测量。
    #[test]
    #[ignore = "需要可创建 HWND 的 Windows 会话和 D3D11；手动运行 Release 诊断"]
    fn release_navigation_cache_probe() -> Result<()> {
        use crate::{
            diagnostics::{Counter, Metric},
            image::{ImageBudget, worker::ImageLoader},
            window,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(std::path::PathBuf::from)
            .context("设置 PIXSTRIDE_TEST_ROOT 指向仓库外诊断目录")?
            .join(format!("cache-probe-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        for index in 0..3u8 {
            let size = 54 + 256 * 256 * 4;
            let mut bmp = vec![index.saturating_mul(80); size];
            bmp[..54].fill(0);
            bmp[..2].copy_from_slice(b"BM");
            bmp[2..6].copy_from_slice(&(size as u32).to_le_bytes());
            bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
            bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
            bmp[18..22].copy_from_slice(&256i32.to_le_bytes());
            bmp[22..26].copy_from_slice(&256i32.to_le_bytes());
            bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
            bmp[28..30].copy_from_slice(&32u16.to_le_bytes());
            std::fs::write(root.join(format!("{index}.bmp")), bmp)?;
        }
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = Box::new(super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation::default(),
        });
        let hwnd = window::create_main_window(&mut context)?;
        window::show_main_window(hwnd);
        let render_shared = Arc::clone(&shared);
        let raw_hwnd = hwnd.0 as isize;
        let animation = loader.take_animation();
        let render_thread = std::thread::spawn(move || {
            crate::renderer::render_thread_with_animation(raw_hwnd, render_shared, animation)
        });
        let count = |counter| shared.metrics.lock().unwrap().counter(counter);
        let uploads = || {
            shared
                .metrics
                .lock()
                .unwrap()
                .sample_count(Metric::ImageTextureUpload)
        };
        let result = (|| -> Result<()> {
            super::request_open(&mut context, &loader, hwnd, root.join("0.bmp"))?;
            pump(&mut context, &loader, hwnd, || {
                count(Counter::ImageSelectionPresented) >= 1
            })?;
            loader.request_preloads(
                context.navigation.generation,
                vec![root.join("1.bmp"), root.join("2.bmp")],
            );
            pump(&mut context, &loader, hwnd, || {
                count(Counter::GpuPreloadMiss) >= 2 && uploads() >= 3
            })?;
            let preloaded_uploads = uploads();
            let decodes_before = count(Counter::CpuCacheMiss);
            let presents_before = count(Counter::ImageSelectionPresented);
            let (gate_started, gate_release) = loader.hold_decode_for_test();
            gate_started.recv_timeout(Duration::from_secs(2))?;
            for index in 0..100 {
                let target = root.join(format!("{}.bmp", 1 + index % 2));
                super::schedule_selection(&mut context, &loader, target);
                pump(&mut context, &loader, hwnd, || {
                    count(Counter::ImageSelectionPresented) > presents_before + index
                })?;
                if index == 4 {
                    gate_release.send(())?;
                }
            }
            assert_eq!(
                count(Counter::CpuCacheMiss),
                decodes_before,
                "GPU 命中不应进入 WIC"
            );
            assert_eq!(uploads(), preloaded_uploads, "GPU 命中不应重新上传纹理");
            assert!(count(Counter::GpuCurrentHit) >= 100);
            assert_eq!(
                count(Counter::AnimationStarted),
                0,
                "普通图片不得启动动画 Worker"
            );
            // 不等待中间画面，模拟快速往返后停在最后一张；只能最终提交最新 Generation。
            for index in 0..200 {
                super::schedule_selection(
                    &mut context,
                    &loader,
                    root.join(format!("{}.bmp", index % 3)),
                );
            }
            let target_generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == target_generation
            })?;
            assert!(shared.is_image_generation_current(target_generation));
            // 修改实际像素并追加一个尾字节；长度变化使修订确定更新，不依赖文件时间戳的精度。
            use std::io::{Seek, SeekFrom, Write};
            let misses_before = count(Counter::CpuCacheMiss);
            let mut changed_file = std::fs::OpenOptions::new()
                .write(true)
                .open(root.join("1.bmp"))?;
            changed_file.seek(SeekFrom::Start(54))?;
            changed_file.write_all(&[123])?;
            drop(changed_file);
            std::fs::OpenOptions::new()
                .append(true)
                .open(root.join("1.bmp"))?
                .write_all(&[0])?;
            super::schedule_selection(&mut context, &loader, root.join("1.bmp"));
            let changed_generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == changed_generation
            })?;
            assert_eq!(count(Counter::CpuCacheMiss), misses_before + 1);
            // 失败必须只是非模态状态；删除文件后仍能继续处理下一次有效选择。
            std::fs::remove_file(root.join("1.bmp"))?;
            let failures_before = count(Counter::ImageLoadFailed);
            super::schedule_selection(&mut context, &loader, root.join("1.bmp"));
            pump(&mut context, &loader, hwnd, || {
                count(Counter::ImageLoadFailed) > failures_before
            })?;
            super::schedule_selection(&mut context, &loader, root.join("0.bmp"));
            let final_generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == final_generation
            })?;
            // 只在测试构建中主动淘汰非当前 GPU 条目，验证 CPU 命中后重传纹理的完整路径。
            let cpu_hits_before = count(Counter::CpuCurrentHit);
            for index in 0..100 {
                shared.pending().clear_gpu_cache = true;
                super::schedule_selection(
                    &mut context,
                    &loader,
                    root.join(format!("{}.bmp", if index % 2 == 0 { 2 } else { 0 })),
                );
                let generation = context.navigation.generation;
                pump(&mut context, &loader, hwnd, || {
                    shared.metrics.lock().unwrap().presented_generation() == generation
                })?;
            }
            assert_eq!(count(Counter::CpuCurrentHit), cpu_hits_before + 100);
            // 真实 WIC 失败也必须留下关联分项，且不能弹框阻止后续有效请求。
            let failures_before = count(Counter::ImageLoadFailed);
            std::fs::write(root.join("broken.jpg"), [0xff, 0xd8])?;
            super::schedule_selection(&mut context, &loader, root.join("broken.jpg"));
            pump(&mut context, &loader, hwnd, || {
                count(Counter::ImageLoadFailed) > failures_before
            })?;
            let report = shared.metrics_report();
            assert!(report.contains("file=\"broken.jpg\""));
            assert!(report.contains("outcome=error:"));
            super::schedule_selection(&mut context, &loader, root.join("0.bmp"));
            let recovered_generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == recovered_generation
            })?;
            // 先保证两个目标均已上传，随后用确定的暂停点检验忙 Worker 不能阻挡新 GPU 命中。
            for name in ["2.bmp", "0.bmp"] {
                super::schedule_selection(&mut context, &loader, root.join(name));
                let generation = context.navigation.generation;
                pump(&mut context, &loader, hwnd, || {
                    shared.metrics.lock().unwrap().presented_generation() == generation
                })?;
            }
            for action in ["gpu-hit", "release", "reverse", "focus-loss", "open-file"] {
                let slow_path = root.join(format!("slow-{action}.bmp"));
                std::fs::copy(root.join("0.bmp"), &slow_path)?;
                context.navigation.directory = Some(crate::image::navigation::ImageDirectory {
                    files: vec![root.join("0.bmp"), slow_path.clone(), root.join("2.bmp")],
                    selected: 1,
                });
                context.navigation.direction = Some(1);
                context.navigation.progress_floor = Some(context.navigation.generation + 1);
                let cancelled_before = count(Counter::DecodeCancelled);
                let hits_before = count(Counter::GpuCurrentHit);
                let (copy_started, copy_release) = loader.hold_copy_for_test();
                super::schedule_selection(&mut context, &loader, slow_path);
                let old_generation = context.navigation.generation;
                pump(&mut context, &loader, hwnd, || {
                    copy_started.try_recv().is_ok()
                })?;
                if action == "reverse" {
                    super::navigate(&mut context, &loader, -1);
                } else if action == "open-file" {
                    super::request_open(&mut context, &loader, hwnd, root.join("2.bmp"))?;
                    assert!(context.navigation.direction.is_none());
                } else {
                    super::schedule_selection(&mut context, &loader, root.join("0.bmp"));
                    if action == "release" || action == "focus-loss" {
                        use windows::Win32::UI::{
                            Input::KeyboardAndMouse::VK_RIGHT,
                            WindowsAndMessaging::{SendMessageW, WM_KEYUP, WM_KILLFOCUS},
                        };
                        let (message, key) = if action == "release" {
                            (WM_KEYUP, usize::from(VK_RIGHT.0))
                        } else {
                            (WM_KILLFOCUS, 0)
                        };
                        // SAFETY: 在 HWND 所属测试线程同步注入无指针消息，WindowContext 活到 DestroyWindow 之后。
                        unsafe {
                            SendMessageW(
                                hwnd,
                                message,
                                Some(windows::Win32::Foundation::WPARAM(key)),
                                Some(Default::default()),
                            );
                        }
                        assert!(!shared.can_present_image_generation(old_generation));
                        super::process_window_action(&mut context, &loader, hwnd);
                        assert!(context.navigation.direction.is_none());
                    }
                }
                let final_generation = context.navigation.generation;
                let final_path = context.navigation.current_path.clone();
                pump(&mut context, &loader, hwnd, || {
                    shared.metrics.lock().unwrap().presented_generation() == final_generation
                })?;
                assert!(
                    count(Counter::GpuCurrentHit) > hits_before,
                    "{action}: WIC 尚未放行，新 GPU 目标应已完成"
                );
                assert!(!shared.can_present_image_generation(old_generation));
                copy_release.send(())?;
                pump(&mut context, &loader, hwnd, || {
                    count(Counter::DecodeCancelled) > cancelled_before
                })?;
                assert_eq!(context.navigation.current_path, final_path);
                assert_eq!(
                    shared.metrics.lock().unwrap().presented_generation(),
                    final_generation,
                    "{action}: 旧解码结束后不得覆盖新图片"
                );
                println!(
                    "in-flight boundary passed: {action}, old={old_generation}, final={final_generation}"
                );
                super::stop_navigation(&mut context, &loader);
            }
            Ok(())
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = render_thread
            .join()
            .map_err(|_| anyhow::anyhow!("诊断渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: 渲染线程和文件线程已 join，HWND 所属测试线程仍持有 WindowContext。
        unsafe {
            DestroyWindow(hwnd)?;
        }
        println!("{}", shared.metrics_report());
        result?;
        render_result?;
        Ok(())
    }
    /// 在真实 HWND/D3D11 上验证合成宽图、层级、普通图片切换和关闭，不代替人工像素观感验收。
    #[test]
    #[ignore = "C3 Release 集成诊断，需要 HWND 和独立 PIXSTRIDE_TILE_CACHE"]
    fn release_large_viewer_probe() -> Result<()> {
        use crate::{
            diagnostics::Counter,
            image::{ImageBudget, worker::ImageLoader},
        };
        use crate::{
            diagnostics::Metric,
            large::stream::tests::{generate, root},
        };
        use std::path::PathBuf;
        let root = root("viewer");
        let cache_root = std::env::var_os("PIXSTRIDE_TILE_CACHE")
            .map(PathBuf::from)
            .context("设置专用 PIXSTRIDE_TILE_CACHE")?;
        let wide = root.join("wide.png");
        generate(&wide, 20000, 65)?;
        let small = root.join("ordinary.png");
        generate(&small, 37, 19)?;
        let slow = root.join("cancel.png");
        generate(&slow, 20000, 1025)?;
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = Box::new(super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation::default(),
        });
        let hwnd = crate::window::create_main_window(&mut context)?;
        crate::window::show_main_window(hwnd);
        let rs = Arc::clone(&shared);
        let raw = hwnd.0 as isize;
        let thread = std::thread::spawn(move || crate::renderer::render_thread(raw, rs));
        let n = |m| shared.metrics.lock().unwrap().sample_count(m);
        let result = (|| -> Result<()> {
            super::request_open(&mut context, &loader, hwnd, small.clone())?;
            let generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
            let misses = shared
                .metrics
                .lock()
                .unwrap()
                .counter(Counter::CpuCurrentMiss);
            super::request_open(&mut context, &loader, hwnd, wide.clone())?;
            pump(&mut context, &loader, hwnd, || n(Metric::LargePreview) == 1)?;
            pump(&mut context, &loader, hwnd, || n(Metric::TileViewport) >= 1)?;
            let before = n(Metric::TileViewport);
            shared.set_view_mode(super::ViewMode::NativePixels);
            pump(&mut context, &loader, hwnd, || {
                n(Metric::TileViewport) > before
            })?;
            for pan in [9300.0, -18600.0, 9300.0] {
                let before = n(Metric::TileViewport);
                shared.pan_by(pan, 0.0);
                pump(&mut context, &loader, hwnd, || {
                    n(Metric::TileViewport) > before
                })?;
            }
            let before = n(Metric::TileViewport);
            shared.zoom_by(0.25);
            pump(&mut context, &loader, hwnd, || {
                n(Metric::TileViewport) > before
            })?;
            shared.resize(0, 0);
            shared.resize(900, 600);
            let before = n(Metric::LargePreview);
            super::request_open(&mut context, &loader, hwnd, small.clone())?;
            let generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
            super::request_open(&mut context, &loader, hwnd, wide.clone())?;
            pump(&mut context, &loader, hwnd, || {
                n(Metric::LargePreview) > before
            })?;
            // 在新源构建已有半成品时切回普通 GPU 缓存；大图 Builder 不得占据 WIC Worker。
            super::request_open(&mut context, &loader, hwnd, slow.clone())?;
            pump(&mut context, &loader, hwnd, || {
                std::fs::read_dir(&cache_root).is_ok_and(|r| {
                    r.filter_map(|e| e.ok())
                        .any(|e| e.file_name().to_string_lossy().starts_with(".build-"))
                })
            })?;
            super::request_open(&mut context, &loader, hwnd, small.clone())?;
            let generation = context.navigation.generation;
            pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
            assert!(
                shared
                    .metrics
                    .lock()
                    .unwrap()
                    .counter(Counter::GpuCurrentHit)
                    > 0
            );
            assert!(
                shared
                    .metrics
                    .lock()
                    .unwrap()
                    .counter(Counter::CpuCurrentMiss)
                    <= misses + 3,
                "大图不应运行完整 WIC 解码"
            );
            // 再次启动构建并在其开始后关闭，验证取消与渲染线程收尾。
            super::request_open(&mut context, &loader, hwnd, slow)?;
            pump(&mut context, &loader, hwnd, || {
                std::fs::read_dir(&cache_root).is_ok_and(|r| {
                    r.filter_map(|e| e.ok())
                        .any(|e| e.file_name().to_string_lossy().starts_with(".build-"))
                })
            })?;
            Ok(())
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = thread
            .join()
            .map_err(|_| anyhow::anyhow!("渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: 所有使用 HWND 的线程已 join；当前线程仍持有窗口上下文。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd)?;
        }
        println!("{}", shared.metrics_report());
        result?;
        render_result?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    /// 只用合成 PNG，关联多 Tile 读取与视口完成；可在测试进程中注入慢读。
    #[test]
    #[ignore = "Release 合成视口分项诊断，需要 HWND 和独立缓存根目录"]
    fn release_tile_viewport_profile() -> Result<()> {
        use crate::{
            diagnostics::Metric,
            image::{ImageBudget, worker::ImageLoader},
            large::{
                stream::tests::{generate, root},
                worker::Request,
            },
        };
        let root = root("viewport-profile");
        let image = root.join("synthetic.png");
        generate(&image, 8193, 4097)?;
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = Box::new(super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation::default(),
        });
        let hwnd = crate::window::create_main_window(&mut context)?;
        crate::window::show_main_window(hwnd);
        let rs = Arc::clone(&shared);
        let raw = hwnd.0 as isize;
        let thread = std::thread::spawn(move || crate::renderer::render_thread(raw, rs));
        let n = |m| shared.metrics.lock().unwrap().sample_count(m);
        let result = (|| -> Result<()> {
            shared.set_image_generation(1);
            shared.request_large(Request {
                page: None,
                generation: 1,
                path: image,
                started: Instant::now(),
                settings: Default::default(),
            });
            pump(&mut context, &loader, hwnd, || n(Metric::TileViewport) > 0)?;
            shared.set_view_mode(super::ViewMode::NativePixels);
            for round in 0..2 {
                let reads = n(Metric::TileRead);
                let uploads = n(Metric::TileUpload);
                for pan in [
                    (-3000.0, -1000.0),
                    (6000.0, 0.0),
                    (0.0, 2000.0),
                    (-6000.0, 0.0),
                    (3000.0, -1000.0),
                ] {
                    let before = n(Metric::TileViewport);
                    shared.pan_by(pan.0, pan.1);
                    pump(&mut context, &loader, hwnd, || {
                        n(Metric::TileViewport) > before
                    })?;
                    println!(
                        "VIEWSTEP round={round} pan={pan:?} total_us={:?}",
                        shared
                            .metrics
                            .lock()
                            .unwrap()
                            .last_sample_us(Metric::TileViewport)
                    );
                }
                if round == 1 {
                    assert_eq!(n(Metric::TileRead), reads, "GPU 复用不应再次读取 Tile");
                    assert_eq!(n(Metric::TileUpload), uploads, "GPU 复用不应再次上传 Tile");
                }
            }
            Ok(())
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render = thread
            .join()
            .map_err(|_| anyhow::anyhow!("渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: Render/Loader 已退出，HWND 与 WindowContext 仍由当前 UI 测试线程持有。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd)?;
        }
        println!("{}", shared.metrics_report());
        result?;
        render?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 一次长按翻图请求，以及观察循环记下的 Present 回填时刻。
    struct FlipObservation {
        generation: u64,
        path: std::path::PathBuf,
        scheduled_at: Instant,
        presented_at: Option<Instant>,
        pass: usize,
        direction: isize,
        step: usize,
    }

    /// 两档配置对比需要的汇总值，用于灵敏度自检。`cold_*` 取第一趟向右那段：此前没有任何缓存，
    /// 量具只有在真实解码参与的段落里才应该拉开两档差距。
    struct FlipRunStats {
        step_p50_us: u64,
        step_p95_us: u64,
        cold_step_p50_us: u64,
        decode_service_p50_us: u64,
    }

    /// 取满足条件的那批翻图的"排入到上图"耗时样本（微秒）；从未上图的记录不贡献样本。
    fn flip_step_us(
        flips: &[FlipObservation],
        keep: impl Fn(&FlipObservation) -> bool,
    ) -> Vec<u64> {
        flips
            .iter()
            .filter(|flip| keep(flip))
            .filter_map(|flip| {
                flip.presented_at
                    .map(|at| at.saturating_duration_since(flip.scheduled_at).as_micros() as u64)
            })
            .collect()
    }

    /// 渲染线程当前已经 Present 返回的图片代际。Present 返回不是上屏时刻，只是翻图节奏的观测点。
    fn presented_generation(shared: &Shared) -> u64 {
        shared
            .metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .presented_generation()
    }

    /// 最近秩百分位，与 `diagnostics::percentile` 同口径；调用方传入已排序样本，空样本返回 0。
    fn flip_percentile_us(sorted: &[u64], percentile: usize) -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let rank = (sorted.len() * percentile).div_ceil(100).saturating_sub(1);
        sorted[rank.min(sorted.len() - 1)]
    }

    /// 长按期间的观察循环：推进窗口消息（含按键动作）、Loader 回信与 GPU 探测答复，并把渲染线程
    /// 刚 Present 的代际回填到对应翻图记录上。节奏与观测都靠短时间忙等保证亚毫秒精度。
    fn pump_flip(
        context: &mut super::WindowContext,
        loader: &crate::image::worker::ImageLoader,
        hwnd: windows::Win32::Foundation::HWND,
        shared: &Shared,
        flips: &mut [FlipObservation],
        deadline: Instant,
        mut stop: impl FnMut(&mut super::WindowContext) -> bool,
    ) -> Result<()> {
        use windows::Win32::{
            System::Threading::WaitForSingleObject,
            UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            },
        };
        // 渲染线程 Present 之后不会唤醒 UI，而 WaitForSingleObject 的超时粒度约 15.6 ms：
        // 用它等待会把"排入选择到上图"整体多算十几毫秒，也会把 16 ms 的按键节奏推到 30 ms。
        // 因此先忙等 200 ms 把观测抖动和节奏误差压到亚毫秒，超预算再退回 1 ms 等待，
        // 避免异常情况下长时间空转。忙等期间仍按正式消息循环的顺序推进消息与回信。
        const SPIN_BUDGET: Duration = Duration::from_millis(200);
        let spin_until = Instant::now() + SPIN_BUDGET;
        // "窗口可见"是本循环量 Present 的前提（见 `restore_minimized_probe_window`），但忙等阶段一轮
        // 只有几微秒，逐轮查询会给微秒级测量本身叠加系统调用成本；按 20 ms 轮询，相对 10 秒期限
        // 足够快，也不会把 16 ms 的按键节奏拖开。
        const VISIBILITY_POLL: Duration = Duration::from_millis(20);
        let mut next_visibility_check = Instant::now();
        let mut last_seen = presented_generation(shared);
        loop {
            if Instant::now() >= next_visibility_check {
                next_visibility_check = Instant::now() + VISIBILITY_POLL;
                restore_minimized_probe_window(hwnd);
            }
            if Instant::now() < spin_until {
                std::hint::spin_loop();
            } else {
                // SAFETY: 测试线程持有 ImageLoader，ready 事件在 loader join 之后才关闭；1 ms 超时只用于观察节奏。
                unsafe {
                    let _ = WaitForSingleObject(loader.ready_handle(), 1);
                }
            }
            let mut message = MSG::default();
            // SAFETY: 测试线程拥有 HWND 并独占其消息队列，只分发本线程取出的有效消息。
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                    super::process_window_action(context, loader, hwnd);
                }
            }
            super::process_loader_messages(context, loader, hwnd);
            super::process_gpu_probe_reply(context, loader, hwnd);
            // 每轮都读一次已上图代际。渲染线程两次记录之间至少隔一次绘制与一次 Present，
            // 忙等窗口内本轮循环只有几微秒，因此不会把两次上图看成一次。
            let presented = presented_generation(shared);
            if presented != last_seen {
                last_seen = presented;
                // 记的是观察时刻，比渲染线程 Present 返回晚几微秒。
                let now = Instant::now();
                if let Some(flip) = flips
                    .iter_mut()
                    .rev()
                    .find(|flip| flip.generation == presented && flip.presented_at.is_none())
                {
                    flip.presented_at = Some(now);
                }
            }
            if stop(context) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                // 超时必须自带现场：光报"没等到"无法区分"渲染线程卡住"、"目标被后续按键顶替"
                // 和"窗口失焦导致长按提前结束"这三种情况，而这三者的处置完全不同。
                let metrics = shared.metrics.lock().unwrap();
                let shown = metrics.counter(crate::diagnostics::Counter::ImageSelectionPresented);
                let progress =
                    metrics.counter(crate::diagnostics::Counter::NavigationProgressPresented);
                let changed = metrics.counter(crate::diagnostics::Counter::NavigationTargetChanged);
                let cancelled = metrics.counter(crate::diagnostics::Counter::DecodeCancelled);
                drop(metrics);
                anyhow::bail!(
                    "长按翻图观察超时，最后 Present 代际={last_seen}，UI 侧当前代际={}，\
                     导航方向={:?}，已上图={shown}，长按进度上图={progress}，目标变化={changed}，\
                     解码取消={cancelled}",
                    context.navigation.generation,
                    context.navigation.direction
                );
            }
        }
    }

    /// 单档翻图长按测量：生成 30 张合成图片，按约 16 ms 的键盘重复节奏按住右方向键 30 次，松键后
    /// 再用同样节奏按住左方向键回到起点，共三趟；随后打印 PERF_METRIC 行并核对不变量。
    fn flip_throughput_probe(label: &'static str, width: u32, height: u32) -> Result<FlipRunStats> {
        use crate::{
            diagnostics::{Counter, Metric},
            image::{ComMta, ImageBudget, orientation_tests, worker::ImageLoader},
            window,
        };
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            Graphics::Imaging::GUID_ContainerFormatJpeg,
            UI::{
                Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT},
                WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_KEYDOWN, WM_KEYUP},
            },
        };

        const FIXTURES: usize = 30;
        const PASSES: usize = 3;
        const STEPS: usize = 30;
        const KEY_REPEAT_GAP: Duration = Duration::from_millis(16);
        const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

        let root = crate::large::stream::tests::root(&format!("flip-{label}"));
        let fixture_started = Instant::now();
        let mut files = Vec::with_capacity(FIXTURES);
        {
            let _com = ComMta::initialize()?;
            for index in 0..FIXTURES as u32 {
                // 文件名零填充并按索引交替 JPEG/PNG：目录按名称排序后两种解码路径依次出现。
                let is_jpeg = index % 2 == 0;
                let path = root.join(format!(
                    "img-{index:02}.{}",
                    if is_jpeg { "jpg" } else { "png" }
                ));
                if is_jpeg {
                    orientation_tests::encode_wic_file(
                        &path,
                        width,
                        height,
                        &orientation_tests::synthetic_bgr(width, height, index),
                        &GUID_ContainerFormatJpeg,
                    )?;
                } else {
                    crate::large::stream::tests::generate(&path, width, height)?;
                }
                files.push(path);
            }
        }
        let fixture_bytes: u64 = files
            .iter()
            .map(|path| std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0))
            .sum();
        println!(
            "FIXTURES label={label} count={} size={width}x{height} bytes={fixture_bytes} generate_ms={}",
            files.len(),
            fixture_started.elapsed().as_millis()
        );

        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = window_context(Arc::clone(&shared));
        let hwnd = window::create_main_window(&mut context)?;
        window::show_main_window(hwnd);
        let render_shared = Arc::clone(&shared);
        let raw_hwnd = hwnd.0 as isize;
        let render_thread =
            std::thread::spawn(move || crate::renderer::render_thread(raw_hwnd, render_shared));
        let count = |counter| shared.metrics.lock().unwrap().counter(counter);
        let samples = |metric| shared.metrics.lock().unwrap().samples_us(metric);
        let file_name = |path: &std::path::Path| -> String {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("?")
                .to_owned()
        };
        let emit = |name: &str, values: &[u64], extra: &str| {
            let mut sorted = values.to_vec();
            sorted.sort_unstable();
            let min = sorted.first().copied().unwrap_or(0);
            let max = sorted.last().copied().unwrap_or(0);
            let p50 = flip_percentile_us(&sorted, 50);
            let p95 = flip_percentile_us(&sorted, 95);
            println!(
                "PERF_METRIC name={name} n={} min_us={min} p50_us={p50} p95_us={p95} max_us={max} {extra}",
                sorted.len()
            );
        };
        // 这一行承载的是计数而不是延迟分布：n 即 GPU 当前选择命中次数。
        let emit_counter = |name: &str, value: u64, extra: &str| {
            println!(
                "PERF_METRIC name={name} n={value} min_us=0 p50_us=0 p95_us=0 max_us=0 {extra}"
            );
        };

        let mut flips: Vec<FlipObservation> = Vec::new();
        let mut presses = 0usize;
        let mut pending_at_release = 0usize;
        let mut settle_us: Vec<u64> = Vec::new();
        let result = (|| -> Result<FlipRunStats> {
            // 先打开第一张并等它上图：GPU 缓存由此变热，长按节奏从真实的首图之后开始。
            super::request_open(&mut context, &loader, hwnd, files[0].clone())?;
            let opened = context.navigation.generation;
            let watch = Arc::clone(&shared);
            pump_flip(
                &mut context,
                &loader,
                hwnd,
                &shared,
                &mut flips,
                Instant::now() + SETTLE_TIMEOUT,
                |_| presented_generation(&watch) == opened,
            )?;
            let presents_at_hold_start = count(Counter::ImageSelectionPresented);

            for pass in 1..=PASSES {
                for direction in [1isize, -1] {
                    let key = if direction > 0 { VK_RIGHT } else { VK_LEFT };
                    for step in 1..=STEPS {
                        let before = context.navigation.generation;
                        // 第一条 WM_KEYDOWN 的 bit30 为 0，其后是系统自动重复，与真人长按一致。
                        let lparam = if step == 1 {
                            LPARAM(1)
                        } else {
                            LPARAM(0x4000_0001)
                        };
                        // SAFETY: 只向本测试线程自有的 HWND 同步发送键盘消息；wParam 是真实虚拟键码，
                        // lParam 仅被窗口过程按位读取，不会被当成指针解引用。
                        unsafe {
                            SendMessageW(
                                hwnd,
                                WM_KEYDOWN,
                                Some(WPARAM(usize::from(key.0))),
                                Some(lparam),
                            );
                        }
                        super::process_window_action(&mut context, &loader, hwnd);
                        presses += 1;
                        if context.navigation.generation != before {
                            let scheduled_at =
                                context.navigation.requested_at.unwrap_or_else(Instant::now);
                            flips.push(FlipObservation {
                                generation: context.navigation.generation,
                                path: context.navigation.current_path.clone().unwrap_or_default(),
                                scheduled_at,
                                presented_at: None,
                                pass,
                                direction,
                                step,
                            });
                        }
                        // 不跳过这段间隔：16 ms 是真人按住方向键的重复节奏，也是解码可用的服务窗口。
                        let pressed_at = Instant::now();
                        pump_flip(
                            &mut context,
                            &loader,
                            hwnd,
                            &shared,
                            &mut flips,
                            pressed_at + SETTLE_TIMEOUT,
                            |_| pressed_at.elapsed() >= KEY_REPEAT_GAP,
                        )?;
                    }
                    // 松键走真实路径：WM_KEYUP → navigation_key_released → WindowAction::NavigationReleased。
                    let released_at = Instant::now();
                    // SAFETY: 与按键消息相同，只向自有 HWND 同步发送，wParam 是同一虚拟键码。
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_KEYUP,
                            Some(WPARAM(usize::from(key.0))),
                            Some(LPARAM(0xC000_0001)),
                        );
                    }
                    super::process_window_action(&mut context, &loader, hwnd);
                    let target = context.navigation.generation;
                    // 松键瞬间是否还有没上图的选择。没有则 KeyReleaseToPresent 不会留下样本，
                    // 这本身就是长按节奏与解码吞吐的结论，不能靠人为拖慢负载去凑数据。
                    if presented_generation(&shared) != target {
                        pending_at_release += 1;
                    }
                    let watch = Arc::clone(&shared);
                    pump_flip(
                        &mut context,
                        &loader,
                        hwnd,
                        &shared,
                        &mut flips,
                        Instant::now() + SETTLE_TIMEOUT,
                        |_| presented_generation(&watch) == target,
                    )?;
                    assert_eq!(
                        presented_generation(&shared),
                        target,
                        "第 {pass} 趟 direction={direction:+} 松键后最终目标没有上图"
                    );
                    // 松键到最终正确画面真正上图的收尾时间；为 0 量级说明松键时画面已经就位。
                    settle_us.push(released_at.elapsed().as_micros() as u64);
                    assert_eq!(
                        shared.viewed_image(),
                        Some((target, (width, height))),
                        "第 {pass} 趟 direction={direction:+} 松键后画面仍停留在旧选择"
                    );
                    assert!(
                        shared.pending().progress_floor.is_none(),
                        "第 {pass} 趟松键后长按进度区间没有清除"
                    );
                    assert_eq!(
                        context.navigation.direction, None,
                        "第 {pass} 趟松键后长按方向没有结束"
                    );
                    let expected = if direction > 0 {
                        &files[STEPS - 1]
                    } else {
                        &files[0]
                    };
                    assert_eq!(
                        context.navigation.current_path.as_ref(),
                        Some(expected),
                        "第 {pass} 趟 direction={direction:+} 的最终选择不是期望文件"
                    );
                    let last = flips.last().expect("长按至少排入一次选择");
                    assert_eq!(last.generation, target, "最终代际应是最后一次排入的选择");
                    assert_eq!(&last.path, expected, "最后一次排入的选择与导航状态不一致");
                }
            }

            // 30 张夹具下每趟只有 29 次成功翻页，第 30 次按在目录边界上是空操作。
            assert_eq!(
                flips.len(),
                PASSES * 2 * (STEPS - 1),
                "每趟应有 29 次向右 + 29 次向左选择"
            );
            assert_eq!(presses, PASSES * 2 * STEPS, "按键次数应等于每趟 60 次");
            let step_us: Vec<u64> = flips
                .iter()
                .filter_map(|flip| {
                    flip.presented_at.map(|at| {
                        at.saturating_duration_since(flip.scheduled_at).as_micros() as u64
                    })
                })
                .collect();
            // 键盘重复节奏由量具自己保证，这里核对它真的跑在约 16 ms：同一段长按内相邻两次
            // 排入选择的间隔就是实际节奏，偏离目标值说明量具本身在掉帧而不是 App 在掉帧。
            let repeat_gap_us: Vec<u64> = flips
                .windows(2)
                .filter(|pair| {
                    pair[0].pass == pair[1].pass && pair[0].direction == pair[1].direction
                })
                .map(|pair| {
                    pair[1]
                        .scheduled_at
                        .saturating_duration_since(pair[0].scheduled_at)
                        .as_micros() as u64
                })
                .collect();
            let mut sorted_gaps = repeat_gap_us.clone();
            sorted_gaps.sort_unstable();
            let gap_p50_us = flip_percentile_us(&sorted_gaps, 50);
            assert!(
                (15_000..=25_000).contains(&gap_p50_us),
                "长按节奏偏离 16 ms（实测 p50={gap_p50_us} µs），量具没有按人类节奏翻图"
            );
            let superseded_us: Vec<u64> = flips
                .iter()
                .enumerate()
                .filter(|(_, flip)| flip.presented_at.is_none())
                .filter_map(|(index, flip)| {
                    // 只有排在它后面的那一次按键才是它被顶替的时刻；段末选择总会上图，不参与。
                    let replaced_at = flips.get(index + 1)?.scheduled_at;
                    Some(
                        replaced_at
                            .saturating_duration_since(flip.scheduled_at)
                            .as_micros() as u64,
                    )
                })
                .collect();
            // 已经排到下一次按键之后才上图的翻图：它确实露过脸，但用户已经把目标换掉了，
            // 属于长按进度帧。它与"从未上图"分开计，才看得出解码吞吐究竟差多少。
            let presented_late = flips
                .iter()
                .enumerate()
                .filter(|(index, flip)| {
                    flip.presented_at.is_some_and(|at| {
                        flips
                            .get(index + 1)
                            .is_some_and(|next| at > next.scheduled_at)
                    })
                })
                .count();
            // 上图次数以 `ImageSelectionPresented` 为准：渲染线程每接受一个新的选择代际才加一，
            // 观察循环只负责给看得见的代际补时间戳，两者允许差出漏看的那几次。
            let presented_flips = step_us.len();
            let hold_presents = count(Counter::ImageSelectionPresented) - presents_at_hold_start;
            assert!(
                presented_flips as u64 <= hold_presents,
                "观察到的上图次数 {presented_flips} 超过 ImageSelectionPresented 计数 {hold_presents}"
            );
            assert!(
                hold_presents <= flips.len() as u64,
                "上图次数 {hold_presents} 超过被排入的翻图次数 {}",
                flips.len()
            );
            let missed_observations = hold_presents as usize - presented_flips;
            assert!(
                missed_observations <= 2,
                "观察循环漏掉 {missed_observations} 次上图，量具观测粒度已不足以逐次记录，指标不可信"
            );
            assert_eq!(
                presented_flips + superseded_us.len(),
                flips.len(),
                "每次翻图要么记到上图耗时、要么计入被顶替，不得静默丢弃"
            );
            let superseded_flips = flips.len() - hold_presents as usize;
            let cancelled = count(Counter::DecodeCancelled);
            let preload_jobs = samples(Metric::PreloadDecode).len();
            // 一个被顶替的选择最多留下一个当前任务，一个预加载任务最多取消一次，故为上界。
            assert!(
                cancelled <= (superseded_flips + preload_jobs) as u64,
                "DecodeCancelled={cancelled} 与顶替次数 {superseded_flips}、预加载任务数 {preload_jobs} 不一致"
            );
            assert_eq!(count(Counter::ImageDecodeFailed), 0, "合成夹具不得解码失败");
            assert_eq!(
                count(Counter::ImageLoadFailed),
                0,
                "长按翻图不得出现读取失败提示"
            );

            let budget = ImageBudget::default();
            let (cpu_bytes, gpu_bytes, cpu_peak, gpu_peak) =
                shared.metrics.lock().unwrap().cache_bytes();
            assert!(
                cpu_bytes <= budget.cpu_cache_bytes,
                "CPU 常驻缓存 {cpu_bytes} 超出文档预算 {}",
                budget.cpu_cache_bytes
            );
            assert!(
                gpu_bytes <= budget.gpu_cache_bytes,
                "GPU 常驻缓存 {gpu_bytes} 超出文档预算 {}",
                budget.gpu_cache_bytes
            );
            assert!(
                gpu_peak <= budget.gpu_cache_bytes,
                "GPU 峰值缓存 {gpu_peak} 超出文档预算 {}",
                budget.gpu_cache_bytes
            );
            assert!(
                cpu_peak <= budget.cpu_cache_bytes + budget.max_decoded_bytes,
                "CPU 峰值缓存 {cpu_peak} 超出“512 MiB 常驻 + 单次解码最多 256 MiB”的文档口径"
            );

            for flip in &flips {
                let outcome = match flip.presented_at {
                    Some(at) => format!(
                        "step_to_present_us={}",
                        at.saturating_duration_since(flip.scheduled_at).as_micros()
                    ),
                    None => "superseded".to_owned(),
                };
                println!(
                    "FLIP pass={} dir={:+} step={:02} file={} gen={} {outcome}",
                    flip.pass,
                    flip.direction,
                    flip.step,
                    file_name(&flip.path),
                    flip.generation,
                );
            }
            for pass in 1..=PASSES {
                for direction in [1isize, -1] {
                    let values = flip_step_us(&flips, |flip| {
                        flip.pass == pass && flip.direction == direction
                    });
                    let mut sorted = values.clone();
                    sorted.sort_unstable();
                    println!(
                        "PASS label={label} pass={pass} dir={direction:+} flips={} presented={} superseded={} p50_us={} p95_us={} max_us={}",
                        STEPS - 1,
                        values.len(),
                        (STEPS - 1) - values.len(),
                        flip_percentile_us(&sorted, 50),
                        flip_percentile_us(&sorted, 95),
                        sorted.last().copied().unwrap_or(0),
                    );
                }
            }
            let worker_service = samples(Metric::ImageWorkerService);
            let release_us = samples(Metric::KeyReleaseToPresent);
            emit(
                &format!("flip_{label}_step_to_present"),
                &step_us,
                &format!(
                    "presses={presses} flips={} presented={presented_flips} missed={missed_observations} presents_counted={hold_presents} superseded={superseded_flips} presented_late={presented_late}",
                    flips.len()
                ),
            );
            emit(
                &format!("flip_{label}_superseded"),
                &superseded_us,
                &format!(
                    "count={superseded_flips} unobserved={} flips={} note=scheduled_to_next_press",
                    superseded_us.len(),
                    flips.len()
                ),
            );
            emit(
                &format!("flip_{label}_decode_service"),
                &worker_service,
                &format!(
                    "current_jobs={} cancelled={cancelled} preload_jobs={preload_jobs} preload_decoded={}",
                    worker_service.len(),
                    count(Counter::PreloadDecoded)
                ),
            );
            emit(
                &format!("flip_{label}_release_to_present"),
                &release_us,
                &format!(
                    "releases={} pending_at_release={pending_at_release}",
                    PASSES * 2
                ),
            );
            emit(
                &format!("flip_{label}_settle_after_release"),
                &settle_us,
                &format!(
                    "releases={} pending_at_release={pending_at_release}",
                    PASSES * 2
                ),
            );
            emit(
                &format!("flip_{label}_key_repeat_gap"),
                &repeat_gap_us,
                &format!("target_ms={}", KEY_REPEAT_GAP.as_millis()),
            );
            emit_counter(
                &format!("flip_{label}_gpu_hit"),
                count(Counter::GpuCurrentHit),
                &format!(
                    "gpu_hit={} gpu_miss={} cpu_hit={} cpu_miss={} cpu_cache_hit={} cpu_cache_miss={} preload_decoded={} decode_cancelled={} progress_presents={} fixtures={FIXTURES} decoded_fixtures={FIXTURES}",
                    count(Counter::GpuCurrentHit),
                    count(Counter::GpuCurrentMiss),
                    count(Counter::CpuCurrentHit),
                    count(Counter::CpuCurrentMiss),
                    count(Counter::CpuCacheHit),
                    count(Counter::CpuCacheMiss),
                    count(Counter::PreloadDecoded),
                    cancelled,
                    count(Counter::NavigationProgressPresented),
                ),
            );
            for pass in 1..=PASSES {
                emit(
                    &format!("flip_{label}_step_to_present_pass{pass}"),
                    &flip_step_us(&flips, |flip| flip.pass == pass),
                    "",
                );
            }
            emit(
                &format!("flip_{label}_step_to_present_jpeg"),
                &flip_step_us(&flips, |flip| {
                    flip.path.extension().is_some_and(|ext| ext == "jpg")
                }),
                "",
            );
            emit(
                &format!("flip_{label}_step_to_present_png"),
                &flip_step_us(&flips, |flip| {
                    flip.path.extension().is_some_and(|ext| ext == "png")
                }),
                "",
            );

            // 复核扫描：逐张清空 GPU 缓存后重走缓存命中路径。任一夹具没在长按阶段真正解码过，
            // 这里就会出现一次 CPU 未命中，从而把“30 张夹具都解码过”变成可失败的断言。
            // 命中可能落在 CPU 缓存，也可能落在还没来得及清掉的 GPU 纹理；后者同样只能由一次
            // 真实解码产生，因此两侧命中数之和也必须正好等于夹具数。
            let sweep_misses_before = count(Counter::CpuCacheMiss);
            let sweep_cpu_hits_before = count(Counter::CpuCurrentHit);
            let sweep_gpu_hits_before = count(Counter::GpuCurrentHit);
            for path in &files {
                shared.pending().clear_gpu_cache = true;
                super::schedule_selection(&mut context, &loader, path.clone());
                let generation = context.navigation.generation;
                let watch = Arc::clone(&shared);
                pump_flip(
                    &mut context,
                    &loader,
                    hwnd,
                    &shared,
                    &mut flips,
                    Instant::now() + SETTLE_TIMEOUT,
                    |_| presented_generation(&watch) == generation,
                )?;
                assert_eq!(
                    shared.viewed_image(),
                    Some((generation, (width, height))),
                    "复核扫描在 {} 处留在旧画面",
                    file_name(path)
                );
            }
            let sweep_cpu_hits = count(Counter::CpuCurrentHit) - sweep_cpu_hits_before;
            let sweep_gpu_hits = count(Counter::GpuCurrentHit) - sweep_gpu_hits_before;
            assert_eq!(
                count(Counter::CpuCacheMiss),
                sweep_misses_before,
                "30 个生成的夹具必须全部在长按阶段解码过一次"
            );
            assert_eq!(
                sweep_cpu_hits + sweep_gpu_hits,
                FIXTURES as u64,
                "复核扫描的 30 次翻页都必须由已有缓存服务，不得重新解码"
            );
            println!(
                "SWEEP fixtures={FIXTURES} cpu_hits={sweep_cpu_hits} gpu_hits={sweep_gpu_hits}"
            );

            let mut sorted = step_us.clone();
            sorted.sort_unstable();
            let mut service = worker_service;
            service.sort_unstable();
            let mut cold = flip_step_us(&flips, |flip| flip.pass == 1 && flip.direction == 1);
            cold.sort_unstable();
            Ok(FlipRunStats {
                step_p50_us: flip_percentile_us(&sorted, 50),
                step_p95_us: flip_percentile_us(&sorted, 95),
                cold_step_p50_us: flip_percentile_us(&cold, 50),
                decode_service_p50_us: flip_percentile_us(&service, 50),
            })
        })();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = render_thread
            .join()
            .map_err(|_| anyhow::anyhow!("翻图探针渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: 渲染线程与两个 Worker 已 join，HWND 仍由当前测试线程持有，WindowContext 尚未释放。
        unsafe {
            DestroyWindow(hwnd)?;
        }
        // 窗口类是进程级资源，正式程序每个进程只注册一次；两档配置共用同一测试进程，
        // 因此第一档收尾时注销它，第二档才能重新建窗。类名封装在 window 模块内。
        anyhow::ensure!(
            window::unregister_main_window_class()?,
            "注销主窗口类失败，下一档配置无法重新建窗"
        );
        println!("{}", shared.metrics_report());
        let stats = result?;
        render_result?;
        std::fs::remove_dir_all(&root)?;
        Ok(stats)
    }

    /// 连续快速翻图的吞吐探针。仓库已有 2 邻居投机预加载，但长按时每次按键重复都会取消它，
    /// 同一时刻只有一个解码在跑；在有界解码池与方向预读立项之前，先用本量具量出真实长按负载。
    ///
    /// 每档跑 3 趟"按住 → 松键 → 反向按住 → 松键"，输出四类 `PERF_METRIC` 行：
    /// `step_to_present`（排入选择到该图 Present 返回）、`superseded`（被后续按键顶替、从未上图的
    /// 次数与其可用服务窗口）、`decode_service`（Worker 服务一张图的耗时）、`release_to_present`
    /// （沿用正式 `KeyReleaseToPresent` 指标，松键到最终正确上图）。另附缓存命中、键盘节奏、
    /// 松键收尾与冷段落/分格式切片。30 张夹具下每个方向的第 30 次按键落在目录边界上，是真实
    /// 长按到头后的空操作，因此每段记录 29 次翻页、60 次按键。
    /// 只用自行生成的合成 JPEG/PNG 与真实 D3D11，不读取任何用户文件。
    #[test]
    #[ignore = "Release 连续长按翻图吞吐诊断，需要 HWND、D3D11 与仓库外 PIXSTRIDE_TEST_ROOT"]
    fn release_flip_throughput_profile() -> Result<()> {
        let full = flip_throughput_probe("1080p", 1920, 1080)?;
        let tiny = flip_throughput_probe("tiny", 64, 64)?;
        println!(
            "SENSITIVITY step_to_present_p50_us 1080p={} tiny={} | step_to_present_p95_us 1080p={} tiny={} | cold_forward_p50_us 1080p={} tiny={} | decode_service_p50_us 1080p={} tiny={}",
            full.step_p50_us,
            tiny.step_p50_us,
            full.step_p95_us,
            tiny.step_p95_us,
            full.cold_step_p50_us,
            tiny.cold_step_p50_us,
            full.decode_service_p50_us,
            tiny.decode_service_p50_us
        );
        // 缓存被命中时两档的 step_to_present 中位数几乎相同，这不是量具失效：真正把两档分开的是
        // 首次向右那段的冷解码。灵敏度断言因此盯住冷段落与 Worker 服务时间两个口径。
        assert!(
            full.decode_service_p50_us > tiny.decode_service_p50_us.saturating_mul(2),
            "1920×1080 与 64×64 的解码服务时间没有拉开，说明本量具测的不是翻图工作量"
        );
        assert!(
            full.cold_step_p50_us > tiny.cold_step_p50_us.saturating_mul(2),
            "冷段落里 1920×1080 与 64×64 的翻图耗时没有拉开，说明本量具测的不是翻图工作量"
        );
        Ok(())
    }

    /// 把一条延迟样本归到对应档位。写成独立函数而不是闭包：闭包会在整轮循环里持续可变借用
    /// `buckets`，与同一轮里按档读取的不可变借用直接冲突。
    fn push_bucket(buckets: &mut Vec<(&'static str, Vec<u64>)>, bucket: &'static str, value: u64) {
        if let Some(entry) = buckets.iter_mut().find(|(name, _)| *name == bucket) {
            entry.1.push(value);
        } else {
            buckets.push((bucket, vec![value]));
        }
    }

    /// 视口输入观察循环：忙等推进窗口消息、Loader 回信与 GPU 探测答复，直到 `Metric::Present`
    /// 的样本数超过基线，返回投递到观察到的 Present 之间的微秒数。
    ///
    /// 忙等优先的理由与 `pump_flip` 相同：`WaitForSingleObject` 的超时粒度约 15.6 ms，用它等
    /// 会把几百微秒的读数整体抬高一个量级。窗口消息在本循环里一并抽干并走正式
    /// `process_window_action`——键与菜单动作只投递不抽取等于自造一条不成立的通路。
    /// 超时报错自带现场：光说"没等到"分不出"渲染线程卡住""窗口被外部最小化"和"这条动作根本没
    /// 发布视口变更"，三者的处置完全不同。
    fn pump_input_present(
        context: &mut super::WindowContext,
        loader: &crate::image::worker::ImageLoader,
        hwnd: windows::Win32::Foundation::HWND,
        baseline: usize,
        started: Instant,
        limit: Duration,
        label: &str,
    ) -> Result<u64> {
        use crate::diagnostics::Metric;
        use windows::Win32::{
            System::Threading::WaitForSingleObject,
            UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            },
        };
        // 借一份 Arc 出来，之后 `present_count` 与 `&mut context` 才能同时存在。
        let shared = Arc::clone(&context.shared);
        const SPIN_BUDGET: Duration = Duration::from_millis(200);
        const VISIBILITY_POLL: Duration = Duration::from_millis(20);
        let spin_until = started + SPIN_BUDGET;
        let deadline = Instant::now() + limit;
        let mut next_visibility_check = Instant::now();
        let present_count = || {
            shared
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sample_count(Metric::Present)
        };
        loop {
            if Instant::now() < spin_until {
                std::hint::spin_loop();
            } else {
                // SAFETY: 测试线程持有 ImageLoader，ready 事件在 loader join 之后才关闭；1 ms 超时只用于观察节奏。
                unsafe {
                    let _ = WaitForSingleObject(loader.ready_handle(), 1);
                }
            }
            if Instant::now() >= next_visibility_check {
                next_visibility_check = Instant::now() + VISIBILITY_POLL;
                restore_minimized_probe_window(hwnd);
            }
            let mut message = MSG::default();
            // SAFETY: 测试线程拥有 HWND 并独占其消息队列，只分发本线程取出的有效消息。
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                    super::process_window_action(context, loader, hwnd);
                }
            }
            super::process_loader_messages(context, loader, hwnd);
            super::process_gpu_probe_reply(context, loader, hwnd);
            if present_count() > baseline {
                // 记的是观察时刻，比渲染线程 Present 返回晚几微秒，与 `pump_flip` 同口径。
                return Ok(started.elapsed().as_micros() as u64);
            }
            if Instant::now() >= deadline {
                let metrics = shared
                    .metrics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let shown = metrics.counter(crate::diagnostics::Counter::ImageSelectionPresented);
                let hit_to_present =
                    metrics.sample_count(crate::diagnostics::Metric::CurrentGpuHitToPresent);
                drop(metrics);
                anyhow::bail!(
                    "{label} 档在 {} ms 内没有等到新的 Present：基线={baseline}、当前={}，\
                     已上图次数={shown}，GPU 命中上图样本={hit_to_present}，UI 侧当前代际={}，视口={:?}",
                    limit.as_millis(),
                    present_count(),
                    context.navigation.generation,
                    (
                        shared.current_snapshot().zoom,
                        shared.current_snapshot().pan
                    )
                );
            }
        }
    }

    /// 固定时长的静默观察窗：推进消息与回信但不看 `Present`，用于给下一档样本清出一个空闲基线。
    fn pump_input_quiet(
        context: &mut super::WindowContext,
        loader: &crate::image::worker::ImageLoader,
        hwnd: windows::Win32::Foundation::HWND,
        span: Duration,
    ) {
        use windows::Win32::{
            System::Threading::WaitForSingleObject,
            UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            },
        };
        let until = Instant::now() + span;
        while Instant::now() < until {
            // SAFETY: 同 `pump_input_present`；这里的 5 ms 等待只用于静默窗口，不参与延迟读数。
            unsafe {
                let _ = WaitForSingleObject(loader.ready_handle(), 5);
            }
            let mut message = MSG::default();
            // SAFETY: 测试线程拥有 HWND 并独占其消息队列，只分发本线程取出的有效消息。
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                    super::process_window_action(context, loader, hwnd);
                }
            }
            super::process_loader_messages(context, loader, hwnd);
            super::process_gpu_probe_reply(context, loader, hwnd);
        }
    }

    /// 滚轮缩放、拖拽平移与复位键的分档输入延迟探针（goal5 W1）。
    ///
    /// 上一轮（goal4 T4）为同一件事写过两版都没入库，死因见 `t4-performance/TICKET-*.md` 第四节：
    /// 起跑判据等 `Metric::Present` 的样本数，于是图还没解出来就在空画布上量重绘（那份 metrics
    /// 里 `图片目录扫描 n=0`、`last successful image Present generation=0`），收尾又卡在
    /// `loader.join()`。本版按 ticket 写明的修法做，三处硬差别：
    /// ① 起跑等 `presented_generation(shared)` 追上刚发起的代际，并把"解码确实发生过"
    ///    （目录扫描、整图解码样本非零，`ImageSelectionPresented >= 1`）作为**前置断言**；
    /// ② 收尾照 `release_flip_throughput_profile` 的 `request_shutdown → render join → loader.join`
    ///    顺序，那时图片确实上过屏；
    /// ③ 每个样本必须自己把视口改掉（缩放比、pan 或视图模式），否则当场报错——"等到一个
    ///    Present"不等于"量到了这条输入的效果"。
    ///
    /// 另配 `control_idle` 对照档：未按下时发的 `WM_MOUSEMOVE` 不改视口，断言它在静默窗口内
    /// **没有**换来任何新 Present。这一档否证的是"环境本来就在持续出帧，所以等待形同虚设"——
    /// 若真在持续出帧，四档延迟数字全都失去意义，必须先看见它。
    ///
    /// 口径：本探针量的是**应用侧墙钟**（投递 → UI 线程观察到 `Present` 样本增加），
    /// 不是 input-to-photon，也不能与 `upload_present_us` 那类跨线程重叠区段相加。
    /// 只用自行生成的合成 PNG 与真实 D3D11，不读取任何用户文件。
    #[test]
    #[ignore = "Release 滚轮/拖拽/复位键到 Present 的分档延迟诊断，需要 HWND、D3D11 与仓库外 PIXSTRIDE_TEST_ROOT"]
    fn release_input_to_present_profile() -> Result<()> {
        use crate::{
            diagnostics::{Counter, Metric},
            image::{ImageBudget, worker::ImageLoader},
            window,
        };
        use windows::Win32::{
            Foundation::{LPARAM, POINT, WPARAM},
            Graphics::Gdi::ClientToScreen,
            UI::{
                Input::KeyboardAndMouse::VK_0,
                WindowsAndMessaging::{
                    DestroyWindow, SendMessageW, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
                    WM_MOUSEMOVE, WM_MOUSEWHEEL,
                },
            },
        };

        const ROUNDS: usize = 5;
        const SAMPLES: usize = 20;
        const CONTROL_SAMPLES: usize = 10;
        const FRAME_LIMIT: Duration = Duration::from_millis(2_000);
        const SETTLE: Duration = Duration::from_millis(60);
        const CONTROL_WINDOW: Duration = Duration::from_millis(120);
        const WHEEL_NOTCH: i16 = 120;
        const PAN_STEP: i32 = 18;

        let root = crate::large::stream::tests::root("input-latency");
        let path = root.join("frame.png");
        crate::large::stream::tests::generate(&path, 1920, 1080)?;

        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = window_context(Arc::clone(&shared));
        let hwnd = window::create_main_window(&mut context)?;
        window::show_main_window(hwnd);
        let render_shared = Arc::clone(&shared);
        let raw_hwnd = hwnd.0 as isize;
        let render_thread =
            std::thread::spawn(move || crate::renderer::render_thread(raw_hwnd, render_shared));

        let count = |counter| {
            shared
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .counter(counter)
        };
        let presents = || {
            shared
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sample_count(Metric::Present)
        };
        let scans = || {
            shared
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sample_count(Metric::DirectoryScan)
        };
        let decodes = || {
            shared
                .metrics
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sample_count(Metric::ImageDecodeTotal)
        };
        fn packed(x: i32, y: i32) -> LPARAM {
            LPARAM((u32::from(x as i16 as u16) | (u32::from(y as i16 as u16) << 16)) as isize)
        }
        fn send(hwnd: windows::Win32::Foundation::HWND, msg: u32, w: usize, l: LPARAM) {
            // SAFETY: 测试只向本线程创建且仍存活的 HWND 同步发送值类型消息，不传递外部指针。
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(l)) };
        }

        let mut buckets: Vec<(&'static str, Vec<u64>)> = Vec::new();
        let mut extra_frames = 0usize;
        let mut control_frames = 0usize;
        let result = (|| -> Result<()> {
            // === 起跑判据：这张图必须真的解出来并上过屏 ===
            super::request_open(&mut context, &loader, hwnd, path.clone())?;
            let opened = context.navigation.generation;
            let watch = Arc::clone(&shared);
            pump(&mut context, &loader, hwnd, || {
                presented_generation(&watch) == opened
            })?;
            assert!(
                count(Counter::ImageSelectionPresented) >= 1,
                "起跑判据不成立：这张图一次都没上过屏，后面量到的只会是空画布重绘"
            );
            assert!(
                scans() >= 1 && decodes() >= 1,
                "解码段计数为零（目录扫描 {}、整图解码 {}），说明样本图没走过解码，档位读数与真实翻图无关",
                scans(),
                decodes()
            );
            assert_eq!(count(Counter::ImageDecodeFailed), 0, "合成夹具不得解码失败");
            assert_eq!(count(Counter::ImageLoadFailed), 0, "合成夹具不得读取失败");

            // 滚轮消息的 lParam 是屏幕坐标（窗口过程自己 ScreenToClient），这里取客户区中心。
            let mut cursor = POINT { x: 350, y: 250 };
            // SAFETY: 有效 HWND 与栈上 POINT，转换不会移动真实鼠标。
            assert!(unsafe { ClientToScreen(hwnd, &mut cursor) }.as_bool());
            let wheel_wparam = |delta: i16| ((delta as u16) as usize) << 16;
            let snapshot = || shared.current_snapshot();

            for round in 1..=ROUNDS {
                let round_start = snapshot();
                // --- 档 1/2：滚轮缩进与缩出成对出现，缩放比因此贴在 1.0 附近，不会顶到上下限 ---
                let mut pair = Vec::with_capacity(SAMPLES * 2);
                for _ in 0..SAMPLES {
                    for (bucket, delta) in [("wheel_in", WHEEL_NOTCH), ("wheel_out", -WHEEL_NOTCH)]
                    {
                        let before = snapshot();
                        let baseline = presents();
                        let started = Instant::now();
                        send(
                            hwnd,
                            WM_MOUSEWHEEL,
                            wheel_wparam(delta),
                            packed(cursor.x, cursor.y),
                        );
                        let elapsed = pump_input_present(
                            &mut context,
                            &loader,
                            hwnd,
                            baseline,
                            started,
                            FRAME_LIMIT,
                            bucket,
                        )?;
                        let after = snapshot();
                        // 判据按**档位名**而不是 delta：两处标签与增量若被调换，按 delta 判
                        // 永远自洽，样本只会安静地挂到错误的档位上。
                        let grew = after.zoom > before.zoom;
                        assert_eq!(
                            grew,
                            bucket == "wheel_in",
                            "{bucket} 档这一步的缩放比方向不对（{} → {}），标签与真实动作不一致",
                            before.zoom,
                            after.zoom
                        );
                        // 静默窗口里再来的帧都属于同一次输入的余波，计成额外帧而不是样本。
                        let seen = presents();
                        pump_input_quiet(&mut context, &loader, hwnd, SETTLE);
                        extra_frames += presents().saturating_sub(seen);
                        pair.push((bucket, elapsed));
                    }
                }
                for (bucket, value) in pair {
                    push_bucket(&mut buckets, bucket, value);
                }

                // --- 档 3：拖拽平移。按下 → 左右交替移动 → 松键，位移必须真的落到 pan 上 ---
                send(hwnd, WM_LBUTTONDOWN, 1, packed(350, 250));
                pump_input_quiet(&mut context, &loader, hwnd, SETTLE);
                for step in 0..SAMPLES {
                    // 左右交替：位移成对抵消，pan 不会一路漂到上限，样本因此可比。
                    let x = if step % 2 == 0 { 350 + PAN_STEP } else { 350 };
                    let before = snapshot();
                    let baseline = presents();
                    let started = Instant::now();
                    send(hwnd, WM_MOUSEMOVE, 1, packed(x, 250));
                    let elapsed = pump_input_present(
                        &mut context,
                        &loader,
                        hwnd,
                        baseline,
                        started,
                        FRAME_LIMIT,
                        "pan_drag",
                    )?;
                    let after = snapshot();
                    assert!(
                        after.pan != before.pan,
                        "pan_drag 档这一步没有改变平移量（{:?} → {:?}），说明拖拽通路没接上",
                        before.pan,
                        after.pan
                    );
                    let seen = presents();
                    pump_input_quiet(&mut context, &loader, hwnd, SETTLE);
                    extra_frames += presents().saturating_sub(seen);
                    push_bucket(&mut buckets, "pan_drag", elapsed);
                }
                send(hwnd, WM_LBUTTONUP, 0, packed(350, 250));
                pump_input_quiet(&mut context, &loader, hwnd, SETTLE);

                // --- 档 4：复位键 0（键盘路径：窗口过程 → WindowAction → process_window_action）---
                for _ in 0..SAMPLES {
                    // 先滚轮放大一档（不计读数）把视口推离恒等，否则按 0 是无操作、读数没有对象。
                    send(
                        hwnd,
                        WM_MOUSEWHEEL,
                        wheel_wparam(WHEEL_NOTCH),
                        packed(cursor.x, cursor.y),
                    );
                    pump_input_quiet(&mut context, &loader, hwnd, SETTLE);
                    let before = snapshot();
                    assert!(
                        before.zoom > 1.0 || before.pan != (0.0, 0.0),
                        "复位档的前置不成立：按 0 之前视口已经恒等，复位与否都看不出区别"
                    );
                    let baseline = presents();
                    let started = Instant::now();
                    // SAFETY: 只向自有 HWND 同步发送键盘消息，wParam 是真实虚拟键码，
                    // lParam 仅被窗口过程按位读取，不会被当成指针解引用。
                    unsafe {
                        SendMessageW(
                            hwnd,
                            WM_KEYDOWN,
                            Some(WPARAM(usize::from(VK_0.0))),
                            Some(LPARAM(1)),
                        );
                    }
                    super::process_window_action(&mut context, &loader, hwnd);
                    let elapsed = pump_input_present(
                        &mut context,
                        &loader,
                        hwnd,
                        baseline,
                        started,
                        FRAME_LIMIT,
                        "key_reset",
                    )?;
                    let after = snapshot();
                    assert!(
                        (after.zoom - 1.0).abs() < f64::EPSILON && after.pan == (0.0, 0.0),
                        "key_reset 档之后视口没有回到恒等（zoom={} pan={:?}），说明这条读数量的是别的键",
                        after.zoom,
                        after.pan
                    );
                    let seen = presents();
                    pump_input_quiet(&mut context, &loader, hwnd, SETTLE);
                    extra_frames += presents().saturating_sub(seen);
                    push_bucket(&mut buckets, "key_reset", elapsed);
                }

                // --- 对照档：不改视口的消息必须在静默窗口里换不到任何新 Present ---
                for _ in 0..CONTROL_SAMPLES {
                    let baseline = presents();
                    send(hwnd, WM_MOUSEMOVE, 0, packed(300, 200));
                    pump_input_quiet(&mut context, &loader, hwnd, CONTROL_WINDOW);
                    control_frames += presents().saturating_sub(baseline);
                }

                for (bucket, values) in &buckets {
                    let round_values: Vec<u64> =
                        values.iter().rev().take(SAMPLES).copied().collect();
                    let mut sorted = round_values;
                    sorted.sort_unstable();
                    println!(
                        "INPUT_ROUND round={round} bucket={bucket} n={} p50_us={} max_us={}",
                        sorted.len(),
                        flip_percentile_us(&sorted, 50),
                        sorted.last().copied().unwrap_or(0),
                    );
                }
                let back = snapshot();
                assert!(
                    (back.zoom - round_start.zoom).abs() < 0.05 && back.pan == round_start.pan,
                    "第 {round} 轮结束时视口没有回到轮初状态（zoom {} → {}，pan {:?} → {:?}），\
                     说明某一档的输入没有真正生效",
                    round_start.zoom,
                    back.zoom,
                    round_start.pan,
                    back.pan
                );
            }

            // === 汇总与有牙的收尾断言 ===
            assert_eq!(
                control_frames, 0,
                "对照档在静默窗口里收到 {control_frames} 次额外 Present，说明空闲时也在持续出帧，\
                 那么每个样本等到的第一个 Present 就可能不属于自己，四档读数全部不成立"
            );
            // `extra_frames` 是"一次输入换来多于一个 Present"的次数。实测 release 为 0、debug 为 1
            // （debug 下有一轮在静默窗口里多出一帧），所以给有界判据而不是恒等于零：
            // 要否证的是"持续出帧"，那会迅速突破上界；同一件事由对照档管得更死。
            assert!(
                extra_frames <= ROUNDS * SAMPLES / 4,
                "静默窗口里累计到 {extra_frames} 次余波帧，超过每档四分之一的容忍，\
                 说明一次输入普遍换来多帧，样本归属不再可信"
            );
            let expected = (ROUNDS * SAMPLES) as u64;
            for (bucket, values) in &buckets {
                assert_eq!(
                    values.len() as u64,
                    expected,
                    "{bucket} 档样本数与 ROUNDS*SAMPLES 不符，量具有静默丢弃"
                );
                assert!(
                    values.iter().all(|value| *value > 0),
                    "{bucket} 档出现 0 µs 样本，说明基线取晚了"
                );
            }
            Ok(())
        })();

        shared.request_shutdown();
        loader.request_stop();
        let render_result = render_thread
            .join()
            .map_err(|_| anyhow::anyhow!("输入延迟探针渲染线程 panic"))?;
        loader.join()?;
        // SAFETY: 渲染线程与 Loader 已 join，HWND 仍由当前测试线程持有，WindowContext 尚未释放。
        unsafe { DestroyWindow(hwnd)? };

        for (bucket, values) in &buckets {
            let mut sorted = values.clone();
            sorted.sort_unstable();
            println!(
                "PERF_METRIC name=input_{bucket} n={} min_us={} p50_us={} p95_us={} max_us={} rounds={ROUNDS} per_round={SAMPLES} settle_ms={} extra_frames={extra_frames}",
                sorted.len(),
                sorted.first().copied().unwrap_or(0),
                flip_percentile_us(&sorted, 50),
                flip_percentile_us(&sorted, 95),
                sorted.last().copied().unwrap_or(0),
                SETTLE.as_millis(),
            );
        }
        println!(
            "INPUT_CONTROL idle_present_frames={control_frames} window_ms={}",
            CONTROL_WINDOW.as_millis()
        );
        println!("{}", shared.metrics_report());
        result?;
        render_result?;
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// C4 已发布缓存的真实 Viewer 路径；路径由本地环境传入，不触碰源图片内容。
    #[test]
    #[ignore = "C4 真实缓存 Viewer 验证，需要明确批准"]
    fn real_large_viewer_probe() -> Result<()> {
        use crate::{
            diagnostics::Metric,
            image::{ImageBudget, worker::ImageLoader},
        };
        anyhow::ensure!(
            std::env::var("PIXSTRIDE_APPROVED_LARGE_CACHE").as_deref() == Ok("1"),
            "缺少真实大图测试批准"
        );
        let source = std::env::var_os("PIXSTRIDE_STRESS_IMAGE")
            .map(std::path::PathBuf::from)
            .context("设置 PIXSTRIDE_STRESS_IMAGE")?;
        crate::large::cache::ensure_local(&source)?;
        let (shared, _event) = test_shared()?;
        let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
        shared.set_ui_ready_event(loader.ready_handle());
        let mut context = Box::new(super::WindowContext {
            shared: Arc::clone(&shared),
            close_started: false,
            drag_position: None,
            fullscreen: Default::default(),
            preferences: Default::default(),
            reader: Default::default(),
            input: Default::default(),
            info_window: None,
            notices: Default::default(),
            alert: None,
            action: None,
            navigation: super::UiNavigation::default(),
        });
        let hwnd = crate::window::create_main_window(&mut context)?;
        crate::window::show_main_window(hwnd);
        let rs = Arc::clone(&shared);
        let raw = hwnd.0 as isize;
        let thread = std::thread::spawn(move || crate::renderer::render_thread(raw, rs));
        let n = |m| shared.metrics.lock().unwrap().sample_count(m);
        let result = (|| -> Result<()> {
            // C3 已验证路由；真实样本诊断直接发布大图请求，避免扫描私人目录或预加载其他私人图片。
            context.navigation.generation = 1;
            context.navigation.current_path = Some(source.clone());
            shared.set_image_generation(1);
            shared.request_large(crate::large::worker::Request {
                page: None,
                generation: 1,
                path: source,
                started: Instant::now(),
                settings: Default::default(),
            });
            pump(&mut context, &loader, hwnd, || n(Metric::LargePreview) > 0)?;
            pump(&mut context, &loader, hwnd, || n(Metric::TileViewport) > 0)?;
            let before = n(Metric::TileViewport);
            shared.set_view_mode(super::ViewMode::NativePixels);
            pump(&mut context, &loader, hwnd, || {
                n(Metric::TileViewport) > before
            })?;
            let mut previous = (0.0, 0.0);
            for _ in 0..2 {
                for y in [-15500.0, -7750.0, 0.0, 7750.0, 15500.0] {
                    for x in [-23300.0, -11650.0, 0.0, 11650.0, 23300.0] {
                        let before = n(Metric::TileViewport);
                        shared.pan_by(x - previous.0, y - previous.1);
                        previous = (x, y);
                        pump(&mut context, &loader, hwnd, || {
                            n(Metric::TileViewport) > before
                        })?;
                    }
                }
            }
            let before = n(Metric::TileViewport);
            shared.set_view_mode(super::ViewMode::Fit);
            pump(&mut context, &loader, hwnd, || {
                n(Metric::TileViewport) > before
            })?;
            // GPU 完成且窗口不变时，不得由 Tile Worker 不断请求重绘。
            let presents = n(Metric::Present);
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                // SAFETY: 测试持有 ready event；短等待仅观察空闲，不替代正式事件驱动循环。
                unsafe {
                    WaitForSingleObject(loader.ready_handle(), 25);
                }
            }
            assert_eq!(n(Metric::Present), presents, "静止后不应持续 Present");
            Ok(())
        })();
        let shutdown = Instant::now();
        shared.request_shutdown();
        loader.request_stop();
        let render_result = thread.join().map_err(|_| anyhow::anyhow!("Render panic"))?;
        loader.join()?;
        // SAFETY: 当前测试线程拥有 HWND，所有渲染资源使用者已退出，上下文仍然有效。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd)?;
        }
        println!("REAL viewer shutdown_us={}", shutdown.elapsed().as_micros());
        println!("{}", shared.metrics_report());
        result?;
        render_result?;
        Ok(())
    }
}
