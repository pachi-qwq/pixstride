//! 单个惰性 MTA 动画生产者。UI 只发布意图；WIC、画布与合成状态归 Worker 独占。
//! 输出最多两个 Credit，包含队列、消费者和所有 Arc 克隆；本模块不安排播放或 Present。

mod apng;
#[cfg(test)]
pub(crate) mod apng_fixture;
#[cfg(test)]
pub(crate) mod apng_tests;
mod compose;
mod decoder;
#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod performance;
#[cfg(test)]
pub(crate) mod tests;
mod webp;
#[cfg(test)]
pub(crate) mod webp_tests;

use super::{
    SourceIdentity,
    memory::{CpuMemory, Pixels},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{CreateEventW, ResetEvent, SetEvent},
};

/// 文件选择版本不随动画推进；Session ID 仅由同一个控制器单调分配。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionKey {
    pub(crate) selection_generation: u64,
    pub(crate) id: u64,
}
/// Disposal 2 的明确输入策略，不代表 Viewer 的最终默认值。
#[derive(Clone, Copy, Debug)]
pub(crate) enum RestoreBackground {
    /// 画布保持 alpha 0，恢复区透出渲染层的屏幕空间棋盘背景，而不是某个 CPU 底色。
    Transparent,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "保留已验证的显式背景策略；Viewer 沿用透明画布")
    )]
    LogicalScreen,
}
/// 消费者请求的扫描轮数独立于 GIF 原始 Loop。None 持续生产，直至取消或关闭。
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) path: PathBuf,
    pub(crate) selection_generation: u64,
    pub(crate) passes: Option<std::num::NonZeroU32>,
    pub(crate) background: RestoreBackground,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Worker 的生产状态；Completed 不代表外部已释放所有帧，须同时查看 credits。
pub(crate) enum Phase {
    Idle,
    Starting,
    Running,
    Paused,
    Cancelling,
    Completed,
    Failed,
    Stopped,
}
/// 原始元数据只描述来源，不制定 Delay 下限或 Loop 播放政策。
#[derive(Clone, Debug)]
pub(crate) struct Metadata {
    pub(crate) source: SourceIdentity,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) frames: u32,
    /// 容器原写的循环次数，不做任何播放解释（播放政策只在 `renderer::playback_clock::passes`）。
    /// u32 而不是 u16 是 APNG 逼出来的：acTL 的 `num_plays` 字段本身就是 4 字节
    /// （<https://www.w3.org/TR/png-3/#acTL-structure>），70000 这种值不能被夹到 65535。
    /// GIF 的 NETSCAPE 与 WebP 的 ANIM 仍然只产出 u16 值域，拓宽不改变它们的行为。
    pub(crate) raw_loop: Option<u32>,
    pub(crate) logical_background: Option<[u8; 4]>,
    pub(crate) worst_pixels: u64,
}
/// 完整 PBGRA8 画布。字段析构顺序为像素、计费、Credit，最后一个 Arc 释放才归还。
pub(crate) struct FrameOutput {
    pub(crate) session: SessionKey,
    pub(crate) metadata: Arc<Metadata>,
    pub(crate) ordinal: u64,
    pub(crate) frame_index: u32,
    pub(crate) pass: u32,
    pub(crate) delay_cs: u16,
    pixels: Pixels,
    _credit: Credit,
}
impl FrameOutput {
    /// 借用完整、紧密排列的 PBGRA8；切片只能活到此帧所有者释放之前。
    pub(crate) fn pixels(&self) -> &[u8] {
        &self.pixels.data
    }
}
#[derive(Clone, Debug)]
/// 当前目标的状态快照；不包含 COM 或借用像素，通知事件只是提示，须重新读取状态。
pub(crate) struct Snapshot {
    pub(crate) session: Option<SessionKey>,
    pub(crate) phase: Phase,
    pub(crate) metadata: Option<Arc<Metadata>>,
    pub(crate) error: Option<String>,
    pub(crate) credits: u8,
    pub(crate) credit_peak: u8,
    pub(crate) queued: usize,
    pub(crate) produced: u64,
    pub(crate) worker_started: bool,
}
/// 事件由 Core 的 Arc 保活。跨线程只发送 HANDLE 数值，绝不传 HWND 或 WIC 对象。
struct Event(isize);
impl Event {
    fn new() -> Result<Self> {
        // SAFETY: 无名 manual-reset event；最后一个 Core 所有者退出后才关闭。
        Ok(Self(
            unsafe { CreateEventW(None, true, false, None) }?.0 as isize,
        ))
    }
    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as _)
    }
    fn set(&self) {
        // SAFETY: Event 的所有者存活，句柄没有借给任何释放者。
        let _ = unsafe { SetEvent(self.handle()) };
    }
    fn reset(&self) {
        // SAFETY: 与 set 相同，控制锁保证消费和通知之间不会丢失状态更新。
        let _ = unsafe { ResetEvent(self.handle()) };
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: Core 最后一个 Arc 已释放，Worker 和消费者均不再借用事件。
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}
struct Target {
    key: SessionKey,
    request: Request,
    paused: bool,
    /// 从第几帧开始发布输出。0 是既有行为；单帧后退用大于 0 的值重新合成到目标帧。
    start: u32,
    /// 暂停期间还允许放行几帧。`allow_step`/`seek` 置 1，由 `publish` 入队时取走；
    /// 若申领时队列里已有本 Session 的帧，`allow_step` 直接记为已花掉（置 0），
    /// 于是额度始终对应"交付一帧"而不是"生产一帧"，暂停中不会因步进而叠加预取。
    steps: u8,
}
struct State {
    target: Option<Target>,
    phase: Phase,
    metadata: Option<Arc<Metadata>>,
    error: Option<String>,
    shutdown: bool,
    credits: u8,
    peak: u8,
    produced: u64,
    queue: VecDeque<Arc<FrameOutput>>,
    metrics: crate::diagnostics::Metrics,
    #[cfg(test)]
    gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    #[cfg(test)]
    copy_probe: Option<(
        Arc<std::sync::atomic::AtomicBool>,
        std::sync::mpsc::SyncSender<()>,
    )>,
}
struct Core {
    state: Mutex<State>,
    changed: Condvar,
    ready: Event,
    done: Event,
    pool: CpuMemory,
    #[cfg(test)]
    fail_init: bool,
}

