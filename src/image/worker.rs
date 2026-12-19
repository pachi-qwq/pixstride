//! 主线程之外分别处理图片解码与文件身份校验。阅读双页时，身份线程还会并行解码副页。

use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{CreateEventW, SetEvent},
};

use crate::{
    app::{ResolvedSelection, Shared},
    diagnostics::{Counter, ImageTaskTrace, Metric},
};

use super::{
    BudgetRejection, ComMta, DecodeCancelled, DecodedImage, ImageBudget, SourceIdentity,
    archive::{ArchiveReader, StagedPage},
    cache::CpuCache,
    check_decode_current, decode_wic_reserved,
    navigation::{FolderDirection, ImageDirectory, SortOrder, folder_image},
};

const PRELOAD_IDLE_DELAY: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub(crate) enum LoaderMessage {
    IdentityResolved {
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        preloads: Vec<PathBuf>,
        result: std::result::Result<SourceIdentity, String>,
    },
    RawPreview {
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        image: Arc<DecodedImage>,
    },
    Current {
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        result: std::result::Result<(Arc<DecodedImage>, bool), String>,
        raw_mismatch: Option<super::raw::ExtensionMismatch>,
    },
    Large {
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
    },
    Directory {
        generation: u64,
        order: SortOrder,
        result: std::result::Result<ImageDirectory, String>,
    },
    Located {
        generation: u64,
        result: std::result::Result<LocatedImage, String>,
    },
    Preloaded {
        generation: u64,
        image: Arc<DecodedImage>,
    },
    /// 副页读取失败时仍通知 UI，由它保留主图单页并按一页翻动。
    SpreadPage {
        generation: u64,
        index: usize,
        companion: bool,
        image: Option<Arc<DecodedImage>>,
    },
    Fatal(String),
}

pub(crate) enum LocateImage {
    FirstInFolder(PathBuf, SortOrder),
    AdjacentFolder(PathBuf, FolderDirection, SortOrder),
    OpenArchive(PathBuf),
    ArchivePage(ArchiveReader, usize),
}

#[derive(Debug)]
pub(crate) enum LocatedImage {
    File(PathBuf),
    Archive {
        reader: ArchiveReader,
        index: usize,
        page: StagedPage,
    },
}

impl LocateImage {
    fn run(self, is_current: impl Fn() -> bool) -> Result<LocatedImage> {
        match self {
            Self::FirstInFolder(path, order) => {
                ImageDirectory::first_image_with_order(&path, order).map(LocatedImage::File)
            }
            Self::AdjacentFolder(path, direction, order) => folder_image(&path, direction, order)?
                .map(LocatedImage::File)
                .context("这个方向没有可浏览的图片文件夹"),
            Self::OpenArchive(path) => {
                Self::ArchivePage(ArchiveReader::open(&path, &is_current)?, 0).run(is_current)
            }
            Self::ArchivePage(reader, index) => {
                let page = reader.stage(index, is_current)?;
                Ok(LocatedImage::Archive {
                    reader,
                    index,
                    page,
                })
            }
        }
    }
}

#[derive(Clone)]
struct DecodeJob {
    selected: Option<SourceIdentity>,
    generation: u64,
    path: PathBuf,
    requested_at: Instant,
    queued_at: Instant,
    queued_behind_preload: bool,
    queued_behind_current: Option<u64>,
}

#[derive(Clone)]
struct IdentityJob {
    page_index: u32,
    generation: u64,
    path: PathBuf,
    requested_at: Instant,
    preloads: Vec<PathBuf>,
}

/// 压缩包成员只携带索引，直到后台线程实际取出任务才解压。
pub(crate) enum PageSource {
    File(PathBuf),
    Archive(ArchiveReader, usize),
}

impl PageSource {
    fn prepare(self, leases: &mut Vec<StagedPage>, current: impl Fn() -> bool) -> Result<PathBuf> {
        match self {
            Self::File(path) => Ok(path),
            Self::Archive(reader, page) => {
                let lease = reader.stage(page, current)?;
                let path = lease.path().to_owned();
                leases.push(lease);
                Ok(path)
            }
        }
    }
}

struct SpreadJob {
    generation: u64,
    companion: Option<(usize, PageSource)>,
    preloads: Vec<(usize, PageSource)>,
}

enum IdentityWork {
    Check(IdentityJob),
    Spread(SpreadJob),
}

#[derive(Default)]
struct IdentityState {
    generation: u64,
    current: Option<IdentityJob>,
    spread: Option<SpreadJob>,
    stopping: bool,
}

struct IdentityControl {
    state: Mutex<IdentityState>,
    changed: Condvar,
}

impl IdentityControl {
    fn lock(&self) -> MutexGuard<'_, IdentityState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next(&self) -> Option<IdentityWork> {
        let mut state = self.lock();
        loop {
            if state.stopping {
                return None;
            }
            if let Some(job) = state.current.take() {
                return Some(IdentityWork::Check(job));
            }
            if let Some(job) = state.spread.take() {
                return Some(IdentityWork::Spread(job));
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        let state = self.lock();
        !state.stopping && state.generation == generation
    }

    fn spread_is_current(&self, generation: u64) -> bool {
        let state = self.lock();
        // 此线程是唯一消费者。槽中另有请求表示当前批次已被替换，包括同页切换布局。
        !state.stopping && state.generation == generation && state.spread.is_none()
    }

    fn queue_spread(&self, mut batch: SpreadJob) {
        let mut state = self.lock();
        if state.stopping || batch.generation != state.generation {
            return;
        }
        batch.preloads.truncate(2);
        state.spread = Some(batch);
        self.changed.notify_one();
    }
}

#[derive(Clone)]
struct ScanJob {
    generation: u64,
    directory: PathBuf,
    current: PathBuf,
    order: SortOrder,
}

#[derive(Default)]
struct WorkState {
    generation: u64,
    progress_floor: Option<u64>,
    selection_pending: bool,
    preload_running: bool,
    active_current_generation: Option<u64>,
    current: Option<DecodeJob>,
    scan: Option<ScanJob>,
    locate: Option<(u64, LocateImage)>,
    preloads: VecDeque<DecodeJob>,
    preload_not_before: Option<Instant>,
    stopping: bool,
    #[cfg(test)]
    test_gate: Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>,
    #[cfg(test)]
    test_copy_delay: Duration,
    #[cfg(test)]
    test_copy_gate: Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>,
}

struct WorkerControl {
    state: Mutex<WorkState>,
    changed: Condvar,
}

impl WorkerControl {
    // 身份校验、扫描和预加载仍只处理最新选择；只有当前图片解码可在同方向长按区间内完成。
    fn can_finish_current(&self, generation: u64) -> bool {
        let state = self.lock();
        !state.stopping
            && generation <= state.generation
            && (generation == state.generation
                || state
                    .progress_floor
                    .is_some_and(|floor| generation >= floor))
    }

