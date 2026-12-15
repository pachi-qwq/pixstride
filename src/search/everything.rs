//! 通过 Everything 的 Unicode IPC v1 搜索本机图片。每个跳转框拥有一个消息线程，
//! UI 只提交最新的查询、接收通知，不参与跨进程的同步发送。

use std::{
    cell::OnceCell,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM},
        System::{
            DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
            HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, PostMessageW, PostThreadMessageW, QS_ALLINPUT, RegisterClassW,
            SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_APP, WM_COPYDATA, WM_NULL,
            WM_QUIT, WNDCLASSW, WNDPROC,
        },
    },
    core::{PCWSTR, w},
};

use crate::image::ASSOCIATION_EXTENSIONS;

/// 通知只唤醒对话框，数据留在邮箱里，已销毁的窗口没有需要回收的消息载荷。
pub(crate) const WM_APP_EVERYTHING_RESULTS: u32 = WM_APP + 0x22;
const QUERY_W: usize = 2;
const MAX_RESULTS: u32 = 200;
const DEBOUNCE: Duration = Duration::from_millis(80);
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PATH_UNITS: usize = 32_767;
const MAX_PACKET: usize = 28 + MAX_RESULTS as usize * (12 + 4 * MAX_PATH_UNITS);

/// 只接受文件命中。原始路径用于打开，文件名和父目录分别显示。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EverythingHit {
    pub(crate) file_name: String,
    pub(crate) parent_dir: PathBuf,
    pub(crate) full_path: PathBuf,
}

/// 一次搜索的最终结果。失联、超时和协议错误只影响全盘搜图标签。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EverythingEvent {
    Results {
        total_found: u32,
        hits: Vec<EverythingHit>,
    },
    NotRunning,
    TimedOut,
    InvalidReply,
}

fn find_server() -> Option<HWND> {
    [
        w!("EVERYTHING_TASKBAR_NOTIFICATION"),
        w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)"),
    ]
    .into_iter()
    .find_map(|name| {
        // SAFETY: name 为静态、以 NUL 结尾的 UTF-16 窗口类名，不读取窗口标题。
        unsafe { FindWindowW(name, None) }.ok()
    })
}

fn query_text(input: &str) -> Option<String> {
    // 防止 OR 和分组符号将关键词移到扩展名限制之外。保留空格和引号短语。
    let keywords = input.replace(
        |c: char| c.is_control() || matches!(c, '|' | '<' | '>'),
        " ",
    );
    let keywords = keywords.trim();
    if keywords.is_empty() {
        return None;
    }
    Some(format!(
        "ext:{};zip;cbz {keywords}",
        ASSOCIATION_EXTENSIONS.join(";")
    ))
}

fn request_bytes(reply: HWND, id: u32, text: &str) -> Vec<u8> {
    // EVERYTHING_IPC_QUERYW 的句柄即使在 64 位系统上也只占一个 DWORD。
    [reply.0 as u32, id, 0, 0, MAX_RESULTS]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .chain(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes))
        .collect()
}

fn dword(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn wide_string(bytes: &[u8], start: usize, table_end: usize) -> Option<String> {
    if start < table_end || start & 1 != 0 {
        return None;
    }
    let mut units = Vec::new();
    for pair in bytes.get(start..)?.chunks_exact(2).take(MAX_PATH_UNITS) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            return String::from_utf16(&units).ok();
        }
        units.push(unit);
    }
    None
}

/// 全部偏移都相对于 LISTW 起点。按字节读取，不依赖跨进程缓冲区的对齐方式。
fn parse_list(bytes: &[u8]) -> Option<EverythingEvent> {
    const HEADER: usize = 28;
    const ITEM: usize = 12;
    let total_found = dword(bytes, 8)?;
    let count = dword(bytes, 20)?;
    if count > MAX_RESULTS
        || count > total_found
        || dword(bytes, 24)? != 0
        || bytes.len() > MAX_PACKET
        || bytes.len() & 1 != 0
    {
        return None;
    }
    let table_end = HEADER.checked_add((count as usize).checked_mul(ITEM)?)?;
    let mut hits = Vec::with_capacity(count as usize);
    for item in bytes.get(HEADER..table_end)?.chunks_exact(ITEM) {
        let flags = dword(item, 0)?;
        let file_name = wide_string(bytes, dword(item, 4)? as usize, table_end)?;
        let mut parent_dir =
            PathBuf::from(wide_string(bytes, dword(item, 8)? as usize, table_end)?);
        // Everything 对盘符根目录可能只回传盘符。直接 join 会生成相对该盘当前目录的路径。
        if parent_dir.as_os_str().len() == 2
            && !parent_dir.has_root()
            && parent_dir.to_str()?.ends_with(':')
        {
            parent_dir.push(r"\");
        }
        if !parent_dir.is_absolute() || file_name.is_empty() || file_name.contains(['/', '\\', ':'])
        {
            return None;
        }
        let full_path = parent_dir.join(&file_name);
        if flags & 3 == 0
            && full_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ASSOCIATION_EXTENSIONS
                        .iter()
                        .chain(["zip", "cbz"].iter())
                        .any(|allowed| allowed.eq_ignore_ascii_case(ext))
                })
        {
            hits.push(EverythingHit {
                file_name,
                parent_dir,
                full_path,
            });
        }
    }
    Some(EverythingEvent::Results { total_found, hits })
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Queued {
        due: Instant,
        text: String,
    },
    Waiting {
        id: u32,
        deadline: Instant,
    },
    Ready(EverythingEvent),
    Closed,
}

