//! 独立于 WIC 的单个 Builder/Tile I/O 线程；最新任务槽、两项答复和独立 CPU 缓存限制并发资源。

use super::cache::{self, CacheBudget, DiskCache, TilePixels};
use crate::app::Shared;
use anyhow::{Context, Result};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, Weak, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// 复用 UI 选择 Generation，只传普通路径和时间，不传 HWND 或 COM 对象。
pub(crate) struct Request {
    pub(crate) page: Option<crate::image::tiff::Page>,
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) started: Instant,
    /// 本次任务的缓存设置快照。由 UI 线程在**发布请求那一刻**从当前 `Preferences` 取，
    /// 所以改了设置不用重启：下一个任务自然带着新值进来，正在跑的那个任务不受影响
    /// （它的预算在开跑时就定了，中途改上限会让"已准入的字节数"与"当前上限"对不上）。
    pub(crate) settings: CacheSettings,
}

/// 一次构建任务要用的缓存设置。装从 `Preferences` 抄来的两个值，外加一个
/// **只对本次任务生效**的上限；**不含**环境变量的影响——env 覆盖在
/// [`configuration`] 里做，那样才能单测「改设置会换预算」与「env 仍能覆盖」
/// 这两件事而不用改进程环境。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CacheSettings {
    /// 用户显式选过的缓存根目录；`None` = 没选过，走默认目录。
    pub(crate) dir: Option<PathBuf>,
    /// 用户选的磁盘上限（GiB），范围见 `settings::LARGE_CACHE_GIB_RANGE`。
    pub(crate) gib: u64,
    /// **本次这一张图**的专用上限（GiB），由首开对话框的「按推荐建立」填。
    ///
    /// 为什么不复用 `gib`：`gib` 是用户的持久偏好，`resolve_gib` 对它强制
    /// `1..=10`（设置页的下拉只有这十档，写进去的也只可能是这十档）。而对话框
    /// 答应的是「把这一张图建起来」，真图可能要 40 GiB——塞进 `gib` 会被那条
    /// `ensure!` 当场打回，而且**顺手把用户的持久设置改成了 40**，那是他没同意的。
    /// 所以单开一格：它不落盘、不进 `Preferences`，只活在这一个 `Request` 里。
    ///
    /// 优先级见 [`resolve_gib`]：env 仍然最高，这样门禁探针注入的预算钉得死。
    pub(crate) this_build_gib: Option<u64>,
}

impl Default for CacheSettings {
    /// 与 `Preferences::default()` 的对应两项一致：没选过目录、上限 2 GiB、
    /// 没有本次专用上限。让 `Request` 在测试里能写 `..Default::default()`，
    /// 也让「忘了传设置」退化成旧行为而不是一个 panic。
    fn default() -> Self {
        Self {
            dir: None,
            gib: crate::settings::LARGE_CACHE_GIB_DEFAULT,
            this_build_gib: None,
        }
    }
}

impl CacheSettings {
    /// 从当前偏好抄一份快照。纯搬运，不做校验：`Preferences` 的解析层已经保证
    /// `large_cache_gib` 落在 1..=10（见 `settings::decode` 与 `set_large_cache_gib`）。
    ///
    /// `this_build_gib` 恒为 `None`：它不是偏好，是**一次对话的结果**，
    /// 由调用方在拿到用户答复后另外填（见 [`CacheSettings::for_this_build`]）。
    pub(crate) fn from_preferences(preferences: &crate::settings::Preferences) -> Self {
        Self {
            dir: preferences.large_cache_dir.clone(),
            gib: preferences.large_cache_gib,
            this_build_gib: None,
        }
    }