    fn lock(&self) -> MutexGuard<'_, WorkState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next(&self) -> Option<Work> {
        let mut state = self.lock();
        loop {
            if state.stopping {
                return None;
            }
            #[cfg(test)]
            if let Some((started, release)) = state.test_gate.take() {
                return Some(Work::TestGate(started, release));
            }
            if let Some((generation, request)) = state.locate.take() {
                if generation == state.generation {
                    return Some(Work::Locate(generation, request));
                }
            }
            if let Some(job) = state.current.take() {
                state.active_current_generation = Some(job.generation);
                return Some(Work::Current(job));
            }
            // 身份校验和 GPU 探测尚未结束时，保留 Worker 给当前选择，避免先进入大目录扫描或旧预加载。
            if state.selection_pending {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            if let Some(job) = state.scan.take() {
                if job.generation == state.generation {
                    return Some(Work::Scan(job));
                }
            }
            while state
                .preloads
                .front()
                .is_some_and(|job| job.generation != state.generation)
            {
                state.preloads.pop_front();
            }
            if !state.preloads.is_empty() {
                let remaining = state
                    .preload_not_before
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_default();
                if remaining.is_zero() {
                    let job = state.preloads.pop_front();
                    state.preload_running = job.is_some();
                    if state.preloads.is_empty() {
                        state.preload_not_before = None;
                    }
                    return job.map(Work::Preload);
                }
                state = self
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
                continue;
            }
            state.preload_not_before = None;
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        let state = self.lock();
        !state.stopping && state.generation == generation
    }
}

enum Work {
    Current(DecodeJob),
    Scan(ScanJob),
    Locate(u64, LocateImage),
    Preload(DecodeJob),
    #[cfg(test)]
    TestGate(mpsc::SyncSender<()>, mpsc::Receiver<()>),
}

/// 管理一个身份线程、一个 WIC 线程、最新请求和三个 UI 等待句柄。
pub(crate) struct ImageLoader {
    control: Arc<WorkerControl>,
    identity_control: Arc<IdentityControl>,
    messages: Receiver<LoaderMessage>,
    ready_event: HANDLE,
    completed_event: HANDLE,
    identity_completed_event: HANDLE,
    thread: Option<JoinHandle<()>>,
    identity_thread: Option<JoinHandle<()>>,
    detached_for_process_exit: bool,
    animation: Option<super::animation::AnimationWorker>,
}

impl ImageLoader {
    /// 只用于验证：让解码线程停在有期限的闸门，身份校验和 GPU 命中必须仍可完成。
    #[cfg(test)]
    pub(crate) fn hold_decode_for_test(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::channel();
        self.control.lock().test_gate = Some((started_tx, release_rx));
        self.control.changed.notify_one();
        (started_rx, release_tx)
    }

    #[cfg(test)]
    pub(crate) fn decode_queued_for_test(&self, generation: u64) -> bool {
        self.control
            .lock()
            .current
            .as_ref()
            .is_some_and(|job| job.generation == generation)
    }