/// UI 只观察资源清理完成；Arc 保活事件，不持有 COM、GPU 或 HWND。
#[derive(Clone)]
pub(crate) struct Completion(Arc<Core>);
impl Completion {
    /// 返回借用句柄；观察者必须活到 Windows 等待返回，不能关闭该句柄。
    pub(crate) fn handle(&self) -> HANDLE {
        self.0.done.handle()
    }
    /// done 置位后再核对最终 Credit 和计费；控制器析构时的快照还可能包含在途 WIC。
    pub(crate) fn resources(&self) -> (super::memory::Usage, Snapshot) {
        (self.0.pool.usage(), snapshot(&self.0.lock()))
    }
    /// 线程清理完成后输出完整 Worker 统计，避免遗漏退出时仍在完成的同步调用。
    pub(crate) fn report(&self) -> String {
        self.0.lock().metrics.report()
    }
}
impl Core {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn current(&self, key: SessionKey) -> bool {
        let s = self.lock();
        !s.shutdown && s.phase != Phase::Failed && s.target.as_ref().is_some_and(|t| t.key == key)
    }
    fn notify(&self) {
        self.ready.set();
        self.changed.notify_all();
    }
    fn phase(&self, key: SessionKey, phase: Phase) {
        let mut s = self.lock();
        if !s.shutdown && s.target.as_ref().is_some_and(|t| t.key == key) {
            s.phase = phase;
            self.notify();
        }
    }
    fn record(&self, metric: crate::diagnostics::Metric, duration: Duration) {
        self.lock().metrics.record(metric, duration);
    }
    fn credit(self: &Arc<Self>, key: SessionKey) -> Result<Credit> {
        let mut s = self.lock();
        loop {
            ensure!(
                !s.shutdown && s.target.as_ref().is_some_and(|t| t.key == key),
                "动画 Session 已失效"
            );
            let (paused, stepping) = s
                .target
                .as_ref()
                .map_or((false, false), |t| (t.paused, t.steps > 0));
            // 暂停封住 Credit 申领；唯一例外是渲染线程放行的一帧步进额度。额度本身在 publish 里
            // 取走，因此"暂停中最多走一帧"这条上限与播放时的两 Credit 约束一样是有界的。
            if (!paused || stepping) && s.credits < 2 {
                s.credits += 1;
                s.peak = s.peak.max(s.credits);
                if !paused {
                    s.phase = Phase::Running;
                }
                return Ok(Credit(Arc::clone(self)));
            }
            let phase = if paused {
                Phase::Paused
            } else {
                Phase::Running
            };
            if s.phase != phase {
                s.phase = phase;
                self.notify();
            }
            let at = Instant::now();
            s = self
                .changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !paused {
                s.metrics.record(
                    crate::diagnostics::Metric::AnimationBackpressure,
                    at.elapsed(),
                );
            }
        }
    }
    /// 发布一帧。暂停时默认封住发布，只有渲染线程给出的单帧步进额度可以放行恰好一帧，
    /// 额度在真正入队这一刻扣掉，因此按住 `.` 也不会攒出第二条队列。
    fn publish(&self, frame: Arc<FrameOutput>) -> bool {
        let mut s = self.lock();
        loop {
            if s.shutdown {
                break;
            }
            let Some(target) = s.target.as_mut().filter(|t| t.key == frame.session) else {
                break;
            };
            if !target.paused {
                break;
            }
            if target.steps > 0 {
                target.steps -= 1;
                break;
            }
            if s.phase != Phase::Paused {
                s.phase = Phase::Paused;
                self.notify();
            }
            s = self
                .changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if s.shutdown || !s.target.as_ref().is_some_and(|t| t.key == frame.session) {
            return false;
        }
        s.queue.push_back(frame);
        s.produced += 1;
        self.notify();
        true
    }
}
struct Credit(Arc<Core>);
impl Drop for Credit {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.credits -= 1;
        self.0.changed.notify_all();
    }
}