    /// 在偏好快照之上叠一个「本次专用上限」，返回新的快照，不改原值。
    ///
    /// 用消耗 `self` 的写法而不是一个 setter，是为了让调用点读起来就是一句话：
    /// 「拿当前偏好，这一张按 N GiB 建」。
    ///
    /// 生产调用点是首开超限对话框的「按推荐建立」（`src/app.rs` 的 `ask_about_over_budget`）：
    /// 它只给这一张图、这一次构建抬上限，从不写 `large_cache_gib`，
    /// 所以下一张超限图仍然会照常问。
    pub(crate) fn for_this_build(mut self, gib: u64) -> Self {
        self.this_build_gib = Some(gib);
        self
    }
}
/// 只传不可变缓存引用和像素所有权；GPU 对象从不出现在后台答复中。
pub(crate) enum Reply {
    Ready {
        generation: u64,
        cache: Arc<DiskCache>,
        preview: Arc<TilePixels>,
        started: Instant,
    },
    /// 构建期粗览预览增量：`rows` 为概览已完成的行数。像素本体走 Shared 单槽信箱，
    /// 这里只发信号，渲染线程收到后按当前代际读取最新快照；过期代际在 publish 处即被丢弃。
    PreviewGrow { generation: u64, rows: u32 },
    Tile {
        generation: u64,
        pixels: Arc<TilePixels>,
        sequence: u64,
        ready_at: Instant,
        read: cache::ReadProfile,
        cpu_hit: bool,
        queue: Duration,
        backpressure: Duration,
    },
    Error {
        generation: u64,
        message: String,
        /// 「缓存超过上限、拒绝构建」时带上那份**结构化事实**，其余失败一律 `None`。
        ///
        /// 为什么不让 UI 侧从 `message` 里 parse：句子是按当前语言现场拼的
        /// （见 `page_text::over_budget_text`），parse 一段人类文案注定做不牢——
        /// 文案一改、语言一切就崩。首开对话框要的是数字（该把本次上限提到多少 GiB、
        /// 建议哪块盘），所以数字走字段，句子只在**显示这一刻**拼。
        ///
        /// 用 `Arc` 而不是值：这条答复要穿两次线程边界（I/O → Render → UI），
        /// 而 `OverBudget` 里带一个 `PathBuf`，克隆三份不值当。
        over_budget: Option<Arc<cache::OverBudget>>,
    },
}
struct ViewJob {
    generation: u64,
    sequence: u64,
    cache: Arc<DiskCache>,
    ids: Vec<usize>,
    queued_at: Instant,
}
#[derive(Default)]
struct State {
    stopping: bool,
    failed: bool,
    build: Option<Request>,
    view: Option<ViewJob>,
    replies: VecDeque<Reply>,
    sequence: u64,
}
struct Control {
    state: Mutex<State>,
    changed: Condvar,
    shared: Weak<Shared>,
}
impl Control {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn valid(&self, generation: u64) -> bool {
        !self.lock().stopping
            && self
                .shared
                .upgrade()
                .is_some_and(|s| s.is_image_generation_current(generation))
    }
    fn progress(&self, generation: u64, stage: super::progress::Stage, elapsed: Duration) -> bool {
        // 和结果发布一样跨越 UI 唤醒持有停止锁，避免分离的 I/O 线程访问已关闭事件。
        let s = self.lock();
        if s.stopping {
            return false;
        }
        if let Some(shared) = self
            .shared
            .upgrade()
            .filter(|s| s.is_image_generation_current(generation))
        {
            shared.publish_large_progress(generation, stage, elapsed);
            true
        } else {
            false
        }
    }
    fn publish(&self, generation: u64, mut reply: Reply) {
        let at = Instant::now();
        let mut s = self.lock();
        while s.replies.len() >= 2 && !s.stopping {
            s = self
                .changed
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        // 持有停止锁直到唤醒完成；Drop 取得同一锁后才允许 Render Thread 结束其事件生命周期。
        if let Some(shared) = self
            .shared
            .upgrade()
            .filter(|shared| !s.stopping && shared.is_image_generation_current(generation))
        {
            if let Reply::Tile {
                ready_at,
                backpressure,
                ..
            } = &mut reply
            {
                *backpressure = at.elapsed();
                shared.record(
                    crate::diagnostics::Metric::TileReplyBackpressure,
                    *backpressure,
                );
                *ready_at = Instant::now();
            }
            s.replies.push_back(reply);
            shared.wake_render_thread();
        }
    }
}

/// 线程只操作文件和像素；Renderer 独占此句柄并在 GPU 资源销毁前请求停止。
pub(crate) struct Worker {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
    done: mpsc::Receiver<()>,
}
impl Worker {
    /// 延迟创建一个可睡眠的文件 Worker；不初始化 COM，也不借用 Windows 事件句柄。
    pub(crate) fn start(shared: &Arc<Shared>) -> Result<Self> {
        let control = Arc::new(Control {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            shared: Arc::downgrade(shared),
        });
        let c = Arc::clone(&control);
        let (tx, done) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("pixstride-tiles".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&c)));
                if let Some(shared) = c.shared.upgrade().filter(|_| result.is_err()) {
                    c.lock().failed=true;
                    let generation = shared.image_generation();
                    c.publish(
                        generation,
                        Reply::Error {
                            generation,
                                message: "大图后台线程发生 panic，已停止接收工作；可浏览普通图片，重试大图需重启程序".into(),
                                // panic 不是超限，没有可交给对话框的数字。
                                over_budget: None,
                        },
                    );
                }
                let _ = tx.send(());
            })?;
        Ok(Self {
            control,
            thread: Some(thread),
            done,
        })
    }
    /// 覆盖待处理构建和视口槽；正在进行的扫描通过共享 Generation 在下个取消点退出。
    pub(crate) fn build(&self, request: Request) -> Result<()> {
        let mut s = self.control.lock();
        anyhow::ensure!(
            !s.failed && !s.stopping,
            "大图线程已退出，重试大图需重启程序"
        );
        s.build = Some(request);
        s.view = None;
        s.replies.clear();
        self.control.changed.notify_all();
        Ok(())
    }
    /// 覆盖视口需求，序号来自现有 Render Snapshot；调用方最多传 `MAX_VISIBLE` 个视口索引，
    /// 其后可以追加少量方向预取索引。Worker 按传入顺序读取，因此视口块永远先完成、先答复。
    pub(crate) fn view(
        &self,
        generation: u64,
        sequence: u64,
        cache: Arc<DiskCache>,
        ids: Vec<usize>,
    ) {
        let mut s = self.control.lock();
        if s.failed || s.stopping {
            return;
        }
        s.sequence = sequence;
        s.view = Some(ViewJob {
            generation,
            sequence,
            cache,
            ids,
            queued_at: Instant::now(),
        });
        self.control.changed.notify_all();
    }
    /// Render Thread 取走最多两个答复并唤醒背压等待者；此处不读文件。
    pub(crate) fn drain(&self) -> Vec<Reply> {
        let mut s = self.control.lock();
        let r = s.replies.drain(..).collect();
        self.control.changed.notify_all();
        r
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        {
            let mut s = self.control.lock();
            s.stopping = true;
            s.build = None;
            s.view = None;
            s.replies.clear();
            self.control.changed.notify_all();
        }
        // 本地文件读通常在下个取消点退出；网络/驱动卡住时不让关闭窗口无界等待。
        // 被分离的线程不持有 HWND、D3D11 或借用事件，停止标志禁止它再发布唤醒。
        if self.done.recv_timeout(Duration::from_secs(2)).is_ok() {
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        } else {
            eprintln!("大图 I/O 未在 2 秒内返回，已停止接收结果，半成品将在下次构建清理");
        }
    }
}

/// 启动后要做的那一次过期缓存清理。由 UI 线程按当前偏好算好，
/// 大图 I/O 线程在 `run()` 开头取走并执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachePurgePlan {
    /// 缓存根目录（已经按 env > 设置 > 默认解析过）。
    pub(crate) root: PathBuf,
    /// 保留时长；`None` = 用户选了「从不清理」，此时连目录都不必读。
    pub(crate) max_age: Option<Duration>,
}

/// 按当前偏好算出启动清理计划。缓存根目录定不下来时回 `None`：
/// 那种情况下没有可清的目录，不必让 I/O 线程白跑一趟。
pub(crate) fn startup_purge_plan(
    preferences: &crate::settings::Preferences,
) -> Option<CachePurgePlan> {
    Some(CachePurgePlan {
        root: effective_cache_root(preferences)?,
        max_age: preferences.cache_expiry.max_age(),
    })
}

/// 环境变量名。门禁与基准脚本靠这两个注入独立的缓存根目录与预算，
/// 所以它们的优先级**必须**高于设置：产品用户走设置页，探针走环境变量，
/// 两边都不该被对方改掉。
const ENV_CACHE_DIR: &str = "PIXSTRIDE_TILE_CACHE";
const ENV_CACHE_GIB: &str = "PIXSTRIDE_TILE_CACHE_GIB";

/// 每 GiB 的字节数。上限校验放在 GiB 这一层做，不在字节层做：
/// `gib * GiB` 在 1..=10 的范围内不可能溢出 u64，写起来也不必处处 checked_mul。
const GIB_BYTES: u64 = 1024 * 1024 * 1024;