    /// 仅用于回归：暂停已进入 CopyPixels 的当前请求，验证旧结果完成前发生的新 UI 意图。
    #[cfg(test)]
    pub(crate) fn hold_copy_for_test(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::channel();
        self.control.lock().test_copy_gate = Some((started_tx, release_rx));
        (started_rx, release_tx)
    }
    pub(crate) fn start(budget: ImageBudget, shared: Arc<Shared>) -> Result<Self> {
        let cpu = super::memory::CpuMemory::new(budget.cpu_cache_bytes);
        // 两个 MTA 各用自己的 WIC Factory，只共享缓存和像素额度。持锁期间不读盘、不解码。
        let cache = Arc::new(Mutex::new(CpuCache::with_pool(
            budget.cpu_cache_bytes,
            cpu.clone(),
        )));
        let decode_cache = Arc::clone(&cache);
        // SAFETY: 无名称 auto-reset event 仅由 UI 持有，worker 每次向 channel 写结果后置位。
        let ready_event = unsafe { CreateEventW(None, false, false, None) }
            .context("创建解码结果通知事件失败")?;
        // SAFETY: 无名称 manual-reset event 在 worker 退出时置位；UI 在 join 之后关闭句柄。
        let completed_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(event) => event,
            Err(error) => {
                // SAFETY: 第一个事件当前只有 start 函数持有，线程尚未启动。
                unsafe {
                    let _ = CloseHandle(ready_event);
                }
                return Err(error).context("创建解码线程完成事件失败");
            }
        };
        // SAFETY: 独立的 manual-reset event 只表示身份校验线程结束，UI 在线程 join 或进程退出前保留句柄。
        let identity_completed_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(event) => event,
            Err(error) => {
                // SAFETY: 两个已创建事件仍由 start 函数独占，尚未启动任何线程。
                unsafe {
                    let _ = CloseHandle(ready_event);
                    let _ = CloseHandle(completed_event);
                }
                return Err(error).context("创建文件身份线程完成事件失败");
            }
        };
        let control = Arc::new(WorkerControl {
            state: Mutex::new(WorkState::default()),
            changed: Condvar::new(),
        });
        let identity_control = Arc::new(IdentityControl {
            state: Mutex::new(IdentityState::default()),
            changed: Condvar::new(),
        });
        let (sender, messages) = mpsc::channel();
        let thread_control = Arc::clone(&control);
        let decode_sender = sender.clone();
        let decode_shared = Arc::clone(&shared);
        let ready_value = ready_event.0 as isize;
        let completion_value = completed_event.0 as isize;
        let thread = match thread::Builder::new()
            .name("pixstride-wic-mta".to_owned())
            .spawn(move || {
                let _completion = CompletionSignal(completion_value);
                let apartment = ComMta::initialize();
                match apartment {
                    Ok(_apartment) => worker_loop(
                        &thread_control,
                        &decode_sender,
                        HANDLE(ready_value as _),
                        budget,
                        &decode_shared,
                        &decode_cache,
                    ),
                    Err(error) => send(
                        &decode_sender,
                        HANDLE(ready_value as _),
                        LoaderMessage::Fatal(format!("WIC 工作线程初始化失败：{error:#}")),
                    ),
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                // SAFETY: 线程未启动，两个事件句柄仍由当前函数独占。
                unsafe {
                    let _ = CloseHandle(ready_event);
                    let _ = CloseHandle(completed_event);
                    let _ = CloseHandle(identity_completed_event);
                }
                return Err(error).context("创建 WIC 解码线程失败");
            }
        };

        let identity_thread_control = Arc::clone(&identity_control);
        let identity_sender = sender.clone();
        let identity_ready_value = ready_event.0 as isize;
        let identity_completion_value = identity_completed_event.0 as isize;
        let identity_shared = Arc::clone(&shared);
        let identity_thread = match thread::Builder::new()
            .name("pixstride-file-identity".to_owned())
            .spawn(move || {
                let _completion = CompletionSignal(identity_completion_value);
                identity_loop(
                    &identity_thread_control,
                    &identity_sender,
                    HANDLE(identity_ready_value as _),
                    &identity_shared,
                    budget,
                    &cache,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                {
                    let mut state = control
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.stopping = true;
                    control.changed.notify_all();
                }
                let _ = thread.join();
                // SAFETY: WIC worker 已 join；身份线程未启动，所有三个事件都不再被线程访问。
                unsafe {
                    let _ = CloseHandle(ready_event);
                    let _ = CloseHandle(completed_event);
                    let _ = CloseHandle(identity_completed_event);
                }
                return Err(error).context("创建文件身份校验线程失败");
            }
        };

        Ok(Self {
            control,
            identity_control,
            messages,
            ready_event,
            completed_event,
            identity_completed_event,
            thread: Some(thread),
            identity_thread: Some(identity_thread),
            detached_for_process_exit: false,
            animation: Some(super::animation::AnimationWorker::new(cpu)),
        })
    }

    /// 返回同一个惰性动画控制器；D1-b1 不从 UI 自动启动 Session。
    #[cfg(test)]
    pub(crate) fn animation(&mut self) -> &mut super::animation::AnimationWorker {
        self.animation.as_mut().expect("测试控制器未移交")
    }

    /// 将唯一控制器移交 Render Thread；共同 CPU 池由两侧的 Arc 保活。
    pub(crate) fn take_animation(&mut self) -> Option<super::animation::AnimationWorker> {
        self.animation.take()
    }

    pub(crate) fn ready_handle(&self) -> HANDLE {
        self.ready_event
    }

    pub(crate) fn completed_handle(&self) -> HANDLE {
        self.completed_event
    }

    /// 借出身份线程的完成事件；句柄仍归 ImageLoader 所有。
    pub(crate) fn identity_completed_handle(&self) -> HANDLE {
        self.identity_completed_event
    }

    pub(crate) fn try_receive(&self) -> Option<LoaderMessage> {
        self.messages.try_recv().ok()
    }

    pub(crate) fn request_open(
        &self,
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        order: SortOrder,
    ) {
        let directory = path.parent().unwrap_or_else(|| Path::new(".")).to_owned();
        let mut state = self.control.lock();
        state.generation = generation;
        state.selection_pending = true;
        state.current = None;
        state.scan = Some(ScanJob {
            generation,
            directory,
            current: path.clone(),
            order,
        });
        state.preloads.clear();
        state.preload_not_before = None;
        self.control.changed.notify_one();
        drop(state);
        self.request_identity(generation, path, requested_at, Vec::new(), None);
    }

    pub(crate) fn rescan(&self, generation: u64, current: PathBuf, order: SortOrder) {
        let Some(directory) = current.parent().map(Path::to_owned) else {
            return;
        };
        let mut state = self.control.lock();
        if !state.stopping && state.generation == generation {
            state.scan = Some(ScanJob {
                generation,
                directory,
                current,
                order,
            });
            self.control.changed.notify_one();
        }
    }

    pub(crate) fn locate(&self, generation: u64, request: LocateImage) {
        {
            let mut state = self.control.lock();
            if state.stopping {
                return;
            }
            state.generation = generation;
            state.progress_floor = None;
            state.selection_pending = false;
            state.current = None;
            state.scan = None;
            state.preloads.clear();
            state.preload_not_before = None;
            state.locate = Some((generation, request));
            self.control.changed.notify_one();
        }
        let mut identity = self.identity_control.lock();
        identity.generation = generation;
        identity.current = None;
        identity.spread = None;
    }

    /// 替换待处理身份校验和预加载；同方向长按中的活动解码可按进度下界完成，不在调用线程读文件。
    pub(crate) fn request_identity(
        &self,
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        preloads: Vec<PathBuf>,
        progress_floor: Option<u64>,
    ) {
        self.request_page_identity(generation, path, requested_at, preloads, progress_floor, 0);
    }

    pub(crate) fn request_page_identity(
        &self,
        generation: u64,
        path: PathBuf,
        requested_at: Instant,
        preloads: Vec<PathBuf>,
        progress_floor: Option<u64>,
        page_index: u32,
    ) {
        // 文件选择变化严格取消旧动画；动画帧本身不递增文件 Generation。
        if let Some(animation) = &self.animation {
            animation.cancel();
        }
        {
            let mut decode = self.control.lock();
            if decode.stopping {
                return;
            }
            decode.generation = generation;
            decode.progress_floor = progress_floor;
            decode.selection_pending = true;
            decode.current = None;
            decode.locate = None;
            if decode
                .scan
                .as_ref()
                .is_some_and(|scan| scan.generation != generation)
            {
                decode.scan = None;
            }
            decode.preloads.clear();
            decode.preload_not_before = None;
            self.control.changed.notify_one();
        }
        let mut state = self.identity_control.lock();
        state.generation = generation;
        state.spread = None;
        state.current = Some(IdentityJob {
            page_index,
            generation,
            path,
            requested_at,
            preloads: preloads.into_iter().take(2).collect(),
        });
        self.identity_control.changed.notify_one();
    }

    /// 主图身份优先，随后并行载入副页和下一对开。空批次取消当前任务并释放后台页租约。
    pub(crate) fn request_spread(
        &self,
        generation: u64,
        companion: Option<(usize, PageSource)>,
        preloads: Vec<(usize, PageSource)>,
    ) {
        self.identity_control.queue_spread(SpreadJob {
            generation,
            companion,
            preloads,
        });
    }

    /// 松键或反向后禁止旧任务作为进度帧完成，最新目标及其单槽请求不受影响。
    pub(crate) fn end_navigation_progress(&self) {
        self.control.lock().progress_floor = None;
        self.control.changed.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn set_copy_delay_for_test(&self, delay: Duration) {
        self.control.lock().test_copy_delay = delay;
    }

    /// GPU 未命中后提交一次解码；调用者和 Worker 都必须使用同一选择代际。
    pub(crate) fn request_decode(&self, selection: ResolvedSelection) {
        crate::diagnostics::cold_start_mark("decode_queued");
        let mut state = self.control.lock();
        if state.stopping || state.generation != selection.generation {
            return;
        }
        state.selection_pending = false;
        state.generation = selection.generation;
        state.current = Some(DecodeJob {
            selected: Some(selection.identity),
            generation: selection.generation,
            path: selection.path,
            requested_at: selection.requested_at,
            queued_at: Instant::now(),
            queued_behind_preload: state.preload_running,
            queued_behind_current: state.active_current_generation,
        });
        if state
            .scan
            .as_ref()
            .is_some_and(|scan| scan.generation != selection.generation)
        {
            state.scan = None;
        }
        state.preloads = selection
            .preloads
            .into_iter()
            .take(2)
            .map(|path| DecodeJob {
                selected: None,
                generation: selection.generation,
                path,
                requested_at: selection.requested_at,
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            })
            .collect();
        state.preload_not_before =
            (!state.preloads.is_empty()).then(|| Instant::now() + PRELOAD_IDLE_DELAY);
        self.control.changed.notify_one();
    }

    pub(crate) fn request_preloads(&self, generation: u64, paths: Vec<PathBuf>) {
        let mut state = self.control.lock();
        if state.generation != generation || state.stopping {
            return;
        }
        state.selection_pending = false;
        state.preloads = paths
            .into_iter()
            .take(2)
            .map(|path| DecodeJob {
                selected: None,
                generation,
                path,
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            })
            .collect();
        state.preload_not_before =
            (!state.preloads.is_empty()).then(|| Instant::now() + PRELOAD_IDLE_DELAY);
        self.control.changed.notify_one();
    }

    /// P7 删除流专用：取消当前动画 Session（Worker 线程保留，可再启动新会话）。
    /// 会话持有的源文件句柄与 WIC 解码器由 Worker 在唤醒后的第一步锁外释放；
    /// 不能用 `shutdown`——那是进程级终态，删除失败后这张图还得能续播。
    pub(crate) fn cancel_animation(&self) {
        if let Some(animation) = &self.animation {
            animation.cancel();
        }
    }

    pub(crate) fn request_stop(&self) {
        if let Some(animation) = &self.animation {
            animation.shutdown();
        }
        let mut state = self.control.lock();
        state.stopping = true;
        state.current = None;
        state.scan = None;
        state.locate = None;
        state.preloads.clear();
        state.preload_not_before = None;
        self.control.changed.notify_all();
        let mut identity = self.identity_control.lock();
        identity.stopping = true;
        identity.current = None;
        identity.spread = None;
        self.identity_control.changed.notify_all();
    }

    /// 超过关闭等待期限后分离线程；进程即将退出，Windows 会回收其仍持有的句柄和资源。
    pub(crate) fn detach_for_process_exit(&mut self) {
        self.request_stop();
        // 丢弃 JoinHandle 会分离线程。不能在 WIC 调用仍运行时关闭它可能使用的通知句柄。
        self.thread.take();
        self.identity_thread.take();
        self.detached_for_process_exit = true;
    }

    pub(crate) fn join(&mut self) -> Result<()> {
        // 不在 UI 上等待不可抢占的动画 WIC；未完成线程由其 Arc 状态继续拥有资源。
        if let Some(animation) = &mut self.animation {
            animation.try_join()?;
        }
        let decode = self.thread.take().map(JoinHandle::join);
        let identity = self.identity_thread.take().map(JoinHandle::join);
        let decode_error = decode.is_some_and(|result| result.is_err());
        let identity_error = identity.is_some_and(|result| result.is_err());
        match (decode_error, identity_error) {
            (false, false) => Ok(()),
            (true, true) => Err(anyhow::anyhow!("WIC 解码线程和文件身份线程发生 panic")),
            (true, false) => Err(anyhow::anyhow!("WIC 解码线程发生未处理的 panic")),
            (false, true) => Err(anyhow::anyhow!("文件身份校验线程发生未处理的 panic")),
        }
    }
}

impl Drop for ImageLoader {
    fn drop(&mut self) {
        if self.detached_for_process_exit {
            return;
        }
        self.request_stop();
        let _ = self.join();
        // SAFETY: Drop 先停止并 join 两个 worker；它们和渲染线程都不再使用三个 UI 持有的事件句柄。
        unsafe {
            let _ = CloseHandle(self.ready_event);
            let _ = CloseHandle(self.completed_event);
            let _ = CloseHandle(self.identity_completed_event);
        }
    }
}

struct CompletionSignal(isize);

impl Drop for CompletionSignal {
    fn drop(&mut self) {
        // SAFETY: UI 直到 worker join 后才关闭完成事件；此 guard 仅在线程退出时置位。
        let _ = unsafe { SetEvent(HANDLE(self.0 as _)) };
    }
}

fn worker_loop(
    control: &WorkerControl,
    sender: &mpsc::Sender<LoaderMessage>,
    ready: HANDLE,
    budget: ImageBudget,
    shared: &Shared,
    cache: &Mutex<CpuCache>,
) {
    while let Some(work) = control.next() {
        match work {
            #[cfg(test)]
            Work::TestGate(started, release) => {
                let _ = started.send(());
                let _ = release.recv_timeout(Duration::from_secs(5));
            }
            Work::Current(job) => {
                crate::diagnostics::cold_start_mark("decode_started");
                if super::raw::is_camera_path(&job.path) {
                    let current = || {
                        control.is_current(job.generation)
                            && shared.is_image_generation_current(job.generation)
                    };
                    if let Ok(Some(image)) = raw_preview(&job.path, cache, budget, current) {
                        send(
                            sender,
                            ready,
                            LoaderMessage::RawPreview {
                                generation: job.generation,
                                path: job.path.clone(),
                                requested_at: job.requested_at,
                                image: Arc::new(image),
                            },
                        );
                    }
                }
                let result = service_image_job(cache, &job, control, budget, shared, true);
                crate::diagnostics::cold_start_mark("decode_done");
                shared.set_cpu_cache_bytes(lock_cache(cache).byte_cost());
                shared.record(Metric::ImageRequestToWorker, job.requested_at.elapsed());
                if control.can_finish_current(job.generation)
                    && shared.can_present_image_generation(job.generation)
                {
                    let large = result
                        .as_ref()
                        .err()
                        .is_some_and(|e| e.is::<BudgetRejection>())
                        && is_large_stream_candidate(&job.path)
                        && shared.is_image_generation_current(job.generation);
                    let message = if large {
                        LoaderMessage::Large {
                            generation: job.generation,
                            path: job.path,
                            requested_at: job.requested_at,
                        }
                    } else {
                        LoaderMessage::Current {
                            generation: job.generation,
                            path: job.path,
                            requested_at: job.requested_at,
                            raw_mismatch: result
                                .as_ref()
                                .err()
                                .and_then(|e| e.downcast_ref::<super::raw::ExtensionMismatch>())
                                .copied(),
                            result: result.map_err(|e| format!("{e:#}")),
                        }
                    };
                    send(sender, ready, message);
                }
                control.lock().active_current_generation = None;
            }
            Work::Locate(generation, request) => {
                let result = request
                    .run(|| control.is_current(generation))
                    .map_err(|error| format!("{error:#}"));
                if control.is_current(generation) {
                    send(sender, ready, LoaderMessage::Located { generation, result });
                }
            }
            Work::Scan(job) => {
                if !control.is_current(job.generation) {
                    continue;
                }
                let started = Instant::now();
                crate::diagnostics::cold_start_mark("scan_started");
                let result =
                    ImageDirectory::scan_with_order(&job.directory, &job.current, job.order);
                crate::diagnostics::cold_start_mark("scan_done");
                shared.record(Metric::DirectoryScan, started.elapsed());
                if control.is_current(job.generation) {
                    send(
                        sender,
                        ready,
                        LoaderMessage::Directory {
                            generation: job.generation,
                            order: job.order,
                            result: result.map_err(|error| format!("{error:#}")),
                        },
                    );
                }
            }
            Work::Preload(job) => {
                if !control.is_current(job.generation) {
                    control.lock().preload_running = false;
                    continue;
                }
                let preload_started = Instant::now();
                match service_image_job(cache, &job, control, budget, shared, false) {
                    Ok((image, _)) if control.is_current(job.generation) => {
                        shared.increment(Counter::PreloadDecoded);
                        send(
                            sender,
                            ready,
                            LoaderMessage::Preloaded {
                                generation: job.generation,
                                image,
                            },
                        );
                    }
                    Ok(_) | Err(_) => {}
                }
                shared.record(Metric::PreloadDecode, preload_started.elapsed());
                shared.set_cpu_cache_bytes(lock_cache(cache).byte_cost());
                control.lock().preload_running = false;
            }
        }
    }
    shared.set_cpu_cache_bytes(0);
}

/// 正常显影结果已缓存时直接交付原图；预览读取失败也继续尝试显影。
fn raw_preview(
    path: &Path,
    cache: &Mutex<CpuCache>,
    budget: ImageBudget,
    current: impl Fn() -> bool,
) -> Result<Option<DecodedImage>> {
    check_decode_current(&current)?;
    let source = SourceIdentity::read(path)?;
    if lock_cache(cache).get(&source).is_some() {
        return Ok(None);
    }
    super::raw::embedded(&source, budget, current, &mut |len| {
        let charge = lock_cache(cache).reserve(len)?;
        super::memory::allocate(len, charge)
    })
}

/// 为同一个请求关联所有分项。队列来源使用同一选择 Generation，不增加新的版本域。
fn service_image_job(
    cache: &Mutex<CpuCache>,
    job: &DecodeJob,
    control: &WorkerControl,
    budget: ImageBudget,
    shared: &Shared,
    current: bool,
) -> Result<(Arc<DecodedImage>, bool)> {
    let started = Instant::now();
    let queue = started.saturating_duration_since(job.queued_at);
    if current {
        shared.record(Metric::ImageWorkerQueueWait, queue);
        if job.queued_behind_preload {
            shared.record(Metric::QueueBehindPreload, queue);
        }
        if job.queued_behind_current.is_some() {
            shared.record(Metric::QueueBehindCurrent, queue);
        }
    }
    let stages = RefCell::new(Vec::with_capacity(16));
    let result = load_with_cache(
        cache,
        (&job.path, job.selected.as_ref()),
        budget,
        shared,
        current,
        || {
            if current {
                control.can_finish_current(job.generation)
                    && shared.can_present_image_generation(job.generation)
            } else {
                control.is_current(job.generation)
            }
        },
        |metric, elapsed| {
            #[cfg(test)]
            if matches!(metric, Metric::WicCopyPixels) {
                // 在调用返回后模拟不可抢占工作，不持有队列锁，也不改变正式程序的等待机制。
                if current {
                    let gate = control.lock().test_copy_gate.take();
                    if let Some((started, release)) = gate {
                        let _ = started.send(());
                        let _ = release.recv_timeout(Duration::from_secs(5));
                    }
                }
                let delay = control.lock().test_copy_delay;
                thread::sleep(delay);
            }
            shared.record(metric, elapsed);
            stages.borrow_mut().push((metric, elapsed));
        },
    );
    let service = started.elapsed();
    if current {
        shared.record(Metric::ImageWorkerService, service);
    }
    let cancelled = result
        .as_ref()
        .err()
        .is_some_and(|error| error.is::<DecodeCancelled>());
    if cancelled {
        shared.increment(Counter::DecodeCancelled);
    }
    if (current && queue >= Duration::from_millis(100))
        || service >= Duration::from_millis(100)
        || (result.is_err() && !cancelled)
    {
        shared.record_image_task(ImageTaskTrace {
            generation: job.generation,
            file_name: job
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            preload: !current,
            queued_behind_current: job.queued_behind_current,
            queued_behind_preload: job.queued_behind_preload,
            queue,
            service,
            still_current: control.is_current(job.generation),
            outcome: task_outcome(&result, &job.path, current),
            stages: stages.into_inner(),
        });
    }
    result
}

/// 超大图（PNG/JPEG/TIFF）的普通预算拒绝是路由决定；预加载不启动 Builder，其他错误仍保留错误标签。
fn task_outcome(result: &Result<(Arc<DecodedImage>, bool)>, path: &Path, current: bool) -> String {
    match result {
        Ok((_, true)) => "cpu-hit".to_owned(),
        Ok((_, false)) => "decoded".to_owned(),
        Err(error) if error.is::<DecodeCancelled>() => "cancelled-stale".to_owned(),
        Err(error) if is_large_stream_candidate(path) && error.is::<BudgetRejection>() => {
            if current {
                "route-to-tiles"
            } else {
                "skip-large-preload"
            }
            .to_owned()
        }
        Err(error) => format!("error: {}", error.root_cause())
            .chars()
            .take(512)
            .collect(),
    }
}

fn identity_loop(
    control: &IdentityControl,
    sender: &mpsc::Sender<LoaderMessage>,
    ready: HANDLE,
    shared: &Shared,
    budget: ImageBudget,
    cache: &Mutex<CpuCache>,
) {
    let mut apartment = None;
    // 上次暂存的页文件留到下一批完成。主线程翻页时能拿到同一份租约和缓存键。
    let mut leases = Vec::new();
    while let Some(work) = control.next() {
        let job = match work {
            IdentityWork::Check(job) => job,
            IdentityWork::Spread(batch) => {
                let generation = batch.generation;
                let current = || control.spread_is_current(generation);
                let mut next_leases = Vec::new();
                let pages = batch
                    .companion
                    .into_iter()
                    .map(|page| (true, page))
                    .chain(batch.preloads.into_iter().map(|page| (false, page)));
                for (companion, (index, source)) in pages {
                    if !current() {
                        break;
                    }
                    let image = (|| -> Result<Arc<DecodedImage>> {
                        if apartment.is_none() {
                            apartment = Some(ComMta::initialize()?);
                        }
                        let path = source.prepare(&mut next_leases, current)?;
                        let (image, _) = load_with_cache(
                            cache,
                            (&path, None),
                            budget,
                            shared,
                            false,
                            current,
                            |metric, elapsed| shared.record(metric, elapsed),
                        )?;
                        Ok(image)
                    })()
                    .ok();
                    if !current() {
                        break;
                    }
                    shared.set_cpu_cache_bytes(lock_cache(cache).byte_cost());
                    send(
                        sender,
                        ready,
                        LoaderMessage::SpreadPage {
                            generation,
                            index,
                            companion,
                            image,
                        },
                    );
                }
                // UI 可能收到最后一页就立即翻页。即使代际刚变化，也要让它能接手已发布的文件。
                if current() || !next_leases.is_empty() {
                    std::mem::swap(&mut leases, &mut next_leases);
                }
                continue;
            }
        };
        let queue_started = Instant::now();
        shared.record(
            Metric::IdentityQueueWait,
            queue_started.saturating_duration_since(job.requested_at),
        );
        let identity_started = Instant::now();
        let result = super::tiff::identify(&job.path, job.page_index, || {
            control.is_current(job.generation)
        });
        shared.record(Metric::SourceIdentityRead, identity_started.elapsed());
        crate::diagnostics::cold_start_mark("identity_read");
        if control.is_current(job.generation) {
            send(
                sender,
                ready,
                LoaderMessage::IdentityResolved {
                    generation: job.generation,
                    path: job.path,
                    requested_at: job.requested_at,
                    preloads: job.preloads,
                    result: result.map_err(|error| format!("{error:#}")),
                },
            );
        }
    }
}

/// 只按扩展名判断 PNG；用于"云端占位一律先拒绝"这条 PNG 既有硬门槛。
fn is_png(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

/// 超大图流式路径的候选，按扩展名筛。
///
/// 这里刻意不看魔术字节：路由发生在每次解码之前，`stream::inspect` 才是魔术字节的判定处（它
/// 按内容决定用哪条行来源，扩展名与内容不符时以内容为准）。扩展名比较是零 I/O 的前筛，好处是
/// 一个改名成 `.png` 的 JPEG 也进得来、随后在 `inspect` 里被正确判成 JPEG；如果反过来在这里
/// 读文件头，等于给每张普通图片多加一次打开开销。
fn is_large_stream_candidate(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "tif" | "tiff"
            )
        })
}

fn lock_cache(cache: &Mutex<CpuCache>) -> MutexGuard<'_, CpuCache> {
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn load_with_cache(
    cache: &Mutex<CpuCache>,
    (path, selected): (&Path, Option<&SourceIdentity>),
    budget: ImageBudget,
    shared: &Shared,
    current: bool,
    is_current: impl Fn() -> bool,
    record: impl Fn(Metric, Duration),
) -> Result<(Arc<DecodedImage>, bool)> {
    check_decode_current(&is_current)?;
    let identity_started = Instant::now();
    let mut identity = match SourceIdentity::read(path) {
        Ok(identity) => identity,
        Err(error) => {
            record(Metric::SourceIdentityRead, identity_started.elapsed());
            return Err(error);
        }
    };
    if let Some(selected) = selected.filter(|s| s.tiff_page().is_some()) {
        anyhow::ensure!(
            selected.same_revision(&identity),
            "TIFF 在选页后发生变化，请重新打开"
        );
        identity.content = selected.content;
    }
    record(Metric::SourceIdentityRead, identity_started.elapsed());
    check_decode_current(&is_current)?;
    let lookup_started = Instant::now();
    let cached = lock_cache(cache).get(&identity);
    if let Some(image) = cached {
        shared.increment(Counter::CpuCacheHit);
        shared.increment(if current {
            Counter::CpuCurrentHit
        } else {
            Counter::CpuPreloadHit
        });
        record(Metric::CpuCacheLookup, lookup_started.elapsed());
        return Ok((image, true));
    }
    shared.increment(Counter::CpuCacheMiss);
    shared.increment(if current {
        Counter::CpuCurrentMiss
    } else {
        Counter::CpuPreloadMiss
    });
    record(Metric::CpuCacheLookup, lookup_started.elapsed());
    if let Some(error) = lock_cache(cache).rejection(&identity) {
        shared.increment(Counter::BudgetRejectionHit);
        return Err(error.into());
    }
    // 大图路由前筛，两条分支的门槛不同，都是有意保留的差异：
    //
    // * PNG 维持既有硬门槛——云端占位文件直接以中文提示失败，绝不自动取回。
    // * JPEG/TIFF 是这次新接的容器。普通尺寸的云端 JPEG 今天可以打开（WIC 按需取回），
    //   不能因为扩展名进了候选集合就凭空多出一条拒绝；所以只在文件已本地驻留时做几何前筛。
    //   真在云上又确实超大时，构建入口的 `ensure_local` 会用同一句中文门槛挡住，不会偷偷下载。
    //
    // 前筛只决定"要不要提前给出预算拒绝"，`stream::inspect` 按魔术字节判容器；扩展名与内容
    // 不符时以内容为准，前筛失败则退回普通 WIC 路径，行为与今天一致。
    if is_png(path) || (is_large_stream_candidate(path) && crate::large::cache::resides_local(path))
    {
        if is_png(path) {
            crate::large::cache::ensure_local(path)?;
        }
        if let Ok(size) = crate::large::stream::inspect_page(path, identity.tiff_page()) {
            if let Err(e) = super::checked_layout(size.width, size.height, budget) {
                if let Some(rejection) = e.downcast_ref::<BudgetRejection>() {
                    lock_cache(cache).remember_rejection(identity, rejection.clone());
                }
                return Err(e);
            }
        }
    }
    let decode_started = Instant::now();
    let result = decode_wic_reserved(path, &identity, budget, &record, is_current, &mut |len| {
        let charge = lock_cache(cache).reserve(len)?;
        super::memory::allocate(len, charge)
    });
    record(
        if current {
            Metric::CurrentWicTotal
        } else {
            Metric::PreloadWicTotal
        },
        decode_started.elapsed(),
    );
    if result
        .as_ref()
        .err()
        .is_some_and(|error| !error.is::<DecodeCancelled>())
    {
        shared.increment(Counter::ImageDecodeFailed);
    }
    if let Some(error) = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<BudgetRejection>())
    {
        lock_cache(cache).remember_rejection(identity, error.clone());
    }
    let decoded = result?;
    let image = Arc::new(decoded);
    lock_cache(cache).insert(Arc::clone(&image));
    Ok((image, false))
}

