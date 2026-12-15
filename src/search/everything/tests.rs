//! 模拟索引窗口只收测试请求，不注册 Everything 的系统类名，不查询本机索引。

use std::{fs, sync::mpsc::Sender, time::SystemTime};

use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, IsWindow};

use super::*;

#[test]
fn limits_search_and_preserves_phrases() {
    assert_eq!(query_text("\0\r\n \t"), None);
    assert_eq!(
        query_text(" snow \"夜 色\"\0\r\n").as_deref(),
        Some("ext:jpg;jpeg;png;bmp;gif;webp;apng;ico;cur;tif;tiff;zip;cbz snow \"夜 色\"")
    );
    assert!(
        !query_text("a|<b>\nc")
            .unwrap()
            .contains(['|', '<', '>', '\n'])
    );
}

fn list(name: &str) -> Vec<u8> {
    let parent = std::env::temp_dir();
    let filename: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let path_offset = 40 + filename.len() as u32 * 2;
    [0_u32, 1, 1, 0, 1, 1, 0, 0, 40, path_offset]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .chain(
            filename
                .into_iter()
                .chain(parent.to_str().unwrap().encode_utf16())
                .chain([0])
                .flat_map(u16::to_le_bytes),
        )
        .collect()
}

#[test]
fn list_rejects_invalid_offsets_counts_strings_and_truncation() {
    assert_eq!(
        parse_list(&[0; 28]),
        Some(EverythingEvent::Results {
            total_found: 0,
            hits: vec![]
        })
    );
    let bytes = list("画页📖.PNG");
    let Some(EverythingEvent::Results { total_found, hits }) = parse_list(&bytes) else {
        panic!("有效回包被拒绝")
    };
    assert_eq!((total_found, hits.len()), (1, 1));
    assert_eq!(hits[0].file_name, "画页📖.PNG");
    assert!(hits[0].parent_dir == std::env::temp_dir());
    assert!(hits[0].full_path == std::env::temp_dir().join("画页📖.PNG"));
    for end in 0..bytes.len() {
        assert!(
            parse_list(&bytes[..end]).is_none(),
            "接受了 {end} 字节截断回包"
        );
    }
    for (offset, value) in [
        (20, u32::MAX),
        (24, 1),
        (32, 0),
        (32, 38),
        (32, 41),
        (36, u32::MAX),
        (36, bytes.len() as u32),
    ] {
        let mut invalid = bytes.clone();
        invalid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(parse_list(&invalid).is_none());
    }
    let mut invalid = bytes;
    invalid[40..42].copy_from_slice(&0xdc00_u16.to_le_bytes());
    assert!(parse_list(&invalid).is_none());
    assert!(parse_list(&list(r"..\escape.png")).is_none());
    assert!(
        matches!(parse_list(&list("file.exe")), Some(EverythingEvent::Results{hits,..}) if hits.is_empty())
    );
}

struct Request {
    reply: usize,
    id: u32,
    text: String,
}

thread_local! {
    static REQUESTS: OnceCell<Sender<Request>> = const { OnceCell::new() };
}