struct Mailbox {
    dialog: usize,
    phase: Phase,
}

impl Mailbox {
    fn finish(&mut self, id: u32, event: EverythingEvent) {
        if !matches!(self.phase, Phase::Waiting { id: active, .. } if id == active) {
            return;
        }
        self.publish(event);
    }

    fn publish(&mut self, event: EverythingEvent) {
        self.phase = Phase::Ready(event);
        if self.dialog != 0 {
            // SAFETY: UI 在销毁对话框时先锁同一邮箱并置 Closed，锁内投递不夹带指针。
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(self.dialog as _)),
                    WM_APP_EVERYTHING_RESULTS,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

thread_local! {
    // 系统只在建窗线程回调窗口过程。线程结束时释放这份 Arc，窗口从不借用 UI 栈。
    static RECEIVER: OnceCell<Arc<Mutex<Mailbox>>> = const { OnceCell::new() };
}

unsafe extern "system" fn receive(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message != WM_COPYDATA || l.0 == 0 {
        // SAFETY: 系统交给本窗口过程的参数原样转发，只在本次回调内使用。
        return unsafe { DefWindowProcW(hwnd, message, w, l) };
    }
    // SAFETY: 非空 LPARAM 由 WM_COPYDATA 提供，COPYDATASTRUCT 在窗口过程返回前有效。
    let copy = unsafe { &*(l.0 as *const COPYDATASTRUCT) };
    RECEIVER.with(|slot| {
        let Some(shared) = slot.get() else {
            return LRESULT(0);
        };
        let Ok(id) = u32::try_from(copy.dwData) else {
            return LRESULT(0);
        };
        if !matches!(shared.lock().unwrap().phase, Phase::Waiting {id:active,..} if active == id) {
            return LRESULT(0);
        }
        // 解析不持锁。期间 UI 可能提交新查询，发布时 finish 再核对一次代次。
        let event = if copy.lpData.is_null() || copy.cbData as usize > MAX_PACKET {
            None
        } else {
            // SAFETY: WM_COPYDATA 在当前回调期间提供 cbData 字节的只读数据，长度已限幅；
            // parse_list 只返回自有数据，窗口过程返回后不再引用发送方缓冲区。
            let bytes = unsafe {
                std::slice::from_raw_parts(copy.lpData.cast::<u8>(), copy.cbData as usize)
            };
            parse_list(bytes)
        };
        shared
            .lock()
            .unwrap()
            .finish(id, event.unwrap_or(EverythingEvent::InvalidReply));
        LRESULT(1)
    })
}

fn message_window(class: PCWSTR, registered: &OnceLock<bool>, callback: WNDPROC) -> Option<HWND> {
    // SAFETY: 获取当前进程模块，不持有额外引用，模块一直存活到工作线程退出。
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    if !registered.get_or_init(|| {
        let descriptor = WNDCLASSW {
            hInstance: instance,
            lpfnWndProc: callback,
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: 仅传入静态类名和程序内的窗口过程，descriptor 在注册期间有效。
        unsafe { RegisterClassW(&descriptor) != 0 }
    }) {
        return None;
    }
    // SAFETY: 当前线程创建并负责销毁仅收消息的窗口，类名与模块和注册时一致。
    unsafe {
        CreateWindowExW(
            Default::default(),
            class,
            None,
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }
    .ok()
}

fn send_query(server: HWND, reply: HWND, id: u32, text: &str) -> Result<(), EverythingEvent> {
    let mut bytes = request_bytes(reply, id, text);
    let copy = COPYDATASTRUCT {
        dwData: QUERY_W,
        cbData: u32::try_from(bytes.len()).map_err(|_| EverythingEvent::InvalidReply)?,
        lpData: bytes.as_mut_ptr().cast(),
    };
    let mut accepted = 0;
    // SAFETY: copy、bytes 与 accepted 均在同步调用期间存活。系统负责复制跨进程的
    // WM_COPYDATA，reply 是当前线程的消息窗，server 已退出时由系统返回失败。
    let sent = unsafe {
        SendMessageTimeoutW(
            server,
            WM_COPYDATA,
            WPARAM(reply.0 as usize),
            LPARAM(std::ptr::from_ref(&copy) as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            300,
            Some(&mut accepted),
        )
    };
    if sent.0 == 0 {
        Err(EverythingEvent::TimedOut)
    } else if accepted == 0 {
        Err(EverythingEvent::NotRunning)
    } else {
        Ok(())
    }
}

/// 跳转框独占此线程。输入替换整个状态，旧代的事件即使已经投递也无法读出。
pub(crate) struct EverythingSearch {
    shared: Arc<Mutex<Mailbox>>,
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl EverythingSearch {
    pub(crate) fn start(dialog: HWND) -> Option<Self> {
        find_server()?;
        Self::spawn(dialog, find_server)
    }

    fn spawn(dialog: HWND, find: impl Fn() -> Option<HWND> + Send + 'static) -> Option<Self> {
        let shared = Arc::new(Mutex::new(Mailbox {
            dialog: dialog.0 as usize,
            phase: Phase::Idle,
        }));
        let inbox = Arc::clone(&shared);
        // 只等本线程建好消息队列。跨进程发送和等待结果都在握手之后。
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("everything".into())
            .spawn(move || {
                static REGISTERED: OnceLock<bool> = OnceLock::new();
                let Some(hwnd) =
                    message_window(w!("PixstrideSearchReply"), &REGISTERED, Some(receive))
                else {
                    return;
                };
                RECEIVER.with(|slot| {
                    let _ = slot.set(Arc::clone(&inbox));
                });
                // SAFETY: 当前线程已有消息窗口，线程 ID 只用于向其队列投递无指针的消息。
                let _ = ready.send(unsafe { GetCurrentThreadId() });
                run(hwnd, &inbox, find);
                // SAFETY: hwnd 由本线程创建，此后没有消息泵，不再使用该句柄。
                let _ = unsafe { DestroyWindow(hwnd) };
            })
            .ok()?;
        Some(Self {
            shared,
            thread_id: started.recv().ok()?,
            worker: Some(worker),
        })
    }

    /// 空输入也要替换状态，以便丢弃上一条查询尚未到达的结果。
    pub(crate) fn submit(&self, query: &str) {
        let text = query_text(query);
        let mut mailbox = self.shared.lock().unwrap();
        match text {
            Some(text) => {
                mailbox.phase = Phase::Queued {
                    due: Instant::now() + DEBOUNCE,
                    text,
                }
            }
            None if query.trim().is_empty() => mailbox.phase = Phase::Idle,
            None => mailbox.publish(EverythingEvent::Results {
                total_found: 0,
                hits: Vec::new(),
            }),
        }
        drop(mailbox);
        self.wake(WM_NULL);
    }

    pub(crate) fn take(&self) -> Option<EverythingEvent> {
        let mut mailbox = self.shared.lock().unwrap();
        if !matches!(mailbox.phase, Phase::Ready(_)) {
            return None;
        }
        if let Phase::Ready(event) = std::mem::take(&mut mailbox.phase) {
            Some(event)
        } else {
            None
        }
    }

    fn wake(&self, message: u32) {
        // SAFETY: 线程已建立消息队列，消息不含指针，线程由 Drop 等待退出。
        let _ = unsafe { PostThreadMessageW(self.thread_id, message, WPARAM(0), LPARAM(0)) };
    }
}

impl Drop for EverythingSearch {
    fn drop(&mut self) {
        self.shared.lock().unwrap().phase = Phase::Closed;
        self.wake(WM_QUIT);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(hwnd: HWND, inbox: &Mutex<Mailbox>, find: impl Fn() -> Option<HWND>) {
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    loop {
        let mut msg = MSG::default();
        // SAFETY: msg 是本线程栈上的可写结构，PeekMessageW 同时派发跨线程发送的消息。
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return;
            }
            // SAFETY: msg 刚从本线程队列取出，分派期间保持有效。
            unsafe { DispatchMessageW(&msg) };
        }
        let mut mailbox = inbox.lock().unwrap();
        let now = Instant::now();
        let wait = match &mailbox.phase {
            Phase::Closed => return,
            Phase::Queued { due, .. } if now >= *due => {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let next = Phase::Waiting {
                    id,
                    deadline: now + REPLY_TIMEOUT,
                };
                let Phase::Queued { text, .. } = std::mem::replace(&mut mailbox.phase, next) else {
                    unreachable!()
                };
                drop(mailbox);
                let result = find()
                    .ok_or(EverythingEvent::NotRunning)
                    .and_then(|server| send_query(server, hwnd, id, &text));
                if let Err(error) = result {
                    inbox.lock().unwrap().finish(id, error)
                }
                continue;
            }
            Phase::Waiting { id, deadline } if now >= *deadline => {
                let id = *id;
                mailbox.finish(id, EverythingEvent::TimedOut);
                continue;
            }
            Phase::Queued { due, .. } | Phase::Waiting { deadline: due, .. } => {
                due.saturating_duration_since(now).as_millis() as u32 + 1
            }
            Phase::Idle | Phase::Ready(_) => u32::MAX,
        };
        drop(mailbox);
        // SAFETY: 不传内核句柄，只等待本线程的消息或下一次防抖、回包期限。
        if unsafe { MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