fn send(sender: &mpsc::Sender<LoaderMessage>, event: HANDLE, message: LoaderMessage) {
    if sender.send(message).is_ok() {
        // SAFETY: `event` 由 ImageLoader 持有，且只有在 worker join 后才关闭；SetEvent 唤醒 UI 等待者。
        let _ = unsafe { SetEvent(event) };
    }
}

#[cfg(test)]
mod tests {
    use super::{Work, WorkState, WorkerControl};
    use std::{
        path::{Path, PathBuf},
        sync::{Condvar, Mutex},
        time::{Duration, Instant},
    };

    #[test]
    fn large_png_routing_is_distinct_from_an_actual_load_error() {
        let error =
            super::super::checked_layout(20000, 1, super::ImageBudget::default()).unwrap_err();
        let result = Err(error);
        assert_eq!(
            super::task_outcome(&result, Path::new("large.PNG"), true),
            "route-to-tiles"
        );
        assert_eq!(
            super::task_outcome(&result, Path::new("large.png"), false),
            "skip-large-preload"
        );
        // 超大 JPEG/TIFF 与 PNG 共用同一条路由：预算拒绝是路由决定，不是加载失败。
        for name in ["large.jpg", "large.JPEG", "large.tif", "large.TIFF"] {
            assert_eq!(
                super::task_outcome(&result, Path::new(name), true),
                "route-to-tiles",
                "{name} 应路由到瓦片路径"
            );
            assert_eq!(
                super::task_outcome(&result, Path::new(name), false),
                "skip-large-preload",
                "{name} 的预加载不应启动 Builder"
            );
        }
        // 不在这条路径上的容器仍然算真正的加载错误；WebP 由 WIC 普通路径负责。
        assert!(super::task_outcome(&result, Path::new("large.webp"), true).starts_with("error:"));
        let failed = Err(anyhow::anyhow!("file unavailable"));
        assert!(super::task_outcome(&failed, Path::new("missing.png"), true).starts_with("error:"));
    }