/// Viewer 生命周期内唯一控制器；构造不建线程。会话替换不会新建替代 Worker。
pub(crate) struct AnimationWorker {
    pool: CpuMemory,
    core: Option<Arc<Core>>,
    thread: Option<JoinHandle<()>>,
    sequence: u64,
    #[cfg(test)]
    fail_init: bool,
    #[cfg(test)]
    initial_gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
}
impl AnimationWorker {
    /// 仅诊断：在真实 WIC 局部帧调用返回后门控发布，隔离慢 Worker 与 UI/Renderer 的生命周期。
    #[cfg(test)]
    pub(crate) fn hold_first_frame_for_test(
        &mut self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (entered, notice) = std::sync::mpsc::sync_channel(1);
        let (release, gate) = std::sync::mpsc::sync_channel(1);
        self.initial_gate = Some((entered, gate));
        (notice, release)
    }
    pub(crate) fn new(pool: CpuMemory) -> Self {
        Self {
            pool,
            core: None,
            thread: None,
            sequence: 0,
            #[cfg(test)]
            fail_init: false,
            #[cfg(test)]
            initial_gate: None,
        }
    }
    /// 只发布文件路径，不在调用线程执行 I/O；COM 初始化失败通过状态通知，不创建替代线程。
    pub(crate) fn start(&mut self, request: Request) -> Result<SessionKey> {
        self.start_at(request, 0)
    }