/// 从进程环境读到的两个注入值。
///
/// 单独立这么一个结构，是为了让「env > 设置 > 默认」这条优先级**可以单测**：
/// `std::env::set_var` 在 edition 2024 里是 `unsafe`，而且改的是整个进程的环境，
/// 并行跑的用例会互相踩。把 env 当成一个可注入的入参，判定逻辑就是纯函数，
/// 真读环境只发生在 [`EnvOverrides::from_process`] 这一个地方。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EnvOverrides {
    /// `PIXSTRIDE_TILE_CACHE` 的原始值。
    pub(crate) dir: Option<PathBuf>,
    /// `PIXSTRIDE_TILE_CACHE_GIB` 的原始字符串。**不在这里 parse**：
    /// 解析失败必须是 `configuration` 的一条错误（会当成构建失败报给用户），
    /// 提前 parse 并丢掉就变成静默回落到设置值了。
    pub(crate) gib: Option<String>,
    /// `%LOCALAPPDATA%`。默认目录由它拼出来，也要能注入才测得了。
    pub(crate) local_appdata: Option<PathBuf>,
}

impl EnvOverrides {
    fn from_process() -> Self {
        Self {
            dir: std::env::var_os(ENV_CACHE_DIR).map(PathBuf::from),
            gib: std::env::var(ENV_CACHE_GIB).ok(),
            local_appdata: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        }
    }
}

/// 解析本次任务的缓存根目录与磁盘预算。优先级 **env > 设置 > 默认**。
///
/// 这个函数**每个构建任务调一次**（在 `run()` 的 build 分支里），不是线程启动时调一次；
/// 加上设置快照按任务传进来，改设置就不用重启程序。
fn configuration(settings: &CacheSettings) -> Result<(PathBuf, CacheBudget)> {
    resolve(&EnvOverrides::from_process(), settings)
}

/// [`configuration`] 的纯函数内核。目录与上限**各自独立**解析：
/// env 只设了目录、没设上限时，上限仍然来自设置，反之亦然。
fn resolve(env: &EnvOverrides, settings: &CacheSettings) -> Result<(PathBuf, CacheBudget)> {
    let root = resolve_root(env, settings)?;
    let mut budget = CacheBudget::default();
    budget.disk_bytes = resolve_gib(env, settings)? * GIB_BYTES;
    Ok((root, budget))
}

/// 当前**生效**的缓存根目录（env > 设置 > 默认）；三处都定不下来时回 `None`。
///
/// 给设置页「大图缓存 · 缓存位置」显示用。显示的必须是生效值而不是「用户选的那个」：
/// 门禁探针会注入 `PIXSTRIDE_TILE_CACHE`，那时两者不一致，
/// 界面上写一个程序其实没在用的路径等于撒谎。
pub(crate) fn effective_cache_root(preferences: &crate::settings::Preferences) -> Option<PathBuf> {
    resolve_root(
        &EnvOverrides::from_process(),
        &CacheSettings::from_preferences(preferences),
    )
    .ok()
}

/// 缓存根目录：`PIXSTRIDE_TILE_CACHE` > 用户选的目录 > `%LOCALAPPDATA%\Pixstride\tiles-v1`。
fn resolve_root(env: &EnvOverrides, settings: &CacheSettings) -> Result<PathBuf> {
    if let Some(root) = &env.dir {
        return Ok(root.clone());
    }
    if let Some(dir) = &settings.dir {
        return Ok(dir.clone());
    }
    env.local_appdata
        .as_ref()
        .map(|local| local.join("Pixstride/tiles-v1"))
        .context("无法确定专用 Tile Cache 目录")
}

/// 本次专用上限的合法上界（GiB）。
///
/// 为什么要有上界：这一格不受设置页那十档约束（真图可能要 40 GiB），但它仍然会
/// 被乘成字节数当磁盘预算用，`gib * GiB` 必须不溢出 u64。取 1 EiB 这个量级：
/// 远大于任何一张图能要的缓存（48000×32000 的 PNG 也才 4.5 GiB），
/// 又离 `u64::MAX / GIB_BYTES ≈ 1.7e10` 有十个数量级的余量。
/// 「本次专用上限」允许的档位上界（GiB）。首开对话框用它判断能不能给出一个可用档位。
pub(crate) const THIS_BUILD_GIB_MAX: u64 = 1024 * 1024;

