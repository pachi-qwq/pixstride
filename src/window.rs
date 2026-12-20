//! 创建 Win32 主窗口，并把输入和尺寸变化转换为最新渲染状态。

mod app_icon;
mod associations;
pub(crate) mod boundary;
pub(crate) mod choice;
mod dialog_template;
pub(crate) mod font;
pub(crate) mod fullscreen;
pub(crate) mod icons;
pub(crate) mod info;
pub(crate) mod input_bindings;
pub(crate) mod large_prompt;
mod menu_bar;
pub(crate) mod notice;
pub(crate) mod settings;

/// 按当前语言与状态重建整条菜单。语言切换之后必须走这里，因为标签在装填时就被拷成
/// UTF-16 写进 `HMENU`，改 `TextKey` 表不会自动传到一个已经建好的菜单上。
pub(crate) fn rebuild_menu(context: &WindowContext, hwnd: HWND) -> Result<()> {
    menu_bar::install(hwnd, &menu_bar::MenuState::from(context))
}

pub(crate) fn open_association_settings(hwnd: HWND) -> Result<()> {
    associations::open_settings(hwnd)
}

pub(crate) fn set_explorer_open_command(enabled: bool) -> Result<()> {
    if enabled {
        associations::add_explorer_verb()
    } else {
        associations::remove_explorer_verb()
    }
}

use std::{
    ffi::{OsString, c_void},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
            POINT, RECT, WPARAM,
        },
        Graphics::Gdi::{
            BeginPaint, EndPaint, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromWindow, PAINTSTRUCT, ScreenToClient,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetKeyState, ReleaseCapture, SetCapture, VK_0, VK_1, VK_C, VK_CONTROL, VK_DELETE,
                VK_END, VK_F, VK_F4, VK_H, VK_HOME, VK_LEFT, VK_N, VK_NEXT, VK_O, VK_OEM_COMMA,
                VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_R, VK_RIGHT, VK_SHIFT,
                VK_TAB,
            },
            Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP},
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
                DefWindowProcW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetWindowLongPtrW,
                IDC_ARROW, IsZoomed, LoadCursorW, MINMAXINFO, PostMessageW, RegisterClassW,
                SC_MAXIMIZE, SC_RESTORE, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER,
                SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CANCELMODE, WM_CAPTURECHANGED,
                WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
                WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_INITMENUPOPUP, WM_KEYDOWN,
                WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
                WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
                WM_MOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE,
                WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER, WNDCLASSW,
                WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
            },
        },
    },
    core::{Error, w},
};

use crate::{
    app::{WindowAction, WindowContext},
    diagnostics::Metric,
    i18n::{self, TextKey, t},
    settings::user_state_dir,
};

/// 根据主窗口所在显示器的物理分辨率与当前 DPI 更新棋盘格宽。
pub(crate) fn sync_checker_cell_px(hwnd: HWND, shared: &crate::app::Shared) {
    let dpi = window_dpi(hwnd);
    let (mon_w, mon_h) = monitor_physical_size(hwnd, shared).unwrap_or((0, 0));
    let cell_px = crate::checker::cell_px_for_screen(mon_w, mon_h, dpi);
    shared.set_checker_cell_px(cell_px);
}

fn monitor_physical_size(hwnd: HWND, shared: &crate::app::Shared) -> Option<(u32, u32)> {
    // SAFETY: MonitorFromWindow 与 GetMonitorInfoW 仅查询窗口所在显示器的几何信息。
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    shared.update_monitor(monitor.0 as isize);
    if monitor.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize 已按结构尺寸填好，系统只在同步调用期间写入栈上的 info。
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return None;
    }
    let width = (info.rcMonitor.right - info.rcMonitor.left).max(0) as u32;
    let height = (info.rcMonitor.bottom - info.rcMonitor.top).max(0) as u32;
    (width > 0 && height > 0).then_some((width, height))
}

const WINDOW_WIDTH: i32 = 1100;
const WINDOW_HEIGHT: i32 = 760;

/// 最小跟踪尺寸（逻辑像素）。宽度下限要容得下菜单条五项与标题栏最短的一条信息；
/// 高度下限要容得下菜单条加一条能用的画布。低于这个尺寸，界面已经无法完成任务，
/// 而不是"有点挤"。公开给用例做换算比对，避免测试自己抄一份数字导致两边一起错。
pub(crate) const MIN_TRACK_WIDTH_DIP: i32 = 420;
pub(crate) const MIN_TRACK_HEIGHT_DIP: i32 = 260;

/// 把键盘焦点明确还给画布。
///
/// 模态对话框关闭后系统会把激活还给 owner 窗口，但"激活"不等于"焦点落在客户区"：画布上现在
/// 叠着反馈层的子控件（空态按钮、播放条），焦点可能停在它们身上，方向键就不再翻图。
/// 非前台时这次调用会失败，那是可接受的——用户此刻在别的程序里，回来时系统会给回焦点。
pub(crate) fn focus_canvas(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    // SAFETY: hwnd 属于当前 UI 线程；SetFocus 只改焦点，不移动窗口也不改 Z 序。
    let _ = unsafe { SetFocus(Some(hwnd)) };
}

#[cfg(test)]
thread_local! {
    // 合成消息不会改变 User32 记录的 DPI。仅覆盖本线程正在测试的 HWND。
    static TEST_DPI: std::cell::Cell<Option<(HWND, u32)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn send_test_dpi(hwnd: HWND, dpi: u32, mut suggested: RECT) {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    let old = TEST_DPI.replace(Some((hwnd, dpi)));
    // SAFETY: 测试线程拥有隐藏主窗口，建议矩形在同步分派及嵌套的尺寸消息期间有效。
    unsafe {
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM((dpi | dpi << 16) as usize)),
            Some(LPARAM((&raw mut suggested) as isize)),
        )
    };
    TEST_DPI.set(old);
}

/// 窗口当前的 DPI。取不到（窗口还没关联 DPI 上下文）时按 96 处理，绝不让 0 参与除法。
pub(crate) fn window_dpi(hwnd: HWND) -> u32 {
    #[cfg(test)]
    if let Some((_, dpi)) = TEST_DPI.get().filter(|(window, _)| *window == hwnd) {
        return dpi;
    }
    // SAFETY: 只查询窗口属性，不改动窗口状态。
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi }
}

/// 普通运行记住的窗口位置与尺寸。只记几何，不记最大化状态：恢复时保持普通窗口更可控，
/// 也不会与无边框全屏的事务互相干扰。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowGeometry {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// 状态文件路径。测试构建里一律返回 `None`，探针不得在宿主机器上留文件。
fn state_path() -> Option<PathBuf> {
    Some(user_state_dir()?.join("state.json"))
}

/// 序列化成扁平 JSON。手写而不是引入 serde：只有四个整数，多一个依赖不划算，
/// 而且解析端与写出端必须同规则，放在一起最容易核对。
fn encode_geometry(geometry: WindowGeometry) -> String {
    format!(
        "{{\"x\":{},\"y\":{},\"width\":{},\"height\":{}}}",
        geometry.x, geometry.y, geometry.width, geometry.height
    )
}

/// 解析状态文件。任何缺字段、非数字、溢出的情况都返回 `None`，由调用方退回默认窗口位置；
/// 坏文件不值得让程序启动失败。
fn decode_geometry(text: &str) -> Option<WindowGeometry> {
    let mut taken = [0i32; 4];
    for (index, key) in ["x", "y", "width", "height"].iter().enumerate() {
        let marker = format!("\"{key}\":");
        let start = text.find(&marker)? + marker.len();
        let digits: String = text[start..]
            .trim_start()
            .chars()
            .take_while(|ch| *ch == '-' || ch.is_ascii_digit())
            .collect();
        taken[index] = digits.parse().ok()?;
    }
    Some(WindowGeometry {
        x: taken[0],
        y: taken[1],
        width: taken[2],
        height: taken[3],
    })
}

/// 把记住的几何钳制回当前虚拟桌面。拔掉副屏后旧坐标常常在屏幕外，没有这一步窗口就再也拖不回来。
/// `bounds` 是 (左, 上, 右, 下)；标题栏高度留作可见余量。
fn clamp_to_bounds(geometry: &mut WindowGeometry, bounds: (i32, i32, i32, i32)) -> bool {
    let (left, top, right, bottom) = bounds;
    if right <= left || bottom <= top {
        return false;
    }
    // 尺寸非法（0 或超过整个桌面）说明文件被改坏或 DPI 剧变，直接放弃恢复。
    if geometry.width <= 0
        || geometry.height <= 0
        || geometry.width > right - left
        || geometry.height > bottom - top
    {
        return false;
    }
    let visible = 48;
    geometry.x = geometry.x.clamp(left, (right - visible).max(left));
    geometry.y = geometry.y.clamp(top, (bottom - visible).max(top));
    true
}

fn load_geometry() -> Option<WindowGeometry> {
    let path = state_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut geometry = decode_geometry(&text)?;
    // SAFETY: GetSystemMetrics 查询的是当前会话桌面度量，无参数也无指针。
    let bounds = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    clamp_to_bounds(&mut geometry, bounds).then_some(geometry)
}

/// 退出时保存几何。取正常态矩形，这样最大化状态下退出也不会记住一个铺满的坐标。
fn save_geometry(hwnd: HWND) {
    let Some(path) = state_path() else {
        return;
    };
    // SAFETY: WINDOWPLACEMENT 的 length 已按结构大小填写，hwnd 属于当前 UI 线程。
    let mut place = windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT {
        length: std::mem::size_of::<windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT>()
            as u32,
        ..Default::default()
    };
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowPlacement(hwnd, &mut place) }
        .is_err()
    {
        return;
    }
    let rect = place.rcNormalPosition;
    let geometry = WindowGeometry {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    };
    if geometry.width <= 0 || geometry.height <= 0 {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 写失败只影响下次恢复，不该让关闭流程出错。
    let _ = std::fs::write(path, encode_geometry(geometry));
}