    /// 从第 `start` 帧开始发布的 Session。0 就是既有的顺序播放；暂停中后退一帧用大于 0 的值，
    /// 由生产者把画布重新合成到该帧，帧状态仍然只在这条有界流水线里推进。
    pub(crate) fn start_at(&mut self, request: Request, start: u32) -> Result<SessionKey> {
        if let Some(core) = &self.core {
            ensure!(!core.lock().shutdown, "动画 Worker 已停止，不能重新启动");
        }
        self.sequence = self.sequence.checked_add(1).context("Session ID 已耗尽")?;
        let key = SessionKey {
            selection_generation: request.selection_generation,
            id: self.sequence,
        };
        let spawn = self.core.is_none();
        if spawn {
            let core = Arc::new(Core {
                state: Mutex::new(State {
                    target: None,
                    phase: Phase::Idle,
                    metadata: None,
                    error: None,
                    shutdown: false,
                    credits: 0,
                    peak: 0,
                    produced: 0,
                    queue: VecDeque::new(),
                    metrics: Default::default(),
                    #[cfg(test)]
                    gate: self.initial_gate.take(),
                    #[cfg(test)]
                    copy_probe: None,
                }),
                changed: Condvar::new(),
                ready: Event::new()?,
                done: Event::new()?,
                pool: self.pool.clone(),
                #[cfg(test)]
                fail_init: self.fail_init,
            });
            self.core = Some(Arc::clone(&core));
        }
        let core = self.core.as_ref().context("缺少动画控制器")?;
        {
            let mut s = core.lock();
            ensure!(!s.shutdown, "动画 Worker 已退出");
            s.target = Some(Target {
                key,
                request,
                paused: false,
                start,
                steps: 0,
            });
            s.phase = Phase::Starting;
            s.metadata = None;
            s.error = None;
            core.notify();
        }
        if spawn {
            let thread_core = Arc::clone(core);
            match thread::Builder::new()
                .name("pixstride-animation-mta".into())
                .spawn(move || thread_main(thread_core))
            {
                Ok(thread) => self.thread = Some(thread),
                Err(error) => {
                    let mut s = core.lock();
                    s.shutdown = true;
                    s.phase = Phase::Failed;
                    s.error = Some(error.to_string());
                    core.notify();
                    core.done.set();
                    return Err(error).context("创建动画 Worker 失败");
                }
            }
        }
        Ok(key)
    }
    /// 请求暂停/恢复；已进入的同步调用可以完成，Worker 确认 Paused 后不再发布**新**帧。
    ///
    /// 暂停不回撤已经排队的帧：`poll` 仍可把 pause 之前就发布好的那一帧交出去。
    /// 这不改变屏幕——渲染侧在暂停期间不向 Worker 取帧（`Player::pump` 的 paused 早退），
    /// 已排队的那一帧要么被下一次步进结算掉（见 `allow_step`），要么在恢复后按原顺序播出。
    pub(crate) fn pause(&self, key: SessionKey, paused: bool) -> bool {
        let Some(core) = &self.core else {
            return false;
        };
        let mut s = core.lock();
        if matches!(s.phase, Phase::Completed | Phase::Failed | Phase::Stopped) {
            return false;
        }
        let Some(target) = s.target.as_mut().filter(|t| t.key == key) else {
            return false;
        };
        target.paused = paused;
        core.notify();
        true
    }
    /// 为暂停中的 Session 放行恰好一帧（`.` 前进一帧）。已有额度时不再叠加，
    /// 因此连按不会把队列堆高：在途帧数的上限仍然是原来的两个 Credit。
    ///
    /// 额度在**交付**这一刻结算，不是在申领这一刻：暂停前可能已经有一帧躺在队列里
    /// （两 Credit 预取的正常结果），那一帧就是这次步进要交出去的帧。若仍把额度留成有效，
    /// `credit()` 与 `publish()` 都会照 `steps > 0` 放行，于是队列里那一帧被取走的同时
    /// 又新发布一帧——"一次步进一帧"就变成了"一次步进一帧外加一次预取"。
    /// 所以队首属于本 Session 时额度当场花掉；队列为空时才留着，由 `publish` 入队时扣掉。
    pub(crate) fn allow_step(&self, key: SessionKey) -> bool {
        let Some(core) = &self.core else {
            return false;
        };
        let mut s = core.lock();
        // 先判队首归属：这一步必须在可变借用 target 之前完成，否则同一份 State 被同时借两次。
        let queued = s.queue.front().is_some_and(|frame| frame.session == key);
        let Some(target) = s.target.as_mut().filter(|t| t.key == key) else {
            return false;
        };
        if target.steps > 0 {
            return false;
        }
        // 队列里已有本 Session 的帧：额度当场结算给那一帧，不再放行第二次预取。
        target.steps = u8::from(!queued);
        core.notify();
        true
    }
    /// 后退一帧用的重启式定位：GIF 画布是前向累积的，要回到第 `target` 帧只能重新合成，
    /// 而"重新合成"必须留在持有画布与解码器的 Worker 里做，不能在渲染侧另建一套帧状态。
    /// 新 Session 一出生就处于暂停并带一份步进额度，因此只会发布 `target` 这一帧。
    pub(crate) fn seek(&mut self, request: Request, target: u32) -> Result<SessionKey> {
        let key = self.start_at(request, target)?;
        let core = self.core.as_ref().context("缺少动画控制器")?;
        {
            let mut s = core.lock();
            if let Some(current) = s.target.as_mut().filter(|t| t.key == key) {
                current.paused = true;
                current.steps = 1;
            }
            core.notify();
        }
        Ok(key)
    }
    /// 立即使旧 Session 的输出失效；队列由 Worker 清理，消费者已有引用仍按最后引用计费。
    pub(crate) fn cancel(&self) {
        if let Some(core) = &self.core {
            let mut s = core.lock();
            if s.shutdown {
                return;
            }
            s.target = None;
            s.phase = Phase::Cancelling;
            s.metadata = None;
            s.error = None;
            // 只失效并唤醒；队列中可能很大的像素由 Worker 在锁外释放，不在 UI 做清理。
            core.notify();
        }
    }
    /// 不阻塞调用者；等待 Credit、暂停和 Idle 都会被唤醒，WIC 只能等同步调用返回。
    pub(crate) fn shutdown(&self) {
        if let Some(core) = &self.core {
            let mut s = core.lock();
            s.shutdown = true;
            s.target = None;
            s.metadata = None;
            core.notify();
        }
    }
    /// 仅在线程已退出时 join；UI 不在本方法内等待不可控 WIC。
    pub(crate) fn try_join(&mut self) -> Result<bool> {
        if self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(false);
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("动画 Worker panic"))?;
        }
        Ok(true)
    }
    /// UI 收到 done 后回收线程句柄；done 在 COM、画布和队列清理后置位，不等待在途 WIC。
    pub(crate) fn join_completed(&mut self) -> Result<bool> {
        if let Some(core) = &self.core {
            // SAFETY: Core 持有无名事件；零超时只查询完成状态，不阻塞 UI 等待解码。
            if unsafe {
                windows::Win32::System::Threading::WaitForSingleObject(core.done.handle(), 0)
            } != windows::Win32::Foundation::WAIT_OBJECT_0
            {
                return Ok(false);
            }
        }
        if let Some(thread) = self.thread.take() {
            // done 后只剩线程函数返回和 Rust 线程尾声；UI 保活 Core，不在此析构外部资源。
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("动画 Worker panic"))?;
        }
        Ok(true)
    }
    /// ready/done 是借用句柄；使用者必须保证控制器或其 Core 仍存活，不得关闭句柄。
    pub(crate) fn ready_handle(&self) -> Option<HANDLE> {
        self.core.as_ref().map(|c| c.ready.handle())
    }
    /// 整个 Worker 的退出事件；单个 Session Completed 后线程仍可复用，不置位此事件。
    #[cfg(test)]
    pub(crate) fn done_handle(&self) -> Option<HANDLE> {
        self.core.as_ref().map(|c| c.done.handle())
    }
    pub(crate) fn completion(&self) -> Option<Completion> {
        self.core.as_ref().map(|c| Completion(Arc::clone(c)))
    }
    /// 消费者在提交前复核；Completed 帧仍有效，Failed、取消和替换后的帧无效。
    pub(crate) fn is_current(&self, frame: &FrameOutput) -> bool {
        self.core.as_ref().is_some_and(|c| c.current(frame.session))
    }
    /// 一次原子消费状态和至多一帧；旧 Session 从入口拒收，持有旧 Arc 的消费者提交前仍须复核。
    pub(crate) fn poll(&self, key: SessionKey) -> (Snapshot, Option<Arc<FrameOutput>>) {
        let Some(core) = &self.core else {
            return (self.snapshot(), None);
        };
        let mut s = core.lock();
        let frame = if !s.shutdown
            && s.phase != Phase::Failed
            && s.target.as_ref().is_some_and(|t| t.key == key)
            && s.queue.front().is_some_and(|f| f.session == key)
        {
            s.queue.pop_front()
        } else {
            None
        };
        let snapshot = snapshot(&s);
        if !s
            .queue
            .front()
            .is_some_and(|f| Some(f.session) == snapshot.session)
        {
            core.ready.reset();
        }
        (snapshot, frame)
    }
    /// 只读当前控制状态；队列可能仍包含待 Worker 退役的旧帧，不能直接据 queued 接收。
    pub(crate) fn snapshot(&self) -> Snapshot {
        self.core
            .as_ref()
            .map(|c| snapshot(&c.lock()))
            .unwrap_or(Snapshot {
                session: None,
                phase: Phase::Idle,
                metadata: None,
                error: None,
                credits: 0,
                credit_peak: 0,
                queued: 0,
                produced: 0,
                worker_started: false,
            })
    }
    /// 共同 CPU 像素池的实时量和历史峰值；不等同于进程 Working Set。
    pub(crate) fn memory_usage(&self) -> super::memory::Usage {
        self.pool.usage()
    }
    /// 汇总有界计时样本；仅诊断/退出时格式化，逐帧路径不写日志。
    #[cfg(test)]
    pub(crate) fn report(&self) -> String {
        self.core
            .as_ref()
            .map(|c| c.lock().metrics.report())
            .unwrap_or_default()
    }
}
impl Drop for AnimationWorker {
    fn drop(&mut self) {
        self.shutdown();
        // 若 WIC 尚未返回，仅分离这一个线程。它独占 COM 并持有 Core/事件/额度的 Arc，
        // 不访问 ImageLoader、HWND 或此控制器。正常流程由 UI 等 done 后调用 join_completed。
        let _ = self.try_join();
    }
}
fn snapshot(s: &State) -> Snapshot {
    Snapshot {
        session: s.target.as_ref().map(|t| t.key),
        phase: s.phase,
        metadata: s.metadata.clone(),
        error: s.error.clone(),
        credits: s.credits,
        credit_peak: s.peak,
        queued: s.queue.len(),
        produced: s.produced,
        worker_started: true,
    }
}
fn run(core: &Arc<Core>) -> Result<()> {
    #[cfg(test)]
    ensure!(!core.fail_init, "注入的 MTA 初始化失败");
    let _com = super::ComMta::initialize()?;
    let mut seen = 0;
    while let Some((key, request, start)) = next_request(core, seen) {
        seen = key.id;
        if let Err(error) = produce(core, key, &request, start) {
            let removed = {
                let mut s = core.lock();
                if !s.shutdown && s.target.as_ref().is_some_and(|t| t.key == key) {
                    s.phase = Phase::Failed;
                    s.error = Some(format!("{error:#}"));
                    let removed = std::mem::take(&mut s.queue);
                    core.notify();
                    removed
                } else {
                    VecDeque::new()
                }
            };
            drop(removed);
        }
    }
    Ok(())
}