unsafe extern "system" fn mock(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != WM_COPYDATA || l.0 == 0 {
        // SAFETY: hwnd 与消息参数由当前测试线程的系统消息泵传入，未修改。
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    // SAFETY: WM_COPYDATA 的结构体非空，仅在当前回调期间借用。
    let copy = unsafe { &*(l.0 as *const COPYDATASTRUCT) };
    if copy.dwData != QUERY_W || copy.cbData < 22 || copy.lpData.is_null() {
        return LRESULT(0);
    }
    // SAFETY: 系统保证回调期间可读 cbData 字节。模拟服务只把自有字符串交给测试线程。
    let bytes =
        unsafe { std::slice::from_raw_parts(copy.lpData.cast::<u8>(), copy.cbData as usize) };
    if dword(bytes, 0) != Some(w.0 as u32)
        || dword(bytes, 8) != Some(0)
        || dword(bytes, 12) != Some(0)
        || dword(bytes, 16) != Some(200)
    {
        return LRESULT(0);
    }
    let Some(text) = wide_string(bytes, 20, 20) else {
        return LRESULT(0);
    };
    let timeout = text.ends_with("timeout");
    REQUESTS.with(|sender| {
        if let Some(tx) = sender.get() {
            let _ = tx.send(Request {
                reply: w.0,
                id: dword(bytes, 4).unwrap(),
                text,
            });
        }
    });
    if timeout {
        // 如果同步发送没有及时超时，拒收会让客户端返回 NotRunning，
        // 防止异步回包超时碰巧给出同一个 TimedOut 而掩盖故障。
        thread::sleep(Duration::from_millis(800));
        return LRESULT(0);
    }
    LRESULT(1)
}

fn respond(request: &Request, mut bytes: Vec<u8>) -> bool {
    let copy = COPYDATASTRUCT {
        dwData: request.id as usize,
        cbData: bytes.len() as u32,
        lpData: bytes.as_mut_ptr().cast(),
    };
    let mut accepted = 0;
    // SAFETY: 测试线程持有 copy 与 bytes 直到同步发送完成，工作线程此时仍持有回复窗口。
    unsafe {
        SendMessageTimeoutW(
            HWND(request.reply as _),
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(std::ptr::from_ref(&copy) as isize),
            SMTO_BLOCK,
            2000,
            Some(&mut accepted),
        )
    };
    accepted == 1
}

fn receive_event(search: &EverythingSearch) -> EverythingEvent {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(event) = search.take() {
            return event;
        }
        assert!(Instant::now() < until, "未收到查询结果");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn message_window_debounces_drops_late_replies_times_out_and_joins() {
    let (tx, rx) = mpsc::channel();
    let (created, ready) = mpsc::channel();
    let server = thread::spawn(move || {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let hwnd = message_window(w!("PixstrideTestIndex"), &REGISTERED, Some(mock)).unwrap();
        REQUESTS.with(|slot| slot.set(tx).unwrap());
        // SAFETY: 当前线程建好窗口后才把线程 ID 交给测试线程，供最后投递退出消息。
        let id = unsafe { GetCurrentThreadId() };
        created.send((hwnd.0 as usize, id)).unwrap();
        let mut msg = MSG::default();
        // SAFETY: msg 是本线程可写栈变量，消息泵读到 WM_QUIT 或错误就退出。
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            // SAFETY: msg 刚由当前线程读出，未离开其生命周期。
            unsafe { DispatchMessageW(&msg) };
        }
        // SAFETY: 本线程创建的消息窗仅在此处销毁一次。
        unsafe { DestroyWindow(hwnd) }.unwrap();
    });
    let (hwnd, tid) = ready.recv().unwrap();
    let search = EverythingSearch::spawn(HWND::default(), move || Some(HWND(hwnd as _))).unwrap();
    let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
    search.submit("|<>\0");
    assert!(
        matches!(search.take(), Some(EverythingEvent::Results { hits, .. }) if hits.is_empty())
    );
    search.submit("discard");
    search.submit("");
    assert!(search.take().is_none());
    let submitted = Instant::now();
    search.submit("first");
    let first = next();
    assert!(first.text.ends_with(" first"));
    assert!(submitted.elapsed() >= Duration::from_millis(80));
    search.submit("second");
    let second = next();
    assert!(second.text.ends_with(" second"));
    assert_ne!(first.id, second.id);
    assert!(!respond(&first, list("old.png")));
    assert!(search.take().is_none());
    assert!(respond(&second, list("new.png")));
    let EverythingEvent::Results { hits, .. } = receive_event(&search) else {
        panic!("未收到第二次查询结果")
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file_name, "new.png");
    search.submit("superseded");
    assert!(respond(&next(), list("cached.png")));
    search.submit("bad");
    assert!(search.take().is_none());
    assert!(respond(&next(), vec![0; 5]));
    assert_eq!(receive_event(&search), EverythingEvent::InvalidReply);
    search.submit("timeout");
    let last = next();
    assert_eq!(receive_event(&search), EverythingEvent::TimedOut);
    drop(search);
    // SAFETY: IsWindow 仅检查记录的句柄是否仍有效，无须解引用失效窗口。
    assert!(!unsafe { IsWindow(Some(HWND(last.reply as _))) }.as_bool());
    // SAFETY: tid 仍属于本测试启动的消息线程，无指针参数。
    unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
    server.join().unwrap();
}

#[test]
#[ignore = "仅在已运行 Everything 且显式指定隔离测试目录时检索合成图片"]
fn local_everything_synthetic_png() {
    let root = PathBuf::from(std::env::var_os("PIXSTRIDE_TEST_ROOT").expect("未设置测试目录"));
    assert!(root.is_absolute() && !root.starts_with(env!("CARGO_MANIFEST_DIR")));
    fs::create_dir_all(&root).unwrap();
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let key = format!("pixstride{unique}");
    let file = root.join(format!("{key}-sample-图页.png"));
    {
        let output = fs::File::create_new(&file).unwrap();
        let mut writer = png::Encoder::new(output, 1, 1).write_header().unwrap();
        writer.write_image_data(&[128]).unwrap();
        writer.finish().unwrap();
    }
    let search = EverythingSearch::start(HWND::default()).expect("未检测到 Everything");
    for (tag, keyword) in [("en", "sample"), ("zh", "图页")] {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            let start = Instant::now();
            search.submit(&format!("{key} {keyword}"));
            match receive_event(&search) {
                EverythingEvent::Results { hits, .. }
                    if hits.len() == 1 && hits[0].full_path == file =>
                {
                    eprintln!(
                        "synthetic {tag} exact=1 elapsed_ms={}",
                        start.elapsed().as_millis()
                    );
                    break;
                }
                EverythingEvent::Results { hits, .. }
                    if hits.is_empty() && Instant::now() < until =>
                {
                    thread::sleep(Duration::from_millis(200))
                }
                EverythingEvent::Results { .. } => panic!("未匹配到唯一合成图片"),
                EverythingEvent::NotRunning => panic!("索引服务已退出"),
                EverythingEvent::TimedOut => panic!("索引服务超时"),
                EverythingEvent::InvalidReply => panic!("索引响应无效"),
            }
        }
    }
}