pub(crate) fn create_main_window(context: &mut Box<WindowContext>) -> Result<HWND> {
    // SAFETY: 模块句柄来自当前进程；返回的 HINSTANCE 在程序运行期间有效，这里只用于注册窗口类。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    let instance = HINSTANCE(module.0);
    let class_name = w!("PixstrideStageAWindow");
    // SAFETY: None 表示加载 IDC_ARROW 标识的系统光标资源；该资源不依赖调用方缓冲区或短期句柄。
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.context("加载系统箭头光标失败")?;
    let window_class = WNDCLASSW {
        // WS_CLIPCHILDREN 是画布反馈层能不能被看见的关键一位：主窗口客户区由 D3D11 交换链覆盖
        // 整幅绘制，少了这一位，Present 与擦背景都会直接盖在反馈层的子窗口上——按钮作为窗口
        // 存在、IsWindowVisible 为真、矩形也在客户区内，但画面上永远看不到（实测 style 里
        // 这一位是 0，播放条三颗按钮 620/621/622 全部隐形）。
        style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hIcon: app_icon::class_icon(instance),
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszClassName: class_name,
        ..Default::default()
    };

    // SAFETY: `window_class` 及其回调指针在注册期间有效；引用的字符串均为静态 UTF-16 字面量。
    if unsafe { RegisterClassW(&window_class) } == 0 {
        // 类名是进程级资源，重复注册返回 ERROR_CLASS_ALREADY_EXISTS 而不是失败：同一个类描述
        // （同一个 window_proc、同一批样式）已经生效，复用即可。窗口销毁不会注销类，所以任何
        // "再次建窗"的路径——包括同一进程里并行的窗口化测试——都会走到这一支。只有别的错误
        // 才是真失败，此时保留 Win32 错误码向上报。
        // SAFETY: GetLastError 读取紧随其后的线程最后一次失败码。
        if unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(Error::from_thread()).context("注册 Win32 窗口类失败");
        }
    }

    let context_pointer = (&mut **context) as *mut WindowContext as *const c_void;
    // SAFETY: Box 中的 WindowContext 地址稳定，且其生命周期长于 HWND。WM_NCCREATE 将指针存入 GWLP_USERDATA。
    // SAFETY: UI 线程在 Box 析构前通过 WM_NCDESTROY 清除此指针；创建期间 lpCreateParams 保持有效。
    // 有历史几何就用它，没有就交给系统默认位置。测试构建永远走后者。
    let restored = context
        .preferences
        .remember_window
        .then(load_geometry)
        .flatten();
    let (x, y, width, height) = match restored {
        Some(geometry) => (geometry.x, geometry.y, geometry.width, geometry.height),
        None => (CW_USEDEFAULT, CW_USEDEFAULT, WINDOW_WIDTH, WINDOW_HEIGHT),
    };
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            w!("Pixstride"),
            // WS_CLIPCHILDREN 必须挂在**窗口**样式上，不是窗口类样式：塞进 `WNDCLASSW.style`
            // 会让 RegisterClassW 直接返回 ERROR_INVALID_PARAMETER(0x80070057)，应用起不来
            // （我踩过，实测退出码 1 + "注册 Win32 窗口类失败"）。
            // 少了这一位，画布的 D3D11 交换链整幅覆盖客户区时会盖掉反馈层子窗口：按钮作为窗口
            // 存在、IsWindowVisible 为真、矩形在客户区内，但画面上永远看不到。
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance),
            Some(context_pointer),
        )
    }
    .context("CreateWindowExW 创建主窗口失败")?;

    // 声明接收拖放，WM_DROPFILES 才会投递到本窗口。这一步失败不影响看图本身，
    // 因此忽略返回值：不让拖放可用性变成启动失败条件。
    // SAFETY: hwnd 刚由本线程创建且仍然有效，DragAcceptFiles 只设置窗口状态位。
    unsafe { DragAcceptFiles(hwnd, true) };

    if let Err(error) = menu_bar::install(hwnd, &menu_bar::MenuState::from(&**context)) {
        // SAFETY: hwnd 属于当前 UI 线程。先解除上下文绑定，再销毁创建失败的窗口。
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd)
                .context("窗口菜单安装失败，窗口也无法销毁")?;
        }
        return Err(error);
    }
    Ok(hwnd)
}

/// 回收站确认对话框。定稿（§4）要求：确认前能核对目标、**取消是默认动作**、按钮写清动作而不是
/// 「是 / 否」，并说明后果（可以从 Windows 回收站还原）。
///
/// 相对 MessageBox 的三点改变都对应真实失误：`MB_YESNO` 的两个字不含动作信息、回车默认落在
/// 第一个按钮上、正文只有一行路径没有后果说明。缩略图这一项没做：把已解码帧交给一个模态
/// 对话框需要额外的跨线程句柄交接，而核对用的关键信息（文件名 + 位置 + 后果）文字已经给全。
pub(crate) fn confirm_recycle(hwnd: HWND, path: &Path) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_DEFPUSHBUTTON, IDOK, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
        WS_TABSTOP,
    };

    // 对话框里「取消」用 IDOK（回车默认落点）、「移入回收站」用 IDYES：这两个标准值同时也是
    // 对话框管理器对 Esc / 关闭按钮的返回值来源，换成自定义 ID 会让 Esc 不再等于取消。
    // `MESSAGEBOX_RESULT` 在 windows 0.62 里包的是 i32，控件 ID 要 u16，这里显式取一次。
    let cancel_id = IDOK.0 as u16;
    let confirm_id = IDYES.0 as u16;

    let title = t(TextKey::RecycleTitle);
    let body = i18n::formatted(TextKey::RecycleBody, &[&path.display().to_string()]);
    let consequence = crate::page_text::p(crate::page_text::PageKey::RecycleConsequence);
    let cancel = t(TextKey::DialogCancel);
    let confirm = t(TextKey::ContextRecycle);

    let mut template = dialog_template::DialogTemplate::new(title, 330, 108);
    template.add(
        dialog_template::STATIC,
        u16::MAX,
        &body,
        [10, 10, 310, 26],
        0,
    );
    template.add(
        dialog_template::STATIC,
        u16::MAX,
        consequence,
        [10, 40, 310, 14],
        0,
    );
    template.add(
        dialog_template::BUTTON,
        cancel_id,
        cancel,
        [148, 72, 80, 18],
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    template.add(
        dialog_template::BUTTON,
        confirm_id,
        confirm,
        [234, 72, 86, 18],
        WS_TABSTOP.0,
    );
    // SAFETY: owner 属于当前 UI 线程；模板在构造时把标签拷成 UTF-16，四个 String
    // 在整个同步调用期间存活。
    let answer = unsafe { template.run(hwnd, Some(recycle_proc), LPARAM(0)) };
    let answer = match answer {
        Ok(value) => value,
        Err(_) => {
            // 模板创建失败就退回系统消息框：确认这一步不能因为样式问题被跳过。
            let text: Vec<u16> = format!("{body}\n\n{consequence}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let wide_title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            // SAFETY: hwnd 属于当前 UI 线程，两个缓冲在整个同步调用中保持有效。
            return unsafe {
                MessageBoxW(
                    Some(hwnd),
                    windows::core::PCWSTR(text.as_ptr()),
                    windows::core::PCWSTR(wide_title.as_ptr()),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                ) == IDYES
            };
        }
    };
    // 只有确认按钮算数；取消、Esc、点关闭都返回 false。
    answer == i64::from(confirm_id) as isize
}

/// 回收站确认框的回调：三个出口（取消 / 确认 / Esc）都直接结束对话框，其余消息交回管理器。
unsafe extern "system" fn recycle_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    _: LPARAM,
) -> isize {
    if message != windows::Win32::UI::WindowsAndMessaging::WM_COMMAND {
        return 0;
    }
    // wparam 低 16 位是控件 ID。三个出口都直接结束对话框，其余通知交回对话框管理器。
    let id = (wparam.0 & 0xFFFF) as u16;
    if [1u16, 2, 6].contains(&id) {
        // SAFETY: 本线程创建的模态对话框，EndDialog 只结束它自己的循环。
        // 1=IDOK（取消按钮）、6=IDYES（移入回收站）、2=IDCANCEL（Esc 与关闭按钮）。
        let _ = unsafe {
            windows::Win32::UI::WindowsAndMessaging::EndDialog(hwnd, i64::from(id) as isize)
        };
        return 1;
    }
    0
}

/// 从 shell 传入的 HDROP 中读出全部拖放路径。
///
/// 先问数量再逐条取，缓冲区长度始终按 `DragQueryFileW` 回报的字符数分配；
/// 读不到条目就跳过，绝不臆造文件名。调用方负责 `DragFinish`。
pub(crate) fn dropped_paths(wparam: WPARAM) -> Vec<PathBuf> {
    if wparam.0 == 0 {
        return Vec::new();
    }
    let hdrop = HDROP(wparam.0 as *mut c_void);
    // SAFETY: hdrop 由 shell 分配并在调用方 DragFinish 之前保持有效；u32::MAX 表示只问数量。
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        // SAFETY: 同上；传 None 表示只要该条目的字符长度。
        let length = unsafe { DragQueryFileW(hdrop, index, None) };
        if length == 0 {
            continue;
        }
        let mut buffer = vec![0u16; (length + 1) as usize];
        // SAFETY: buffer 至少 length + 1 个 u16，写入字符数不会超过 length（不含终止符）。
        let written = unsafe { DragQueryFileW(hdrop, index, Some(&mut buffer)) };
        if written == 0 || written as usize > buffer.len() {
            continue;
        }
        paths.push(PathBuf::from(OsString::from_wide(
            &buffer[..written as usize],
        )));
    }
    paths
}

/// 注销主窗口类。正式进程每个进程只注册一次、退出时由系统连同类一起回收；只有需要在同一进程内
/// 反复建窗的 Release 探针调用它，类名字面量因此继续留在本模块，不泄漏到调用方。
#[cfg(test)]
pub(crate) fn unregister_main_window_class() -> Result<bool> {
    use windows::Win32::UI::WindowsAndMessaging::UnregisterClassW;
    // SAFETY: 只查询当前模块句柄；类名与本模块 create_main_window 注册的字面量一致。
    // 调用方保证该类下的窗口已全部销毁；仍有窗口时 UnregisterClassW 只返回失败，不产生副作用。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    let removed =
        unsafe { UnregisterClassW(w!("PixstrideStageAWindow"), Some(HINSTANCE(module.0))) }.is_ok();
    Ok(removed)
}