/// 取下一个待生产的 Session，连同它的首帧序号（正常播放为 0，单帧后退时为后退目标）。
fn next_request(core: &Core, seen: u64) -> Option<(SessionKey, Request, u32)> {
    loop {
        let mut s = core.lock();
        let stale = s.queue.front().is_some_and(|frame| {
            s.shutdown
                || !s
                    .target
                    .as_ref()
                    .is_some_and(|target| target.key == frame.session)
        });
        if stale {
            let removed = std::mem::take(&mut s.queue);
            drop(s);
            drop(removed); // Credit 析构重新取锁；大缓冲释放也留在 Worker。
            continue;
        }
        if s.shutdown {
            return None;
        }
        if let Some(target) = &s.target {
            if target.key.id != seen {
                return Some((target.key, target.request.clone(), target.start));
            }
        } else if s.phase != Phase::Idle {
            s.phase = Phase::Idle;
            core.notify();
        }
        drop(
            core.changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

fn thread_main(core: Arc<Core>) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&core)));
    let removed = {
        let mut s = core.lock();
        if !matches!(result, Ok(Ok(()))) {
            s.error = Some(match result {
                Ok(Err(e)) => format!("{e:#}"),
                _ => "动画 Worker panic".into(),
            });
            s.phase = Phase::Failed;
        } else {
            s.phase = Phase::Stopped;
        }
        s.shutdown = true;
        s.target = None;
        let removed = std::mem::take(&mut s.queue);
        core.notify();
        removed
    };
    drop(removed); // Frame 的 Credit 析构必须在控制锁外执行。
    core.done.set();
}
/// 一条 Session 的生产后端。**容器决定"怎么读帧、怎么合成画布"**，Worker 只负责额度、
/// 队列、暂停与发布这两件事，三者在这些环节上对 GIF、WebP 和 APNG 完全一致。
///
/// 之所以是枚举而不是 trait 对象：分支少、都不需要跨线程传递（整条流水线独占一个
/// MTA 线程），静态分发省掉一次装箱，也让"新容器必须同时给出 decode/apply/canvas"
/// 在编译期就摊开。
enum Producer {
    /// GIF：局部 Patch + 三种 disposal，见 `compose.rs`。行为与本次改动前逐字一致。
    Gif {
        decoder: decoder::Decoder,
        composer: compose::Composer,
    },
    /// WebP：整幅画布 + source-over/覆盖 + 恢复背景色，见 `webp.rs`。不复用 GIF 的
    /// `Patch{rect,disposal,delay}` 语义。
    WebP {
        decoder: webp::Decoder,
        composer: webp::Composer,
    },
    /// APNG：整幅画布 + fcTL 的 blend_op/dispose_op，见 `apng.rs`。三种语义各自独立实现，
    /// 既不走 GIF 的 disposal 分支也不走 WebP 的 blending 分支——APNG 的 BACKGROUND 是
    /// "清成全透明黑"而不是恢复文件背景色，方向也与 WebP 的默认相反。
    ///
    /// `decoder` 装在堆上：`png` 的 Reader 自带 inflate 状态与行缓冲，直接放进枚举会让
    /// 这个变体比另外两个大近 1 KB，而 `Producer` 是会被整体移动的类型。
    Apng {
        decoder: Box<apng::Decoder>,
        composer: apng::Composer,
    },
}