/// 磁盘上限（GiB）：`PIXSTRIDE_TILE_CACHE_GIB` > **本次专用** > 用户选的上限 > 默认 2 GiB。
///
/// env 排最前是有意的：门禁的 17 条探针靠 `PIXSTRIDE_TILE_CACHE_GIB` 钉死预算，
/// 探针进程里对话框不生效是可以接受的（探针不开真图），反过来让一次对话盖掉探针
/// 会让门禁变得不确定。「本次专用」排在设置值之前，是因为它代表用户对**这一张图**
/// 的显式同意，而设置值是他之前对**所有图**定的默认。
///
/// env 的校验语义与改动前一字不差：必须 parse 成正整数、必须落在 1..=10，
/// 报错文案也不改（探针脚本与既有台账按这两句话判读）。
///
/// 设置值也再校一次——它正常来路（`settings::decode` / `set_large_cache_gib`）已经保证
/// 在范围内，但 `Preferences` 是 `pub(crate)` 结构体，任何一处直接写字段都能绕过校验；
/// 预算是磁盘写入量的闸，闸门前多一道检查不亏。
///
/// 「本次专用」那一格用的是另一把尺：不受 `1..=10` 约束（对话框答应的就是超出设置档位
/// 的那个数），但仍拒绝 0 与溢出量级——0 GiB 的预算会让下一张图立刻再次超限，
/// 弹一个永远点不动的对话框。
fn resolve_gib(env: &EnvOverrides, settings: &CacheSettings) -> Result<u64> {
    if let Some(value) = &env.gib {
        let gib: u64 = value
            .parse()
            .context("PIXSTRIDE_TILE_CACHE_GIB 必须为正整数")?;
        anyhow::ensure!(
            crate::settings::LARGE_CACHE_GIB_RANGE.contains(&gib),
            // 校验语义（正整数、1..=10）与改动前一致。原文案里那句「超过 2 GiB 需负责人批准」
            // 已经不成立：上限现在是用户在「设置 → 大图缓存」里显式选的，
            // 留着一句指向已废除流程的话只会让人以为还要走审批。
            "磁盘缓存上限必须在 1–10 GiB 之间"
        );
        return Ok(gib);
    }
    if let Some(gib) = settings.this_build_gib {
        anyhow::ensure!(
            (1..=THIS_BUILD_GIB_MAX).contains(&gib),
            "本次构建上限 {gib} GiB 不在 1–{THIS_BUILD_GIB_MAX} GiB 的合法范围内"
        );
        return Ok(gib);
    }
    let gib = settings.gib;
    anyhow::ensure!(
        crate::settings::LARGE_CACHE_GIB_RANGE.contains(&gib),
        "大图缓存上限 {gib} GiB 超出 1–10 GiB 的合法范围"
    );
    Ok(gib)
}
fn run(control: &Control) {
    // 启动后空闲时清一次过期缓存。放在等第一个任务之前，因为这一刻线程一定空闲；
    // take 保证一个进程生命周期里最多执行一次，不会每次开大图都重扫缓存根目录。
    //
    // **失败只记日志，绝不影响看图**：清理是省磁盘的锦上添花，一次读不出目录、
    // 删不掉被占用的条目，都不该让用户打不开图片。所以这里不 `?`、不发布 Reply::Error。
    if let Some(plan) = control
        .shared
        .upgrade()
        .and_then(|shared| shared.take_startup_cache_purge())
    {
        if plan.max_age.is_some() {
            let started = Instant::now();
            match cache::purge_expired(&plan.root, std::time::SystemTime::now(), plan.max_age) {
                Ok(report) if report.removed_entries > 0 => println!(
                    "大图缓存过期清理：删除 {} 份 / {} 字节，保留 {} 份；耗时 {:.1}s",
                    report.removed_entries,
                    report.removed_bytes,
                    report.retained_entries,
                    started.elapsed().as_secs_f64()
                ),
                Ok(_) => {}
                Err(error) => eprintln!("大图缓存过期清理未完成，保留现有缓存：{error:#}"),
            }
        }
    }

    let mut cache_key = PathBuf::new();
    let mut cpu: VecDeque<Arc<TilePixels>> = VecDeque::new();
    let mut peak_cpu = 0usize;
    let mut hits = 0u64;
    let mut misses = 0u64;
    loop {
        let (build, view) = {
            let mut s = control.lock();
            while !s.stopping && s.build.is_none() && s.view.is_none() {
                s = control
                    .changed
                    .wait(s)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if s.stopping {
                println!(
                    "Tile CPU resident peak={peak_cpu} bytes; hits={hits} misses={misses}; excludes bounded reply/upload staging"
                );
                return;
            }
            if let Some(b) = s.build.take() {
                (Some(b), None)
            } else {
                (None, s.view.take())
            }
        };
        if let Some(job) = build {
            cpu.clear();
            cache_key.clear();
            let result = (|| -> Result<_> {
                // 按任务解析：设置快照来自发布请求那一刻的 `Preferences`，
                // 环境变量仍然优先，门禁探针因此照旧能注入独立缓存。
                let (root, budget) = configuration(&job.settings)?;
                // 粗览增量发布：字节本体走 Shared 单槽信箱，信号走既有有界 Reply 通道；不开新线程。
                // sink 返回 false 时 Builder 的采集器立即静默，取消/换图后不会再发布过期代际。
                // 闭包只捕获 Copy 状态与 &Control（Control: Sync），因此满足 sink 的 Send 约束。
                let generation = job.generation;
                let started = job.started;
                let first_preview = std::cell::Cell::new(true);
                let sink = Box::new(move |frame: Arc<super::overview::OverviewFrame>| -> bool {
                    if !control.valid(generation) {
                        return false;
                    }
                    if first_preview.replace(false) {
                        println!(
                            "Big image overview preview: first grow rows={} elapsed_us={}",
                            frame.rows,
                            started.elapsed().as_micros()
                        );
                    }
                    let rows = frame.rows;
                    if let Some(shared) = control.shared.upgrade() {
                        shared.publish_overview(generation, frame);
                    }
                    control.publish(generation, Reply::PreviewGrow { generation, rows });
                    true
                });
                let (cache, r) = cache::build_or_open_with_overview(
                    (&job.path, job.page),
                    &root,
                    budget,
                    || control.valid(job.generation),
                    |stage| {
                        if control.progress(job.generation, stage, job.started.elapsed()) {
                            eprintln!(
                                "大图缓存：{}；已用 {:.1}s",
                                stage.description(),
                                job.started.elapsed().as_secs_f64()
                            );
                        }
                    },
                    sink,
                )?;
                if let Some(scan) = &r.scan {
                    // 容器名取自实际判定的行来源，不是扩展名：`convert_rows` 在 PNG 上是逐行
                    // 预乘累计，在 JPEG/TIFF 上是一次性的 WIC 打开+转换器初始化，两侧口径不同。
                    println!(
                        "{} scan: {}x{}, rows={}, owned_row_bytes={}",
                        scan.container.label(),
                        scan.size.width,
                        scan.size.height,
                        scan.rows,
                        scan.owned_row_bytes
                    );
                    println!(
                        "{} phases us: read_rows={} convert_rows={} pyramid_visitor={} (visitor includes writes); build phases={:?}",
                        scan.container.label(),
                        scan.decode_rows.as_micros(),
                        scan.convert_rows.as_micros(),
                        scan.visitor.as_micros(),
                        r.phases
                    );
                }
                control.progress(
                    job.generation,
                    super::progress::Stage::Preview,
                    job.started.elapsed(),
                );
                let preview = cache
                    .plan
                    .levels
                    .iter()
                    .find(|l| l.columns == 1 && l.rows == 1)
                    .context("缺少预览层")?
                    .first;
                let pixels = Arc::new(cache.read_tile(preview)?);
                println!(
                    "Tile cache: hit={} build_or_open_us={} scan_us={:?} data_bytes={} tiles={} builder_owned_estimate={} decoder_allowance={} preview_publishes={}",
                    r.cache_hit,
                    r.elapsed.as_micros(),
                    r.scan.as_ref().map(|s| s.elapsed.as_micros()),
                    cache.plan.bytes,
                    cache.plan.tiles.len(),
                    r.builder_owned_bytes,
                    super::stream::StreamBudget::default().decoder_bytes,
                    r.preview_publishes
                );
                Ok((Arc::new(cache), pixels))
            })();
            if control.valid(job.generation) {
                match result {
                    Ok((cache, preview)) => {
                        cache_key = cache.directory.clone();
                        cpu.clear();
                        control.publish(
                            job.generation,
                            Reply::Ready {
                                generation: job.generation,
                                cache,
                                preview,
                                started: job.started,
                            },
                        );
                    }
                    Err(e) => {
                        // 只有「超限拒绝构建」这一种失败带结构化事实：downcast 拿到就用，
                        // 拿不到（磁盘满、源文件读不出来、被取消……）就是 None，
                        // UI 侧照旧只显示 `message`，不会去猜。
                        let over_budget =
                            e.downcast_ref::<cache::OverBudget>().cloned().map(Arc::new);
                        control.publish(
                            job.generation,
                            Reply::Error {
                                generation: job.generation,
                                message: format!("{e:#}"),
                                over_budget,
                            },
                        );
                    }
                }
            }
        }
        if let Some(job) = view {
            if job.cache.directory != cache_key {
                cpu.clear();
                cache_key = job.cache.directory.clone();
            }
            let mut disk_misses = Vec::new();
            for id in job.ids {
                if !control.valid(job.generation) || control.lock().sequence != job.sequence {
                    disk_misses.clear();
                    break;
                }
                let at = Instant::now();
                let queue = job.queued_at.elapsed();
                if let Some(s) = control.shared.upgrade() {
                    s.record(crate::diagnostics::Metric::TileWorkerQueue, queue);
                }
                if let Some(pixels) = cpu
                    .iter()
                    .position(|p| p.id == id)
                    .and_then(|i| cpu.remove(i))
                {
                    hits += 1;
                    if let Some(s) = control.shared.upgrade() {
                        s.record(crate::diagnostics::Metric::TileRead, at.elapsed());
                        s.record(crate::diagnostics::Metric::TileCpuHit, at.elapsed());
                    }
                    cpu.push_back(Arc::clone(&pixels));
                    while cpu.iter().map(|p| p.bytes.len()).sum::<usize>() > 64 * 1024 * 1024 {
                        cpu.pop_front();
                    }
                    peak_cpu = peak_cpu.max(cpu.iter().map(|p| p.bytes.len()).sum());
                    if control.valid(job.generation) && control.lock().sequence == job.sequence {
                        control.publish(
                            job.generation,
                            Reply::Tile {
                                generation: job.generation,
                                pixels,
                                sequence: job.sequence,
                                ready_at: Instant::now(),
                                read: cache::ReadProfile::default(),
                                cpu_hit: true,
                                queue,
                                backpressure: Duration::ZERO,
                            },
                        );
                    }
                } else {
                    disk_misses.push(id);
                }
            }
            // 对未命中的多块视口需求采用最多 4 路有界并发读取，共享无锁 seek_read，显著压缩冷盘平移长尾。
            const PARALLEL_TILE_READERS: usize = 4;
            let mut aborted = false;
            for chunk in disk_misses.chunks(PARALLEL_TILE_READERS) {
                if aborted
                    || !control.valid(job.generation)
                    || control.lock().sequence != job.sequence
                {
                    break;
                }
                let queue = job.queued_at.elapsed();
                let results = if chunk.len() == 1 {
                    let id = chunk[0];
                    let t0 = Instant::now();
                    let r = job.cache.read_tile_profiled(id);
                    vec![(id, t0.elapsed(), r)]
                } else {
                    let cache_ref = &job.cache;
                    thread::scope(|scope| {
                        let handles: Vec<_> = chunk
                            .iter()
                            .map(|&id| {
                                scope.spawn(move || {
                                    let t0 = Instant::now();
                                    let r = cache_ref.read_tile_profiled(id);
                                    (id, t0.elapsed(), r)
                                })
                            })
                            .collect();
                        handles
                            .into_iter()
                            .map(|h| {
                                h.join().unwrap_or_else(|_| {
                                    (
                                        0,
                                        Duration::ZERO,
                                        Err(anyhow::anyhow!("并行 Tile 读取线程 panic")),
                                    )
                                })
                            })
                            .collect()
                    })
                };
                for (_id, read_elapsed, outcome) in results {
                    misses += 1;
                    match outcome {
                        Ok((p, profile)) => {
                            if let Some(s) = control.shared.upgrade() {
                                s.record(
                                    crate::diagnostics::Metric::TileAllocation,
                                    profile.allocation,
                                );
                                s.record(
                                    crate::diagnostics::Metric::TileFileRead,
                                    profile.file_read,
                                );
                                s.record(crate::diagnostics::Metric::TileCrc, profile.crc);
                                s.record(crate::diagnostics::Metric::TileRead, read_elapsed);
                                s.record(crate::diagnostics::Metric::TileDiskRead, read_elapsed);
                            }
                            let pixels = Arc::new(p);
                            cpu.push_back(Arc::clone(&pixels));
                            while cpu.iter().map(|p| p.bytes.len()).sum::<usize>()
                                > 64 * 1024 * 1024
                            {
                                cpu.pop_front();
                            }
                            peak_cpu = peak_cpu.max(cpu.iter().map(|p| p.bytes.len()).sum());
                            if control.valid(job.generation)
                                && control.lock().sequence == job.sequence
                            {
                                control.publish(
                                    job.generation,
                                    Reply::Tile {
                                        generation: job.generation,
                                        pixels,
                                        sequence: job.sequence,
                                        ready_at: Instant::now(),
                                        read: profile,
                                        cpu_hit: false,
                                        queue,
                                        backpressure: Duration::ZERO,
                                    },
                                );
                            }
                        }
                        Err(e) => {
                            control.publish(
                                job.generation,
                                Reply::Error {
                                    generation: job.generation,
                                    message: format!("{e:#}"),
                                    // 读瓦片失败不是超限：缓存已经建好了，没有可抬的上限。
                                    over_budget: None,
                                },
                            );
                            aborted = true;
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_replies_stop_a_blocked_publisher_and_reject_stale_generations() -> Result<()> {
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        let control = Arc::new(Control {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            shared: Arc::downgrade(&shared),
        });
        for _ in 0..2 {
            control.publish(
                1,
                Reply::Error {
                    generation: 1,
                    message: String::new(),
                    over_budget: None,
                },
            );
        }
        assert_eq!(control.lock().replies.len(), 2);
        // 进度走 UI 的独立单槽；即使 Tile 答复占满，也不能在这里等待 Renderer。
        assert!(control.progress(1, super::super::progress::Stage::Checking, Duration::ZERO));
        let c = Arc::clone(&control);
        let thread = thread::spawn(move || {
            c.publish(
                1,
                Reply::Error {
                    generation: 1,
                    message: String::new(),
                    over_budget: None,
                },
            )
        });
        {
            let mut s = control.lock();
            s.stopping = true;
            control.changed.notify_all();
        }
        thread
            .join()
            .map_err(|_| anyhow::anyhow!("发布线程 panic"))?;
        assert_eq!(control.lock().replies.len(), 2);
        assert!(!control.progress(1, super::super::progress::Stage::Syncing, Duration::ZERO));
        {
            let mut s = control.lock();
            s.stopping = false;
            s.replies.clear();
        }
        shared.set_image_generation(2);
        control.publish(
            1,
            Reply::Error {
                generation: 1,
                message: String::new(),
                over_budget: None,
            },
        );
        assert!(control.lock().replies.is_empty());
        assert!(!control.valid(1));
        assert!(control.valid(2));
        shared.request_shutdown();
        assert!(!control.valid(2));
        Ok(())
    }
    /// 取消/换图路径不发布过期代际：Reply::PreviewGrow 走 publish 的代际过滤，
    /// Shared 概览信箱按代际拒绝写入，读取也只认当前代际。
    #[test]
    fn preview_grow_reply_and_overview_slot_reject_stale_generations() -> Result<()> {
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        let control = Arc::new(Control {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            shared: Arc::downgrade(&shared),
        });
        let frame = |rows: u32| {
            Arc::new(super::super::overview::OverviewFrame {
                source: super::super::stream::StreamSize::new(4, 8),
                factor: 1,
                width: 4,
                height: 8,
                rows,
                bytes: vec![0; 4 * rows as usize * 4],
            })
        };
        // 代际 1 在位：信号与字节都能送达渲染线程。
        shared.publish_overview(1, frame(3));
        control.publish(
            1,
            Reply::PreviewGrow {
                generation: 1,
                rows: 3,
            },
        );
        assert_eq!(control.lock().replies.len(), 1);
        assert!(shared.read_overview(1).is_some());
        control.lock().replies.clear();
        // 切图后代际 2：过期信号不进答复队列，过期快照不进信箱，任何旧代际读取都为空。
        shared.set_image_generation(2);
        shared.publish_overview(1, frame(5));
        control.publish(
            1,
            Reply::PreviewGrow {
                generation: 1,
                rows: 5,
            },
        );
        assert!(control.lock().replies.is_empty());
        assert!(shared.read_overview(1).is_none());
        assert!(shared.read_overview(2).is_none());
        // 新代际的第一次发布覆盖信箱内容；旧代帧随 Arc 一起释放。
        shared.publish_overview(2, frame(4));
        assert_eq!(shared.read_overview(2).as_ref().map(|f| f.rows), Some(4));
        // 关闭路径：与 Reply::Error 相同，publish 与信箱都立即拒收，读侧随代际失效一起变空。
        control.lock().replies.clear();
        shared.request_shutdown();
        control.publish(
            2,
            Reply::PreviewGrow {
                generation: 2,
                rows: 7,
            },
        );
        shared.publish_overview(2, frame(7));
        assert!(control.lock().replies.is_empty());
        assert!(shared.read_overview(2).is_none());
        Ok(())
    }

    #[test]
    fn latest_build_slot_replaces_old_work_and_idle_shutdown_joins() -> Result<()> {
        let (shared, _event) = crate::app::tests::test_shared()?;
        let control = Arc::new(Control {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            shared: Arc::downgrade(&shared),
        });
        let (_tx, done) = mpsc::channel();
        let worker = Worker {
            control: Arc::clone(&control),
            thread: None,
            done,
        };
        for generation in 1..=1000 {
            worker.build(Request {
                page: None,
                generation,
                path: PathBuf::from("own.png"),
                started: Instant::now(),
                settings: Default::default(),
            })?;
        }
        assert_eq!(control.lock().build.as_ref().unwrap().generation, 1000);
        control.lock().failed = true;
        assert!(
            worker
                .build(Request {
                    page: None,
                    generation: 1001,
                    path: PathBuf::from("new.png"),
                    started: Instant::now(),
                    settings: Default::default()
                })
                .is_err()
        );
        assert_eq!(control.lock().build.as_ref().unwrap().generation, 1000);
        // 测试构造没有线程；不触发正式 Drop 的两秒等待。
        drop(_tx);
        drop(worker);
        let worker = Worker::start(&shared)?;
        let at = Instant::now();
        drop(worker);
        assert!(at.elapsed() < Duration::from_secs(1));
        Ok(())
    }

    #[test]
    fn switching_source_clears_old_replies_and_keeps_only_latest_viewport() -> Result<()> {
        let root = super::super::stream::tests::root("switch");
        let image = root.join("own.png");
        super::super::stream::tests::generate(&image, 9, 11)?;
        let (cache, _) =
            cache::build_or_open(&image, &root.join("tiles"), CacheBudget::default(), || true)?;
        let cache = Arc::new(cache);
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        let control = Arc::new(Control {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            shared: Arc::downgrade(&shared),
        });
        let (tx, done) = mpsc::channel();
        let worker = Worker {
            control: Arc::clone(&control),
            thread: None,
            done,
        };
        control.publish(
            1,
            Reply::Error {
                generation: 1,
                message: "old".into(),
                over_budget: None,
            },
        );
        for generation in 2..=100 {
            shared.set_image_generation(generation);
            worker.build(Request {
                page: None,
                generation,
                path: image.clone(),
                started: Instant::now(),
                settings: Default::default(),
            })?;
            worker.view(generation, generation, Arc::clone(&cache), vec![0]);
        }
        let state = control.lock();
        assert!(state.replies.is_empty());
        assert_eq!(state.build.as_ref().unwrap().generation, 100);
        assert_eq!(state.view.as_ref().unwrap().sequence, 100);
        drop(state);
        control.publish(
            1,
            Reply::Error {
                generation: 1,
                message: "late".into(),
                over_budget: None,
            },
        );
        assert!(worker.drain().is_empty());
        drop(tx);
        drop(worker);
        drop(cache);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    // ---------------------------------------------------------------------
    // 预算解析：env > 设置 > 默认
    // ---------------------------------------------------------------------

    const GIB: u64 = 1024 * 1024 * 1024;

    /// 只有 `%LOCALAPPDATA%`、没有 env 注入、没有用户设置：走默认目录与 2 GiB。
    /// 这一档就是改动前的行为，必须一字不变——门禁的 17 条探针与既有台账都按它判读。
    #[test]
    fn defaults_keep_the_pre_existing_behaviour() -> Result<()> {
        let env = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: Some(PathBuf::from(concat!("C:", r"\Users\x\AppData\Local"))),
        };
        let (root, budget) = resolve(&env, &CacheSettings::default())?;
        assert_eq!(
            root,
            PathBuf::from(concat!("C:", r"\Users\x\AppData\Local")).join("Pixstride/tiles-v1")
        );
        assert_eq!(budget.disk_bytes, 2 * GIB);
        // 其余预算字段不受影响：这一轮只动磁盘上限与根目录。
        assert_eq!(budget.builder_bytes, CacheBudget::default().builder_bytes);
        assert_eq!(budget.tile_edge, CacheBudget::default().tile_edge);
        Ok(())
    }

    /// **改设置会换预算**：这是本轮的主要目的——上限与目录都来自用户设置，不用重启。
    #[test]
    fn changing_settings_changes_the_budget_without_a_restart() -> Result<()> {
        let env = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: Some(PathBuf::from(concat!("C:", r"\Users\x\AppData\Local"))),
        };
        // 逐个上限档都要落到对应的字节数，不是只测一个点。
        for gib in crate::settings::LARGE_CACHE_GIB_RANGE {
            let settings = CacheSettings {
                dir: None,
                gib,
                this_build_gib: None,
            };
            let (_, budget) = resolve(&env, &settings)?;
            assert_eq!(
                budget.disk_bytes,
                gib * GIB,
                "设置 {gib} GiB 没换成对应预算"
            );
        }
        // 目录同理：用户选了哪儿就落哪儿，不再被 %LOCALAPPDATA% 覆盖。
        let chosen = PathBuf::from(concat!("E:", r"\pixstride-tiles"));
        let (root, _) = resolve(
            &env,
            &CacheSettings {
                dir: Some(chosen.clone()),
                gib: 4,
                this_build_gib: None,
            },
        )?;
        assert_eq!(root, chosen);

        // 从设置快照构造：`Preferences` 的两个字段必须原样搬过来，
        // 而「本次专用上限」不是偏好，恒为 None（它由对话框答复另外填）。
        let preferences = crate::settings::Preferences {
            large_cache_dir: Some(chosen.clone()),
            large_cache_gib: 8,
            ..crate::settings::Preferences::default()
        };
        assert_eq!(
            CacheSettings::from_preferences(&preferences),
            CacheSettings {
                dir: Some(chosen),
                gib: 8,
                this_build_gib: None,
            }
        );
        Ok(())
    }

    /// **env 仍能覆盖设置**：门禁探针与基准脚本靠这两个环境变量注入独立缓存，
    /// 产品用户走设置页，两边都不该被对方改掉。目录与上限各自独立覆盖。
    #[test]
    fn environment_overrides_settings_independently() -> Result<()> {
        let settings = CacheSettings {
            dir: Some(PathBuf::from(concat!("E:", r"\user-chosen"))),
            gib: 8,
            this_build_gib: None,
        };

        // 两个都注入：env 全赢。
        let both = EnvOverrides {
            dir: Some(PathBuf::from(concat!("C:", r"\probe\tiles"))),
            gib: Some("2".into()),
            local_appdata: Some(PathBuf::from(concat!("C:", r"\Users\x\AppData\Local"))),
        };
        let (root, budget) = resolve(&both, &settings)?;
        assert_eq!(root, PathBuf::from(concat!("C:", r"\probe\tiles")));
        assert_eq!(budget.disk_bytes, 2 * GIB);

        // 只注入目录：上限仍然来自设置。
        let dir_only = EnvOverrides {
            gib: None,
            ..both.clone()
        };
        let (root, budget) = resolve(&dir_only, &settings)?;
        assert_eq!(root, PathBuf::from(concat!("C:", r"\probe\tiles")));
        assert_eq!(budget.disk_bytes, 8 * GIB, "只注入目录时上限不该被拉回默认");

        // 只注入上限：目录仍然来自设置。
        let gib_only = EnvOverrides {
            dir: None,
            ..both.clone()
        };
        let (root, budget) = resolve(&gib_only, &settings)?;
        assert_eq!(root, PathBuf::from(concat!("E:", r"\user-chosen")));
        assert_eq!(budget.disk_bytes, 2 * GIB);

        // 都没设：回落到 %LOCALAPPDATA% 默认目录。
        let none = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: Some(PathBuf::from(concat!("C:", r"\Users\x\AppData\Local"))),
        };
        let (root, _) = resolve(&none, &CacheSettings::default())?;
        assert_eq!(
            root,
            PathBuf::from(concat!("C:", r"\Users\x\AppData\Local")).join("Pixstride/tiles-v1")
        );
        Ok(())
    }

    /// env 的上限校验语义与改动前一字不差：非正整数报错、越界报错、边界 1 与 10 合法。
    #[test]
    fn environment_limit_validation_semantics_are_unchanged() {
        let env = |gib: &str| EnvOverrides {
            dir: None,
            gib: Some(gib.into()),
            local_appdata: Some(PathBuf::from(concat!("C:", r"\local"))),
        };
        // 合法边界。
        for (text, expected) in [("1", 1u64), ("2", 2), ("10", 10)] {
            let (_, budget) = resolve(&env(text), &CacheSettings::default())
                .unwrap_or_else(|error| panic!("{text} 应当合法：{error:#}"));
            assert_eq!(budget.disk_bytes, expected * GIB);
        }
        // 非整数：错误里必须点出这个环境变量名，用户/脚本才知道该改哪儿。
        for broken in ["", "abc", "2.5", "-2", "99999999999999999999999"] {
            let error = resolve(&env(broken), &CacheSettings::default())
                .err()
                .unwrap_or_else(|| panic!("{broken:?} 应当被拒绝"));
            assert!(
                format!("{error:#}").contains("PIXSTRIDE_TILE_CACHE_GIB"),
                "非整数的报错没点出变量名：{error:#}"
            );
        }
        // 越界：0 与 11 都拒。
        for out_of_range in ["0", "11", "9999"] {
            let error = resolve(&env(out_of_range), &CacheSettings::default())
                .err()
                .unwrap_or_else(|| panic!("{out_of_range} 应当被拒绝"));
            assert!(
                format!("{error:#}").contains("1–10 GiB"),
                "越界的报错没说清合法范围：{error:#}"
            );
        }
    }

    /// 设置里的上限被绕过校验直接写坏时（`Preferences` 是 pub(crate) 结构体，
    /// 任何一处直接写字段都能绕过 `set_large_cache_gib`），预算解析必须自己挡住。
    /// 这是磁盘写入量的最后一道闸，不能指望上游永远守规矩。
    #[test]
    fn out_of_range_settings_are_rejected_at_resolution_time() {
        let env = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: Some(PathBuf::from(concat!("C:", r"\local"))),
        };
        for gib in [0u64, 11, u64::MAX] {
            let error = resolve(
                &env,
                &CacheSettings {
                    dir: None,
                    gib,
                    this_build_gib: None,
                },
            )
            .err()
            .unwrap_or_else(|| panic!("设置上限 {gib} 应当被拒绝"));
            assert!(
                format!("{error:#}").contains("1–10 GiB"),
                "报错没说清合法范围：{error:#}"
            );
        }
    }

    /// 「本次专用上限」的优先级：**env > 本次 > 设置 > 默认**。
    ///
    /// 三件事各自钉一条：
    /// - 本次能盖掉设置值，而且**不受 1..=10 约束**——40 GiB 正是设置页下拉里
    ///   根本没有、真图却可能要的那一档；塞进 `gib` 会被那条 `ensure!` 当场打回。
    /// - env 仍然最高：门禁的 17 条探针靠 `PIXSTRIDE_TILE_CACHE_GIB` 钉死预算，
    ///   一次对话盖掉它会让门禁变得不确定。
    /// - 本次这一格也有闸：0 与溢出量级都拒，且报错点出这是「本次构建上限」，
    ///   不与设置值那条「1–10 GiB」混为一谈。
    #[test]
    fn this_build_limit_beats_settings_but_not_the_environment() -> Result<()> {
        let no_env = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: Some(PathBuf::from(concat!("C:", r"\local"))),
        };
        let settings = CacheSettings {
            dir: None,
            gib: 2,
            this_build_gib: None,
        };
        // 没填本次上限：走设置值。
        assert_eq!(resolve(&no_env, &settings)?.1.disk_bytes, 2 * GIB);
        // 填了本次上限：盖掉设置值，并且越过设置档位的天花板。
        let raised = settings.clone().for_this_build(40);
        assert_eq!(raised.this_build_gib, Some(40));
        assert_eq!(resolve(&no_env, &raised)?.1.disk_bytes, 40 * GIB);
        // 设置值本身没被动过：这一格只活在这一个 Request 里，不落盘。
        assert_eq!(settings.gib, 2);
        // env 仍然最高，探针预算钉得死。
        let probe = EnvOverrides {
            gib: Some("3".into()),
            ..no_env.clone()
        };
        assert_eq!(resolve(&probe, &raised)?.1.disk_bytes, 3 * GIB);
        // 本次上限的闸：0 会让下一张图立刻再超限（弹一个永远点不动的对话框），
        // 溢出量级会让 `gib * GIB_BYTES` 回绕成一个极小的预算。
        for broken in [0u64, THIS_BUILD_GIB_MAX + 1] {
            let error = resolve(&no_env, &settings.clone().for_this_build(broken))
                .err()
                .unwrap_or_else(|| panic!("本次上限 {broken} GiB 应当被拒绝"));
            assert!(
                format!("{error:#}").contains("本次构建上限"),
                "报错没点出这是本次专用上限：{error:#}"
            );
        }
        Ok(())
    }

    /// 启动清理计划跟着「自动清理」偏好走：从不清理时 `max_age` 为 `None`，
    /// 天数档折算成对应的秒数。根目录定不下来时整个计划为 `None`。
    #[test]
    fn startup_purge_plan_follows_the_expiry_preference() {
        let day = Duration::from_secs(24 * 60 * 60);
        let base = crate::settings::Preferences::default();

        let plan = startup_purge_plan(&base).expect("默认偏好下应当能定出缓存根目录");
        assert_eq!(plan.max_age, Some(90 * day), "默认档是 90 天");

        let never = crate::settings::Preferences {
            cache_expiry: crate::settings::CacheExpiry::Never,
            ..base.clone()
        };
        // 「从不清理」折算成 None：run() 据此连缓存目录都不读。
        assert_eq!(startup_purge_plan(&never).map(|p| p.max_age), Some(None));

        for (expiry, days) in [
            (crate::settings::CacheExpiry::Days(30), 30u32),
            (crate::settings::CacheExpiry::Days(180), 180),
        ] {
            let preferences = crate::settings::Preferences {
                cache_expiry: expiry,
                ..base.clone()
            };
            assert_eq!(
                startup_purge_plan(&preferences).map(|p| p.max_age),
                Some(Some(day * days))
            );
        }
    }

    /// 启动清理计划在一个进程生命周期里最多被执行一次：`take` 之后槽位就空了。
    /// 否则每次开大图都会重扫一遍缓存根目录，那是白花的 I/O。
    #[test]
    fn startup_cache_purge_is_armed_once_and_taken_once() -> Result<()> {
        let (shared, _event) = crate::app::tests::test_shared()?;
        assert!(
            shared.take_startup_cache_purge().is_none(),
            "没装填时不该有"
        );
        shared.arm_startup_cache_purge(CachePurgePlan {
            root: PathBuf::from(concat!("C:", r"\somewhere\tiles")),
            max_age: Some(Duration::from_secs(60)),
        });
        let first = shared.take_startup_cache_purge();
        assert_eq!(
            first.map(|plan| plan.root),
            Some(PathBuf::from(concat!("C:", r"\somewhere\tiles")))
        );
        assert!(
            shared.take_startup_cache_purge().is_none(),
            "取走之后槽位必须清空，否则会重复清理"
        );
        Ok(())
    }

    /// 三处都取不到目录时报错，不悄悄落到当前目录——那等于把几 GiB 缓存
    /// 写进用户没同意的位置，还可能是一个只读或临时目录。
    #[test]
    fn missing_every_directory_source_is_an_error() {
        let env = EnvOverrides {
            dir: None,
            gib: None,
            local_appdata: None,
        };
        let error = resolve(&env, &CacheSettings::default()).expect_err("三处都没有目录时必须报错");
        assert!(
            format!("{error:#}").contains("无法确定专用 Tile Cache 目录"),
            "报错文案变了：{error:#}"
        );
    }
}