pub(crate) fn show_main_window(hwnd: HWND) {
    // 测试构建（含 Release 无人值守探针）显示窗口但不激活：探针在用户桌面上运行
    // 时不应抢占前台焦点；正式 exe 的启动行为保持 SW_SHOW 不变。
    let cmd = if cfg!(test) {
        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE
    } else {
        windows::Win32::UI::WindowsAndMessaging::SW_SHOW
    };
    // SAFETY: 当前 UI 线程只对自己创建的 HWND 调用 ShowWindow。
    unsafe {
        let _ = ShowWindow(hwnd, cmd);
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE 的 lParam 指向有效的 CREATESTRUCTW；调用方保证创建参数中的指针覆盖窗口生命周期。
        // SAFETY: lParam 仅在当前 WM_NCCREATE 回调中解引用，且来自本模块传给 CreateWindowExW 的结构体。
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let context = create.lpCreateParams as *mut WindowContext;
        // SAFETY: 该指针来自本模块调用 CreateWindowExW 时传入的参数，且可存入指针宽度的窗口数据槽。
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, context as isize) };
    }

    // SAFETY: 只有 UI 线程的窗口过程读取此槽。WM_NCCREATE 初始化，WM_NCDESTROY 清除；消息循环退出后才释放 Box。
    let context_pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowContext;
    if context_pointer.is_null() {
        // SAFETY: WM_NCCREATE 之前或 WM_NCDESTROY 之后的消息使用系统默认处理，不访问应用指针。
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    // WM_SETICON 会同步进入窗口过程。先更新图标，再借用上下文或进入全屏消息处理。
    app_icon::on_message(hwnd, message, wparam);

    // SAFETY: 指针来自本 HWND 的活动 Box，当前线程即其 UI 所有者。
    // 全屏 API 会同步发送 WM_SIZE/DPI；先处理事务，避免独占 context 借用跨越这些回调。
    if let Some(result) =
        unsafe { fullscreen::handle_message(hwnd, message, wparam, lparam, context_pointer) }
    {
        return result;
    }

    // SAFETY: 只读取当前 HWND 的状态，借用在系统处理窗口命令前结束。
    if message == WM_LBUTTONDBLCLK
        && unsafe {
            !(*context_pointer).close_started
                && (*context_pointer).fullscreen.is_windowed()
                && (*context_pointer).input.double_click_maximize()
        }
    {
        // SAFETY: HWND 由本线程拥有。系统处理最大化或还原时会同步发出尺寸消息，此处没有持有窗口上下文引用。
        return unsafe {
            let command = if IsZoomed(hwnd).as_bool() {
                SC_RESTORE
            } else {
                SC_MAXIMIZE
            };
            DefWindowProcW(hwnd, WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0))
        };
    }

    // SAFETY: 该指针指向 WM_NCCREATE 安装的活动 Box；回调由窗口所属 UI 线程串行执行，不会并发修改它。
    let context = unsafe { &mut *context_pointer };

    match message {
        WM_MOUSEWHEEL if !context.close_started => {
            use input_bindings::Wheel;
            let delta = ((wparam.0 >> 16) as u16) as i16;
            match context.input.wheel() {
                Wheel::Zoom
                    if context.reader.mode != crate::app::reading::ReadingMode::Off
                        && wparam.0 & 0x0008 == 0 =>
                {
                    context.scroll_reading(delta);
                }
                Wheel::Zoom => {
                    let (x, y) = mouse_position(lparam);
                    let mut point = POINT { x, y };
                    // SAFETY: HWND 属于本 UI 线程且仍有效；point 是栈上的可写 POINT。
                    if unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
                        context.shared.zoom_at(
                            1.2f64.powf(f64::from(delta) / 120.0),
                            (f64::from(point.x), f64::from(point.y)),
                        );
                    }
                    // 滚轮这条不走 `process_window_action`（键盘与菜单走那条），标题必须在这里
                    // 自己跟上：画面变了、标题栏的百分数原地不动，用户就没法确认滚到了哪一档。
                    crate::app::refresh_title_if_image(context, hwnd);
                }
                Wheel::Browse => {
                    let by = context.input.wheel_navigation_delta(delta);
                    if by != 0 {
                        context.action =
                            Some(context.orient_input_action(WindowAction::NavigateOnce(by)));
                    }
                }
                Wheel::PanVertical => context.shared.pan_by(0.0, f64::from(delta) * 0.8),
                Wheel::Disabled => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK
            if !context.close_started
                && matches!(
                    (context.input.pan_button(), message),
                    (input_bindings::PanButton::Left, WM_LBUTTONDOWN)
                        | (
                            input_bindings::PanButton::Middle,
                            WM_MBUTTONDOWN | WM_MBUTTONDBLCLK
                        )
                ) =>
        {
            context.drag_position = Some(mouse_position(lparam));
            // SAFETY: 当前 UI 线程的 HWND 仍有效；捕获在松键、失焦或系统取消时释放。
            unsafe {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE if !context.close_started => {
            if let Some(previous) = context.drag_position {
                let next = mouse_position(lparam);
                context.shared.pan_by(
                    f64::from(next.0 - previous.0),
                    f64::from(next.1 - previous.1),
                );
                context.drag_position = Some(next);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            if matches!(
                (context.input.pan_button(), message),
                (input_bindings::PanButton::Left, WM_LBUTTONUP)
                    | (input_bindings::PanButton::Middle, WM_MBUTTONUP)
            ) {
                cancel_drag(context);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            context.drag_position = None;
            LRESULT(0)
        }
        WM_CANCELMODE => {
            cancel_drag(context);
            LRESULT(0)
        }
        WM_SIZE => {
            if !context.close_started {
                let mut client = RECT::default();
                if wparam.0 == SIZE_MINIMIZED as usize {
                    context.shared.resize(0, 0);
                // SAFETY: HWND 由本 UI 线程拥有，查询真实客户区物理像素，避免 WM_SIZE 的 16 位打包截断。
                } else if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
                    // 只拖动右边框也可能改变窗口占据面积最大的显示器。
                    sync_checker_cell_px(hwnd, &context.shared);
                    context.shared.resize(
                        (client.right - client.left).max(0) as u32,
                        (client.bottom - client.top).max(0) as u32,
                    );
                    // 画布反馈层是贴在客户区边角的子窗口，尺寸一变就要重新量位置。
                    context.notices.relayout(hwnd);
                    // Fit 的等效倍率随视口变（双击最大化、拖边框、进出全屏都落在这条消息上），
                    // 标题栏的百分数跟着换；最小化分支上面已单独走 resize(0,0)，不刷假数据。
                    crate::app::refresh_title_if_image(context, hwnd);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN if !context.close_started => {
            let input_started = Instant::now();
            // SAFETY: GetKeyState 查询当前 UI 线程键盘状态，不接收指针或外部缓冲区。
            let control_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            // SAFETY: 同上，Shift 也只读当前线程的键盘状态。
            let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            let key = wparam.0 as u32;
            if key == VK_TAB.0 as u32 && !control_down && context.notices.focus_first_button() {
                return LRESULT(0);
            }
            let action = context
                .input
                .key_action(
                    key,
                    control_down,
                    shift_down,
                    // lparam bit 30 标记系统自动重复。
                    lparam.0 & (1 << 30) != 0,
                )
                .map(|action| context.orient_input_action(action));
            context.input.track_key_down(key, action.as_ref());
            let repeated = lparam.0 & (1 << 30) != 0;
            context.action = match (repeated, action) {
                (true, Some(WindowAction::Next)) => Some(WindowAction::ContinueNavigation(1)),
                (true, Some(WindowAction::Previous)) => Some(WindowAction::ContinueNavigation(-1)),
                (true, Some(WindowAction::PageNext)) => Some(WindowAction::ContinueNavigation(10)),
                (true, Some(WindowAction::PagePrevious)) => {
                    Some(WindowAction::ContinueNavigation(-10))
                }
                (_, action) => action,
            };
            context
                .shared
                .record(Metric::InputHandling, input_started.elapsed());
            LRESULT(0)
        }
        WM_DROPFILES if !context.close_started => {
            // wparam 是 shell 持有的 HDROP，必须用 DragQueryFileW 读取并由 Shell 释放；
            // 这里只取第一个路径，拖多个文件时不做队列，避免与"拖入即切换"的直觉冲突。
            let paths = dropped_paths(wparam);
            // SAFETY: hdrop 由 shell 分配并交给本窗口，读完必须 DragFinish 释放，否则句柄泄漏。
            unsafe { DragFinish(HDROP(wparam.0 as *mut c_void)) };
            if let Some(path) = paths.into_iter().next() {
                context.action = Some(WindowAction::OpenPath(path));
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK if !context.close_started => {
            let snapshot = context.shared.current_snapshot();
            context.action = context
                .input
                .double_click(snapshot.view_mode)
                .map(|action| context.orient_input_action(action));
            LRESULT(0)
        }
        WM_CONTEXTMENU if !context.close_started => {
            // lparam 是屏幕坐标（低 16 位 x、高 16 位 y，有符号）；wparam 只是"被右键的句柄"，
            // 在非客户区触发时为 -1，这里不参与判定。
            cancel_drag(context);
            let mut point = POINT {
                x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
            };
            if point.x == 0 && point.y == 0 {
                // 键盘 Menu 键与部分触摸来源会给出 (0,0)，那不是"屏幕左上角"而是"没提供位置"；
                // 这时用真实光标位置更符合直觉。取不到就维持原值，菜单会落在左上角而不是失败。
                let mut cursor = POINT::default();
                // SAFETY: 只查询当前线程的光标位置到一个栈上结构。
                if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
                    point = cursor;
                }
            }
            // 九项命令的绑定串来自当前键位配置，菜单条与按键入口用同一份 InputBindings。
            if let Some(action) = show_context_menu(hwnd, point, context.input) {
                context.action = Some(action);
            }
            LRESULT(0)
        }
        // 各顶层菜单按正常 Windows 下拉展开（包括「设置」下拉首项打开设置对话框），
        // 避免鼠标从「文件」划向「浏览」时路过「设置」误弹模态设置窗。
        WM_INITMENUPOPUP if !context.close_started => {
            let menu = windows::Win32::UI::WindowsAndMessaging::HMENU(wparam.0 as *mut c_void);
            menu_bar::update_checks(menu, &menu_bar::MenuState::from(&*context));
            LRESULT(0)
        }
        WM_TIMER if !context.close_started && wparam.0 == crate::app::reading::SLIDESHOW_TIMER => {
            if context.action.is_none() {
                context.action = Some(WindowAction::SlideshowTick);
            }
            LRESULT(0)
        }
        WM_COMMAND if !context.close_started => {
            // lparam 为 0 表示来自菜单或加速键；非 0 表示来自子窗口控件——画布反馈层
            // （空态按钮、播放条、失败卡）就是子窗口。两类各有各的 ID 空间，互不解释对方。
            let from_menu = lparam.0 == 0;
            let id = (wparam.0 & 0xFFFF) as u32;
            if from_menu {
                if let Some(action) = action_for_command(id) {
                    context.action = Some(action);
                }
            } else if let Some(intent) = context.notices.command(wparam) {
                // 反馈层的按钮只转成**已有动作**，不发明第二套语义：与菜单、按键同一条路。
                let action = match intent {
                    notice::NoticeIntent::Open => WindowAction::Open,
                    notice::NoticeIntent::RecentFolders => WindowAction::RecentFolders,
                    notice::NoticeIntent::Previous => WindowAction::Previous,
                    notice::NoticeIntent::Next => WindowAction::Next,
                    notice::NoticeIntent::TogglePlay => WindowAction::ToggleAnimation,
                    notice::NoticeIntent::FrameBack => WindowAction::FrameStepBackward,
                    notice::NoticeIntent::FrameForward => WindowAction::FrameStepForward,
                    // 收起失败卡时同步清掉主控的 `context.alert`，避免它继续霸占最高优先级挡住后续反馈。
                    notice::NoticeIntent::Dismiss => {
                        context.alert = None;
                        return LRESULT(0);
                    }
                };
                if context.action.is_none() {
                    context.action = Some(action);
                }
            }
            LRESULT(0)
        }
        WM_KEYUP if !context.close_started => {
            let key = wparam.0 as u32;
            let direction = context.input.release_key(key);
            #[cfg(test)]
            let direction = direction.or_else(|| {
                // 诊断可直接注入导航进度，再用默认方向键发 WM_KEYUP。
                // 正式路径只接受在 WM_KEYDOWN 中实际记录过的物理键。
                if context.input.has_held_navigation() {
                    return None;
                }
                match key as u16 {
                    key if key == VK_LEFT.0 => Some(-1),
                    key if key == VK_RIGHT.0 => Some(1),
                    _ => None,
                }
            });
            if let Some(direction) = direction {
                context.navigation_key_released(direction, Instant::now());
            }
            LRESULT(0)
        }
        WM_KILLFOCUS if !context.close_started => {
            context.input.clear_navigation_key();
            cancel_drag(context);
            context.shared.end_navigation_progress();
            context.action = Some(WindowAction::StopNavigation);
            LRESULT(0)
        }
        // 最小跟踪尺寸。不设这一条，用户能把窗口缩到菜单条折行、标题栏字段全被省略号吃掉的
        // 宽度——到那时界面已经不能完成它的本职工作。数值按 DPI 换算一次，逻辑像素口径与
        // 设计稿一致（稿子的窄容器断点是 410/480/500px，这里取比它们更宽松的硬下限）。
        WM_GETMINMAXINFO => {
            // SAFETY: WM_GETMINMAXINFO 规定 lParam 指向本线程在本次调用期间可读写的 MINMAXINFO。
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let dpi = window_dpi(hwnd);
            let scale = |dip: i32| -> i32 { (dip * dpi as i32 + 48) / 96 };
            info.ptMinTrackSize.x = scale(MIN_TRACK_WIDTH_DIP);
            info.ptMinTrackSize.y = scale(MIN_TRACK_HEIGHT_DIP);
            LRESULT(0)
        }
        // 系统高对比度方案或字体设置变化时，重排一次画布反馈层以跟上最新的系统色与字体度量。
        WM_SETTINGCHANGE | WM_THEMECHANGED if !context.close_started => {
            if message == WM_SETTINGCHANGE {
                context.shared.invalidate_output();
            }
            context.notices.relayout(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED if !context.close_started => {
            // DPI 切换会改变客户区坐标系，不能延续旧拖动的起点。
            cancel_drag(context);
            // 反馈层的尺寸是 DIP 值，DPI 一变就要按新比例重排。下面的 SetWindowPos 会再触发一次
            // WM_SIZE，那里也会重排一次；这里先排一次是为了让新 DPI 立刻生效，不等系统回调。
            context.notices.relayout(hwnd);
            // SAFETY: WM_DPICHANGED 规定 lParam 指向建议的 RECT，且仅在本回调期间有效；SetWindowPos 会同步复制坐标。
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            let width = suggested.right - suggested.left;
            let height = suggested.bottom - suggested.top;
            // SAFETY: `hwnd` 属于当前 UI 线程，建议矩形使用屏幕像素坐标。
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            sync_checker_cell_px(hwnd, &context.shared);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_MOVE if !context.close_started => {
            if message == WM_DISPLAYCHANGE {
                context.shared.invalidate_output();
            }
            sync_checker_cell_px(hwnd, &context.shared);
            // SAFETY: 交由系统继续完成默认的移动/显示变更处理。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: BeginPaint 与 EndPaint 在拥有窗口的 UI 线程上配对调用，完成 WM_PAINT 验证。
            unsafe {
                BeginPaint(hwnd, &mut paint);
                let _ = EndPaint(hwnd, &paint);
            }
            if !context.close_started {
                context.shared.redraw();
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // 无边框全屏会移除 WS_OVERLAPPEDWINDOW（连同 WS_SYSMENU），DefWindowProc 因此不再把
        // 带 Alt 上下文的 F4 合成为 SC_CLOSE；这里显式还原该关闭路径。
        WM_SYSKEYDOWN
            if wparam.0 == VK_F4.0 as usize
                && lparam.0 & (1 << 29) != 0
                && !context.close_started =>
        {
            // SAFETY: 只向当前线程自有的 HWND 投递 WM_CLOSE，不触碰其他窗口或线程的队列。
            unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM::default(), LPARAM::default()) }
                .ok();
            LRESULT(0)
        }
        WM_CLOSE => {
            if !context.close_started {
                cancel_drag(context);
                // 在窗口仍处正常态时保存几何；再晚就只能读到已销毁或已缩放的矩形。
                if context.preferences.remember_window {
                    save_geometry(hwnd);
                }
                context.close_started = true;
                context.shared.request_shutdown();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // 子窗口随父窗口销毁是系统行为，但画刷与句柄记录要在这里交还，不能等 Drop 兜底。
            context.notices.destroy();
            context.fullscreen.destroy_detached_menu(hwnd);
            // SAFETY: PostQuitMessage 只向当前 UI 线程的消息队列投递退出消息。
            unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: 调用方释放 Box 前先清空窗口回调上下文。
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            // SAFETY: 窗口数据槽已清空，DefWindowProcW 负责剩余的非客户区销毁过程。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        _ => {
            // SAFETY: 未处理的消息继续使用 Win32 默认行为。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// UI 切图、失焦或系统取消时终止左键拖动；不影响导航和播放状态。
pub(crate) fn cancel_drag(context: &mut WindowContext) {
    if context.drag_position.take().is_some() {
        // SAFETY: 仅 UI 消息/动作处理调用；只释放当前线程的捕获，先清空位置以处理重入的 CaptureChanged。
        let _ = unsafe { ReleaseCapture() };
    }
}

fn mouse_position(value: LPARAM) -> (i32, i32) {
    (
        (value.0 as u16 as i16) as i32,
        ((value.0 >> 16) as u16 as i16) as i32,
    )
}

/// CF_DIB 的注册格式编号。写常量而不是引 `Win32_System_Ole::CF_DIB`：那个常量住在 OLE 模块里，
/// 为一个文档固定的编号开整个特性面不划算。编号 8 由 Win32 剪贴板格式表定义。
const CLIPBOARD_FORMAT_DIB: u32 = 8;
/// CF_BITMAP 的标准格式编号，同上按文档常量写死。
const CLIPBOARD_FORMAT_BITMAP: u32 = 2;

/// 把 CF_DIB 负载解析成 `CreateDIBSection` 所需的节区描述：表头长度检查、正几何校验
/// （bottom-up 方向、宽高 > 0）、负载长度与几何一致、`BITMAPINFO` 构造。纯函数、零剪贴板
/// 副作用，默认套件直接单测（P7 收口：这四道护栏原先埋在 `copy_image_to_clipboard` 体内，
/// 而真实剪贴板探针 `#[ignore]` 不进默认套件也不进门禁，`biHeight` 翻负在探针之外无网）。
/// 返回的负载切片就是表头之后的原字节，调用方逐字搬入节区，两个位图格式按构造一致。
pub(crate) fn clipboard_dib_section_info(
    dib: &[u8],
) -> Result<(windows::Win32::Graphics::Gdi::BITMAPINFO, &[u8])> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER};
    // 表头就是 build_dib 刚写的那 40 字节，从这里取宽高而不是加参数：格式自洽由它独家保证。
    if dib.len() < crate::image::DIB_HEADER_BYTES {
        bail!("CF_DIB 负载不足 40 字节表头");
    }
    let width = i32::from_le_bytes(dib[4..8].try_into().expect("4 字节切片"));
    let height = i32::from_le_bytes(dib[8..12].try_into().expect("4 字节切片"));
    if width <= 0 || height <= 0 {
        bail!("CF_DIB 表头方向或尺寸非法：{width}x{height}");
    }
    let payload = &dib[crate::image::DIB_HEADER_BYTES..];
    if (width as u64) * 4 * (height as u64) != payload.len() as u64 {
        bail!("CF_DIB 负载长度与表头几何不符");
    }
    // DIB 节区即 HBITMAP：用与 CF_DIB 相同的 bottom-up 32bpp 几何建位图，像素由调用方把
    // 同一份负载逐字节搬进去——两个格式的像素必然一致，不存在"位图和 DIB 各画一份"的漂移面。
    let bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    Ok((bitmap_info, payload))
}

/// 把画面按**主流查看器交付的格式组合**放进剪贴板：
/// - `CF_BITMAP`（HBITMAP）：老派 GDI 程序唯一认识的图像格式——只交 CF_DIB 时它们在
///   "有没有位图"这一步就判无；
/// - `CF_DIB`：bottom-up 32bpp，`image::build_dib` 负责字节布局并有纯函数单测；
/// - 注册格式 `"PNG"`：Chromium 系应用（新版 QQ / 微信 / Discord）粘贴图像时优先读它。
///
/// P6 只交 top-down CF_DIB 一份，人工验收实测"画图能贴、QQ 拒收"；一次复制交齐三种，
/// 任何一个接收端在其它软件那里能用，在这里就能用。PNG 注册失败（返回 0）只降级为
/// 两格式，不影响 DIB/BITMAP 的交付。
///
/// 四处容易踩的地方写在代码里：
/// - `SetClipboardData` **成功之后负载的所有权归系统**（HGLOBAL 与 HBITMAP 都是），再
///   `GlobalFree`/`DeleteObject` 就是双重释放；所以每条路径只有移交失败才由本函数回收。
/// - `GlobalUnlock` 返回 FALSE 在 windows-rs 里统一映射成 `Err`，含义包括"块还有其他锁"，
///   不能当失败判据；这里是单次锁-拷-解，不因为它报错。
/// - 剪贴板是整机单锁资源，别的程序占着就打不开。这属于正常竞争，文案要能行动。
/// - `CloseClipboard` 必须无条件执行，否则失败路径会把整机的剪贴板锁死。
pub(crate) fn copy_image_to_clipboard(hwnd: HWND, dib: &[u8], png: Option<&[u8]>) -> Result<()> {
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::Graphics::Gdi::{CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HGDIOBJ};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    // 表头解析、正几何、负载长度与 BITMAPINFO 构造全在纯函数里，护栏由默认套件单测兜住；
    // 本函数只剩"建区 → 搬像素 → 移交"。
    let (bitmap_info, payload) = clipboard_dib_section_info(dib)?;
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: bmi 在调用期间存活；bits 由系统在本进程地址空间内分配并回传，长度由
    // 表头几何（width*4*height）决定，与下面拷贝的 payload 一致。
    let hbitmap = unsafe {
        CreateDIBSection(
            None,
            &bitmap_info,
            DIB_RGB_COLORS,
            &mut bits,
            Default::default(),
            0,
        )
    }
    .map_err(|error| anyhow::anyhow!("创建剪贴板位图失败：{error}"))?;
    if bits.is_null() {
        // SAFETY: 空指针意味着没有可写的像素区，句柄本身也归零；只需释放半成句柄。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        }
        bail!("CreateDIBSection 返回空像素指针");
    }
    // SAFETY: bits 指向刚由本函数按表头几何请求分配的 width*4*height 字节区；
    // `clipboard_dib_section_info` 已证明 payload 与其等长且区域不重叠。
    unsafe {
        std::ptr::copy_nonoverlapping(payload.as_ptr(), bits as *mut u8, payload.len());
    }
    let png_format: u32 = match png {
        // SAFETY: 宽字符串由 w! 生成，静态生命周期；注册失败（0）按缺格式降级。
        Some(_) => unsafe { RegisterClipboardFormatW(w!("PNG")) },
        None => 0,
    };

    // 在打开剪贴板**之前**准备失败，就不会留下"开而未关"的整机锁。以下全部失败路径都在闭包里。
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        // SAFETY: 移交还没开始，位图句柄仍归本函数。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        }
        return Err(anyhow::anyhow!("剪贴板正被其他程序占用，请稍后再试"));
    }
    // 移交前失败时负责回收 HBITMAP；移交成功后所有权已归系统，绝不能再 DeleteObject。
    let mut bitmap_owned = true;
    let result = (|| -> Result<()> {
        // SAFETY: 已持有剪贴板所有权。
        unsafe { EmptyClipboard() }.context("清空剪贴板失败")?;
        let put_global = |format: u32, bytes: &[u8]| -> Result<()> {
            // SAFETY: GMEM_MOVEABLE 是交给 SetClipboardData 的唯一合法形态；长度就是本次负载长度。
            let handle =
                unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.context("分配剪贴板内存失败")?;
            if handle.is_invalid() {
                return Err(anyhow::anyhow!(
                    "分配剪贴板内存失败：GlobalAlloc 返回空句柄"
                ));
            }
            // SAFETY: 句柄有效；返回指针的可用容量就是上面分配的字节数。
            let pointer = unsafe { GlobalLock(handle) } as *mut u8;
            if pointer.is_null() {
                // SAFETY: 尚未交给任何人，所有权仍在本闭包。
                let _ = unsafe { GlobalFree(Some(handle)) };
                return Err(anyhow::anyhow!("锁定剪贴板内存失败"));
            }
            // SAFETY: 源与目标都是本次调用内有效的字节缓冲，长度一致且区域不重叠。
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
                let _ = GlobalUnlock(handle);
            }
            // SAFETY: 格式编号是标准或已注册格式；句柄由本线程分配且尚未移交。
            // HGLOBAL 在 windows-rs 里是独立包装类型，而 SetClipboardData 收的是 HANDLE；
            // 两者都是同一个指针宽度的不透明句柄，这里只做类型转写，不复制所有权。
            if let Err(error) = unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) } {
                // SAFETY: 移交失败，所有权还在本闭包手上，必须由这里回收。
                let _ = unsafe { GlobalFree(Some(handle)) };
                return Err(error).context("写入剪贴板失败");
            }
            Ok(())
        };
        // 老 GDI 程序先找 CF_BITMAP：它排最前，也是三条里唯一交 HBITMAP 的。
        // SAFETY: 句柄由本函数 CreateDIBSection 分配且尚未移交。
        match unsafe { SetClipboardData(CLIPBOARD_FORMAT_BITMAP, Some(HANDLE(hbitmap.0))) } {
            Ok(_) => bitmap_owned = false,
            Err(error) => {
                // SAFETY: 移交失败，所有权仍在，必须回收，否则每次失败泄漏一个 GDI 对象。
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(hbitmap.0));
                }
                bitmap_owned = false;
                return Err(error).context("写入 CF_BITMAP 失败");
            }
        }
        put_global(CLIPBOARD_FORMAT_DIB, dib)?;
        if let Some(png_bytes) = png
            && png_format != 0
        {
            put_global(png_format, png_bytes)?;
        }
        Ok(())
    })();
    if result.is_err() && bitmap_owned {
        // SAFETY: 上面已 DeleteObject 的路径都把 bitmap_owned 置了 false，这里只兜残路径。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        }
    }
    // SAFETY: 与 OpenClipboard 配对；无论上面成败都必须释放整机剪贴板锁。
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// P7 删除流的执行序：**先静默、后尝试、失败间隔重试**。顺序由本函数固定——调用点写不出
/// "忘了先静默"的删除（静默不是可选步骤，而是执行器的第一个参数）。
/// 三个闭包都可注入，单元测试不碰真 shell、更不碰宿主回收站。
pub(crate) fn recycle_with_quiesce<T>(
    quiesce: &dyn Fn(),
    attempt: &dyn Fn() -> std::result::Result<(), T>,
    wait: &dyn Fn(),
    attempts: u32,
) -> std::result::Result<u32, (u32, T)> {
    assert!(attempts >= 1, "至少尝试一次");
    quiesce();
    let mut used = 1u32;
    loop {
        match attempt() {
            Ok(()) => return Ok(used),
            Err(error) => {
                if used >= attempts {
                    return Err((used, error));
                }
                wait();
                used += 1;
            }
        }
    }
}

/// 把一个文件送进回收站。`FOF_ALLOWUNDO` 是这条路径存在的**前提**：
/// 用户按 Delete 期待的是"能撤回"，不是"永久销毁"，所以任何改动都不许把它降级成直删。
///
/// `pFrom` 要求"双个 NUL 结尾"的路径串（列表以空串收尾），这是 shell 的旧约定，
/// 少一个 NUL 会读到越界内存——下面构造时显式补了两个 0。
///
/// 标志取 `FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION`，再加 `FOF_NOERRORUI`：
/// 失败由本函数返回错误码，交给上层用中文提示呈现。不 suppress 系统错误框的话用户会同时看到
/// 两份提示，而且那个框是模态的，会把消息循环卡在原地。
pub(crate) fn recycle_file(path: &Path) -> Result<()> {
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    // 路径本身带 NUL 会被 shell 误判成列表结束，先拒绝掉。
    let file = path.to_string_lossy();
    if file.contains('\0') {
        bail!("文件名里含有非法的空字符，已拒绝删除：{file}");
    }
    let buffer: Vec<u16> = file.encode_utf16().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(buffer.as_ptr()),
        pTo: windows::core::PCWSTR::null(),
        // 结构里的 fFlags 是裸 u16（这个结构跟随旧 Win32 头文件，不是 newtype），
        // 所以标志取出来再降位宽；四个标志都在 u16 范围内，越界会在这里 panic 而不是静默截断。
        fFlags: u16::try_from((FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI).0)
            .expect("shell 操作标志超出 u16 范围"),
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: windows::core::PCWSTR::null(),
    };
    // SAFETY: `buffer` 与 `operation` 都在本次同步调用期间存活，且 buffer 以双 NUL 收尾；
    // hwnd 取默认值（无拥有窗口），因此不会与正在处理的消息重入。
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(anyhow::anyhow!(
            "移入回收站失败（shell 错误码 0x{code:08X}）：{}",
            path.display()
        ));
    }
    if operation.fAnyOperationsAborted.as_bool() {
        bail!("移入回收站被取消：{}", path.display());
    }
    Ok(())
}

/// 虚拟键与修饰位 → 窗口动作。这张表单独成为函数，是为了让"哪个键触发什么"第一次可以在
/// 不建窗口、不发消息的前提下被逐条判定（`src/app/interaction_tests.rs`）。
///
/// `key_repeat` 是 `WM_KEYDOWN` 的 lparam bit 30：按住不放时系统会连续投同一条消息。
/// 翻图与缩放必须吃重复（长按连翻），而显示方向与取样模式必须**只认首次按下**——
/// 否则按住 R 会在几秒内把画面转成幻灯片，按住 N 会让标题栏抖动。
pub(crate) fn key_action(
    vkey: u32,
    control_down: bool,
    shift_down: bool,
    key_repeat: bool,
) -> Option<WindowAction> {
    match (vkey, control_down, shift_down, key_repeat) {
        (0x44, false, false, false) => Some(WindowAction::ToggleSpread),
        (0x44, false, true, false) => Some(WindowAction::ToggleSpreadOffset),
        (0x44, true, true, false) => Some(WindowAction::ToggleSpreadGap),
        (0x20, false, _, false) => Some(WindowAction::ToggleAnimation),
        (key, true, _, _) if key == VK_O.0 as u32 => Some(WindowAction::Open),
        (key, _, _, _) if key == VK_LEFT.0 as u32 => Some(WindowAction::Previous),
        (key, _, _, _) if key == VK_RIGHT.0 as u32 => Some(WindowAction::Next),
        (key, false, _, _) if key == VK_F.0 as u32 => Some(WindowAction::Fit),
        (key, false, _, _) if key == VK_1.0 as u32 => Some(WindowAction::NativePixels),
        // Home/End 与 PageUp/PageDown：长按目录时逐个按方向键太慢，这里给绝对与批量跳转。
        (key, false, _, _) if key == VK_HOME.0 as u32 => Some(WindowAction::First),
        (key, false, _, _) if key == VK_END.0 as u32 => Some(WindowAction::Last),
        (key, false, _, _) if key == VK_PRIOR.0 as u32 => Some(WindowAction::PagePrevious),
        (key, false, _, _) if key == VK_NEXT.0 as u32 => Some(WindowAction::PageNext),
        // 数字键区与主键盘的 +/- 在 VK_OEM_PLUS/MINUS 上是同一个虚拟键，shift 状态不区分，
        // 因此这里不加 control 条件也不至于吃掉 Ctrl+Plus。
        (key, false, _, _) if key == VK_OEM_PLUS.0 as u32 => Some(WindowAction::ZoomIn),
        (key, false, _, _) if key == VK_OEM_MINUS.0 as u32 => Some(WindowAction::ZoomOut),
        // 0 重置为适应窗口；1 仍是既有的原始像素（100%），两条不互相覆盖。
        (key, false, _, _) if key == VK_0.0 as u32 => Some(WindowAction::ResetView),
        // 显示镜像：H。Shift+H 与 H 同义，避免为同一个动作编出第二条语义；自动重复不触发。
        (key, false, _, false) if key == VK_H.0 as u32 => Some(WindowAction::FlipHorizontal),
        // 显示旋转：R 顺时针、Shift+R 逆时针。Shift 在这里**是**语义的一部分（两个方向），
        // 与 H 那条"Shift 不参与"正好相反，所以两条不能图省事合并成同一条件。
        (key, false, false, false) if key == VK_R.0 as u32 => Some(WindowAction::RotateClockwise),
        (key, false, true, false) if key == VK_R.0 as u32 => {
            Some(WindowAction::RotateCounterClockwise)
        }
        // Ctrl+C 复制当前画面。Shift 不参与（Ctrl+Shift+C 是同一个意图）；自动重复不触发，
        // 否则按住不放会一遍遍重写剪贴板，也会让别的程序反复丢失剪贴板链上的位置。
        (key, true, _, false) if key == VK_C.0 as u32 => Some(WindowAction::CopyImage),
        // N：切换放大取样模式。只认首次按下——按住会让标题栏在两档之间抖动。
        (key, false, _, false) if key == VK_N.0 as u32 => Some(WindowAction::ToggleSampling),
        // Delete：移入回收站。只认无修饰的首次按下——Ctrl+Delete / Shift+Delete 留给宿主，
        // 自动重复更不能让一次按住连着吃掉整叠照片。
        (key, false, false, false) if key == VK_DELETE.0 as u32 => Some(WindowAction::DeleteImage),
        // `.` / `,`：暂停时逐帧步进。只认首次按下——按住本该是「往前翻很多帧」，
        // 但单帧步进的用途是看清差异，连发只会让人看不清停在哪一帧。
        (key, false, _, false) if key == VK_OEM_PERIOD.0 as u32 => {
            Some(WindowAction::FrameStepForward)
        }
        (key, false, _, false) if key == VK_OEM_COMMA.0 as u32 => {
            Some(WindowAction::FrameStepBackward)
        }
        _ => None,
    }
}

/// 文件菜单里"打开图片或压缩包"的命令 ID。它不属于画布右键那九项，但和它们共用
/// `action_for_command` 这一条解释路径，所以单独留个常量而不是混进 `CONTEXT_BASE`。
const OPEN_COMMAND: u32 = 1;

/// 右键命令的 ID 起点。菜单条占用 100–313 与 1，这段留给画布右键，互不重叠：
/// `WM_COMMAND` 只有一张解释表，撞号就等于两个入口做同一件事时行为分叉。
const CONTEXT_BASE: u32 = 400;

/// 画布右键的唯一来源表：命令 ID、文案键、以及它映射回的**既有** `WindowAction`。
///
/// 设计稿定稿只有一层九项，顺序照抄，不再挂任何二级菜单；其余命令留在菜单条里。
/// 这张表同时喂给 `TrackPopupMenu` 与 `WM_COMMAND`，所以右键、菜单条、按键三条入口必然落在
/// 同一个动作上——想在右键里加一项，就得先有一个已存在的动作，并让它在主菜单里也能走到。
/// 标签走 `TextKey`：菜单文案与「键盘和鼠标」设置页里的动作名同源，切换语言时两处一起变。
fn menu_commands() -> Vec<(u32, TextKey, WindowAction)> {
    [
        (TextKey::ContextPrevious, WindowAction::Previous),
        (TextKey::ContextNext, WindowAction::Next),
        (TextKey::ContextJump, WindowAction::JumpToImage),
        (TextKey::ContextFit, WindowAction::Fit),
        (TextKey::ContextNative, WindowAction::NativePixels),
        (TextKey::ContextRotate, WindowAction::RotateClockwise),
        (TextKey::ContextCopy, WindowAction::CopyImage),
        (TextKey::ContextInfo, WindowAction::ImageInfo),
        // 破坏性动作放最后，写明去向是"进回收站"而不是"删除"。
        (TextKey::ContextRecycle, WindowAction::DeleteImage),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (key, action))| (CONTEXT_BASE + index as u32, key, action))
    .collect()
}

/// 命令 ID → 既有动作。画布右键、菜单条与 `WM_COMMAND` 三条入口共用这一份解释。
pub(crate) fn action_for_command(id: u32) -> Option<WindowAction> {
    if id == OPEN_COMMAND {
        return Some(WindowAction::Open);
    }
    menu_commands()
        .into_iter()
        .find(|(known, _, _)| *known == id)
        .map(|(_, _, action)| action)
        .or_else(|| menu_bar::action(id))
}

/// 按**文案键**取动作。只给测试用：ID 由表内位置推导，插一行就全体位移，用字面 ID 断言
/// "菜单某项 == 某按键"等于把行的位置当成契约。`TextKey` 才是用户看见的那个东西，
/// 而且它不随语言变化，比拿中文字面量当查询键更稳（本轮接入 R 时正被位置契约咬到两次）。
#[cfg(test)]
pub(crate) fn menu_action(key: TextKey) -> Option<WindowAction> {
    menu_commands()
        .into_iter()
        .find(|(_, known, _)| *known == key)
        .map(|(_, _, action)| action)
}

/// 菜单项标签 + 当前绑定。Win32 会把 `\t` 之后的文字右对齐成 accelerator 列，
/// 所以这里只需要把绑定串接在后面；没有键的动作只留标签，不留一个孤零零的制表符。
fn menu_item_text(key: TextKey, binding: Option<&str>) -> String {
    match binding {
        Some(chord) => format!("{}\t{chord}", t(key)),
        None => t(key).to_owned(),
    }
}

/// 弹出上下文菜单并返回用户选中的动作。
///
/// 用 `TPM_NONOTIFY | TPM_RETURNCMD` 而不是"发 WM_COMMAND"的经典写法：后者要求先
/// `SetForegroundWindow` 才能让菜单在点外面时正常关闭，而那会把前台从用户正在用的程序上抢走
/// （负责人明确反对过）。返回 0 表示用户按 Esc 或直接点了别处，此时不产生任何动作。
/// 菜单项由 `menu_commands()` 生成，命令 ID 与 `action_for_command` 共用同一张表。
/// 只有一层：设计稿定稿把九项直接摆在右键上，不再收进「更多操作」这类二级菜单。
fn show_context_menu(
    hwnd: HWND,
    at: POINT,
    input: input_bindings::InputBindings,
) -> Option<WindowAction> {
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu,
    };

    let menu = unsafe { CreatePopupMenu() }.ok()?;
    // 绑定串必须在转 UTF-16 之前先活过整个函数：String 一旦 drop，PCWSTR 就是悬垂指针。
    let commands = menu_commands();
    let labels: Vec<String> = commands
        .iter()
        .map(|(_, key, action)| menu_item_text(*key, input.binding_text(action).as_deref()))
        .collect();
    // 标签转 UTF-16：AppendMenuW 要的是以 0 结尾的宽字符串，生命周期必须覆盖整个调用。
    let wide: Vec<Vec<u16>> = labels
        .iter()
        .map(|label| label.encode_utf16().chain(Some(0)).collect())
        .collect();
    for ((id, _, _), units) in commands.iter().zip(&wide) {
        // SAFETY: `units` 是本函数持有的 UTF-16 缓冲且以 0 结尾，调用为同步，
        // wID 只取表内的正整数。
        if unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                *id as usize,
                windows::core::PCWSTR(units.as_ptr()),
            )
        }
        .is_err()
        {
            // SAFETY: 建了就一定要销毁，否则菜单句柄泄漏。
            unsafe {
                let _ = DestroyMenu(menu);
            }
            return None;
        }
    }
    // SAFETY: hwnd 属于当前 UI 线程且仍在消息处理栈内；坐标来自系统；菜单在返回后立即销毁。
    let chosen = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
            at.x,
            at.y,
            // nreserved：文档要求为 None（保留位）。
            None,
            hwnd,
            None,
        )
    };
    unsafe {
        let _ = DestroyMenu(menu);
    }
    // TrackPopupMenu 的返回值在失败时是 0 且伴随错误码；0 同时是"用户没选"，两者都不产生动作。
    u32::try_from(chosen.0).ok().and_then(action_for_command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右键菜单表的自检：定稿就是一层九项且顺序固定、ID 连续无空洞、每项都能映射回一个既有
    /// 动作，而且菜单里绝不出现"只该由机器产生"的动作。弹出菜单本身要人点，见文档人工验收项。
    #[test]
    fn menu_command_table_is_the_single_source_of_action_meaning() {
        let commands = menu_commands();

        // 定稿的九项与顺序。写成整表比对，是为了让"顺手加回一项"或"调个顺序"必须显式改这里，
        // 而不是在某次改动里静默发生——设计稿把这一层当成契约。
        let order: Vec<TextKey> = commands.iter().map(|(_, key, _)| *key).collect();
        assert_eq!(
            order,
            vec![
                TextKey::ContextPrevious,
                TextKey::ContextNext,
                TextKey::ContextJump,
                TextKey::ContextFit,
                TextKey::ContextNative,
                TextKey::ContextRotate,
                TextKey::ContextCopy,
                TextKey::ContextInfo,
                TextKey::ContextRecycle,
            ],
            "画布右键必须是一层九项且顺序照定稿"
        );

        // ID 必须从 CONTEXT_BASE 起连续：这样"手写 ID 撞号"在结构上不可能发生，
        // 且不会与菜单条（100–313）或文件菜单（OPEN_COMMAND=1）重叠。
        let ids: Vec<u32> = commands.iter().map(|(id, _, _)| *id).collect();
        let expected: Vec<u32> = (CONTEXT_BASE..CONTEXT_BASE + commands.len() as u32).collect();
        assert_eq!(ids, expected, "右键命令 ID 必须连续且不与其他入口重叠");
        assert!(
            !ids.contains(&OPEN_COMMAND),
            "右键 ID 段不得吃掉文件菜单的 OPEN_COMMAND"
        );
        assert!(
            ids.iter().all(|id| menu_bar::action(*id).is_none()),
            "右键 ID 与菜单条的命令号撞了，同一个 WM_COMMAND 会有两种解释"
        );

        // 标签非空且不重复（两项同名会让菜单变成谜面）。两种语言各查一遍。
        for locale in [crate::i18n::Locale::ZhCn, crate::i18n::Locale::En] {
            crate::i18n::with_locale(locale, || {
                let mut labels: Vec<&str> = commands.iter().map(|(_, key, _)| t(*key)).collect();
                assert!(
                    labels.iter().all(|label| !label.trim().is_empty()),
                    "菜单标签不能为空"
                );
                labels.sort_unstable();
                let before = labels.len();
                labels.dedup();
                assert_eq!(labels.len(), before, "菜单标签出现重复");
            });
        }

        // 每个 ID 都要能被解回动作；0（用户没选）与越界 ID 必须是 None。
        // WindowAction 只有部分变体实现 PartialEq，因此用 Debug 文本做逐 ID 回读比对。
        for (id, label, want) in &commands {
            assert_eq!(
                action_for_command(*id).map(|action| format!("{action:?}")),
                Some(format!("{want:?}")),
                "菜单项 {label:?}（ID {id}）取不回自己登记的动作"
            );
        }
        assert!(action_for_command(0).is_none(), "0 必须表示没有选择");
        assert!(
            action_for_command(9999).is_none(),
            "未登记的 ID 不得产生动作"
        );

        // 菜单只能是用户意图类动作。OpenPath / NavigationReleased / StopNavigation 是机器
        // 产生的（拖放、松键、失焦），出现在菜单里就等于给它们编第二条语义。
        for (_, label, action) in &commands {
            assert!(
                !matches!(
                    action,
                    WindowAction::OpenPath(_)
                        | WindowAction::NavigationReleased { .. }
                        | WindowAction::StopNavigation
                ),
                "菜单项 {label:?} 绑到了机器专用动作"
            );
        }
    }

    /// 键表与菜单表必须给出**同一套**动作语义：同一个意图在两条入口上是同一个枚举值。
    ///
    /// 查行按**文案键**而不是数字 ID：ID 由表内位置推导，插一行就全体位移，拿字面 ID 断言
    /// 等于把"这一行在第几位"当成了契约（本轮加旋转项时正踩在这个坑上）。文案键既不随位置
    /// 漂移，也不随语言变化，正是用户看见的那一项。
    #[test]
    fn menu_and_keyboard_agree_on_the_same_actions() {
        let action_of = |key: TextKey| -> WindowAction {
            menu_action(key).unwrap_or_else(|| panic!("右键菜单里没有 {key:?} 这一项"))
        };
        // 定稿九项里凡是有按键的，按键与菜单项必须落在同一个动作上。
        let pairs = [
            (TextKey::ContextPrevious, VK_LEFT.0 as u32, false, false),
            (TextKey::ContextNext, VK_RIGHT.0 as u32, false, false),
            (TextKey::ContextFit, VK_F.0 as u32, false, false),
            (TextKey::ContextNative, VK_1.0 as u32, false, false),
            (TextKey::ContextRotate, VK_R.0 as u32, false, false),
            (TextKey::ContextCopy, VK_C.0 as u32, true, false),
            (TextKey::ContextRecycle, VK_DELETE.0 as u32, false, false),
        ];
        for (key, vkey, control, shift) in pairs {
            assert_eq!(
                action_of(key),
                key_action(vkey, control, shift, false)
                    .unwrap_or_else(|| panic!("{key:?} 对应的按键 (vkey={vkey:#X}) 没有动作")),
                "菜单的 {key:?} 与按键 (vkey={vkey:#X}, ctrl={control}, shift={shift}) 不是同一个动作"
            );
        }
        // 右键每一项都要在菜单条或按键上也有同一条动作：右键不得发明第二套语义。
        for (_, key, action) in menu_commands() {
            assert!(
                menu_bar::covers(&action) || key_action_matches(&action),
                "右键项 {key:?} 的动作 {action:?} 只有右键一条路，菜单条和按键里没有它"
            );
        }
    }

    /// 某个动作是否由按键产生。扫描本项目键表里用到的键码，修饰键组合枚举三种常用情况。
    fn key_action_matches(action: &WindowAction) -> bool {
        // 这两个键只在测试断言里用到，导入留在测试模块内，免得正式构建出现未使用导入。
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
        let scan = [
            VK_LEFT.0 as u32,
            VK_RIGHT.0 as u32,
            VK_UP.0 as u32,
            VK_DOWN.0 as u32,
            VK_F.0 as u32,
            VK_0.0 as u32,
            VK_1.0 as u32,
            VK_R.0 as u32,
            VK_C.0 as u32,
            VK_H.0 as u32,
            VK_N.0 as u32,
            VK_DELETE.0 as u32,
            VK_HOME.0 as u32,
            VK_END.0 as u32,
            VK_PRIOR.0 as u32,
            VK_NEXT.0 as u32,
            0x20, // VK_SPACE，暂停/继续播放
        ];
        scan.into_iter().any(|vk| {
            [(false, false), (true, false), (false, true)]
                .into_iter()
                .any(|(control, shift)| {
                    key_action(vk, control, shift, false).as_ref() == Some(action)
                })
        })
    }

    /// 几何记忆的三段纯逻辑：编解码、坏文件拒绝、越界钳制。测试构建里 state_path() 恒为 None，
    /// 所以这里验的是解析与钳制本身，不去碰宿主机的 %LOCALAPPDATA%。
    #[test]
    fn window_geometry_round_trips_and_rejects_bad_state() {
        let geometry = WindowGeometry {
            x: -120,
            y: 34,
            width: 1440,
            height: 900,
        };
        let text = encode_geometry(geometry);
        assert_eq!(
            decode_geometry(&text),
            Some(geometry),
            "写出的自己读不回来：{text}"
        );
        // 负坐标是合法的（副屏常在主屏左侧），不能被解析成 0。
        assert_eq!(
            decode_geometry(r#"{"x":-1,"y":-2,"width":3,"height":4}"#).map(|g| (g.x, g.y)),
            Some((-1, -2))
        );
        for broken in [
            "",
            "{}",
            r#"{"x":1,"y":2,"width":3}"#,
            r#"{"x":"一","y":2,"width":3,"height":4}"#,
            r#"{"x":99999999999999,"y":2,"width":3,"height":4}"#,
            "not json at all",
        ] {
            assert_eq!(
                decode_geometry(broken),
                None,
                "坏状态必须整体拒绝而不是半采信：{broken:?}"
            );
        }
        // 测试构建里绝不落盘。
        assert_eq!(state_path(), None);
    }

    #[test]
    fn window_geometry_stays_reachable_after_a_monitor_change() {
        let bounds = (0, 0, 1920, 1080);
        let mut off_right = WindowGeometry {
            x: 4000,
            y: 100,
            width: 800,
            height: 600,
        };
        assert!(clamp_to_bounds(&mut off_right, bounds));
        assert!(
            off_right.x <= 1920 - 48 && off_right.x >= 0,
            "右侧离屏没有被拉回：{off_right:?}"
        );
        let mut off_top_left = WindowGeometry {
            x: -5000,
            y: -4000,
            width: 800,
            height: 600,
        };
        assert!(clamp_to_bounds(&mut off_top_left, bounds));
        assert!(
            off_top_left.x >= 0 && off_top_left.y >= 0,
            "左上离屏没有被拉回：{off_top_left:?}"
        );
        // 尺寸非法或桌面度量为空时放弃恢复，而不是把窗口压成一条线。
        let mut zero = WindowGeometry {
            x: 10,
            y: 10,
            width: 0,
            height: 600,
        };
        assert!(!clamp_to_bounds(&mut zero, bounds));
        let mut sane = WindowGeometry {
            x: 10,
            y: 10,
            width: 800,
            height: 600,
        };
        assert!(!clamp_to_bounds(&mut sane, (0, 0, 0, 0)));
        assert_eq!(
            sane,
            WindowGeometry {
                x: 10,
                y: 10,
                width: 800,
                height: 600
            },
            "拒绝恢复时不应顺手改动坐标"
        );
    }

    #[test]
    fn packed_mouse_coordinates_keep_both_signs() {
        let packed = u32::from((-1537i16) as u16) | (u32::from((-281i16) as u16) << 16);
        assert_eq!(mouse_position(LPARAM(packed as isize)), (-1537, -281));
    }

    /// 自己按 shell 的格式搭一个 HDROP 内存块，验证解析读回每一条路径。
    /// 这覆盖的是真正会读错的地方（偏移、fWide、双 NUL 结尾），不是重测 shell。
    #[test]
    fn dropped_paths_reads_every_entry_of_a_shell_blob() {
        use std::iter;
        // windows 0.62 把 GlobalFree 放在 Foundation 里，其余全局内存接口在 System::Memory。
        use windows::Win32::Foundation::GlobalFree;
        use windows::Win32::System::Memory::{
            GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
        };
        // 不写带盘符的绝对路径：文档与源码检查都禁止在仓库里出现本机路径，
        // 而解析逻辑只关心 UTF-16、空格与非 ASCII，相对名同样覆盖这些分支。
        let names = ["first.png", "目录 空格\\Ünicode.webp", "sub\\third.ico"];
        let mut wide: Vec<u16> = Vec::new();
        for name in names {
            wide.extend(name.encode_utf16().chain(iter::once(0)));
        }
        wide.push(0); // 列表结尾的额外 NUL
        const HEADER: usize = 20;
        let total = HEADER + wide.len() * 2;
        // SAFETY: GMEM_MOVEABLE 分配全局内存；长度覆盖头部与全部 UTF-16 数据。
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, total) }.expect("全局内存分配失败");
        // SAFETY: 刚分配的块未被释放；写入范围不超过 total 字节。
        unsafe {
            let base = GlobalLock(hmem) as *mut u8;
            assert!(!base.is_null(), "GlobalLock 返回空指针");
            (base as *mut u32).write(HEADER as u32); // pFiles：文件列表相对结构起始的偏移
            (base.add(4) as *mut i32).write(10); // pt.x
            (base.add(8) as *mut i32).write(20); // pt.y
            (base.add(12) as *mut i32).write(0); // fNC
            (base.add(16) as *mut i32).write(1); // fWide = 使用 Unicode
            std::ptr::copy_nonoverlapping(wide.as_ptr(), base.add(HEADER) as *mut u16, wide.len());
            // GlobalUnlock 返回 FALSE 有两种含义：真的失败，或块因其它持有者仍处于锁定计数中；
            // windows-rs 把两者都映射成 Err。DragQueryFileW 内部也会锁/解同一块内存，
            // 因此这里不拿它的返回值当判据——本用例要验的是路径解析，不是全局内存引用计数。
            let _ = GlobalUnlock(hmem);
        }
        let paths = dropped_paths(WPARAM(hmem.0 as usize));
        // SAFETY: 与上面的 GlobalAlloc 配对，读取已结束。释放失败只会在块仍被锁定时发生，
        // 那是上面同一条引用计数语义，不是解析缺陷；这里不让它变成不稳定断言。
        let _ = unsafe { GlobalFree(Some(hmem)) };
        let expected: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        assert_eq!(paths, expected, "拖放路径解析与 shell 结构不一致");

        // 空句柄必须安静地返回空列表，而不是解引用空指针。
        assert!(dropped_paths(WPARAM(0)).is_empty());
    }

    /// Delete 的真实通路：把一个**本用例自己创建的合成文件**送进回收站。
    ///
    /// 标 `#[ignore]` 是硬要求：它会动宿主的回收站，默认 `cargo test` 绝不许碰任何真实文件，
    /// 更不许往回收站里塞东西。判据分两半：
    /// - 自动可证的：调用返回成功、未 abort、原路径之后不再存在，且对同一路径再删一次会失败
    ///   （否则"静默没删成"也会一路绿灯）。
    /// - 只能人工确认的：文件确实出现在回收站里且可以被还原。回收站内容列举要走上层 shell 的
    ///   文件夹枚举，本用例不去抓那个，因此**这一条写在这里当作已知边界**，不当成已验证。
    #[test]
    #[ignore = "会真的写入宿主回收站；只在显式要求时运行，且只碰本用例自建的合成文件"]
    fn release_recycle_removes_a_synthetic_file_without_abort() -> Result<()> {
        use std::fs;
        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("pixstride-recycle-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("synthetic-delete-me.png");
        fs::write(&file, b"synthetic fixture, not a user file")?;
        assert!(file.exists(), "前置条件：合成文件必须先存在");

        let result = (|| -> Result<()> {
            recycle_file(&file)?;
            assert!(
                !file.exists(),
                "调用报告成功，但文件还在原处：说明删除其实没发生"
            );
            // 再删一次必须失败：路径已经不在了，shell 会返回非 0。
            // 这一条防的是"任何返回值都被当成成功"。
            let again = recycle_file(&file);
            assert!(
                again.is_err(),
                "对不存在的路径重复删除也报成功，说明返回值判定是空的"
            );
            println!(
                "RECYCLE synthetic_file_removed=true second_call_refused=true path={:?}",
                file.file_name().unwrap(),
            );
            println!("RECYCLE bin_membership=manual-acceptance (回收站内可还原需人工确认)");
            Ok(())
        })();
        // 收尾：真删除用例已经把文件移进回收站，这里只清目录本身。
        let _ = fs::remove_dir_all(&root);
        result
    }

    /// Ctrl+C 的真实通路：把 `build_dib` 与 `build_png` 的负载交给剪贴板，再逐字节读回。
    ///
    /// 标 `#[ignore]` 是硬要求：这个用例**真的会覆盖宿主机的剪贴板**，默认 `cargo test`
    /// 不该动用户正在粘贴的东西。字节怎么排已由 `src/image/dib_tests.rs` 的纯函数用例钉住，
    /// 这里只验 Win32 边界：**三种格式**（CF_BITMAP / CF_DIB / "PNG"）的编号、所有权移交，
    /// 以及系统没有替我们改写负载。函数名前缀是门禁契约的黑名单锚点，不许去掉。
    #[test]
    #[ignore = "会覆盖宿主剪贴板；只在显式要求时运行"]
    fn release_clipboard_carries_the_three_formats_we_handed_it() -> Result<()> {
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
        };

        // 3×2 的已知像素：行优先递增，任何翻行或截断都会立刻改变字节序列。
        let width = 3u32;
        let height = 2u32;
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|index| [index as u8, 40 + index as u8, 200 - index as u8, 255])
            .collect();
        let source = crate::image::SourceIdentity::read(std::path::Path::new("Cargo.toml"))?;
        let image = crate::image::DecodedImage {
            source,
            width,
            height,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: width * 4,
            pixels,
            animation_poster: None,
            _charge: None,
        };
        let expected = crate::image::build_dib(&image);
        assert_eq!(expected.len(), crate::image::DIB_HEADER_BYTES + 24);
        let expected_png = crate::image::build_png(&image)?;
        // PNG 负载必须有 PNG 签名，否则说明编码通路整个没跑起来。
        assert_eq!(&expected_png[..8], b"\x89PNG\r\n\x1a\n");

        // SAFETY: STATIC 是系统类，字符串是静态字面量；窗口隐藏，只由本线程拥有。
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("clipboard probe"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                64,
                48,
                None,
                None,
                None,
                None,
            )
        }?;

        let result = (|| -> Result<()> {
            copy_image_to_clipboard(hwnd, &expected, Some(&expected_png))?;
            // SAFETY: 只读取本次刚写入的格式；剪贴板在本次调用结束前关闭。
            if unsafe { OpenClipboard(None) }.is_err() {
                return Err(anyhow::anyhow!("读回时打不开剪贴板"));
            }
            let read = (|| -> Result<()> {
                // 这个函数在 windows-rs 里返回 Result<()>：格式不存在就是 Err，没有 BOOL 可读。
                unsafe { IsClipboardFormatAvailable(CLIPBOARD_FORMAT_DIB) }
                    .context("剪贴板里没有 CF_DIB，说明写入根本没被系统接受")?;
                // SAFETY: 上面已确认格式存在；返回的句柄由系统持有，本函数只读不释放。
                let handle = unsafe { GetClipboardData(CLIPBOARD_FORMAT_DIB) }
                    .context("读取剪贴板 CF_DIB 失败")?;
                // GetClipboardData 给的是 HANDLE，而 Global* 一族要 HGLOBAL；同为指针宽度的
                // 不透明句柄，这里只做类型转写。
                let block = HGLOBAL(handle.0);
                // SAFETY: 句柄来自系统且已确认存在。
                let pointer = unsafe { GlobalLock(block) } as *const u8;
                assert!(!pointer.is_null(), "CF_DIB 内存锁不住");
                // SAFETY: 长度向系统要（GlobalSize），不拿我们自己的期望值当依据。
                let size = unsafe { GlobalSize(block) };
                // SAFETY: 上面确认了指针非空，容量由同一句柄的 GlobalSize 给出。
                let got = unsafe { std::slice::from_raw_parts(pointer, size) }.to_vec();
                // SAFETY: 与上面的 GlobalLock 配对，只做解锁。
                let _ = unsafe { GlobalUnlock(block) };
                assert_eq!(got.len(), expected.len(), "剪贴板里的负载长度被改过");
                assert_eq!(got, expected, "剪贴板里的字节与我们交出去的不自洽");
                // 单独再钉一次方向：biHeight 必须是正的 2（bottom-up 正统方向，P7 换向的落点）。
                assert_eq!(i32::from_le_bytes(got[8..12].try_into().unwrap()), 2);

                // CF_BITMAP：必须存在且句柄非空。内容与 DIB 的同构由 CreateDIBSection
                // 的构造保证（同一份像素逐字节搬入），这里只验移交成功。
                unsafe { IsClipboardFormatAvailable(CLIPBOARD_FORMAT_BITMAP) }
                    .context("剪贴板里没有 CF_BITMAP，老派 GDI 程序会看空")?;
                let bitmap_handle = unsafe { GetClipboardData(CLIPBOARD_FORMAT_BITMAP) }
                    .context("读取 CF_BITMAP 句柄失败")?;
                assert!(!bitmap_handle.0.is_null(), "CF_BITMAP 句柄为空");

                // 注册格式 "PNG"：编号由系统当场分配，不写死。
                let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
                assert_ne!(png_format, 0, "注册 PNG 剪贴板格式失败");
                unsafe { IsClipboardFormatAvailable(png_format) }
                    .context("剪贴板里没有 PNG 格式")?;
                let png_handle =
                    unsafe { GetClipboardData(png_format) }.context("读取 PNG 负载失败")?;
                let png_block = HGLOBAL(png_handle.0);
                // SAFETY: 句柄来自系统且刚确认存在。
                let png_pointer = unsafe { GlobalLock(png_block) } as *const u8;
                assert!(!png_pointer.is_null(), "PNG 负载锁不住内存");
                // SAFETY: 长度同样向系统要。
                let png_size = unsafe { GlobalSize(png_block) };
                let got_png = unsafe { std::slice::from_raw_parts(png_pointer, png_size) }.to_vec();
                // SAFETY: 与上面的 GlobalLock 配对。
                let _ = unsafe { GlobalUnlock(png_block) };
                assert_eq!(got_png, expected_png, "剪贴板里的 PNG 与我们交出去的不自洽");
                Ok(())
            })();
            // SAFETY: 与 OpenClipboard 配对。
            unsafe {
                let _ = CloseClipboard();
            }
            read
        })();

        // SAFETY: 本线程拥有该窗口，且剪贴板已关闭。
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        result
    }

    /// 执行序契约：`recycle_with_quiesce` 必须先调用一次 quiesce，然后才开始 shell 尝试。
    /// 变异检验：把 quiesce() 挪到循环后或删掉，本用例立即红——这正是 P7 用户踩到的
    /// "会话没静默直接删" 的产品形状。
    #[test]
    fn recycle_quiesces_before_first_attempt() {
        let log: std::cell::RefCell<Vec<&'static str>> = std::cell::RefCell::new(Vec::new());
        let outcome: std::result::Result<u32, (u32, &str)> = recycle_with_quiesce(
            &|| log.borrow_mut().push("quiesce"),
            &|| {
                log.borrow_mut().push("attempt");
                Ok(())
            },
            &|| log.borrow_mut().push("wait"),
            4,
        );
        assert_eq!(outcome, Ok(1), "首次尝试就该成功并返回尝试次数");
        assert_eq!(
            log.borrow().as_slice(),
            &["quiesce", "attempt"][..],
            "静默必须严格发生在第一次尝试之前，且只静默一次"
        );
    }

    /// 重试语义：第 3 次成功 ⇒ 恰好等 2 次、总尝试 3 次；全失败 ⇒ 返回耗尽次数与末次错误。
    #[test]
    fn recycle_retries_until_settled_then_gives_up_with_count() {
        let waits = std::cell::Cell::new(0u32);
        let ok = recycle_with_quiesce(
            &|| {},
            &|| {
                if waits.get() < 2 {
                    Err(waits.get())
                } else {
                    Ok(())
                }
            },
            &|| {
                waits.set(waits.get() + 1);
            },
            5,
        );
        assert_eq!(ok, Ok(3), "第 3 次成功应上抛总尝试数");
        assert_eq!(waits.get(), 2, "失败两次之间等待两次，成功之后不再等待");

        // P7 收口补强：耗尽分支用**递增**错误值并记录等待次数。旧写法三次尝试交回的都是
        // 同一个常量错误，实现缓存首次错误照样绿；也没有任何断言钉"耗尽前恰好等待
        // attempts-1 次"。现在两个失败方向各有一行对账。
        let waits = std::cell::Cell::new(0u32);
        let tries = std::cell::Cell::new(0u32);
        let exhausted = recycle_with_quiesce(
            &|| {},
            &|| -> std::result::Result<(), u32> {
                tries.set(tries.get() + 1);
                Err(tries.get())
            },
            &|| waits.set(waits.get() + 1),
            4,
        );
        assert_eq!(
            exhausted,
            Err((4, 4)),
            "耗尽时必须带回**末次**错误与总次数，不是首次"
        );
        assert_eq!(waits.get(), 3, "耗尽前恰好等待 attempts-1 次");
        assert_eq!(tries.get(), 4, "预算 4 次就必须尝试满 4 次");
    }

    /// `CreateDIBSection` 护栏的纯函数单测（P7 收口新增，零剪贴板副作用）：
    /// 正常 bottom-up DIB 必须解析出 biHeight 为正且与几何逐字段一致的 BITMAPINFO，
    /// 负载切片与表头之后的原字节逐字节相同。变异检验 M-B5：把 helper 的
    /// `biHeight: height` 改成 `-height`，本用例立刻红。
    #[test]
    fn clipboard_dib_section_info_pins_bottom_up_geometry() {
        use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
        let (width, height): (i32, i32) = (3, 2);
        let payload: Vec<u8> = (0..(width * height * 4).unsigned_abs())
            .map(|i| i as u8 + 10)
            .collect();
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&width.to_le_bytes());
        dib.extend_from_slice(&height.to_le_bytes()); // 正高度 = bottom-up
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&BI_RGB.0.to_le_bytes());
        dib.resize(crate::image::DIB_HEADER_BYTES, 0);
        dib.extend_from_slice(&payload);

        let (info, got) = clipboard_dib_section_info(&dib).expect("合法 bottom-up DIB 不该被拒");
        let header = &info.bmiHeader;
        assert_eq!(
            header.biSize as usize,
            std::mem::size_of::<BITMAPINFOHEADER>(),
            "biSize 必须是 40 字节表头本身"
        );
        assert_eq!(header.biWidth, width);
        assert_eq!(header.biHeight, height);
        assert!(
            header.biHeight > 0,
            "交给 CreateDIBSection 的方向位必须为正（bottom-up）"
        );
        assert_eq!(header.biPlanes, 1);
        assert_eq!(header.biBitCount, 32);
        assert_eq!(header.biCompression, BI_RGB.0);
        assert_eq!(
            got,
            &payload[..],
            "负载必须就是表头之后的原字节，不许重排或截断"
        );
    }

    /// 四类坏输入必须全被拒绝（纯函数，零剪贴板副作用）：负高度、零宽、零高、截断表头、
    /// 负载长度与几何失配。任何一条放行，都会在探针之外的默认套件里无声流向真 clipboard API。
    #[test]
    fn clipboard_dib_section_info_rejects_bad_inputs() {
        let build = |width: i32, height: i32, payload_len: usize| -> Vec<u8> {
            let mut dib = vec![0u8; crate::image::DIB_HEADER_BYTES + payload_len];
            dib[0..4].copy_from_slice(&40u32.to_le_bytes());
            dib[4..8].copy_from_slice(&width.to_le_bytes());
            dib[8..12].copy_from_slice(&height.to_le_bytes());
            dib[12..14].copy_from_slice(&1u16.to_le_bytes());
            dib[14..16].copy_from_slice(&32u16.to_le_bytes());
            dib
        };
        assert!(
            clipboard_dib_section_info(&[0u8; crate::image::DIB_HEADER_BYTES - 1]).is_err(),
            "截断表头必须拒"
        );
        assert!(
            clipboard_dib_section_info(&build(3, -2, 24)).is_err(),
            "负高度必须拒"
        );
        assert!(
            clipboard_dib_section_info(&build(0, 2, 16)).is_err(),
            "零宽必须拒"
        );
        assert!(
            clipboard_dib_section_info(&build(3, 0, 12)).is_err(),
            "零高必须拒"
        );
        assert!(
            clipboard_dib_section_info(&build(3, 2, 20)).is_err(),
            "3x2 声称 24 字节负载却只给 20，必须拒"
        );
    }

    /// 至少一次：预算写 0 属于调用方 bug，宁可当场 panic 也不许静默零尝试报错。
    #[test]
    #[should_panic(expected = "至少尝试一次")]
    fn recycle_requires_at_least_one_attempt() {
        let _ = recycle_with_quiesce(&|| {}, &|| Ok::<(), ()>(()), &|| {}, 0);
    }
}