/// 一次"尚未合成"的帧输出。三种容器的帧描述形状不同，这里只做包装，不强行统一字段。
enum Edit {
    Patch(decoder::Patch),
    Layer(webp::Layer),
    Subframe(apng::Layer),
}

impl Edit {
    /// 该帧的显示时长，单位百分之一秒。GIF 直接来自 GCE，WebP 由 ANMF 毫秒向上取整换算，
    /// APNG 由 fcTL 的分数（秒）按 `apng::centiseconds` 的规则四舍五入。
    fn delay(&self) -> u16 {
        match self {
            Self::Patch(patch) => patch.delay,
            Self::Layer(layer) => layer.delay_cs,
            Self::Subframe(layer) => layer.delay_cs,
        }
    }
}

/// 静态解码路径唯一需要知道的 WebP 事实：这是不是一个动画容器、多少帧、首帧多久。
/// 返回 poster 元数据而不是 `webp::Info`，是为了不把容器解析细节漏到 `image` 层。
/// 结构读不通（坏文件、非 WebP）返回 None：静态路径维持既有行为，坏字节由 WIC 解码自己报。
pub(crate) fn webp_poster(path: &Path) -> Option<super::AnimationPoster> {
    let info = webp::poster_info(path)?;
    Some(super::AnimationPoster {
        frames: info.frames,
        delay_cs: info.poster_delay_cs.unwrap_or(0),
    })
}

/// 静态解码路径唯一需要知道的 APNG 事实：`.apng` 入口、结构读得通、确实带 acTL 时，
/// 给出一帧数与首帧时长。与 `webp_poster` 同一契约：只看块头，不建帧表，不改内容标签，
/// 结构读不通返回 None（静态路径的既有行为不变，坏字节仍由 WIC 自己报）。
///
/// 这条探测**只在扩展名是 `.apng` 时被调用**（见 `image::decode_wic_reserved`）：
/// 带 `.png` 后缀的 APNG 不在本轮范围，按 PNG 的后向兼容定义就是静态默认图。
pub(crate) fn apng_poster(path: &Path) -> Option<super::AnimationPoster> {
    let info = apng::poster_info(path)?;
    Some(super::AnimationPoster {
        frames: info.frames,
        delay_cs: info.poster_delay_cs.unwrap_or(0),
    })
}

fn path_has_extension(path: &Path, name: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(name))
}