    #[test]
    fn latest_selection_replaces_pending_work_and_old_preloads() {
        let control = WorkerControl {
            state: Mutex::new(WorkState::default()),
            changed: Condvar::new(),
        };
        {
            let mut state = control.lock();
            state.generation = 1;
            state.current = Some(super::DecodeJob {
                selected: None,
                generation: 1,
                path: PathBuf::from("old.jpg"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.preloads.push_back(super::DecodeJob {
                selected: None,
                generation: 1,
                path: PathBuf::from("older.jpg"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.generation = 2;
            state.current = Some(super::DecodeJob {
                selected: None,
                generation: 2,
                path: PathBuf::from("latest.png"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.preloads.clear();
        }
        assert!(
            matches!(control.next(), Some(Work::Current(job)) if job.generation == 2 && job.path == Path::new("latest.png"))
        );
        assert!(!control.is_current(1));
    }

    #[test]
    fn a_running_old_preload_becomes_stale_and_current_work_runs_next() {
        let control = WorkerControl {
            state: Mutex::new(WorkState::default()),
            changed: Condvar::new(),
        };
        {
            let mut state = control.lock();
            state.generation = 1;
            state.preloads.push_back(super::DecodeJob {
                selected: None,
                generation: 1,
                path: PathBuf::from("slow-preload.jpg"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
        }

        let active = control.next().expect("预加载任务已取出");
        assert!(matches!(active, Work::Preload(_)));
        {
            let mut state = control.lock();
            state.generation = 2;
            state.current = Some(super::DecodeJob {
                selected: None,
                generation: 2,
                path: PathBuf::from("latest.png"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.preloads.clear();
        }

        assert!(!control.is_current(1));
        assert!(matches!(control.next(), Some(Work::Current(job)) if job.generation == 2));
    }

    #[test]
    fn current_selection_preempts_a_delayed_preload() {
        let control = WorkerControl {
            state: Mutex::new(WorkState::default()),
            changed: Condvar::new(),
        };
        {
            let mut state = control.lock();
            state.generation = 3;
            state.current = Some(super::DecodeJob {
                selected: None,
                generation: 3,
                path: PathBuf::from("selected.jpg"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.preloads.push_back(super::DecodeJob {
                selected: None,
                generation: 3,
                path: PathBuf::from("neighbor.jpg"),
                requested_at: Instant::now(),
                queued_at: Instant::now(),
                queued_behind_preload: false,
                queued_behind_current: None,
            });
            state.preload_not_before = Some(Instant::now() + Duration::from_secs(5));
        }

        assert!(
            matches!(control.next(), Some(Work::Current(job)) if job.path == Path::new("selected.jpg"))
        );
    }

    #[test]
    fn progress_range_applies_only_to_current_work_and_closes_on_release() {
        let control = WorkerControl {
            state: Mutex::new(WorkState::default()),
            changed: Condvar::new(),
        };
        {
            let mut state = control.lock();
            state.generation = 8;
            state.progress_floor = Some(3);
        }
        assert!(control.can_finish_current(4));
        assert!(!control.is_current(4));
        assert!(!control.can_finish_current(2));
        assert!(!control.can_finish_current(9));
        control.lock().progress_floor = None;
        assert!(!control.can_finish_current(7));
        assert!(control.can_finish_current(8));
        control.lock().stopping = true;
        assert!(!control.can_finish_current(8));
    }

    #[test]
    fn tiff_loader_navigates_same_size_pages_and_reloads_replaced_source() -> anyhow::Result<()> {
        use super::LoaderMessage;
        use crate::image::formats_tests::write_oriented_tiff;
        let root = crate::large::stream::tests::root("tiff-loader");
        let path = root.join("pages.tif");
        write_oriented_tiff(&path, &[(6, 4); 3], true, 1)?;
        let (shared, _wake) = crate::app::tests::test_shared()?;
        let loader = super::ImageLoader::start(super::ImageBudget::default(), shared.clone())?;
        let timeout = Duration::from_secs(5);
        for (generation, index, hit) in [
            (1, 0, false),
            (2, 1, false),
            (3, 2, false),
            (4, 0, true),
            (5, 1, false),
            (6, 2, false),
        ] {
            if generation == 5 {
                write_oriented_tiff(&path, &[(7, 4), (7, 4), (16_385, 2)], true, 6)?;
            }
            shared.set_image_generation(generation);
            let requested_at = Instant::now();
            loader.request_page_identity(
                generation,
                path.clone(),
                requested_at,
                Vec::new(),
                None,
                index,
            );
            let LoaderMessage::IdentityResolved {
                result: Ok(identity),
                ..
            } = loader.messages.recv_timeout(timeout)?
            else {
                panic!("未读到 TIFF 页面")
            };
            let page = identity.tiff_page().unwrap();
            assert_eq!(page.position(), (index as usize + 1, 3));
            assert_eq!(
                page.target(None, usize::MAX).map(|t| t.index),
                (index != 2).then_some(2)
            );
            assert_eq!(
                page.target(None, 0).map(|t| t.index),
                (index != 0).then_some(0)
            );
            if index == 0 {
                assert_eq!(page.step(None, -1), None);
                let next = page.target(None, page.step(None, 1).unwrap()).unwrap();
                let last = page
                    .target(Some(next), page.step(Some(next), 10).unwrap())
                    .unwrap();
                assert_eq!((next.index, last.index, last.previous), (1, 2, page));
                assert_eq!(page.step(Some(last), -10), Some(1));
                assert_eq!(page.step(Some(last), 1), None);
            }
            loader.request_decode(super::ResolvedSelection {
                generation,
                path: path.clone(),
                identity,
                requested_at,
                preloads: Vec::new(),
            });
            if generation == 6 {
                assert!(matches!(
                    loader.messages.recv_timeout(timeout)?,
                    LoaderMessage::Large { generation: 6, .. }
                ));
                continue;
            }
            let LoaderMessage::Current {
                result: Ok((image, cached)),
                ..
            } = loader.messages.recv_timeout(timeout)?
            else {
                panic!("没有收到页面像素")
            };
            assert_eq!(cached, hit);
            if generation == 5 {
                assert_eq!((image.width, image.height), (4, 7));
                assert_eq!(&image.pixels[12..16], &[81, 81, 81, 255]);
            } else {
                let seed = (20 + 61 * index) as u8;
                assert_eq!(&image.pixels[..4], &[seed, seed, seed, 255]);
            }
        }
        drop(loader);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn spread_decodes_while_primary_waits_and_shares_the_same_pixels() -> anyhow::Result<()> {
        use super::{LoaderMessage, PageSource};
        use std::sync::Arc;

        let _com = super::ComMta::initialize()?;
        let fixture = crate::image::orientation_tests::Fixture::new()?;
        let path = fixture.write("page.jpg", None)?;
        let (shared, _wake) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        let loader = super::ImageLoader::start(super::ImageBudget::default(), shared)?;
        let (started, release) = loader.hold_decode_for_test();
        let timeout = Duration::from_secs(5);
        started.recv_timeout(timeout)?;
        let requested_at = Instant::now();
        loader.request_identity(1, path.clone(), requested_at, Vec::new(), None);
        loader.request_spread(
            1,
            Some((1, PageSource::File(path.clone()))),
            vec![
                (2, PageSource::File(path.clone())),
                (3, PageSource::File(path.with_extension("missing"))),
            ],
        );
        let receive = || loader.messages.recv_timeout(timeout);
        let LoaderMessage::IdentityResolved {
            result: Ok(identity),
            ..
        } = receive()?
        else {
            panic!("主图身份应先返回");
        };
        let LoaderMessage::SpreadPage {
            generation: 1,
            index: 1,
            companion: true,
            image: Some(page),
        } = receive()?
        else {
            panic!("主图解码暂停时，副页仍应先于预读载入");
        };
        let LoaderMessage::SpreadPage {
            generation: 1,
            index: 2,
            companion: false,
            image: Some(hit),
        } = receive()?
        else {
            panic!("预读未返回像素");
        };
        assert!(Arc::ptr_eq(&page, &hit));
        assert!(matches!(
            receive()?,
            LoaderMessage::SpreadPage {
                index: 3,
                image: None,
                ..
            }
        ));
        loader.request_decode(super::ResolvedSelection {
            generation: 1,
            path,
            identity,
            requested_at,
            preloads: Vec::new(),
        });
        release.send(())?;
        let LoaderMessage::Current {
            result: Ok((image, true)),
            ..
        } = receive()?
        else {
            panic!("主图解码线程应命中副页缓存");
        };
        assert!(Arc::ptr_eq(&page, &image));
        Ok(())
    }

    #[test]
    fn spread_keeps_archive_preloads_until_reused_and_reports_missing_companions()
    -> anyhow::Result<()> {
        use super::{ArchiveReader, LoaderMessage, PageSource};
        use std::{fs, io::Write, sync::Arc};

        let _com = super::ComMta::initialize()?;
        let fixture = crate::image::orientation_tests::Fixture::new()?;
        let page = fixture.write("page.jpg", None)?;
        let path = fixture.root.join("book.cbz");
        let mut archive = rawzip::ZipArchiveWriter::new(fs::File::create(&path)?);
        let (mut entry, config) = archive
            .new_file("page.jpg")
            .compression_method(rawzip::CompressionMethod::STORE)
            .start()?;
        let mut writer = config.wrap(&mut entry);
        writer.write_all(&fs::read(page)?)?;
        let (_, descriptor) = writer.finish()?;
        entry.finish(descriptor)?;
        archive.finish()?;
        let reader = ArchiveReader::open(&path, || true)?;
        let (shared, _wake) = crate::app::tests::test_shared()?;
        let loader = super::ImageLoader::start(super::ImageBudget::default(), shared)?;
        let receive = || loader.messages.recv_timeout(Duration::from_secs(5));
        loader.request_spread(
            0,
            Some((1, PageSource::Archive(reader.clone(), 1))),
            vec![(2, PageSource::Archive(reader.clone(), 0))],
        );
        assert!(matches!(
            receive()?,
            LoaderMessage::SpreadPage {
                index: 1,
                companion: true,
                image: None,
                ..
            }
        ));
        let LoaderMessage::SpreadPage {
            index: 2,
            image: Some(preload),
            ..
        } = receive()?
        else {
            panic!("副页失败后仍应预读下一页");
        };
        loader.request_spread(0, Some((2, PageSource::Archive(reader, 0))), Vec::new());
        let LoaderMessage::SpreadPage {
            index: 2,
            companion: true,
            image: Some(companion),
            ..
        } = receive()?
        else {
            panic!("暂存的预读页未能作为副页返回");
        };
        assert!(Arc::ptr_eq(&preload, &companion));
        assert!(preload.source.path.is_file());
        drop(loader);
        assert!(!preload.source.path.exists());
        Ok(())
    }

    #[test]
    fn spread_yields_to_primary_and_cancels_on_replacement_navigation_or_stop() {
        use super::{IdentityWork, SpreadJob};
        let batch = || SpreadJob {
            generation: 8,
            companion: None,
            preloads: Vec::new(),
        };
        let control = super::IdentityControl {
            state: Mutex::new(super::IdentityState {
                generation: 8,
                current: Some(super::IdentityJob {
                    page_index: 0,
                    generation: 8,
                    path: PathBuf::from("primary.jpg"),
                    requested_at: Instant::now(),
                    preloads: Vec::new(),
                }),
                spread: None,
                stopping: false,
            }),
            changed: Condvar::new(),
        };
        control.queue_spread(SpreadJob {
            preloads: (1..=4)
                .map(|i| (i, super::PageSource::File(PathBuf::new())))
                .collect(),
            ..batch()
        });
        control.queue_spread(SpreadJob {
            generation: 7,
            ..batch()
        });
        assert!(matches!(control.next(), Some(IdentityWork::Check(_))));
        let Some(IdentityWork::Spread(job)) = control.next() else {
            panic!("主图身份之后应处理双页请求");
        };
        assert_eq!(job.preloads.iter().map(|p| p.0).collect::<Vec<_>>(), [1, 2]);
        assert!(control.spread_is_current(8));
        control.queue_spread(batch());
        assert!(!control.spread_is_current(8));
        assert!(matches!(control.next(), Some(IdentityWork::Spread(_))));
        control.lock().generation = 9;
        assert!(!control.spread_is_current(8));
        assert!(control.spread_is_current(9));
        control.lock().stopping = true;
        assert!(!control.spread_is_current(9));
        assert!(control.next().is_none());
    }

    #[test]
    fn identity_requests_coalesce_and_stop_wakes_a_waiter() {
        let control = std::sync::Arc::new(super::IdentityControl {
            state: Mutex::new(super::IdentityState::default()),
            changed: Condvar::new(),
        });
        for generation in 1..=200 {
            let mut state = control.lock();
            state.generation = generation;
            state.current = Some(super::IdentityJob {
                page_index: 0,
                generation,
                path: PathBuf::from("latest.jpg"),
                requested_at: Instant::now(),
                preloads: Vec::new(),
            });
        }
        assert!(
            matches!(control.next(), Some(super::IdentityWork::Check(job)) if job.generation == 200)
        );
        assert!(!control.is_current(199));
        let waiter = std::sync::Arc::clone(&control);
        let thread = std::thread::spawn(move || waiter.next().is_none());
        {
            let mut state = control.lock();
            state.stopping = true;
            control.changed.notify_all();
        }
        assert!(thread.join().unwrap());
    }
}