impl Producer {
    /// 按入口扩展名选择容器后端，返回该 Session 的元数据与已分配好画布的生产者。
    /// 扩展名与 `SourceIdentity::read` 的内容标签在这里合流：`.gif` 必须是 GifPosterV1 入口，
    /// `.webp` 必须是 Static 入口且容器带 Animation 标记，`.apng` 必须是 Static 入口且容器带
    /// acTL/fcTL，三边都在各自的 `identity()` 里核对。
    ///
    /// 只有 `.png` 后缀的 APNG 到不了这里——它不在入口集合里，`is_supported_path` 认它、
    /// 静态路径按默认图显示它，但绝不起动画 Session。
    fn open(
        request: &Request,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<(Metadata, Self)> {
        let background = |metadata: &Metadata| match request.background {
            RestoreBackground::Transparent => compose::CanvasBackground::Viewer,
            RestoreBackground::LogicalScreen => {
                compose::CanvasBackground::Solid(metadata.logical_background.unwrap_or([0; 4]))
            }
        };
        if path_has_extension(&request.path, "gif") {
            let decoder = decoder::Decoder::open(&request.path, pool, current)?;
            let metadata = decoder.metadata.clone();
            let composer = compose::Composer::new(
                pool,
                metadata.width,
                metadata.height,
                background(&metadata),
            )?;
            return Ok((metadata, Self::Gif { decoder, composer }));
        }
        if path_has_extension(&request.path, "apng") {
            // APNG 的合成器不吃 `background`：它唯一的恢复动作是"清成全透明黑"或"回退快照"，
            // 与文件背景色无关。bKGD 仍然进 `Metadata::logical_background`，供需要底色的一方取用。
            let decoder = Box::new(apng::Decoder::open(&request.path, pool, current)?);
            let metadata = decoder.metadata.clone();
            let composer = apng::Composer::new(pool, metadata.width, metadata.height)?;
            return Ok((metadata, Self::Apng { decoder, composer }));
        }
        ensure!(
            path_has_extension(&request.path, "webp"),
            "动画 Session 只接受 .gif、.webp 或 .apng 入口，当前是 {}",
            request.path.display()
        );
        let decoder = webp::Decoder::open(&request.path, pool, current)?;
        let metadata = decoder.metadata.clone();
        let composer =
            webp::Composer::new(pool, metadata.width, metadata.height, background(&metadata))?;
        Ok((metadata, Self::WebP { decoder, composer }))
    }
    /// 取第 `index` 帧的像素，不做合成。
    fn decode(
        &mut self,
        index: u32,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<Edit> {
        match self {
            Self::Gif { decoder, .. } => decoder.frame(index, pool, current).map(Edit::Patch),
            Self::WebP { decoder, .. } => decoder.frame(index, pool, current).map(Edit::Layer),
            Self::Apng { decoder, .. } => decoder.frame(index, pool, current).map(Edit::Subframe),
        }
    }
    fn apply(&mut self, edit: &Edit, pool: &CpuMemory, current: &impl Fn() -> bool) -> Result<()> {
        match (self, edit) {
            (Self::Gif { composer, .. }, Edit::Patch(patch)) => {
                composer.apply(patch, pool, current)
            }
            (Self::WebP { composer, .. }, Edit::Layer(layer)) => composer.apply(layer, current),
            (Self::Apng { composer, .. }, Edit::Subframe(layer)) => {
                composer.apply(layer, pool, current)
            }
            // 上面三臂已经由 `open` 绑定好容器，正常流程走不到下面六条；真到了就是流水线内部错配。
            // 三容器两两组合都要有名字，否则错配会伪装成"某个后端解不出帧"。
            (Self::Gif { .. }, Edit::Layer(_)) => Err(anyhow::anyhow!("GIF 后端收到 WebP 帧")),
            (Self::Gif { .. }, Edit::Subframe(_)) => Err(anyhow::anyhow!("GIF 后端收到 APNG 帧")),
            (Self::WebP { .. }, Edit::Patch(_)) => Err(anyhow::anyhow!("WebP 后端收到 GIF 帧")),
            (Self::WebP { .. }, Edit::Subframe(_)) => Err(anyhow::anyhow!("WebP 后端收到 APNG 帧")),
            (Self::Apng { .. }, Edit::Patch(_)) => Err(anyhow::anyhow!("APNG 后端收到 GIF 帧")),
            (Self::Apng { .. }, Edit::Layer(_)) => Err(anyhow::anyhow!("APNG 后端收到 WebP 帧")),
        }
    }
    /// 当前整幅画布的只读借用，长度恒为 `width * height * 4`。
    fn canvas(&self) -> &[u8] {
        match self {
            Self::Gif { composer, .. } => &composer.pixels.data,
            Self::WebP { composer, .. } => composer.pixels(),
            Self::Apng { composer, .. } => composer.pixels(),
        }
    }
    /// 新一轮扫描开始：画布回到初始状态。三种容器都必须重置累积状态，
    /// 否则第二遍的像素会把第一遍的残留算进来。
    fn reset(&mut self) {
        match self {
            Self::Gif { composer, .. } => composer.reset(),
            Self::WebP { composer, .. } => composer.reset(),
            // APNG 只需要重置画布：帧游标由 `apng::Decoder::frame` 自己在索引回退时归零，
            // 于是"跳轮"和"后退到第 0 帧"共用同一条复位路径。
            Self::Apng { composer, .. } => composer.reset(),
        }
    }
    /// 仅诊断：GIF 后端在 WIC 局部帧调用返回后门控发布。WebP 与 APNG 没有对应的钩子，
    /// 现有那条探针（`release_animation_cancel_copy_probe`）跑的是 GIF 夹具，行为不变。
    #[cfg(test)]
    fn set_copy_probe(
        &mut self,
        probe: Option<(
            std::sync::Arc<std::sync::atomic::AtomicBool>,
            std::sync::mpsc::SyncSender<()>,
        )>,
    ) {
        match self {
            Self::Gif { decoder, .. } => decoder.copy_probe = probe,
            Self::WebP { .. } | Self::Apng { .. } => {
                if probe.is_some() {
                    println!("该后端没有 CopyPixels 门控；这条探针只覆盖 GIF");
                }
            }
        }
    }
}

/// 生产一个 Session 的输出。`start` 为首个**发布**的帧号：0 是顺序播放，
/// 大于 0 表示先静默合成到该帧再发布，用于暂停状态下的单帧后退。
/// 容器后端由 `Producer::open` 按入口扩展名选定；本函数只管额度、发布、轮次与取消。
fn produce(core: &Arc<Core>, key: SessionKey, request: &Request, start: u32) -> Result<()> {
    use crate::diagnostics::Metric;
    let at = Instant::now();
    // AnimationInit 现在含画布分配（GIF 也分配画布，只是原先记在别的计时段之外）；
    // 这条指标只做诊断，没有测试断言它的数值。
    let initialized = Producer::open(request, &core.pool, &|| core.current(key));
    core.record(Metric::AnimationInit, at.elapsed());
    let (metadata, mut producer) = initialized?;
    #[cfg(test)]
    producer.set_copy_probe(core.lock().copy_probe.clone());
    let metadata = Arc::new(metadata);
    {
        let mut s = core.lock();
        ensure!(
            !s.shutdown && s.target.as_ref().is_some_and(|t| t.key == key),
            "Session 已失效"
        );
        s.metadata = Some(Arc::clone(&metadata));
        core.notify();
    }
    // 帧号上界在这里就夹住：越界的步进目标不可能变成越界的输出。
    ensure!(start < metadata.frames, "步进目标帧号超出帧数");
    // 起始帧之前的帧只参与合成、不申领 Credit 也不发布：画布必须逐帧累积（GIF 按 disposal
    // 规则累积局部帧，WebP 按 blending/disposal 累积帧矩形），但"在途两帧"的额度上限和队列
    // 长度都不因后退而改变，内存峰值与顺序播放一致。
    for index in 0..start {
        let current = || core.current(key);
        let at = Instant::now();
        let decoded = producer.decode(index, &core.pool, &current);
        core.record(Metric::AnimationDecode, at.elapsed());
        let edit = decoded?;
        ensure!(current(), "Session 已失效");
        let at = Instant::now();
        producer.apply(&edit, &core.pool, &current)?;
        core.record(Metric::AnimationCompose, at.elapsed());
    }
    let (mut pass, mut next) = (0u32, start);
    loop {
        while next < metadata.frames {
            let index = next;
            next += 1;
            // ordinal 是帧在源序列里的绝对位置（第 pass 轮的第 index 帧），消费者据此拒绝重复、
            // 跳号与轮次错乱；由 pass/index 直接算出，后退起点不会让它倒退。
            let ordinal = u64::from(pass) * u64::from(metadata.frames) + u64::from(index);
            let credit = core.credit(key)?;
            let current = || core.current(key);
            let at = Instant::now();
            let decoded = producer.decode(index, &core.pool, &current);
            core.record(Metric::AnimationDecode, at.elapsed());
            let edit = decoded?;
            #[cfg(test)]
            {
                let gate = core.lock().gate.take();
                if let Some((started, release)) = gate {
                    let _ = started.send(());
                    let _ = release.recv_timeout(Duration::from_secs(10));
                }
            }
            ensure!(current(), "Session 已失效");
            let at = Instant::now();
            producer.apply(&edit, &core.pool, &current)?;
            core.record(Metric::AnimationCompose, at.elapsed());
            let at = Instant::now();
            let canvas = producer.canvas();
            let mut pixels = Pixels::new(&core.pool, canvas.len())?;
            pixels.data.copy_from_slice(canvas);
            let frame = Arc::new(FrameOutput {
                session: key,
                metadata: Arc::clone(&metadata),
                ordinal,
                frame_index: index,
                pass,
                // `edit` 在这一轮结束前一直保持存活，与重构前的 GIF 峰值口径逐字节一致：
                // 帧缓冲和输出缓冲确有一段时间同时计费，`animation_peak` 的基线数字就来自这里。
                delay_cs: edit.delay(),
                pixels,
                _credit: credit,
            });
            core.record(Metric::AnimationOutput, at.elapsed());
            if !core.publish(frame) {
                return Ok(());
            }
        }
        pass = pass.checked_add(1).context("动画扫描轮次溢出")?;
        if request.passes.is_some_and(|n| pass >= n.get()) {
            break;
        }
        next = 0;
        producer.reset(); // 不跳过任何合成步骤；测试消费者可丢弃输出，但不能跳帧解码。
    }
    drop(producer);
    core.phase(key, Phase::Completed);
    Ok(())
}
