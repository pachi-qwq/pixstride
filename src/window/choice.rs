//! 跳转到图片与最近文件夹共用的单选列表对话框。
//!
//! 两条入口共用一套外壳（DESIGN-SPEC §10 / §11）：跳转列表带筛选框、可以开到两万条成员；
//! 最近文件夹不筛选，靠「上级目录 › 目录名」把同名目录区分开。
//!
//! 规模是怎么扛住的：列表用 `LBS_NODATA | LBS_OWNERDRAWFIXED` 虚拟化，条目文本一直留在
//! 本模块的 [`State`] 里，控件只保存「视图行 → 原始下标」这一层映射（`rows`）。筛选因此
//! 退化成一次 `LB_SETCOUNT`，不再有两万次 `LB_ADDSTRING`。同时列表子类接管了离屏双缓冲
//! 绘制、折叠文本缓存与 `DwmFlush` 垂直同步像素级平滑滚屏（60/120/144/240Hz 自适应），
//! 并继续保留原生 `LISTBOX` 的选中下标、无障碍名与 `LBS_HASSTRINGS`（≤512 行）能力。
//!
//! 无障碍（定稿第 7 条，正面回答）：
//! 1. 虚拟化之后行文本不在控件里，`LB_GETTEXT` 取不到东西——**owner-draw + `LBS_NODATA`
//!    的行文本系统确实读不到**，UIA 代理只能报「第 N 项 / 共 M 项」。
//!    `probe_jump_twenty_thousand` 会把 `LB_GETTEXTLEN` 的实测值打进日志作为证据。
//! 2. 因此行数不超过 [`ACCESSIBLE_ROW_LIMIT`] 时保留 `LBS_HASSTRINGS`，每行都往控件塞真实
//!    文本，读屏可逐行朗读（最近文件夹 12 条永远走这条路，两万行才退到虚拟化）。
//! 3. 两种模式都额外保住两处：列表容器名用 `list_label`（`SetWindowTextW`，listbox 不绘制
//!    自己的窗口文本，MSAA 拿它当 accName）；选中行一变就把 `full` 写进「完整名称 / 完整
//!    路径」那个只读编辑框——标准控件，文本对辅助功能完全可见。
//! 4. 没做：给虚拟列表写 UIA fragment provider。`UiaReturnRawElementProvider` 属于
//!    `Win32_UI_UIAutomation`，本项目没启用该 feature 也不允许新增依赖，所以这个缺口留在
//!    回执里点名，不在本轮偷偷绕过。

use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    mem::size_of,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Globalization::{NORM_FORM, NormalizeString},
        Graphics::{
            Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
            // DrawTextW / 双缓冲 / 字体与系统配色调用只在这里出现；DT_* 与 LOGFONTW 同属 Gdi 命名空间。
            Gdi::{
                BeginPaint, BitBlt, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
                COLOR_WINDOWTEXT, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW,
                DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject, DrawTextW,
                EndPaint, FillRect, GetDC, GetObjectW, GetSysColor, GetSysColorBrush,
                GetTextExtentPoint32W, GetTextMetricsW, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ,
                InvalidateRect, LOGFONTW, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient,
                SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, UpdateWindow,
            },
        },
        Storage::FileSystem::GetLogicalDrives,
        System::{
            LibraryLoader::GetModuleHandleW,
            Memory::{
                MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
                PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
            },
        },
        UI::{
            // EM_SETCUEBANNER、ODS_SELECTED 与控件结构体在 0.62 归 Controls，不在 WindowsAndMessaging。
            Controls::{
                DRAWITEMSTRUCT, EM_GETCUEBANNER, EM_SCROLLCARET, EM_SETCUEBANNER, EM_SETSEL,
                ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, MEASUREITEMSTRUCT,
                NMHDR, ODS_SELECTED, SetScrollInfo, TCIF_TEXT, TCITEMW, TCM_GETCURSEL,
                TCM_GETITEMRECT, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE, TCS_SINGLELINE,
                TCS_TABS, WC_TABCONTROLW,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, SetFocus, VIRTUAL_KEY, VK_1, VK_3, VK_CONTROL, VK_DOWN,
                VK_END, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                BS_DEFPUSHBUTTON, CreateWindowExW, DLGC_WANTMESSAGE, DLGC_WANTTAB, EN_CHANGE,
                ES_AUTOHSCROLL, ES_MULTILINE, ES_READONLY, EndDialog, GWL_STYLE, GWLP_USERDATA,
                GetClientRect, GetDlgItem, GetParent, GetScrollInfo, GetWindowLongPtrW,
                GetWindowRect, HMENU, HWND_TOP, IDCANCEL, IDOK, IsWindowVisible, LB_ADDSTRING,
                LB_GETCURSEL, LB_RESETCONTENT, LB_SETCOUNT, LB_SETCURSEL, LB_SETITEMHEIGHT,
                LBN_DBLCLK, LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NODATA, LBS_NOINTEGRALHEIGHT,
                LBS_NOTIFY, LBS_OWNERDRAWFIXED, MSG, MoveWindow, PostMessageW, SB_BOTTOM,
                SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
                SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_TRACKPOS, SPI_GETWHEELSCROLLLINES,
                SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetDlgItemTextW,
                SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW,
                WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_DESTROY,
                WM_DRAWITEM, WM_ERASEBKGND, WM_GETDLGCODE, WM_GETFONT, WM_GETTEXT,
                WM_GETTEXTLENGTH, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_INITDIALOG,
                WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MEASUREITEM,
                WM_MOUSEWHEEL, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETFOCUS, WM_SETFONT,
                WM_SETREDRAW, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED, WM_VSCROLL, WS_BORDER,
                WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use super::dialog_template::{BUTTON, DialogTemplate, EDIT, LISTBOX, STATIC};
use super::font;
use crate::i18n::{TextKey, t};
use crate::page_text::{PageKey, formatted, p};
use crate::search::everything::{EverythingEvent, EverythingSearch, WM_APP_EVERYTHING_RESULTS};

const LIST: u16 = 100;
const FILTER: u16 = 101;
const CLEAR: u16 = 102;
const COUNT: u16 = 103;
const DETAIL_LABEL: u16 = 104;
const DETAIL_VALUE: u16 = 105;
const NOTICE_TITLE: u16 = 106;
const NOTICE_HINT: u16 = 107;
const FILTER_LABEL: u16 = 108;
const MODE_TABS: u16 = 109;

/// 按路径浏览模式下单个目录最多扫描的条目数，避免超大目录阻塞界面线程。
const PATH_SCAN_LIMIT: usize = 10_000;
/// 路径模式空列表启动时的默认可见行数，避免无图启动时对话框缩得过矮。
const EMPTY_JUMP_INITIAL_ROWS: usize = 8;

/// 列表平滑滚动的 VSync 节拍消息（由后台 `DwmFlush` 节拍器按显示器原生刷新率投递）。
const WM_APP_SCROLL_TICK: u32 = WM_APP + 0x21;
const LIST_SUBCLASS_ID: usize = 0x5058_434C;
/// 平滑滚动指数收敛时间常数（秒）：约 29 ms 半衰期，兼顾跟手响应与 120Hz+ 逐帧丝滑感。
const SMOOTH_SCROLL_TAU_SEC: f64 = 0.042;

/// 静态文本居中（`SS_CENTER`）。windows 0.62 把它和其余 `SS_*` 放在
/// `Win32::System::SystemServices::STATIC_STYLES` 里，而该 feature 没在本项目开启，Cargo.toml
/// 又不许动，所以按 Winuser.h 的常量值就地定义（值 1，与 crate 内 `STATIC_STYLES(1u32)` 一致）。
const SS_CENTER: u32 = 0x0001;

/// 行文本会存进控件、屏幕阅读器可以逐行朗读的行数上限。超过它才虚拟化。
const ACCESSIBLE_ROW_LIMIT: usize = 512;

/// 尾部保真时至少完整保留的字符数（设计稿 §10.1-5「尾段保底 12 字符」）。
const MIN_TAIL: usize = 12;

/// 主行长过这个字符数才展开底部的「完整名称」详情区，避免普通中等长度文件名白占一行。
const DETAIL_TRIGGER: usize = 36;

/// 折叠时的省略号，放在开头表示「前面还有，尾部是完整的」。
const ELLIPSIS: char = '…';

/// 同名目录靠上级区分时的分隔符：U+203A 两侧空格（设计稿 §11.2）。
pub(crate) const FOLDER_SEPARATOR: &str = " › ";

/// 行内左右留白（DIP，按窗口 DPI 放大后使用）。
const PAD_X: i32 = 8;

/// 行内上下留白（DIP）：单行列表取紧凑的 4 DIP，既清晰又不把单行撑得松散。
const ROW_PAD_Y: i32 = 4;

/// 主行与次要行之间的行距（DIP）。
const HINT_GAP: i32 = 2;

/// 列表框在行集之外留的内边距（DIP，上下各一份）。
const LIST_PAD_Y: i32 = 4;

/// 列表行区的上限高度（DIP）：行数超过上限就把列表钉在这里，多出来的交给滚动条。
const LIST_MAX_BODY: i32 = 240;

/// 列表行区的下限高度（DIP）。空态那一组（大标题 + 说明 + 清除按钮）要落在行区里，
/// 而带筛选框的列表随时可能筛到 0 条，所以下限对这种列表一直生效。
const NOTICE_MIN_BODY: i32 = 100;

/// 空态那一组从上到下的总高度（DIP）：标题 20 + 6 + 说明 36 + 12 + 按钮 24。
const NOTICE_BLOCK: i32 = 20 + 6 + 36 + 12 + 24;

/// 「当前」标记与主行文字之间的水平间距（DIP）。
const MARKER_GAP: i32 = 8;

/// 次要行字号 = 正文字号 × 6/7（从系统字体派生的一档，不自造字号）。
const HINT_SIZE_NUM: i32 = 6;
const HINT_SIZE_DEN: i32 = 7;

/// 次要行字体的最小字符高（像素），再小的 DPI 也保证可读。
const HINT_MIN_PX: i32 = 9;

/// normaliz.h 里 `NORM_NFC` 的判别值（`NORM_OTHER=0, NORM_NFC=1, NORM_NFD=2, NORM_NFKC=3,
/// NORM_NFKD=4`）。windows 0.62 只生成了 `NORM_FORM` 类型，没生成这些枚举成员。
/// 早先写死成 4 其实是 `NORM_NFKD`（兼容分解），会把「は+U+3099」原样退回，NFC 从未生效。
const NORM_NFC: NORM_FORM = NORM_FORM(1);

/// 一条候选项。文本由调用方备好，本模块只管显示与选择。
pub(crate) struct ChoiceEntry {
    /// 列表主行：已按定稿折叠，可以带 ` › ` 上级目录。
    pub main: String,
    /// 次要行：最近文件夹的完整路径、压缩包成员的包内目录。
    pub hint: Option<String>,
    /// 完整名称或完整路径，供详情区、`title` 与筛选使用。
    pub full: String,
    /// 当前项：行尾加「当前」标记。
    pub current: bool,
}

/// 一次列表选择请求。
pub(crate) struct ChoiceList<'a> {
    pub title: &'a str,
    /// 列表的无障碍名（「图片」/「最近浏览的文件夹」）。
    pub list_label: &'a str,
    pub entries: &'a [ChoiceEntry],
    pub initial: usize,
    /// 跳转 = true（显示筛选框并即时筛选）；最近文件夹 = false。
    pub search: bool,
    /// 目录本身没图片时的空态（大标题, 说明）。为 `None` 且条目为空时直接返回 `None`。
    pub empty: Option<(&'a str, &'a str)>,
    /// 计数行模板：`PageKey::JumpTotal` 或 `PageKey::RecentTotal`。
    pub count_template: PageKey,
}

/// 跳转框的确认结果。全盘搜索与路径候选都将完整路径交给原有打开流程。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JumpSelection {
    CurrentEntry(usize),
    OpenPath(PathBuf),
}

/// 跳转对话框当前的检索模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchMode {
    CurrentFolder = 0,
    Path = 1,
    Everything = 2,
}

impl SearchMode {
    fn from_index(index: isize, everything: bool) -> Option<Self> {
        match index {
            0 => Some(Self::CurrentFolder),
            1 => Some(Self::Path),
            2 if everything => Some(Self::Everything),
            _ => None,
        }
    }
}

/// 全盘搜索的列表只保留最近一次提交对应的结果，切走或重新输入时立即清空。
#[derive(Default)]
struct EverythingPage {
    search: Option<EverythingSearch>,
    query: String,
    reply: Option<EverythingEvent>,
}

impl EverythingPage {
    fn submit(&mut self, query: &str) {
        self.reply = None;
        if let Some(search) = &self.search {
            search.submit(query);
        }
    }

    fn hits(&self) -> &[crate::search::everything::EverythingHit] {
        match &self.reply {
            Some(EverythingEvent::Results { hits, .. }) => hits,
            _ => &[],
        }
    }

    fn selection(&self, view: usize) -> Option<JumpSelection> {
        self.hits()
            .get(view)
            .map(|hit| JumpSelection::OpenPath(hit.full_path.clone()))
    }
}

/// 按路径打开模式中的单条候选（文件夹、磁盘卷或可打开的图片/压缩包）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PathCandidate {
    display: String,
    full_path: PathBuf,
    is_dir: bool,
    is_drive: bool,
}

/// 当前父目录的磁盘扫描缓存：输入过滤字符时只在内存筛选，避免每次击键重扫目录。
#[derive(Default)]
struct PathDirCache {
    dir: Option<PathBuf>,
    entries: Vec<PathCandidate>,
}

/// 注册 `SysTabControl32` 通用控件类（全进程仅初始化一次）。
fn ensure_tab_control_class() {
    static INIT: OnceLock<()> = OnceLock::new();
    let _ = INIT.get_or_init(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES,
        };
        // SAFETY: icc 为栈上有效结构体，仅注册标准标签页通用控件类。
        let _ = unsafe { InitCommonControlsEx(&raw const icc) };
    });
}

/// 打开对话框。返回选中项在**原始 entries** 里的下标；取消或空列表返回 `None`。
pub(crate) fn choose(owner: HWND, request: &ChoiceList<'_>) -> Result<Option<usize>> {
    if request.entries.is_empty() && request.empty.is_none() {
        return Ok(None);
    }
    let two_line = has_hint_line(request.entries);
    let ruler = Ruler::new();
    let detail = needs_detail_with_ruler(request.entries, &ruler);
    // 模板那一版行高按 96 DPI 现量（与模板字体同源）；真实 DPI 下的行高由 `initialize`
    // 用列表控件实际在用的字体再量一次，并把行区落位到实测像素。
    let design = ruler.design_rows(two_line);
    let state = RefCell::new(State::new(owner, request, detail, two_line));
    let strings_mode = state.borrow().strings_mode;
    let template = build_template(
        request,
        strings_mode,
        detail,
        design.height,
        design.name_line,
        &ruler,
    );
    // SAFETY: owner 由当前消息循环持有。模态调用返回之前，state 与它借用的 request 都活在
    // 本栈帧上；指针只交给本线程的对话框过程经 RefCell 借用，不外传、不留到 run 之后。
    let value = unsafe {
        template.run(
            owner,
            Some(dialog_proc),
            LPARAM(std::ptr::from_ref(&state) as isize),
        )
    }?;
    if let Some(error) = state.borrow_mut().error.take() {
        return Err(error.context("选择列表中途出错"));
    }
    Ok(usize::try_from(value)
        .ok()
        .and_then(|value| value.checked_sub(1))
        .filter(|&index| index < request.entries.len()))
}

/// 打开跳转对话框。在本机运行 Everything 时提供全盘搜索。
///
/// 即使 `request.entries` 为空也会打开对话框，并直接落到「按路径打开」标签预填 `initial_dir`，
/// 使无图启动或空目录状态下按 `Ctrl+G` 仍可直接键入或补全本地路径。
pub(crate) fn choose_jump(
    owner: HWND,
    request: &ChoiceList<'_>,
    initial_dir: Option<&Path>,
) -> Result<Option<JumpSelection>> {
    ensure_tab_control_class();
    let two_line = has_hint_line(request.entries);
    let ruler = Ruler::new();
    let detail = needs_detail_with_ruler(request.entries, &ruler);
    let design = ruler.design_rows(two_line);
    let state = RefCell::new(State::new_with_mode(
        owner,
        request,
        detail,
        two_line,
        true,
        initial_dir,
    ));
    let strings_mode = state.borrow().strings_mode;
    let template = build_template_with_mode(
        request,
        strings_mode,
        detail,
        true,
        design.height,
        design.name_line,
        &ruler,
    );
    // SAFETY: owner 由当前消息循环持有。模态调用返回之前，state 与它借用的 request 都活在
    // 本栈帧上；指针只交给本线程的对话框过程经 RefCell 借用，不外传、不留到 run 之后。
    let value = unsafe {
        template.run(
            owner,
            Some(dialog_proc),
            LPARAM(std::ptr::from_ref(&state) as isize),
        )
    }?;
    if let Some(error) = state.borrow_mut().error.take() {
        return Err(error.context("选择列表中途出错"));
    }
    if value == 0 {
        return Ok(None);
    }
    Ok(state.borrow_mut().selection.take())
}

/// 对话框的绘制与筛选状态，生命周期跟着一次模态调用。
struct State<'a> {
    owner: HWND,
    /// 本对话框自身。`WM_INITDIALOG` 里装上，销毁阶段还要靠它找子控件归还 GDI 对象。
    dialog: HWND,
    request: &'a ChoiceList<'a>,
    /// 只有跳转框提供模式标签，最近文件夹仍用单一列表。
    path_jump: bool,
    /// 当前激活的模式标签；单模式列表固定为 `CurrentFolder`。
    mode: SearchMode,
    /// 路径模式下用于空输入兜底与首次预填的起始目录。
    initial_dir: Option<PathBuf>,
    /// 是否已为路径模式做过首次目录预填，避免用户主动清空后再切换回来被强行覆盖。
    path_initialized: bool,
    /// 切换标签时分别保留查询串。
    folder_query: String,
    path_query: String,
    everything: EverythingPage,
    /// 路径模式下当前可见的候选列表。
    path_candidates: Vec<PathCandidate>,
    /// 当前父目录的目录项缓存。
    path_cache: PathDirCache,
    /// 程序主动写回 `FILTER` 文本期间抑制同步 `EN_CHANGE` 重入。
    suppress_en_change: bool,
    /// 模态对话框确认后带出的结构化选择结果。
    selection: Option<JumpSelection>,
    /// 与 entries 同序的检索键（NFC + 小写 + `\`→`/`），打开时算一次。
    keys: Vec<String>,
    /// 视图行 → 原始下标。空筛选时就是 `0..entries.len()`。
    rows: Vec<u32>,
    query: String,
    /// 输入法合成与 Enter 的门控，判据见 [`ImeGate`]。
    ime: ImeGate,
    /// 是否用 `LBS_HASSTRINGS`（行数在 `ACCESSIBLE_ROW_LIMIT` 以内）。
    strings_mode: bool,
    /// 这一批条目是否需要「完整名称 / 完整路径」那一行；模板里没有这两块控件时为 false。
    detail_band: bool,
    name_font: HFONT,
    hint_font: HFONT,
    /// 这一批条目要不要给次要行留高度：最近文件夹与压缩包成员是双行，普通跳转列表是单行。
    two_line: bool,
    /// 列表控件所在显示器的 DPI；行内留白与行距都由它换算，不写死物理像素。
    dpi: i32,
    /// 行排版尺寸（物理像素，`initialize` 里按控件真实字体实测）。
    metrics: RowMetrics,
    /// 实测用：本对话框收到多少次 WM_MEASUREITEM。两万行时这个数字决定选固定行高还是可变行高。
    measure_requests: usize,
    /// 缓存的系统色与右对齐标签尺寸，避免每次滚动重绘都调 `SystemParametersInfoW` 与重复量字。
    palette: ListPalette,
    /// 按列表宽度缓存的折叠后 UTF-16 行文，滚屏期间零二分测宽、零堆分配。
    row_cache: RowCache,
    /// 列表离屏双缓冲，尺寸不变时复用，避免逐行直绘屏幕 DC 造成闪烁与掉帧。
    backbuffer: Backbuffer,
    /// 像素级平滑滚动状态（支持高精度滚轮/触控板与 120Hz+ 逐帧收敛）。
    scroll: SmoothScroll,
    /// 懒启动的 DWM VSync 节拍器：静止时挂起在条件变量上零 CPU 占用，滚屏时按屏幕刷新率驱动。
    pacer: Option<ScrollPacer>,
    error: Option<anyhow::Error>,
}

/// 缓存的系统配色与右对齐辅助标签度量，仅在初始化与系统主题切换时更新。
struct ListPalette {
    bg_window: HBRUSH,
    bg_highlight: HBRUSH,
    fg_window: COLORREF,
    fg_highlight: COLORREF,
    fg_hint: COLORREF,
    marker_utf16: Vec<u16>,
    marker_width: i32,
    folder_tag_utf16: Vec<u16>,
    folder_tag_width: i32,
    drive_tag_utf16: Vec<u16>,
    drive_tag_width: i32,
}

impl Default for ListPalette {
    fn default() -> Self {
        Self {
            bg_window: HBRUSH::default(),
            bg_highlight: HBRUSH::default(),
            fg_window: COLORREF(0),
            fg_highlight: COLORREF(0),
            fg_hint: COLORREF(0),
            marker_utf16: Vec::new(),
            marker_width: 0,
            folder_tag_utf16: Vec::new(),
            folder_tag_width: 0,
            drive_tag_utf16: Vec::new(),
            drive_tag_width: 0,
        }
    }
}

impl ListPalette {
    fn refresh(&mut self, hint_font: HFONT) {
        // SAFETY: GetSysColor / GetSysColorBrush 只读取系统主题色表，系统画刷无需释放。
        unsafe {
            self.bg_window = GetSysColorBrush(COLOR_WINDOW);
            self.bg_highlight = GetSysColorBrush(COLOR_HIGHLIGHT);
            self.fg_window = COLORREF(GetSysColor(COLOR_WINDOWTEXT));
            self.fg_highlight = COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT));
        }
        self.fg_hint = font::secondary_text_color(true);
        let marker = p(PageKey::JumpCurrent);
        self.marker_utf16 = marker.encode_utf16().collect();
        self.marker_width = measure_font_width(hint_font, marker);
        let folder_tag = p(PageKey::JumpPathFolderTag);
        self.folder_tag_utf16 = folder_tag.encode_utf16().collect();
        self.folder_tag_width = measure_font_width(hint_font, folder_tag);
        let drive_tag = p(PageKey::JumpPathDriveTag);
        self.drive_tag_utf16 = drive_tag.encode_utf16().collect();
        self.drive_tag_width = measure_font_width(hint_font, drive_tag);
    }
}

struct CachedRow {
    main_utf16: Vec<u16>,
    hint_utf16: Option<Vec<u16>>,
}

#[derive(Default)]
struct RowCache {
    for_width: i32,
    entries: HashMap<usize, CachedRow>,
}

impl RowCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.for_width = 0;
    }

    fn prepare_for_width(&mut self, width: i32) {
        if self.for_width != width {
            self.entries.clear();
            self.for_width = width;
        }
    }
}

/// 列表控件离屏双缓冲，随对话框销毁统一释放 GDI 对象。
#[derive(Default)]
struct Backbuffer {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Backbuffer {
    fn ensure(&mut self, screen_dc: HDC, width: i32, height: i32) -> Option<HDC> {
        if width <= 0 || height <= 0 {
            return None;
        }
        if !self.dc.0.is_null() && self.width == width && self.height == height {
            return Some(self.dc);
        }
        self.release();
        // SAFETY: screen_dc 在 WM_PAINT 期间有效；创建的内存 DC 与位图归本结构所有并在 release 中配对释放。
        unsafe {
            let dc = CreateCompatibleDC(Some(screen_dc));
            if dc.0.is_null() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            if bitmap.0.is_null() {
                let _ = DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            self.dc = dc;
            self.bitmap = bitmap;
            self.previous = previous;
            self.width = width;
            self.height = height;
            Some(dc)
        }
    }

    fn release(&mut self) {
        if !self.dc.0.is_null() {
            // SAFETY: 还原初始位图后再依次删除自建位图与内存 DC，不泄漏 GDI 句柄。
            unsafe {
                if !self.previous.is_invalid() {
                    SelectObject(self.dc, self.previous);
                }
                if !self.bitmap.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
                }
                let _ = DeleteDC(self.dc);
            }
        }
        self.dc = HDC::default();
        self.bitmap = HBITMAP::default();
        self.previous = HGDIOBJ::default();
        self.width = 0;
        self.height = 0;
    }
}

/// 像素级平滑滚动状态（纯数学与状态，可脱离窗口单测）。
struct SmoothScroll {
    current_px: f64,
    target_px: f64,
    max_px: f64,
    last_tick: Option<Instant>,
    /// 滚轮每格滚动行数；`None` 表示系统设为「一次滚动一屏」（`WHEEL_PAGESCROLL`）。
    wheel_lines: Option<i32>,
}

impl SmoothScroll {
    fn new(wheel_lines: Option<i32>) -> Self {
        Self {
            current_px: 0.0,
            target_px: 0.0,
            max_px: 0.0,
            last_tick: None,
            wheel_lines: wheel_lines.map(|lines| lines.clamp(1, 10)),
        }
    }

    fn set_wheel_lines(&mut self, wheel_lines: Option<i32>) {
        self.wheel_lines = wheel_lines.map(|lines| lines.clamp(1, 10));
    }

    fn set_bounds(&mut self, row_count: usize, row_height: i32, viewport_h: i32) {
        let total = (row_count as i64) * i64::from(row_height.max(1));
        self.max_px = (total - i64::from(viewport_h.max(0))).max(0) as f64;
        self.current_px = self.current_px.clamp(0.0, self.max_px);
        self.target_px = self.target_px.clamp(0.0, self.max_px);
    }

    fn is_animating(&self) -> bool {
        (self.target_px - self.current_px).abs() >= 0.5
    }

    fn current_i32(&self) -> i32 {
        self.current_px.round().clamp(0.0, self.max_px) as i32
    }

    fn add_wheel_delta(&mut self, delta: i16, row_height: i32, viewport_h: i32) -> bool {
        if delta == 0 || self.max_px <= 0.0 {
            return false;
        }
        let row_h = row_height.max(1);
        let page = viewport_h.max(row_h);
        let step = f64::from(match self.wheel_lines {
            Some(lines) => (row_h * lines).min(page),
            None => page,
        });
        let shift = -(f64::from(delta) / 120.0) * step;
        // 滑行中途反向滚动时立刻以当前可见位置为起点，消除反向拖泥带水。
        let base = if (self.target_px - self.current_px) * shift < 0.0 {
            self.current_px
        } else {
            self.target_px
        };
        self.target_px = (base + shift).clamp(0.0, self.max_px);
        if self.last_tick.is_none() {
            self.last_tick = Some(Instant::now());
        }
        self.is_animating()
    }

    fn step_dt(&mut self, dt_sec: f64) -> bool {
        if !self.is_animating() {
            self.current_px = self.target_px;
            self.last_tick = None;
            return false;
        }
        let dt = dt_sec.clamp(0.001, 0.05);
        let alpha = 1.0 - (-dt / SMOOTH_SCROLL_TAU_SEC).exp();
        self.current_px += (self.target_px - self.current_px) * alpha;
        if (self.target_px - self.current_px).abs() < 0.5 {
            self.current_px = self.target_px;
            self.last_tick = None;
            false
        } else {
            true
        }
    }

    fn advance_now(&mut self) -> bool {
        let now = Instant::now();
        let dt = self
            .last_tick
            .map_or(1.0 / 120.0, |prev| now.duration_since(prev).as_secs_f64());
        self.last_tick = Some(now);
        let still = self.step_dt(dt);
        if !still {
            self.last_tick = None;
        }
        still
    }

    fn jump_to(&mut self, px: f64) {
        let clamped = px.clamp(0.0, self.max_px);
        self.current_px = clamped;
        self.target_px = clamped;
        self.last_tick = None;
    }

    fn ensure_row_visible(
        &mut self,
        row: usize,
        row_height: i32,
        viewport_h: i32,
        animate: bool,
    ) -> bool {
        let row_h = f64::from(row_height.max(1));
        let view_h = f64::from(viewport_h.max(1));
        let top = (row as f64) * row_h;
        let bottom = top + row_h;
        let base = if animate {
            self.target_px
        } else {
            self.current_px
        };
        let next = if top < base {
            top
        } else if bottom > base + view_h {
            bottom - view_h
        } else {
            base
        }
        .clamp(0.0, self.max_px);
        if animate {
            self.target_px = next;
            if self.is_animating() && self.last_tick.is_none() {
                self.last_tick = Some(Instant::now());
            }
            self.is_animating()
        } else {
            self.jump_to(next);
            false
        }
    }
}

struct PacerSignal {
    active: bool,
    stopped: bool,
}

/// 按显示器原生刷新率驱动滚屏帧的 `DwmFlush` 节拍器（支持 60/120/144/240Hz）。
///
/// 静止时挂起在条件变量上不消耗 CPU；滚屏期间每逢 DWM 合成垂直同步投递一条合并后的
/// `WM_APP_SCROLL_TICK`，不在队列中堆积多余消息。
struct ScrollPacer {
    control: Arc<(Mutex<PacerSignal>, Condvar)>,
    tick_pending: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ScrollPacer {
    fn start(list: HWND) -> Option<Self> {
        let target_raw = list.0 as isize;
        let refresh_hz = desktop_refresh_hz();
        let control = Arc::new((
            Mutex::new(PacerSignal {
                active: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let tick_pending = Arc::new(AtomicBool::new(false));
        let thread_control = Arc::clone(&control);
        let thread_pending = Arc::clone(&tick_pending);
        let handle = thread::Builder::new()
            .name("pixstride-choice-scroll".to_owned())
            .spawn(move || {
                let fallback_step = Duration::from_micros(1_000_000 / u64::from(refresh_hz));
                let target = HWND(target_raw as *mut core::ffi::c_void);
                loop {
                    {
                        let (lock, cv) = &*thread_control;
                        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                        while !guard.active && !guard.stopped {
                            guard = cv.wait(guard).unwrap_or_else(|p| p.into_inner());
                        }
                        if guard.stopped {
                            break;
                        }
                    }
                    let before = Instant::now();
                    // SAFETY: DwmFlush 仅等待下一次桌面合成垂直同步，不持有任何窗口或指针引用。
                    let flushed = unsafe { DwmFlush() }.is_ok();
                    if !flushed || before.elapsed() < Duration::from_millis(1) {
                        // 无 DWM 或远程会话下退回按刷新率定步长休眠，绝不空转占满核心。
                        thread::sleep(fallback_step);
                    }
                    {
                        let (lock, _) = &*thread_control;
                        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.stopped || !guard.active {
                            continue;
                        }
                    }
                    if thread_pending
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        // SAFETY: PostMessageW 向列表窗口投递整数消息；窗口已销毁时返回 Err 并立刻停止。
                        let posted = unsafe {
                            PostMessageW(
                                Some(target),
                                WM_APP_SCROLL_TICK,
                                WPARAM::default(),
                                LPARAM::default(),
                            )
                        };
                        if posted.is_err() {
                            thread_pending.store(false, Ordering::Release);
                            break;
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            control,
            tick_pending,
            handle: Some(handle),
        })
    }

    fn set_active(&self, active: bool) {
        let (lock, cv) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.stopped && guard.active != active {
            guard.active = active;
            if active {
                cv.notify_one();
            }
        }
    }

    fn mark_tick_consumed(&self) {
        self.tick_pending.store(false, Ordering::Release);
    }

    fn stop(&mut self) {
        {
            let (lock, cv) = &*self.control;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            guard.active = false;
            guard.stopped = true;
            cv.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ScrollPacer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 从 DWM 读取桌面合成刷新率（60/120/144/240Hz 等），用于无 VSync 时的退路步长。
fn desktop_refresh_hz() -> u32 {
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize 已填为结构体大小，DwmGetCompositionTimingInfo 仅填充栈上 info；HWND 为空表示桌面主合成器。
    if unsafe { DwmGetCompositionTimingInfo(HWND::default(), &raw mut info) }.is_ok()
        && info.rateRefresh.uiDenominator > 0
        && info.rateRefresh.uiNumerator > 0
    {
        let hz = (f64::from(info.rateRefresh.uiNumerator)
            / f64::from(info.rateRefresh.uiDenominator))
        .round() as u32;
        return hz.clamp(30, 360);
    }
    60
}

fn system_wheel_scroll_lines() -> Option<i32> {
    let mut lines: u32 = 3;
    // SAFETY: SPI_GETWHEELSCROLLLINES 向栈上 u32 写入系统滚轮行数设置。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&raw mut lines).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if !ok || lines == 0 {
        Some(3)
    } else if lines == u32::MAX {
        None
    } else {
        Some((lines as i32).clamp(1, 10))
    }
}

fn measure_font_width(font: HFONT, text: &str) -> i32 {
    if font.is_invalid() || text.is_empty() {
        return 0;
    }
    // SAFETY: GetDC(None) 与 ReleaseDC 配对调用，只在函数内量单段文本宽度。
    let dc = unsafe { GetDC(None) };
    if dc.0.is_null() {
        return 0;
    }
    let width = text_width(dc, font, text);
    // SAFETY: dc 由上面 GetDC(None) 获取，释放后不再使用。
    unsafe {
        let _ = ReleaseDC(None, dc);
    }
    width
}

impl<'a> State<'a> {
    fn new(owner: HWND, request: &'a ChoiceList<'a>, detail_band: bool, two_line: bool) -> Self {
        Self::new_with_mode(owner, request, detail_band, two_line, false, None)
    }

    fn new_with_mode(
        owner: HWND,
        request: &'a ChoiceList<'a>,
        detail_band: bool,
        two_line: bool,
        path_jump: bool,
        initial_dir: Option<&Path>,
    ) -> Self {
        let keys = request
            .entries
            .iter()
            .map(|entry| search_key(&entry.full))
            .collect();
        let rows = (0..request.entries.len().min(u32::MAX as usize) as u32).collect();
        let start_in_path = path_jump && request.entries.is_empty();
        let mode = if start_in_path {
            SearchMode::Path
        } else {
            SearchMode::CurrentFolder
        };
        let initial_dir = initial_dir.map(Path::to_path_buf);
        let path_query = if start_in_path {
            initial_dir
                .as_deref()
                .map(format_dir_path)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let query = if start_in_path {
            path_query.clone()
        } else {
            String::new()
        };
        Self {
            owner,
            dialog: HWND::default(),
            request,
            path_jump,
            mode,
            initial_dir,
            path_initialized: start_in_path,
            folder_query: String::new(),
            path_query,
            everything: EverythingPage::default(),
            path_candidates: Vec::new(),
            path_cache: PathDirCache::default(),
            suppress_en_change: false,
            selection: None,
            keys,
            rows,
            query,
            ime: ImeGate::default(),
            strings_mode: request.entries.len() <= ACCESSIBLE_ROW_LIMIT,
            detail_band,
            name_font: HFONT::default(),
            hint_font: HFONT::default(),
            two_line,
            dpi: window_dpi(owner),
            // 先按所有者 DPI 估一版，`initialize` 拿到列表控件的真实字体后换成实测值。
            metrics: row_metrics_at(owner, two_line),
            measure_requests: 0,
            palette: ListPalette::default(),
            row_cache: RowCache::default(),
            backbuffer: Backbuffer::default(),
            scroll: SmoothScroll::new(system_wheel_scroll_lines()),
            pacer: None,
            error: None,
        }
    }

    /// 当前模式下列表正在展示的行数。
    fn active_row_count(&self) -> usize {
        match self.mode {
            SearchMode::CurrentFolder => self.rows.len(),
            SearchMode::Path => self.path_candidates.len(),
            SearchMode::Everything => self.everything.hits().len(),
        }
    }

    fn remember_query(&mut self) {
        let slot = match self.mode {
            SearchMode::CurrentFolder => &mut self.folder_query,
            SearchMode::Path => &mut self.path_query,
            SearchMode::Everything => &mut self.everything.query,
        };
        slot.clone_from(&self.query);
    }

    fn shortcut(&self, key: u32) -> Option<SearchMode> {
        if !self.path_jump {
            return None;
        }
        mode_shortcut_target(self.mode, key, self.everything.search.is_some())
    }

    /// 视图行对应的原始下标。越界返回 `None`，调用方据此放弃这次绘制或选择。
    fn original_of(&self, view: usize) -> Option<usize> {
        self.rows.get(view).map(|&index| index as usize)
    }

    /// 原始下标在当前视图里的位置（被筛掉就是 `None`）。
    fn view_of(&self, original: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|&index| index as usize == original)
    }
}

impl Drop for State<'_> {
    fn drop(&mut self) {
        release_gdi(self);
    }
}

// --------------------------------------------------------------------------------------
// 首帧
// --------------------------------------------------------------------------------------

/// 对话框与它的每个子控件都同步画一遍。
///
/// 新建的窗口各自带一条待画请求，系统是按队列一条条派发的，窗口在这之前就已经可见；
/// 于是在刚打开的那一瞬取图会拿到半张画（先建的控件有内容、后建的只剩底色）。这里把父窗
/// 和模板里所有控件按覆盖顺序补画一次，让第一帧就是完整的一帧。
fn paint_first_frame(dialog: HWND) {
    let controls = [
        MODE_TABS,
        LIST,
        NOTICE_TITLE,
        NOTICE_HINT,
        CLEAR,
        DETAIL_LABEL,
        DETAIL_VALUE,
        COUNT,
        FILTER_LABEL,
        FILTER,
        IDCANCEL.0 as u16,
        IDOK.0 as u16,
    ];
    let mut targets = vec![dialog];
    for id in controls {
        if let Ok(control) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
            targets.push(control);
        }
    }
    for target in targets {
        // SAFETY: 这些句柄都是本对话框自己刚创建的窗口，InvalidateRect/UpdateWindow
        // 只提出并重放绘制请求，不读写调用方内存。
        let _ = unsafe { InvalidateRect(Some(target), None, true) };
        let _ = unsafe { UpdateWindow(target) };
    }
}

/// 这一批条目里有没有需要「完整名称 / 完整路径」那一行的。整批算一次，不按选中行开关：
/// 按选中行开关会让对话框底部在长短名之间来回跳，也会在全是短名时留出一段没用的空白。
///
/// 除字符数上限与折叠标志外，还会按 96 DPI 列表内宽实测每个主行宽度，防止较宽的中文文件名
/// 字符数不足 `DETAIL_TRIGGER` 却在列表里被省略时丢失完整名称区。
#[cfg(test)]
fn needs_detail(entries: &[ChoiceEntry]) -> bool {
    let ruler = Ruler::new();
    needs_detail_with_ruler(entries, &ruler)
}

fn needs_detail_with_ruler(entries: &[ChoiceEntry], ruler: &Ruler) -> bool {
    // 列表宽度 404 DIP 扣除边框与滚动条约 24 DIP，得到主行可绘制宽度（96 DPI）。
    const LIST_INNER_96_DIP: i32 = 436 - 16 * 2 - 24;
    let marker_px = ruler.width(p(PageKey::JumpCurrent));
    needs_detail_measured(entries, LIST_INNER_96_DIP, marker_px, |text| {
        ruler.width(text)
    })
}

fn needs_detail_measured(
    entries: &[ChoiceEntry],
    list_inner_px: i32,
    marker_px: i32,
    mut measure: impl FnMut(&str) -> i32,
) -> bool {
    let pad = PAD_X * 2;
    entries.iter().any(|entry| {
        if entry.full.chars().count() > DETAIL_TRIGGER
            || entry.main != entry.full
            || entry.hint.as_deref().is_some_and(|hint| !hint.is_empty())
        {
            return true;
        }
        let reserved = if entry.current {
            marker_px + MARKER_GAP
        } else {
            0
        };
        let room = (list_inner_px - pad - reserved).max(24);
        measure(&entry.main) > room
    })
}

// --------------------------------------------------------------------------------------
// 布局
// --------------------------------------------------------------------------------------

/// 对话框几何（96 DPI 基准像素）。`DialogTemplate` 收 DLU，换算集中在 [`Ruler`]，
/// 这样这些数字可以直接对着设计稿读。
struct Geometry {
    width: i32,
    height: i32,
    #[cfg(test)]
    mode_tabs: [i32; 4],
    filter_label: [i32; 4],
    edit: [i32; 4],
    list: [i32; 4],
    notice_title: [i32; 4],
    notice_hint: [i32; 4],
    clear: [i32; 4],
    detail_label: [i32; 4],
    detail_value: [i32; 4],
    count: [i32; 4],
    cancel: [i32; 4],
    open: [i32; 4],
}

/// DIP（96 DPI 设计像素）→ 目标 DPI 的物理像素。留白、行距这类设计尺寸一律走这里换算，
/// 这样同一份布局在 96/144/192 下算出来的都是各自空间里的同一个数。
fn dip(value: i32, dpi: i32) -> i32 {
    (value * dpi.max(96) + 48) / 96
}

/// 可见行上限：行高越大，钉得住的行数越少（双行批次因此比单行少几行）。
fn visible_row_cap(row_height: i32, dpi: i32) -> i32 {
    (dip(LIST_MAX_BODY, dpi) / row_height.max(1)).max(1)
}

/// 列表高度 = `min(行数, 可见上限) × 行高 + 上下内边距`。
///
/// 行数少的时候列表就短，窗口跟着短；超过上限才钉在上限高度、由 `WS_VSCROLL` 出滚动条。
/// 早先这里是写死的 190/214：三行文件底下压着一百多 DIP 的死白，就是这么来的。
///
/// `filterable` = 有筛选框。这种列表随时能筛到 0 条，空态那一组要落在行区里，
/// 所以行区有个下限；下限对不能筛的列表只在「本来就是空列表」时生效。
fn list_height(rows: usize, row_height: i32, filterable: bool, dpi: i32) -> i32 {
    let visible = (rows as i32).min(visible_row_cap(row_height, dpi)).max(0);
    let body = visible * row_height;
    let floor = if filterable || rows == 0 {
        dip(NOTICE_MIN_BODY, dpi)
    } else {
        0
    };
    body.max(floor) + dip(LIST_PAD_Y, dpi) * 2
}

/// 对话框布局。`detail` = 这一批条目里有没有需要「完整名称 / 完整路径」那一行；
/// `rows` / `row_height` 决定列表行区，窗口高度由它推出来，不再写死。
#[cfg(test)]
fn geometry(search: bool, detail: bool, rows: usize, row_height: i32, label_line: i32) -> Geometry {
    geometry_for(search, false, detail, rows, row_height, label_line)
}

/// 带顶部标签条（`path_jump`）的对话框布局计算。
fn geometry_for(
    search: bool,
    path_jump: bool,
    detail: bool,
    rows: usize,
    row_height: i32,
    label_line: i32,
) -> Geometry {
    let width = 436;
    let margin = 16;
    let inner = width - margin * 2;
    let top = 14;
    let tab_height = 26;
    #[cfg(test)]
    let mode_tabs = [margin, top, inner, tab_height];
    let filter_top = top + if path_jump { tab_height + 6 } else { 0 };
    // 标签高度用现量的字体行高，不写死。这里以前是常量 15 DIP，而标签吃的是小号字体：
    // 15 装不下它的 tmHeight，底部被切掉一两像素，实拍看起来就是"字挤在一起"。
    let label_height = label_line.max(12);
    let edit_height = 23;
    let list_box_height = list_height(rows, row_height, search, 96);
    let list_top = filter_top
        + if search {
            label_height + 4 + edit_height + 6
        } else {
            0
        };
    let list_bottom = list_top + list_box_height;
    let detail_top = list_bottom + 8;
    let detail_height = 34;
    // 没有长名条目就不预留那一行：用户拍的跳转列表里，列表下面那一大段空白正是
    // 「详情带被隐藏、位置还占着」留下来的。
    let foot_top = if detail {
        detail_top + detail_height + 8
    } else {
        list_bottom + 14
    };
    let button_height = 24;
    let button_width = 82;
    let height = foot_top + button_height + 14;
    // 空态那一组在行区里垂直居中：行区收到多短，它就跟着挪多高，不会顶到列表外。
    let notice_top = list_top + ((list_box_height - NOTICE_BLOCK) / 2).max(0);
    Geometry {
        width,
        height,
        #[cfg(test)]
        mode_tabs,
        filter_label: [margin, filter_top, inner, label_height],
        edit: [margin, filter_top + label_height + 4, inner, edit_height],
        list: [margin, list_top, inner, list_box_height],
        notice_title: [margin, notice_top, inner, 20],
        notice_hint: [margin, notice_top + 26, inner, 36],
        clear: [(width - 110) / 2, notice_top + 74, 110, button_height],
        detail_label: [margin, detail_top + 8, 84, 18],
        detail_value: [margin + 92, detail_top, inner - 92, detail_height],
        count: [margin, foot_top + 4, 200, 18],
        cancel: [
            width - margin - button_width,
            foot_top,
            button_width,
            button_height,
        ],
        open: [
            width - margin - button_width * 2 - 8,
            foot_top,
            button_width,
            button_height,
        ],
    }
}

/// 对话框模板字体的排版尺：把「96 DPI 设计像素」换成模板要的 DLU，顺带量文本宽度。
///
/// User32 把 DLU 换成像素时用的是模板字体在目标 DPI 下的平均字宽与字高
/// （横 1 DLU = baseUnitX/4，竖 1 DLU = baseUnitY/8）。原先这里写死「横竖都约 1.5 像素一档」，
/// 而本机 96 DPI 基准实测是横 1.75、竖 2.14，纵向因此被拉伸约 1.4 倍：跳转列表底部那块大空白、
/// 以及按钮被拉成砖头，都是这一处来的。所以横竖分开、按现量的基准换算。
///
/// 这把尺子本该和字体一起住在 `dialog_template.rs`（DS_SETFONT 的磅值就是它写进模板的），
/// 本轮不许改那个文件，先由跳转列表与边界弹窗两个模块共用这里的实现。
pub(super) struct Ruler {
    screen: HDC,
    memory: HDC,
    font: HFONT,
    /// 模板字体的定义（96 DPI）。行高要由它派生出次要行那一款，字号不能两处各编一个。
    log: LOGFONTW,
    /// 模板字体在 96 DPI 下的平均字宽（= 4 × 横向 DLU 的像素数）。
    base_x: i32,
    /// 模板字体在 96 DPI 下的字高（= 8 × 纵向 DLU 的像素数）。
    base_y: i32,
}

impl Ruler {
    /// 取系统消息字体（96 DPI 基准，与 `DialogTemplate` 写进模板的那份同源）并量出排版基准单位。
    pub(super) fn new() -> Self {
        Self::from_log(font::message_font(96))
    }

    fn from_log(log: LOGFONTW) -> Self {
        // SAFETY: 屏幕 DC 只用来造内存 DC，下面 Drop 里成对归还。
        let screen = unsafe { GetDC(None) };
        // SAFETY: screen 是刚取到的显示 DC（为 NULL 时按显示设备创建，同样合法）。
        let memory = unsafe { CreateCompatibleDC(Some(screen)) };
        // SAFETY: log 是本函数局部量，CreateFontIndirectW 会把定义复制进新字体对象。
        let font = unsafe { CreateFontIndirectW(&raw const log) };
        let mut base_x = 6;
        let mut base_y = 15;
        if !memory.0.is_null() && !font.is_invalid() {
            // SAFETY: memory 有效；previous 是选入前 DC 里的对象，同处还原。
            let previous = unsafe { SelectObject(memory, HGDIOBJ(font.0)) };
            let mut text = TEXTMETRICW::default();
            // SAFETY: text 是本函数的可写局部量，size_of 由签名保证；memory 已选入目标字体。
            if unsafe { GetTextMetricsW(memory, &mut text as *mut TEXTMETRICW) }.as_bool() {
                base_x = text.tmAveCharWidth.max(1);
                base_y = text.tmHeight.max(1);
            }
            // SAFETY: previous 是上面 SelectObject 返回的原对象，只还原不释放。
            unsafe { SelectObject(memory, previous) };
        }
        Self {
            screen,
            memory,
            font,
            log,
            base_x,
            base_y,
        }
    }

    /// 列表行的排版尺寸（96 DPI 设计像素）：主行就是模板字体，次要行由它缩一档。
    /// 真实 DPI 下的那一版由 `initialize` 用控件实际字体另量，这里只喂模板。
    pub(super) fn design_rows(&self, two_line: bool) -> RowMetrics {
        let hint_log = hint_logfont(&self.log);
        // SAFETY: hint_log 是本函数的局部量，CreateFontIndirectW 复制走定义。
        let hint = unsafe { CreateFontIndirectW(&raw const hint_log) };
        let metrics = row_metrics(self.memory, self.font, hint, two_line, 96);
        if !hint.is_invalid() {
            // SAFETY: 刚创建的字体只在这一次测量里选入过 DC，且已还原。
            let _ = unsafe { DeleteObject(HGDIOBJ(hint.0)) };
        }
        metrics
    }

    /// 用模板字体量一段文本的像素宽（96 DPI 基准）。量不到时按「一字符一档」估，
    /// 宁可按钮宽一点，也不能把文案截掉。
    pub(super) fn width(&self, text: &str) -> i32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        if self.memory.0.is_null() || self.font.is_invalid() {
            return (units.len() as i32).max(1) * 8;
        }
        // SAFETY: memory 由本结构持有且活着；units 在调用期间不变；size 是栈上可写结构。
        let previous = unsafe { SelectObject(self.memory, HGDIOBJ(self.font.0)) };
        let mut size = SIZE::default();
        // SAFETY: 同上，GetTextExtentPoint32W 只写 size。
        let measured = unsafe { GetTextExtentPoint32W(self.memory, &units, &raw mut size) };
        // SAFETY: previous 是选入前的对象。
        unsafe { SelectObject(self.memory, previous) };
        if measured.as_bool() && size.cx > 0 {
            size.cx
        } else {
            (units.len() as i32).max(1) * 8
        }
    }

    /// 设计像素 → 模板 DLU。横竖各按自己的基准单位，纵向一档比横向高，写死同一个数就会拉长。
    fn dlu(&self, px: i32, base: i32, per: i32) -> u16 {
        // per = 4（横）或 8（竖）：1 DLU = base/per 像素。
        u16::try_from((px * per).div_euclid(base).max(1)).unwrap_or(u16::MAX)
    }

    pub(super) fn dlu_x(&self, px: i32) -> u16 {
        self.dlu(px, self.base_x, 4)
    }

    pub(super) fn dlu_y(&self, px: i32) -> u16 {
        self.dlu(px, self.base_y, 8)
    }

    /// 设计像素矩形 → 模板 DLU 矩形。
    pub(super) fn rect(&self, rect: [i32; 4]) -> [u16; 4] {
        [
            self.dlu_x(rect[0]),
            self.dlu_y(rect[1]),
            self.dlu_x(rect[2]),
            self.dlu_y(rect[3]),
        ]
    }
}

impl Drop for Ruler {
    fn drop(&mut self) {
        if !self.font.is_invalid() {
            // SAFETY: 字体由本结构 CreateFontIndirectW 创建，此刻没有任何 DC 还选着它。
            let _ = unsafe { DeleteObject(HGDIOBJ(self.font.0)) };
        }
        if !self.memory.0.is_null() {
            // SAFETY: 内存 DC 由本结构 CreateCompatibleDC 创建，字体已还原。
            let _ = unsafe { DeleteDC(self.memory) };
        }
        if !self.screen.0.is_null() {
            // SAFETY: 与 `new` 里的 GetDC(None) 配对，归还后不再使用该 DC。
            let _ = unsafe { ReleaseDC(None, self.screen) };
        }
    }
}

fn initial_layout_rows(entries_len: usize, path_jump: bool) -> usize {
    if path_jump && entries_len == 0 {
        EMPTY_JUMP_INITIAL_ROWS
    } else {
        entries_len
    }
}

fn build_template(
    request: &ChoiceList<'_>,
    strings_mode: bool,
    detail: bool,
    row_height: i32,
    label_line: i32,
    ruler: &Ruler,
) -> DialogTemplate {
    build_template_with_mode(
        request,
        strings_mode,
        detail,
        false,
        row_height,
        label_line,
        ruler,
    )
}

fn build_template_with_mode(
    request: &ChoiceList<'_>,
    strings_mode: bool,
    detail: bool,
    path_jump: bool,
    row_height: i32,
    label_line: i32,
    ruler: &Ruler,
) -> DialogTemplate {
    let layout_rows = initial_layout_rows(request.entries.len(), path_jump);
    let space = geometry_for(
        request.search,
        path_jump,
        detail,
        layout_rows,
        row_height,
        label_line,
    );
    let mut template = DialogTemplate::new(
        request.title,
        ruler.dlu_x(space.width),
        ruler.dlu_y(space.height),
    );
    if request.search {
        // 筛选框上方保留简短常驻标签，与框内占位文案分工明确。
        let label_key = if path_jump {
            if request.entries.is_empty() {
                PageKey::JumpPathLabel
            } else {
                PageKey::JumpFilterSwitchHint
            }
        } else {
            PageKey::JumpFilterCompact
        };
        template.add(
            STATIC,
            FILTER_LABEL,
            p(label_key),
            ruler.rect(space.filter_label),
            0,
        );
        template.add(
            EDIT,
            FILTER,
            "",
            ruler.rect(space.edit),
            WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        );
    }
    // 虚拟化列表必须自带 owner-draw；`LBS_NODATA` 与 `LBS_HASSTRINGS` 二选一。
    let list_style = WS_TABSTOP.0
        | WS_BORDER.0
        | WS_VSCROLL.0
        | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED) as u32
        | if strings_mode {
            LBS_HASSTRINGS as u32
        } else {
            LBS_NODATA as u32
        };
    template.add(LISTBOX, LIST, "", ruler.rect(space.list), list_style);
    // 覆盖层排在列表之后创建，压得住下面的静态文本不会被列表擦掉。
    template.add(
        STATIC,
        NOTICE_TITLE,
        "",
        ruler.rect(space.notice_title),
        SS_CENTER,
    );
    template.add(
        STATIC,
        NOTICE_HINT,
        "",
        ruler.rect(space.notice_hint),
        SS_CENTER,
    );
    template.add(
        BUTTON,
        CLEAR,
        p(PageKey::JumpClearFilter),
        ruler.rect(space.clear),
        WS_TABSTOP.0,
    );
    if detail {
        template.add(STATIC, DETAIL_LABEL, "", ruler.rect(space.detail_label), 0);
        template.add(
            EDIT,
            DETAIL_VALUE,
            "",
            ruler.rect(space.detail_value),
            ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOHSCROLL as u32 | WS_BORDER.0,
        );
    }
    template.add(STATIC, COUNT, "", ruler.rect(space.count), 0);
    template.add(
        BUTTON,
        IDCANCEL.0 as u16,
        t(TextKey::DialogCancel),
        ruler.rect(space.cancel),
        WS_TABSTOP.0,
    );
    template.add(
        BUTTON,
        IDOK.0 as u16,
        t(TextKey::DialogOpen),
        ruler.rect(space.open),
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    template
}

// --------------------------------------------------------------------------------------
// 消息处理
// --------------------------------------------------------------------------------------

/// 经由 `RefCell` 安全借用本对话框槽位中的状态，避免同步子控件消息重入造成重复可变借用。
fn with_state<R>(dialog: HWND, action: impl FnOnce(&mut State<'_>) -> R) -> Option<R> {
    // SAFETY: GWLP_USERDATA 仅由本对话框 WM_INITDIALOG 写入并在 WM_NCDESTROY 清零；
    // 槽位指向调用方栈帧上的 `RefCell<State>`，只在创建该对话框的 UI 线程访问。
    let pointer = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *const RefCell<State<'_>>;
    if pointer.is_null() {
        return None;
    }
    // SAFETY: 非空指针在模态调用或隐藏窗口销毁前保持有效；`try_borrow_mut` 保证无重入别名。
    let cell = unsafe { &*pointer };
    let Ok(mut guard) = cell.try_borrow_mut() else {
        return None;
    };
    Some(action(&mut guard))
}

/// `WM_COMMAND` 在释放 `RefCell<State>` 借用后需要执行的后续动作。
enum CommandOutcome {
    Unhandled,
    Continue,
    AutoSwitchPath(String),
    DescendPath(String),
    Close { owner: HWND, value: usize },
    Fail,
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // SAFETY: DialogTemplate::run 把栈上 `RefCell<State>` 指针原样交回，此刻指针有效。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            let init_failed = with_state(dialog, |state| {
                state.dialog = dialog;
                if let Err(error) = initialize(dialog, state) {
                    state.error = Some(error);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if init_failed {
                // SAFETY: 此时已释放 RefCell 借用；对话框还在本线程的模态调用里。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            // initialize 已按当前模式把焦点显式放到 FILTER 或 LIST（并把预填路径光标移至末尾），
            // 返回 0 阻止对话框管理器改把焦点切到首个 WS_TABSTOP 控件（如 MODE_TABS）或全选文本。
            0
        }
        WM_NOTIFY => {
            if lparam.0 != 0 {
                // SAFETY: 系统保证 WM_NOTIFY 的 lparam 在本条消息内指向有效的 NMHDR。
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                if header.idFrom == usize::from(MODE_TABS) && header.code == TCN_SELCHANGE {
                    let next = with_state(dialog, |state| {
                        if !state.path_jump {
                            return None;
                        }
                        // SAFETY: MODE_TABS 归本对话框所有，TCM_GETCURSEL 只读当前选中标签索引。
                        let selected =
                            unsafe { SendMessageW(header.hwndFrom, TCM_GETCURSEL, None, None) }.0;
                        SearchMode::from_index(selected, state.everything.search.is_some())
                    })
                    .flatten();
                    if let Some(mode) = next {
                        switch_mode(dialog, mode, None, true);
                    }
                    return 1;
                }
            }
            0
        }
        WM_MEASUREITEM => {
            // SAFETY: 系统保证 WM_MEASUREITEM 的 lparam 指向本条消息内有效的 MEASUREITEMSTRUCT。
            let Some(item) = (unsafe { item_ref::<MEASUREITEMSTRUCT>(lparam) }) else {
                return 0;
            };
            // DRAWITEMSTRUCT/MEASUREITEMSTRUCT 的 CtlID 是 u32，控件号常量按 u16 定义。
            if item.CtlID != u32::from(LIST) {
                return 0;
            }
            // 行高只依赖窗口 DPI 与系统消息字体，创建期第一条 WM_MEASUREITEM 时状态还没装上，
            // 所以这里用同一个函数现算，保证测量与绘制永远同一口径。状态装上之后 `initialize`
            // 会用控件真实字体再量一次并 `LB_SETITEMHEIGHT` 落回控件，兜底值不会留下。
            let height = with_state(dialog, |state| {
                state.measure_requests += 1;
                state.metrics.height
            })
            .unwrap_or_else(|| row_metrics_at(dialog, false).height);
            // SAFETY: 系统随消息交来可写的 MEASUREITEMSTRUCT，本条消息内有效且无其它借用。
            unsafe {
                let item = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
                item.itemHeight = height as u32;
            }
            1
        }
        WM_DRAWITEM => {
            // SAFETY: 系统保证 WM_DRAWITEM 的 lparam 指向本条消息内有效的 DRAWITEMSTRUCT。
            let Some(item) = (unsafe { item_ref::<DRAWITEMSTRUCT>(lparam) }) else {
                return 0;
            };
            // DRAWITEMSTRUCT/MEASUREITEMSTRUCT 的 CtlID 是 u32，控件号常量按 u16 定义。
            if item.CtlID != u32::from(LIST) {
                return 0;
            }
            let handled = with_state(dialog, |state| {
                if let Err(error) = draw_row(state, item) {
                    state.error = Some(error);
                }
            })
            .is_some();
            isize::from(handled)
        }
        WM_COMMAND => {
            let id = wparam.0 as u16;
            let notification = (wparam.0 >> 16) as u32;
            if id == CLEAR {
                // 先更新状态并释放 RefCell 借用，再向编辑框写入空文本，避免同步触发的
                // `EN_CHANGE` 与当前处理帧发生重入借用冲突。
                let prepared = with_state(dialog, |state| {
                    state.query.clear();
                    state.remember_query();
                    state.suppress_en_change = true;
                    // 清除筛选是显式动作，不应把下一次 Enter 误判为输入法残留。
                    state.ime.allow_enter();
                })
                .is_some();
                if !prepared {
                    return 0;
                }
                clear_filter_controls(dialog);
                let mut failed = false;
                with_state(dialog, |state| {
                    state.suppress_en_change = false;
                    if let Err(error) = refresh_active_mode(dialog, state) {
                        state.error = Some(error);
                    }
                    failed = state.error.is_some();
                });
                if failed {
                    // SAFETY: RefCell 借用已释放；本线程模态对话框以取消值结束。
                    let _ = unsafe { EndDialog(dialog, 0) };
                }
                return 1;
            }

            let outcome = with_state(dialog, |state| {
                if id == IDCANCEL.0 as u16 {
                    state.selection = None;
                    return CommandOutcome::Close {
                        owner: state.owner,
                        value: 0,
                    };
                }
                if id == IDOK.0 as u16 || (id == LIST && notification == LBN_DBLCLK) {
                    let is_dblclk = id == LIST && notification == LBN_DBLCLK;
                    let confirmed = confirm_selection(dialog, state, is_dblclk);
                    return if state.error.is_some() {
                        CommandOutcome::Fail
                    } else {
                        confirmed
                    };
                }
                if id == LIST && notification == LBN_SELCHANGE {
                    if let Err(error) = show_selection(dialog, state) {
                        state.error = Some(error);
                    }
                } else if id == FILTER && notification == EN_CHANGE {
                    if state.suppress_en_change || !state.ime.text_changed() {
                        // 程序主动同步文本或输入法还在合成时，这一版文本不触发刷新（设计稿 §0.4-7）。
                        return CommandOutcome::Continue;
                    }
                    read_query(dialog, state);
                    if state.path_jump
                        && state.mode == SearchMode::CurrentFolder
                        && looks_like_disk_path(&state.query)
                    {
                        return CommandOutcome::AutoSwitchPath(state.query.clone());
                    }
                    state.remember_query();
                    if let Err(error) = refresh_active_mode(dialog, state) {
                        state.error = Some(error);
                    }
                } else {
                    return CommandOutcome::Unhandled;
                }
                if state.error.is_some() {
                    CommandOutcome::Fail
                } else {
                    CommandOutcome::Continue
                }
            })
            .unwrap_or(CommandOutcome::Unhandled);

            match outcome {
                CommandOutcome::Unhandled => 0,
                CommandOutcome::Continue => 1,
                CommandOutcome::AutoSwitchPath(typed) => {
                    switch_mode(dialog, SearchMode::Path, Some(typed), false);
                    1
                }
                CommandOutcome::DescendPath(dir_text) => {
                    apply_path_text(dialog, &dir_text);
                    1
                }
                CommandOutcome::Fail => {
                    // SAFETY: RefCell 借用已释放；用取消值结束，错误由 choose 交回调用方。
                    let _ = unsafe { EndDialog(dialog, 0) };
                    1
                }
                CommandOutcome::Close { owner, value } => {
                    close_dialog(dialog, owner, value);
                    1
                }
            }
        }
        WM_APP_EVERYTHING_RESULTS => {
            let failed = with_state(dialog, |state| {
                if state.mode == SearchMode::Everything
                    && let Some(reply) = state
                        .everything
                        .search
                        .as_ref()
                        .and_then(EverythingSearch::take)
                {
                    state.everything.reply = Some(reply);
                    state.row_cache.clear();
                    if let Err(error) = sync_rows(dialog, state) {
                        state.error = Some(error);
                        return true;
                    }
                }
                false
            });
            if failed == Some(true) {
                // SAFETY: 已释放状态借用，当前线程仍持有模态对话框。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_MOUSEWHEEL => {
            // SAFETY: LIST 来自本对话框模板；窗口空白处滚动滚轮时转发到列表平滑滚屏。
            if let Ok(list) = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }
                && unsafe { IsWindowVisible(list) }.as_bool()
            {
                // SAFETY: list 归本对话框所有，转发原始滚轮参数。
                let _ = unsafe { SendMessageW(list, message, Some(wparam), Some(lparam)) };
                return 1;
            }
            0
        }
        WM_THEMECHANGED | WM_SETTINGCHANGE => {
            with_state(dialog, |state| {
                state.palette.refresh(state.hint_font);
                state.scroll.set_wheel_lines(system_wheel_scroll_lines());
                state.row_cache.clear();
            });
            // SAFETY: LIST 来自本对话框模板；主题或系统滚轮设置变更后仅请求重绘。
            if let Ok(list) = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) } {
                // SAFETY: list 为本对话框子控件。
                let _ = unsafe { InvalidateRect(Some(list), None, false) };
            }
            0
        }
        WM_CLOSE => {
            let owner = with_state(dialog, |state| state.owner);
            if let Some(owner) = owner {
                close_dialog(dialog, owner, 0);
            } else {
                // SAFETY: 本线程的模态对话框。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_DESTROY => {
            // 先结束消息窗线程，防止窗口句柄被系统重新分配后仍有搜索通知发来。
            drop(with_state(dialog, |state| state.everything.search.take()));
            with_state(dialog, release_gdi);
            0
        }
        WM_NCDESTROY => {
            // SAFETY: 子控件均已销毁，此时清零槽位可防止极晚期消息解引用。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            0
        }
        _ => 0,
    }
}

/// 把消息里的 lParam 当结构体读。空指针一律当「不归我处理」。
///
/// # Safety
/// 调用方必须确认本条消息的 lParam 确实指向 `T`（`WM_MEASUREITEM`/`WM_DRAWITEM` 由系统保证）。
unsafe fn item_ref<T>(lparam: LPARAM) -> Option<&'static T> {
    (lparam.0 != 0).then(|| unsafe { &*(lparam.0 as *const T) })
}

/// 关闭对话框：先把焦点交还画布，再结束模态调用（定稿 §10.3 / §11.2）。
fn close_dialog(dialog: HWND, owner: HWND, value: usize) {
    // SAFETY: owner 与对话框同属当前 UI 线程；SetFocus 只改焦点，不抢前台。
    // 刻意不调 SetForegroundWindow——主窗口一直是本对话框的所有者。
    let _ = unsafe { SetFocus(Some(owner)) };
    // SAFETY: 模态对话框由本线程结束，value 是「原始下标 + 1」或取消值 0。
    let _ = unsafe { EndDialog(dialog, value as isize) };
}

fn initialize(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    // 父窗擦背景不许盖住子控件：模板建出来的对话框没有 WS_CLIPCHILDREN，一次整窗擦除就会把
    // 已经画好的按钮还原成底色，取图时看到的是「控件在、画面空」。
    // SAFETY: dialog 属于当前线程，只读写它自己的样式位。
    let style = unsafe { GetWindowLongPtrW(dialog, GWL_STYLE) };
    unsafe { SetWindowLongPtrW(dialog, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize) };
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.context("无法打开选择列表")?;
    // SAFETY: WM_GETFONT 返回控件正在使用的字体句柄，由控件持有，这里只取不释放。
    let handle = unsafe { SendMessageW(list, WM_GETFONT, None, None).0 };
    state.name_font = HFONT(handle as *mut core::ffi::c_void);
    state.dpi = window_dpi(list);
    state.hint_font = create_hint_font(state.name_font, state.dpi)?;
    state.palette.refresh(state.hint_font);
    state.metrics = measured_rows(state.name_font, state.hint_font, state.two_line, state.dpi);
    // 行高落回控件：模板创建列表那一次 WM_MEASUREITEM 早于状态安装，拿到的是按单行估的兜底值。
    // 双行批次（最近文件夹、压缩包成员）不补这一下就会被压成单行高度，次要行整行看不见。
    // SAFETY: list 属于本线程的对话框，LB_SETITEMHEIGHT 只写一个高度值。
    let _ = unsafe {
        SendMessageW(
            list,
            LB_SETITEMHEIGHT,
            Some(WPARAM(0)),
            Some(LPARAM(state.metrics.height as isize)),
        )
    };
    fit_list_band(dialog, state);
    apply_detail_padding(dialog, state);
    // 接管列表的离屏双缓冲绘制、像素级平滑滚屏与点击命中，保留原生 LISTBOX 的选中下标与无障碍契约。
    // SAFETY: list 与本对话框同属当前 UI 线程；回调只经父窗口 RefCell 借用状态并在 WM_NCDESTROY 解除。
    let _ = unsafe { SetWindowSubclass(list, Some(list_subclass), LIST_SUBCLASS_ID, 0) };
    if state.path_jump {
        state.everything.search = EverythingSearch::start(dialog);
        create_mode_tabs(dialog, state)?;
    }
    if state.request.search {
        install_filter_box(dialog, state)?;
    }
    // 列表的无障碍名：listbox 不绘制自己的窗口文本，MSAA 拿它当 accName。
    let label = wide(state.request.list_label);
    // SAFETY: label 在本调用期间存活；listbox 不用窗口文本渲染任何内容。
    let _ = unsafe { SetWindowTextW(list, PCWSTR(label.as_ptr())) };
    if state.mode == SearchMode::Path {
        state.suppress_en_change = true;
        if !state.query.is_empty() {
            set_filter_text_and_caret_end(dialog, &state.query);
        }
        state.suppress_en_change = false;
        refresh_path_candidates(dialog, state)?;
    } else {
        state.rows = filter_rows(&state.keys, "");
        sync_rows(dialog, state)?;
        if !state.rows.is_empty() {
            let initial = state
                .view_of(
                    state
                        .request
                        .initial
                        .min(state.request.entries.len().saturating_sub(1)),
                )
                .unwrap_or(0);
            set_cursel_quietly(list, initial);
            let view_h = list_client_height(list);
            state
                .scroll
                .set_bounds(state.rows.len(), state.metrics.height, view_h);
            state
                .scroll
                .ensure_row_visible(initial, state.metrics.height, view_h, false);
            sync_scrollbar(list, state);
        }
        show_selection(dialog, state)?;
    }
    // 默认焦点：跳转落在筛选框，最近文件夹落在列表本身（设计稿 §10.3 / §11.2）。
    let target = if state.request.search {
        unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }.ok()
    } else {
        Some(list)
    };
    if let Some(target) = target.filter(|hwnd| !hwnd.is_invalid()) {
        // SAFETY: 目标是自己对话框的子控件，与当前线程一致。
        let _ = unsafe { SetFocus(Some(target)) };
    }
    // 首帧必须在窗口可见之前画完整。对话框是 WM_INITDIALOG 返回后才显示，子控件的首次
    // WM_PAINT 排在后面的队列里一条条走；取图（或人眼）落在这一串中间，就会拿到「先建的控件
    // 有内容、后建的打开/取消只是一块底色」的半张画——台账里 found=True / inkShare=0 即此。
    // 这里逐个控件同步补画：先父窗底色，再列表、编辑框与三个按钮，顺序即覆盖顺序。
    paint_first_frame(dialog);
    Ok(())
}

/// 只有启动本地查询线程成功时才添加第三个标签。
fn create_mode_tabs(dialog: HWND, state: &State<'_>) -> Result<()> {
    ensure_tab_control_class();
    // 以模板放好的筛选标签/输入框物理坐标作为对齐基准，保证标签条左右与下方控件逐像素齐平。
    // SAFETY: FILTER_LABEL / FILTER / LIST 均来自本对话框模板且归当前 UI 线程所有。
    let anchor = [FILTER_LABEL, FILTER, LIST]
        .into_iter()
        .find_map(|id| {
            unsafe { GetDlgItem(Some(dialog), i32::from(id)) }
                .ok()
                .and_then(child_bounds)
        })
        .context("无法定位跳转模式标签条位置")?;
    let [fx, fy, fw, _] = anchor;
    let gap = dip(6, state.dpi);
    let want_h = dip(26, state.dpi);
    let tab_y = (fy - gap - want_h).max(dip(8, state.dpi));
    let tab_h = (fy - gap - tab_y).max(dip(22, state.dpi));
    // SAFETY: 读取当前进程模块句柄，供 CreateWindowExW 创建子控件。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    // SAFETY: dialog 归当前 UI 线程所有，WC_TABCONTROLW 已通过 ensure_tab_control_class 注册。
    let tabs = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WC_TABCONTROLW,
            w!(""),
            WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_TABSTOP.0
                    | WS_CLIPSIBLINGS.0
                    | TCS_TABS
                    | TCS_SINGLELINE,
            ),
            fx,
            tab_y,
            fw,
            tab_h,
            Some(dialog),
            Some(HMENU(usize::from(MODE_TABS) as *mut core::ffi::c_void)),
            Some(HINSTANCE(module.0)),
            None,
        )
    }
    .context("无法创建跳转模式标签页控件")?;
    // SAFETY: tabs 归本对话框所有；放到 Z 序首位使其在 Tab 顺序里位于筛选框之上。
    let _ = unsafe {
        SetWindowPos(
            tabs,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    if !state.name_font.is_invalid() {
        // SAFETY: name_font 由对话框模板持有，生命周期覆盖整个对话框。
        unsafe {
            SendMessageW(
                tabs,
                WM_SETFONT,
                Some(WPARAM(state.name_font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    let extra = state
        .everything
        .search
        .is_some()
        .then_some(PageKey::JumpTabEverything);
    for (index, key) in [PageKey::JumpTabCurrent, PageKey::JumpTabPath]
        .into_iter()
        .chain(extra)
        .enumerate()
    {
        let mut label = wide(p(key));
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: PWSTR(label.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: label 活到同步 SendMessageW 返回，tabs 归本对话框所有。
        unsafe {
            SendMessageW(
                tabs,
                TCM_INSERTITEMW,
                Some(WPARAM(index)),
                Some(LPARAM((&raw const item) as isize)),
            );
        }
    }
    if extra.is_some() {
        fit_search_tabs(dialog, tabs, fw, state.dpi)?;
    }
    // SAFETY: tabs 归本对话框所有；TCM_SETCURSEL 不发送 TCN_SELCHANGE。
    unsafe {
        SendMessageW(tabs, TCM_SETCURSEL, Some(WPARAM(state.mode as usize)), None);
    }
    Ok(())
}

/// 宽字体下模板横向单位与标签实际字宽可能不同。按原生控件量出的三个标签宽度补齐窗口，
/// 避免「全盘搜图」被标签条右侧的滚动箭头遮住。
fn fit_search_tabs(dialog: HWND, tabs: HWND, available: i32, dpi: i32) -> Result<()> {
    let mut required = dip(6, dpi);
    for index in 0..3 {
        let mut rect = RECT::default();
        // SAFETY: tabs 刚插入三项，TCM_GETITEMRECT 同步写入本次循环的栈上矩形。
        let measured = unsafe {
            SendMessageW(
                tabs,
                TCM_GETITEMRECT,
                Some(WPARAM(index)),
                Some(LPARAM((&raw mut rect) as isize)),
            )
        };
        if measured.0 == 0 {
            return Ok(());
        }
        required += rect.right - rect.left;
    }
    let delta = required - available;
    if delta <= 0 {
        return Ok(());
    }
    let mut outer = RECT::default();
    // SAFETY: dialog 由当前 UI 线程持有，outer 是可写的局部矩形，只在初始化时调整窗口。
    unsafe {
        GetWindowRect(dialog, &raw mut outer)?;
        SetWindowPos(
            dialog,
            None,
            outer.left - delta / 2,
            outer.top,
            outer.right - outer.left + delta,
            outer.bottom - outer.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    for id in [
        MODE_TABS,
        FILTER_LABEL,
        FILTER,
        LIST,
        NOTICE_TITLE,
        NOTICE_HINT,
        DETAIL_VALUE,
        COUNT,
        CLEAR,
        IDOK.0 as u16,
        IDCANCEL.0 as u16,
    ] {
        // SAFETY: 只查询本对话框的子控件，短文件名布局可能没有详情框。
        let Ok(child) = (unsafe { GetDlgItem(Some(dialog), i32::from(id)) }) else {
            continue;
        };
        let Some([x, y, width, height]) = child_bounds(child) else {
            continue;
        };
        let (shift, grow) = if id == CLEAR {
            (delta / 2, 0)
        } else if id == IDOK.0 as u16 || id == IDCANCEL.0 as u16 {
            (delta, 0)
        } else {
            (0, delta)
        };
        // SAFETY: child 属于当前线程，坐标来自该控件的父窗口客户区。
        unsafe { MoveWindow(child, x + shift, y, width + grow, height, false) }?;
    }
    Ok(())
}

/// 为「完整名称 / 完整路径」多行只读框设置按 DPI 缩放的内部留白。
fn apply_detail_padding(dialog: HWND, state: &State<'_>) {
    if !state.detail_band {
        return;
    }
    // SAFETY: DETAIL_VALUE 来自本对话框模板且归当前 UI 线程所有。
    if let Ok(detail_value) = unsafe { GetDlgItem(Some(dialog), i32::from(DETAIL_VALUE)) } {
        font::apply_edit_padding(detail_value, state.dpi, true);
    }
}

/// 按当前模式同步筛选标签文案与输入框占位符。
fn update_filter_chrome(dialog: HWND, mode: SearchMode, path_jump: bool) -> Result<()> {
    let label_key = match mode {
        SearchMode::CurrentFolder if path_jump => PageKey::JumpFilterSwitchHint,
        SearchMode::CurrentFolder => PageKey::JumpFilterCompact,
        SearchMode::Path => PageKey::JumpPathLabel,
        SearchMode::Everything => PageKey::JumpEverythingLabel,
    };
    let placeholder_key = match mode {
        SearchMode::CurrentFolder => PageKey::JumpFilterPlaceholder,
        SearchMode::Path => PageKey::JumpPathPlaceholder,
        SearchMode::Everything => PageKey::JumpEverythingInput,
    };
    set_text(dialog, FILTER_LABEL, p(label_key))?;
    // SAFETY: FILTER 来自本对话框模板且归当前 UI 线程所有。
    let filter =
        unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }.context("无法打开筛选框")?;
    let placeholder = wide(p(placeholder_key));
    // SAFETY: placeholder 在本调用期间存活，EM_SETCUEBANNER 自己复制一份；wparam=1 让占位符
    // 在获得焦点后仍然留着，与设计稿的 placeholder 行为一致。
    unsafe {
        SendMessageW(
            filter,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(placeholder.as_ptr() as isize)),
        );
    }
    Ok(())
}

/// 装筛选框的占位文案、单行内边距与子类过程。标签保留模板默认正文字体与正常文字色，
/// 子类负责接管 IME、列表导航键与标签快捷键。
fn install_filter_box(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    // SAFETY: FILTER 来自本对话框模板且归当前 UI 线程所有。
    let filter =
        unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }.context("无法打开筛选框")?;
    font::apply_edit_padding(filter, state.dpi, false);
    update_filter_chrome(dialog, state.mode, state.path_jump)?;
    // SAFETY: 子类过程与编辑框同属当前线程；回调只通过父窗口经 RefCell 借用状态，
    // 并在 WM_NCDESTROY 解除子类挂接。
    let _ = unsafe { SetWindowSubclass(filter, Some(edit_subclass), usize::from(FILTER), 0) };
    Ok(())
}

/// 控件在父窗客户区里的位置（物理像素）。`MoveWindow` 要的就是这套坐标，
/// 而 `GetWindowRect` 给的是屏幕坐标，中间隔一次 `ScreenToClient`。
fn child_bounds(control: HWND) -> Option<[i32; 4]> {
    // GetParent 在 windows 0.62 里返回 Result：无父窗（错误码 0）会被算成 Err，
    // 这里当作"量不了"直接放弃，不拿默认句柄去算坐标。
    let Ok(parent) = (unsafe { GetParent(control) }) else {
        return None;
    };
    if parent.is_invalid() {
        return None;
    }
    let mut outer = RECT::default();
    // SAFETY: 两个结构都是本函数的可写局部量，句柄由调用方保证有效。
    unsafe { GetWindowRect(control, &mut outer as *mut RECT) }.ok()?;
    let mut point = POINT {
        x: outer.left,
        y: outer.top,
    };
    // SAFETY: parent 由上面的有效性检查保证；point 是本函数栈上的 POINT。
    let _ = unsafe { ScreenToClient(parent, &mut point as *mut POINT) };
    Some([
        point.x,
        point.y,
        outer.right - outer.left,
        outer.bottom - outer.top,
    ])
}

/// 把列表行区收到「实测行数 × 实测行高」，并把它下方的控件与窗口整体平移。
///
/// 为什么模板之外还要再落这一遍位：模板走 DLU，User32 换算成像素用的是对话框字体在目标 DPI
/// 下的字模高度；行高用的是列表控件自己那款字体的 tmHeight。两处各自取整，谁也不知道对方
/// 最后落在哪个像素上，而「列表下边界 − 最后一行下边界 ≤ 1.5 行高」这条判据是逐像素的。
/// 所以模板只当近似，这里以控件的真实高度为准收口。窗口此刻还没显示，挪动不会被看见。
fn fit_list_band(dialog: HWND, state: &State<'_>) {
    let Ok(list) = (unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }) else {
        return;
    };
    let Some([x, y, width, have]) = child_bounds(list) else {
        return;
    };
    let layout_rows = initial_layout_rows(state.request.entries.len(), state.path_jump);
    let want = list_height(
        layout_rows,
        state.metrics.height,
        state.request.search,
        state.dpi,
    );
    let delta = want - have;
    if delta != 0 {
        // SAFETY: list 是本对话框刚创建、当前线程持有的子控件。
        let _ = unsafe { MoveWindow(list, x, y, width, want, false) };
        for id in [
            NOTICE_TITLE,
            NOTICE_HINT,
            CLEAR,
            DETAIL_LABEL,
            DETAIL_VALUE,
            COUNT,
            IDCANCEL.0 as u16,
            IDOK.0 as u16,
        ] {
            let Ok(control) = (unsafe { GetDlgItem(Some(dialog), i32::from(id)) }) else {
                continue;
            };
            if let Some([cx, cy, cw, ch]) = child_bounds(control) {
                // SAFETY: 同一对话框的子控件；bRepaint=false，首帧由 `paint_first_frame` 统一补。
                let _ = unsafe { MoveWindow(control, cx, cy + delta, cw, ch, false) };
            }
        }
        let mut outer = RECT::default();
        // SAFETY: dialog 属于当前线程，outer 是本函数的可写局部量。
        if unsafe { GetWindowRect(dialog, &mut outer as *mut RECT) }.is_ok() {
            // 顶边往下让半档，窗口的中心保持在 DS_CENTER 原本给的位置上。
            let _ = unsafe {
                SetWindowPos(
                    dialog,
                    None,
                    outer.left,
                    outer.top - delta / 2,
                    outer.right - outer.left,
                    outer.bottom - outer.top + delta,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
    }
    apply_detail_padding(dialog, state);
}

/// 一行的排版尺寸。单位跟调用方：模板那一版是 96 DPI 设计像素，绘制那一版是目标 DPI 的
/// 物理像素。四个高度全部由 `GetTextMetricsW` 现量，不留写死的数字。
#[derive(Clone, Copy, Debug)]
pub(super) struct RowMetrics {
    /// 主行字体高度（tmHeight）。
    name_line: i32,
    /// 次要行字体高度（tmHeight）。
    hint_line: i32,
    /// 主行基线到文字框顶部的距离（tmAscent）——「当前」标记就是靠它跟文件名对齐基线的。
    name_ascent: i32,
    /// 次要行基线到文字框顶部的距离（tmAscent）。
    hint_ascent: i32,
    /// 主行与次要行之间的行距。
    gap: i32,
    /// 整行高 = 文字块 + 上下留白。
    height: i32,
}

impl RowMetrics {
    /// 量不到任何字体时的兜底，等于 Segoe UI 9pt 在 96 DPI 下的实测值放大到目标 DPI。
    fn fallback(dpi: i32) -> Self {
        let name_line = dip(15, dpi);
        let hint_line = dip(13, dpi);
        let gap = dip(HINT_GAP, dpi);
        Self {
            name_line,
            hint_line,
            name_ascent: dip(12, dpi),
            hint_ascent: dip(10, dpi),
            gap,
            height: name_line + gap + hint_line + dip(ROW_PAD_Y, dpi) * 2,
        }
    }
}

/// 窗口所在显示器的 DPI，取不到时按 96 算（`GetDpiForWindow` 对空句柄返回 0）。
fn window_dpi(window: HWND) -> i32 {
    // SAFETY: 只查询窗口自己的 DPI，不读写窗口内容。
    unsafe { GetDpiForWindow(window) }.max(96) as i32
}

/// 这一批条目里有没有带次要行的（最近文件夹每行都带完整路径，压缩包成员带包内目录）。
/// 行高是整张列表共用的一个数，所以按「有没有」而不是「选中那行」来定。
fn has_hint_line(entries: &[ChoiceEntry]) -> bool {
    entries
        .iter()
        .any(|entry| entry.hint.as_deref().is_some_and(|hint| !hint.is_empty()))
}

/// 系统消息字体（= `DialogTemplate` 写进模板的那一份）在目标 DPI 下的定义。
fn message_logfont(dpi: u32) -> LOGFONTW {
    font::message_font(dpi)
}

/// 次要行/「当前」标记那一款字体：主行字体缩一档（6/7），族名、字符集、字距一概不动。
/// 早先这里把「次要行的行高」当成了字号，结果次要行比正文还大一号——标记看着比文件名粗重
/// 就是从这来的。
fn hint_logfont(name: &LOGFONTW) -> LOGFONTW {
    let mut hint = *name;
    let scaled = (name.lfHeight * HINT_SIZE_NUM) / HINT_SIZE_DEN;
    // lfHeight 为负表示按字符高取，为正表示按单元高取；缩档时保持原符号且绝对值不低于 HINT_MIN_PX。
    hint.lfHeight = if name.lfHeight <= 0 {
        (-HINT_MIN_PX).min(scaled)
    } else {
        HINT_MIN_PX.max(scaled)
    };
    hint.lfWeight = 400;
    hint
}

/// 量一款字体的 (tmHeight, tmAscent)。量不到时退回按 lfHeight 估，宁可略高也不能压字。
fn font_box(dc: HDC, font: HFONT) -> (i32, i32) {
    let mut log = LOGFONTW::default();
    if dc.0.is_null() || font.is_invalid() {
        return (0, 0);
    }
    // SAFETY: font 是调用方持有的有效句柄；log 是本函数的可写局部量，大小参数与类型一致。
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(font.0),
            size_of::<LOGFONTW>() as i32,
            Some(&mut log as *mut LOGFONTW as *mut core::ffi::c_void),
        )
    };
    let estimated = if read == size_of::<LOGFONTW>() as i32 && log.lfHeight != 0 {
        // 字符高 12 的 Segoe UI 实测 tmHeight 15 / tmAscent 12，按同比例兜底。
        let cell = log.lfHeight.abs();
        (cell + cell / 4, cell)
    } else {
        (0, 0)
    };
    // SAFETY: dc 由调用方保证有效；previous 是选入前的对象，同处还原。
    let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    let mut text = TEXTMETRICW::default();
    // SAFETY: text 是本函数的可写局部量，size_of 由签名保证。
    let measured = unsafe { GetTextMetricsW(dc, &mut text as *mut TEXTMETRICW) }.as_bool();
    // SAFETY: previous 是上面 SelectObject 返回的原对象，只还原不释放。
    unsafe { SelectObject(dc, previous) };
    if measured && text.tmHeight > 0 && text.tmAscent > 0 {
        (text.tmHeight, text.tmAscent)
    } else {
        estimated
    }
}

/// 两款字体一起量完，合成整行高。`two_line` = 这一批要不要给次要行留高度。
fn row_metrics(dc: HDC, name: HFONT, hint: HFONT, two_line: bool, dpi: i32) -> RowMetrics {
    let (name_line, name_ascent) = font_box(dc, name);
    let (hint_line, hint_ascent) = font_box(dc, hint);
    if name_line == 0 || hint_line == 0 {
        return RowMetrics::fallback(dpi);
    }
    let gap = dip(HINT_GAP, dpi);
    let block = name_line + if two_line { gap + hint_line } else { 0 };
    RowMetrics {
        name_line,
        hint_line,
        name_ascent,
        hint_ascent,
        gap,
        height: block + dip(ROW_PAD_Y, dpi) * 2,
    }
}

/// 按窗口 DPI 现造两款字体并量一次。状态还没装上的那趟 `WM_MEASUREITEM` 走这里，
/// 保证测量与绘制同一口径；`initialize` 用的是控件真实字体（`measured_rows`）。
fn row_metrics_at(window: HWND, two_line: bool) -> RowMetrics {
    let dpi = window_dpi(window);
    let name_log = message_logfont(dpi as u32);
    let hint_log = hint_logfont(&name_log);
    // SAFETY: 屏幕 DC 只用来造内存 DC，下面成对归还。
    let screen = unsafe { GetDC(None) };
    // SAFETY: screen 是刚取到的显示 DC（为 NULL 时按显示设备创建，同样合法）。
    let memory = unsafe { CreateCompatibleDC(Some(screen)) };
    // SAFETY: 两份定义都是本函数的局部量，CreateFontIndirectW 复制走内容。
    let (name, hint) = unsafe {
        (
            CreateFontIndirectW(&raw const name_log),
            CreateFontIndirectW(&raw const hint_log),
        )
    };
    let metrics = row_metrics(memory, name, hint, two_line, dpi);
    for font in [name, hint] {
        if !font.is_invalid() {
            // SAFETY: 这两款字体由本函数创建，且已在 `row_metrics` 里还原出 DC。
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
        }
    }
    if !memory.0.is_null() {
        // SAFETY: 内存 DC 由本结构 CreateCompatibleDC 创建，字体已还原。
        let _ = unsafe { DeleteDC(memory) };
    }
    if !screen.0.is_null() {
        // SAFETY: 与上面的 GetDC(None) 配对，归还后不再使用该 DC。
        let _ = unsafe { ReleaseDC(None, screen) };
    }
    metrics
}

/// 用列表控件真实在用的两款字体量行排版——绘制、测量、行区高度三处必须同一份数字。
fn measured_rows(name: HFONT, hint: HFONT, two_line: bool, dpi: i32) -> RowMetrics {
    // SAFETY: 屏幕 DC 只用来造内存 DC，下面成对归还。
    let screen = unsafe { GetDC(None) };
    // SAFETY: screen 是刚取到的显示 DC。
    let memory = unsafe { CreateCompatibleDC(Some(screen)) };
    let metrics = row_metrics(memory, name, hint, two_line, dpi);
    if !memory.0.is_null() {
        // SAFETY: 与 CreateCompatibleDC 配对，此刻没有字体还选在里面。
        let _ = unsafe { DeleteDC(memory) };
    }
    if !screen.0.is_null() {
        // SAFETY: 与 GetDC(None) 配对。
        let _ = unsafe { ReleaseDC(None, screen) };
    }
    metrics
}

/// 次要行字体：直接拿列表在用的那款字体缩一档造出来。取不到控件字体时退回系统消息字体。
fn create_hint_font(name_font: HFONT, dpi: i32) -> Result<HFONT> {
    let mut probe = LOGFONTW::default();
    // SAFETY: name_font 是控件正在使用的字体句柄（可能为空句柄，此时 GetObjectW 直接返回 0）；
    // probe 是本函数的可写局部量，大小与 cbSize 参数一致。
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(name_font.0),
            size_of::<LOGFONTW>() as i32,
            Some(&mut probe as *mut LOGFONTW as *mut core::ffi::c_void),
        )
    };
    let log = if read == size_of::<LOGFONTW>() as i32 && probe.lfHeight != 0 {
        probe
    } else {
        message_logfont(dpi as u32)
    };
    let hint = hint_logfont(&log);
    // SAFETY: hint 是本函数局部量，CreateFontIndirectW 会把定义复制进新字体对象。
    let font = unsafe { CreateFontIndirectW(&raw const hint) };
    if font.is_invalid() {
        bail!("无法创建次要行字体");
    }
    Ok(font)
}

fn release_gdi(state: &mut State<'_>) {
    if let Some(mut pacer) = state.pacer.take() {
        pacer.stop();
    }
    state.backbuffer.release();
    state.row_cache.clear();
    if !state.hint_font.is_invalid() {
        // SAFETY: 该句柄由本模块 CreateFontIndirectW 创建，仅在绘制与测宽内临时选入并还原，
        // 不挂在任何子控件的 WM_SETFONT 上，此刻释放安全。
        let _ = unsafe { DeleteObject(HGDIOBJ(state.hint_font.0)) };
    }
    state.hint_font = HFONT::default();
    state.name_font = HFONT::default();
}

/// 列表客户区高度（像素）。
fn list_client_height(list: HWND) -> i32 {
    let mut rect = RECT::default();
    // SAFETY: list 归本对话框所有，rect 为本函数栈上可写结构体。
    if unsafe { GetClientRect(list, &raw mut rect) }.is_ok() {
        (rect.bottom - rect.top).max(0)
    } else {
        0
    }
}

/// 在不触发原生 LISTBOX 直接绘制的前提下更新选中行，避免原生旧滚动位置闪现。
fn set_cursel_quietly(list: HWND, cursor: usize) {
    // SAFETY: list 归本对话框所有；WM_SETREDRAW(0/1) 仅关闭并恢复控件内部的即时重绘标志。
    unsafe {
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendMessageW(list, LB_SETCURSEL, Some(WPARAM(cursor)), None);
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
    }
}

/// 将像素级滚动范围与位置同步给原生竖向滚动条（完整 32 位范围，支持 2 万行拖动）。
fn sync_scrollbar(list: HWND, state: &State<'_>) {
    let view_h = list_client_height(list).max(1);
    let total = (state.active_row_count() as i64) * i64::from(state.metrics.height.max(1));
    let n_max = (total - 1).clamp(0, i64::from(i32::MAX)) as i32;
    let info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        nMin: 0,
        nMax: n_max,
        nPage: view_h as u32,
        nPos: state.scroll.current_i32(),
        nTrackPos: 0,
    };
    // SAFETY: list 归本对话框所有，info 已按 cbSize 初始化为本函数栈上只读结构。
    unsafe {
        SetScrollInfo(list, SB_VERT, &raw const info, true);
    }
}

/// 按需懒启动并切换 DWM VSync 滚屏节拍器。隐藏窗口（例如无界面单测）不启动后台线程。
fn ensure_pacer_active(list: HWND, state: &mut State<'_>, active: bool) -> bool {
    if !active {
        if let Some(pacer) = &state.pacer {
            pacer.set_active(false);
        }
        return false;
    }
    // SAFETY: list 归本对话框所有，IsWindowVisible 只读窗口可见性。
    if !unsafe { IsWindowVisible(list) }.as_bool() {
        return false;
    }
    if state.pacer.is_none() {
        state.pacer = ScrollPacer::start(list);
    }
    if let Some(pacer) = &state.pacer {
        pacer.set_active(true);
        true
    } else {
        false
    }
}

/// 离屏双缓冲整帧重绘列表客户区：先清底色，再只画当前像素视口内可见的切片，最后一次性 `BitBlt`。
fn paint_list(list: HWND, state: &mut State<'_>) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: 仅在 list 的 WM_PAINT 中调用，BeginPaint 与函数末尾的 EndPaint 成对匹配。
    let screen_dc = unsafe { BeginPaint(list, &raw mut ps) };
    if screen_dc.0.is_null() {
        // SAFETY: 与 BeginPaint 成对调用。
        let _ = unsafe { EndPaint(list, &raw const ps) };
        return;
    }
    let mut client = RECT::default();
    // SAFETY: list 有效，client 为栈上可写结构体。
    if unsafe { GetClientRect(list, &raw mut client) }.is_err() {
        // SAFETY: 与 BeginPaint 成对调用。
        let _ = unsafe { EndPaint(list, &raw const ps) };
        return;
    }
    let width = (client.right - client.left).max(0);
    let height = (client.bottom - client.top).max(0);
    if width > 0 && height > 0 {
        // SAFETY: list 归本对话框所有，LB_GETCURSEL 只读当前选中行。
        let cursel = unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 };
        let (dc, buffered) = match state.backbuffer.ensure(screen_dc, width, height) {
            Some(memory_dc) => (memory_dc, true),
            None => (screen_dc, false),
        };
        // SAFETY: dc 在本次绘制期间有效；bg_window 为系统画刷。
        unsafe {
            FillRect(dc, &raw const client, state.palette.bg_window);
        }
        state.row_cache.prepare_for_width(width);
        let row_h = state.metrics.height.max(1);
        let scroll_px = state.scroll.current_i32();
        let row_count = state.active_row_count();
        let first = (scroll_px / row_h).max(0) as usize;
        let last = (((scroll_px + height + row_h - 1) / row_h).max(0) as usize).min(row_count);
        for view in first..last {
            let top = (view as i32) * row_h - scroll_px;
            let row_rect = RECT {
                left: 0,
                top,
                right: width,
                bottom: top + row_h,
            };
            let selected = cursel >= 0 && cursel as usize == view;
            draw_row_into(dc, state, view, row_rect, selected, false);
        }
        if buffered {
            // SAFETY: screen_dc 与 dc 宽高一致且均在 WM_PAINT 期间有效。
            let _ = unsafe { BitBlt(screen_dc, 0, 0, width, height, Some(dc), 0, 0, SRCCOPY) };
        }
    }
    // SAFETY: 与 BeginPaint 成对调用。
    let _ = unsafe { EndPaint(list, &raw const ps) };
}

/// 缓存并绘制单行文字：配色、标记宽度与折叠后 UTF-16 全部复用缓存，滚屏期间零重复测宽。
fn draw_row_into(
    dc: HDC,
    state: &mut State<'_>,
    view: usize,
    row_rect: RECT,
    selected: bool,
    fill_unselected_bg: bool,
) {
    let (original, main, hint, current) = match state.mode {
        SearchMode::Path => {
            draw_path_row_into(dc, state, view, row_rect, selected, fill_unselected_bg);
            return;
        }
        SearchMode::CurrentFolder => {
            let Some(original) = state.original_of(view) else {
                return;
            };
            let entry = &state.request.entries[original];
            (
                original,
                entry.main.as_str(),
                entry.hint.as_deref(),
                entry.current,
            )
        }
        SearchMode::Everything => {
            let Some(hit) = state.everything.hits().get(view) else {
                return;
            };
            (view, hit.file_name.as_str(), hit.parent_dir.to_str(), false)
        }
    };
    if selected {
        // SAFETY: dc 在当前绘制回调中有效，bg_highlight 为系统画刷。
        unsafe {
            FillRect(dc, &raw const row_rect, state.palette.bg_highlight);
        }
    } else if fill_unselected_bg {
        // SAFETY: dc 在当前绘制回调中有效，bg_window 为系统画刷。
        unsafe {
            FillRect(dc, &raw const row_rect, state.palette.bg_window);
        }
    }
    let text_color = if selected {
        state.palette.fg_highlight
    } else {
        state.palette.fg_window
    };
    let hint_color = if selected {
        state.palette.fg_highlight
    } else {
        state.palette.fg_hint
    };
    let pad = dip(PAD_X, state.dpi);
    let left = row_rect.left + pad;
    let right = row_rect.right - pad;
    let row_h = (row_rect.bottom - row_rect.top).max(0);
    let has_hint = hint.is_some_and(|h| !h.is_empty());
    let boxes = row_boxes(&state.metrics, row_rect.top, row_h, has_hint);
    let marker_width = if current {
        state.palette.marker_width
    } else {
        0
    };
    let gap = if current {
        dip(MARKER_GAP, state.dpi)
    } else {
        0
    };
    let room = (right - left - marker_width - gap).max(24);
    let hint_room = (right - left).max(24);
    let name_font = state.name_font;
    let hint_font = state.hint_font;
    // 长列表扫遍两万条时限制缓存容量，避免无界增长；清空后可见的 ~10 行在 0.1ms 内重建。
    if state.row_cache.entries.len() > 4096 && !state.row_cache.entries.contains_key(&original) {
        state.row_cache.entries.clear();
    }
    let cached = state.row_cache.entries.entry(original).or_insert_with(|| {
        let (main_folded, _) = fold_tail(main, room, &mut |text| text_width(dc, name_font, text));
        let hint_utf16 = hint.filter(|h| !h.is_empty()).map(|h| {
            let (hint_folded, _) =
                fold_tail(h, hint_room, &mut |text| text_width(dc, hint_font, text));
            hint_folded.encode_utf16().collect()
        });
        CachedRow {
            main_utf16: main_folded.encode_utf16().collect(),
            hint_utf16,
        }
    });
    draw_line_utf16(
        dc,
        [
            left,
            boxes.name_top,
            left + room,
            boxes.name_top + state.metrics.name_line,
        ],
        &mut cached.main_utf16,
        text_color,
        name_font,
    );
    if current && !state.palette.marker_utf16.is_empty() {
        // 与文件名同一基线、同一列右对齐，右边距就是行内留白 `pad`。
        draw_line_utf16(
            dc,
            [
                right - marker_width,
                boxes.marker_top,
                right,
                boxes.marker_top + state.metrics.hint_line,
            ],
            &mut state.palette.marker_utf16,
            hint_color,
            hint_font,
        );
    }
    if let Some(hint_units) = cached.hint_utf16.as_mut() {
        draw_line_utf16(
            dc,
            [
                left,
                boxes.hint_top,
                right,
                boxes.hint_top + state.metrics.hint_line,
            ],
            hint_units,
            hint_color,
            hint_font,
        );
    }
}

/// 绘制路径模式单行候选：左对齐显示名称，文件夹/磁盘在右侧以辅助字体与基线对齐标注类型。
fn draw_path_row_into(
    dc: HDC,
    state: &mut State<'_>,
    view: usize,
    row_rect: RECT,
    selected: bool,
    fill_unselected_bg: bool,
) {
    let Some(candidate) = state.path_candidates.get(view) else {
        return;
    };
    let is_drive = candidate.is_drive;
    let is_dir = candidate.is_dir;
    if selected {
        // SAFETY: dc 在当前绘制回调中有效，bg_highlight 为系统画刷。
        unsafe {
            FillRect(dc, &raw const row_rect, state.palette.bg_highlight);
        }
    } else if fill_unselected_bg {
        // SAFETY: dc 在当前绘制回调中有效，bg_window 为系统画刷。
        unsafe {
            FillRect(dc, &raw const row_rect, state.palette.bg_window);
        }
    }
    let text_color = if selected {
        state.palette.fg_highlight
    } else {
        state.palette.fg_window
    };
    let hint_color = if selected {
        state.palette.fg_highlight
    } else {
        state.palette.fg_hint
    };
    let pad = dip(PAD_X, state.dpi);
    let left = row_rect.left + pad;
    let right = row_rect.right - pad;
    let row_h = (row_rect.bottom - row_rect.top).max(0);
    let boxes = row_boxes(&state.metrics, row_rect.top, row_h, false);
    let tag_width = if is_drive {
        state.palette.drive_tag_width
    } else if is_dir {
        state.palette.folder_tag_width
    } else {
        0
    };
    let gap = if tag_width > 0 {
        dip(MARKER_GAP, state.dpi)
    } else {
        0
    };
    let room = (right - left - tag_width - gap).max(24);
    let name_font = state.name_font;
    let hint_font = state.hint_font;
    if state.row_cache.entries.len() > 4096 && !state.row_cache.entries.contains_key(&view) {
        state.row_cache.entries.clear();
    }
    let display = &state.path_candidates[view].display;
    let cached = state.row_cache.entries.entry(view).or_insert_with(|| {
        let (main_folded, _) =
            fold_tail(display, room, &mut |text| text_width(dc, name_font, text));
        CachedRow {
            main_utf16: main_folded.encode_utf16().collect(),
            hint_utf16: None,
        }
    });
    draw_line_utf16(
        dc,
        [
            left,
            boxes.name_top,
            left + room,
            boxes.name_top + state.metrics.name_line,
        ],
        &mut cached.main_utf16,
        text_color,
        name_font,
    );
    if is_drive && !state.palette.drive_tag_utf16.is_empty() {
        draw_line_utf16(
            dc,
            [
                right - tag_width,
                boxes.marker_top,
                right,
                boxes.marker_top + state.metrics.hint_line,
            ],
            &mut state.palette.drive_tag_utf16,
            hint_color,
            hint_font,
        );
    } else if is_dir && !state.palette.folder_tag_utf16.is_empty() {
        draw_line_utf16(
            dc,
            [
                right - tag_width,
                boxes.marker_top,
                right,
                boxes.marker_top + state.metrics.hint_line,
            ],
            &mut state.palette.folder_tag_utf16,
            hint_color,
            hint_font,
        );
    }
}

/// `WM_DRAWITEM` 兜底绘制：仍复用缓存配色与折叠文本，防止外部直接投递绘制消息时退回慢路径。
fn draw_row(state: &mut State<'_>, item: &DRAWITEMSTRUCT) -> Result<()> {
    let dc = item.hDC;
    if dc.0.is_null() {
        bail!("选择列表拿不到绘制设备上下文");
    }
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let width = (item.rcItem.right - item.rcItem.left).max(0);
    state.row_cache.prepare_for_width(width);
    draw_row_into(dc, state, item.itemID as usize, item.rcItem, selected, true);
    Ok(())
}

/// 一行里三块文字的顶边。
///
/// `DrawTextW` 带 `DT_TOP` 时基线 = 顶边 + tmAscent，两款字体 ascent 不同，同顶边就等于不同
/// 基线。所以「当前」标记的顶边按两款字体的 ascent 差折算，落下来正好和文件名同一条基线：
/// `marker_top + hint_ascent == name_top + name_ascent`，差恒为 0 像素。
fn row_boxes(metrics: &RowMetrics, row_top: i32, row_height: i32, has_hint: bool) -> RowBoxes {
    let block = metrics.name_line
        + if has_hint {
            metrics.gap + metrics.hint_line
        } else {
            0
        };
    let name_top = row_top + ((row_height - block) / 2).max(0);
    RowBoxes {
        name_top,
        hint_top: name_top + metrics.name_line + metrics.gap,
        marker_top: name_top + metrics.name_ascent - metrics.hint_ascent,
    }
}

/// 一行的三块文字顶边，见 [`row_boxes`]。
#[derive(Clone, Copy, Debug)]
struct RowBoxes {
    name_top: i32,
    hint_top: i32,
    marker_top: i32,
}

fn draw_line_utf16(dc: HDC, bounds: [i32; 4], units: &mut [u16], color: COLORREF, font: HFONT) {
    if units.is_empty() {
        return;
    }
    let mut rect = RECT {
        left: bounds[0],
        top: bounds[1],
        right: bounds[2],
        bottom: bounds[3],
    };
    // SAFETY: dc 只在本次绘制里使用；units 与 rect 在调用期间有效；
    // 字体在同一个函数里选入并还原，previous 是调用前已经在 DC 里的对象。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            units,
            &mut rect,
            // DT_TOP：顶对齐才让「顶边 + tmAscent = 基线」成立，行内三块文字靠它对齐基线。
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_TOP,
        );
        SelectObject(dc, previous);
    }
}

/// 用给定字体量一段文字的像素宽度。
fn text_width(dc: HDC, font: HFONT, text: &str) -> i32 {
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: units 在调用期间不变；size 是本函数栈上的可写结构；字体选入后在同处还原。
    let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    let mut size = SIZE::default();
    let measured = unsafe { GetTextExtentPoint32W(dc, &units, &raw mut size) };
    unsafe {
        SelectObject(dc, previous);
    }
    if measured.as_bool() {
        size.cx
    } else {
        // 量不出来就按「一字符一档」估：宁可少画几个字，也不能让整行消失。
        (units.len() as i32) * 8
    }
}

// --------------------------------------------------------------------------------------
// 筛选
// --------------------------------------------------------------------------------------

/// 归一化一条检索键：NFC → 小写 → 把 `\` 折成 `/`。
///
/// 为什么要 NFC：包内目录名可能来自 macOS 样本（`ぱ` 存成 `は`+ 组合浊点），预组合与分解
/// 两种写法在用户眼里是同一个名字。纯 ASCII 名（`IMG_2043.jpg`）NFC 是恒等变换，直接走快路，
/// 两万条里省下的正是绝大部分调用。`\`→`/` 让 `第01卷\封面.jpg` 与 `第01卷/封面.jpg` 同键。
fn search_key(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase().replace('\\', "/");
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let normalized = nfc_units(&units);
    String::from_utf16_lossy(&normalized)
        .to_lowercase()
        .replace('\\', "/")
}

/// 原地 NFC。问不到长度或写不下就退回原串——筛选不能因为归一化失败而变严。
fn nfc_units(units: &[u16]) -> Vec<u16> {
    // SAFETY: 目标传 None 只问长度，不写任何内存。
    let needed = unsafe { NormalizeString(NORM_NFC, units, None) };
    if needed <= 0 {
        return units.to_vec();
    }
    let mut buffer = vec![0u16; needed as usize];
    // SAFETY: buffer 可写且长度就是刚问到的 needed，NormalizeString 不会越过 cwdstlength。
    let written = unsafe { NormalizeString(NORM_NFC, units, Some(&mut buffer)) };
    if written <= 0 {
        return units.to_vec();
    }
    buffer.truncate(written as usize);
    buffer
}

/// 筛选判据：空查询 = 全量；否则按子串命中归一化后的完整名称。返回的是**原始下标**，
/// 视图位置就是它在结果里的序号——映射只有一处，不会两边各算一遍算歪。
fn filter_rows(keys: &[String], query: &str) -> Vec<u32> {
    if query.is_empty() {
        return (0..keys.len().min(u32::MAX as usize) as u32).collect();
    }
    keys.iter()
        .enumerate()
        .filter(|(_, key)| key.contains(query))
        .map(|(index, _)| index as u32)
        .collect()
}

fn read_query(dialog: HWND, state: &mut State<'_>) {
    let Ok(filter) = (unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }) else {
        return;
    };
    // SAFETY: filter 是本对话框的子控件；缓冲区由本函数持有，长度带结尾 NUL。
    let length = unsafe { SendMessageW(filter, WM_GETTEXTLENGTH, None, None).0 }.max(0) as usize;
    let mut units = vec![0u16; length + 1];
    let written = unsafe {
        SendMessageW(
            filter,
            WM_GETTEXT,
            Some(WPARAM(units.len())),
            Some(LPARAM(units.as_mut_ptr() as isize)),
        )
    }
    .0;
    let taken = (written.max(0) as usize).min(length);
    state.query = String::from_utf16_lossy(&units[..taken]);
}

/// 按当前激活模式刷新列表内容与辅助界面。
fn refresh_active_mode(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    match state.mode {
        SearchMode::CurrentFolder => refilter(dialog, state),
        SearchMode::Path => refresh_path_candidates(dialog, state),
        SearchMode::Everything => {
            state.everything.submit(&state.query);
            state.row_cache.clear();
            sync_rows(dialog, state)
        }
    }
}

/// 把当前查询落到控件上：重建视图、换行集、刷计数与空态。
fn refilter(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let query = search_key(state.query.trim());
    state.rows = filter_rows(&state.keys, &query);
    sync_rows(dialog, state)
}

/// 按当前路径输入刷新磁盘候选并同步到列表控件。
fn refresh_path_candidates(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let fallback = state.initial_dir.as_deref();
    state.path_candidates = list_path_candidates(&mut state.path_cache, &state.query, fallback);
    state.row_cache.clear();
    sync_rows(dialog, state)
}

/// 路径候选写入 `LBS_HASSTRINGS` 的读屏文本，与绘制内容一致。
fn path_row_text(candidate: &PathCandidate) -> String {
    let mut text = candidate.display.clone();
    if candidate.is_drive {
        text.push(' ');
        text.push_str(p(PageKey::JumpPathDriveTag));
    } else if candidate.is_dir {
        text.push(' ');
        text.push_str(p(PageKey::JumpPathFolderTag));
    }
    text
}

/// 把当前模式的视图行灌进 listbox。虚拟化只发两条 `LB_SETCOUNT`；字符串模式重建条目文本。
fn sync_rows(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    // SAFETY: LIST 来自本对话框模板且归当前 UI 线程所有。
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.context("无法打开选择列表")?;
    let keep = if state.mode == SearchMode::CurrentFolder {
        // SAFETY: list 归本对话框所有，LB_GETCURSEL 只读当前选中行。
        state.original_of(unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 }.max(0) as usize)
    } else {
        None
    };
    let row_count = state.active_row_count();
    // 批量更新期间关闭控件即时重绘，避免字符串模式下逐行触发多次滚动条与直绘开销。
    // SAFETY: list 归本对话框所有，下面无论成败都保证配对恢复 WM_SETREDRAW(1)。
    unsafe { SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None) };
    let populate_result = (|| -> Result<()> {
        if state.strings_mode {
            // SAFETY: list 由本对话框持有，LB_RESETCONTENT 没有参数。
            unsafe { SendMessageW(list, LB_RESETCONTENT, None, None) };
            let mut buffer: Vec<u16> = Vec::new();
            for view in 0..row_count {
                let text = match state.mode {
                    SearchMode::CurrentFolder => {
                        row_text(&state.request.entries[state.rows[view] as usize])
                    }
                    SearchMode::Path => path_row_text(&state.path_candidates[view]),
                    SearchMode::Everything => {
                        let hit = &state.everything.hits()[view];
                        format!("{} {}", hit.file_name, hit.parent_dir.display())
                    }
                };
                buffer.clear();
                buffer.extend(text.encode_utf16().chain([0]));
                // SAFETY: 同步发送期间 buffer 保留以 NUL 结尾的文本，列表会复制它。
                let added = unsafe {
                    SendMessageW(
                        list,
                        LB_ADDSTRING,
                        None,
                        Some(LPARAM(buffer.as_ptr() as isize)),
                    )
                };
                if added.0 < 0 {
                    bail!("选择列表无法容纳全部项目（第 {view} 行写入失败）");
                }
            }
        } else {
            // 先置 0 再设回：条数没变、内容变了的情况下，单发 LB_SETCOUNT 不会让控件重置内部计数。
            for count in [0usize, row_count] {
                // SAFETY: LB_SETCOUNT 只接受一个计数；虚拟化列表不持有 per-item 内存，
                // 所以两万行也不会耗尽控件堆。
                let result = unsafe { SendMessageW(list, LB_SETCOUNT, Some(WPARAM(count)), None) };
                if result.0 < 0 {
                    bail!(
                        "虚拟列表无法容纳 {} 个项目（LB_SETCOUNT 返回 {}）",
                        row_count,
                        result.0
                    );
                }
            }
        }
        Ok(())
    })();
    let target = keep
        .and_then(|original| state.view_of(original))
        .unwrap_or(0);
    let cursor = if row_count == 0 { usize::MAX } else { target };
    if populate_result.is_ok() {
        // SAFETY: cursor 要么是 -1（清除选中），要么落在当前行集之内。
        unsafe { SendMessageW(list, LB_SETCURSEL, Some(WPARAM(cursor)), None) };
    }
    // SAFETY: 与上面的 WM_SETREDRAW(0) 配对恢复。
    unsafe { SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None) };
    populate_result?;
    let view_h = list_client_height(list);
    state
        .scroll
        .set_bounds(row_count, state.metrics.height, view_h);
    if row_count == 0 {
        state.scroll.jump_to(0.0);
    } else {
        state
            .scroll
            .ensure_row_visible(cursor, state.metrics.height, view_h, false);
    }
    ensure_pacer_active(list, state, false);
    sync_scrollbar(list, state);
    // SAFETY: list 属于本线程的对话框，离屏双缓冲整帧重绘无需背景擦除。
    let _ = unsafe { InvalidateRect(Some(list), None, false) };
    update_chrome(dialog, state)
}

/// 存进 `LBS_HASSTRINGS` 的行文本：可见主行打头，再补次要行与「当前」，
/// 让读屏念出来的和画出来的对得上（label-in-name）。
fn row_text(entry: &ChoiceEntry) -> String {
    let mut text = entry.main.clone();
    if let Some(hint) = entry.hint.as_deref().filter(|hint| !hint.is_empty()) {
        text.push(' ');
        text.push_str(hint);
    }
    if entry.current {
        text.push(' ');
        text.push_str(p(PageKey::JumpCurrent));
    }
    text
}

/// 计数行、空态覆盖、打开按钮可用性的唯一刷新点。
fn update_chrome(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let (counting, nothing, filtering, title, hint, can_open) = match state.mode {
        SearchMode::CurrentFolder => {
            let total = state.request.entries.len();
            let filtered = state.rows.len();
            let counting = if state.query.is_empty() {
                formatted(state.request.count_template, &[&group_thousands(total)])
            } else {
                formatted(
                    PageKey::JumpShown,
                    &[&group_thousands(filtered), &group_thousands(total)],
                )
            };
            let nothing = filtered == 0;
            let filtering = !state.query.is_empty();
            let (title, hint) = if nothing && filtering {
                (
                    t(TextKey::JumpNoMatch).to_owned(),
                    p(PageKey::JumpTryShorter).to_owned(),
                )
            } else if nothing {
                match state.request.empty {
                    Some((heading, detail)) => (heading.to_owned(), detail.to_owned()),
                    None => (String::new(), String::new()),
                }
            } else {
                (String::new(), String::new())
            };
            (counting, nothing, filtering, title, hint, !nothing)
        }
        SearchMode::Path => {
            let count = state.path_candidates.len();
            let counting = formatted(PageKey::JumpPathTotal, &[&group_thousands(count)]);
            let nothing = count == 0;
            let filtering = !state.query.trim().is_empty();
            let (title, hint) = if nothing {
                (
                    p(PageKey::JumpPathEmpty).to_owned(),
                    p(PageKey::JumpPathEmptyHint).to_owned(),
                )
            } else {
                (String::new(), String::new())
            };
            let can_open = !nothing || existing_trimmed_path(&state.query).is_some();
            (counting, nothing, filtering, title, hint, can_open)
        }
        SearchMode::Everything => {
            let count = state.everything.hits().len();
            let filtering = !state.query.trim().is_empty();
            let mut counting = String::new();
            let mut hint = "";
            let title = match &state.everything.reply {
                None if !filtering => "",
                None => p(PageKey::JumpEverythingWaiting),
                Some(EverythingEvent::NotRunning) => p(PageKey::JumpEverythingStopped),
                Some(EverythingEvent::TimedOut) => p(PageKey::JumpEverythingTimeout),
                Some(EverythingEvent::InvalidReply) => p(PageKey::JumpEverythingInvalid),
                Some(EverythingEvent::Results { total_found, .. }) => {
                    counting = formatted(
                        PageKey::JumpEverythingCount,
                        &[
                            &group_thousands(count),
                            &group_thousands(*total_found as usize),
                        ],
                    );
                    hint = p(PageKey::JumpTryShorter);
                    t(TextKey::JumpNoMatch)
                }
            };
            (
                counting,
                count == 0,
                filtering,
                title.to_owned(),
                hint.to_owned(),
                count > 0,
            )
        }
    };
    set_text(dialog, COUNT, &counting)?;
    set_text(dialog, NOTICE_TITLE, &title)?;
    set_text(dialog, NOTICE_HINT, &hint)?;
    show(dialog, LIST, !nothing);
    show(dialog, NOTICE_TITLE, nothing && !title.is_empty());
    show(dialog, NOTICE_HINT, nothing && !hint.is_empty());
    show(dialog, CLEAR, nothing && filtering);
    // SAFETY: IDOK 是当前对话框的打开按钮，句柄由窗口持有。
    let open = unsafe { GetDlgItem(Some(dialog), IDOK.0) }.ok();
    if let Some(open) = open.filter(|hwnd| !hwnd.is_invalid()) {
        // SAFETY: 打开按钮是本对话框的子控件，EnableWindow 只改可用状态。
        let _ = unsafe { EnableWindow(open, can_open) };
    }
    show_selection(dialog, state)
}

/// 选中行变化时刷新「完整名称 / 完整路径」。
fn show_selection(dialog: HWND, state: &State<'_>) -> Result<()> {
    // 没有详情带时这两块控件根本不存在，写文本会失败并被当成对话框错误。
    if !state.detail_band {
        return Ok(());
    }
    match state.mode {
        SearchMode::CurrentFolder => {
            let entry = selected_original(dialog, state).map(|index| &state.request.entries[index]);
            let Some(entry) = entry else {
                show(dialog, DETAIL_LABEL, false);
                show(dialog, DETAIL_VALUE, false);
                return Ok(());
            };
            // 0 匹配分支会隐藏详情带；重新命中后必须显式恢复可见。
            show(dialog, DETAIL_LABEL, true);
            show(dialog, DETAIL_VALUE, true);
            let key = if entry.full.contains('/')
                || entry.full.contains('\\')
                || entry.main.contains('›')
            {
                PageKey::JumpFullPath
            } else {
                PageKey::JumpFullName
            };
            set_text(dialog, DETAIL_LABEL, p(key))?;
            set_text(dialog, DETAIL_VALUE, &entry.full)
        }
        SearchMode::Path | SearchMode::Everything => {
            let path = if state.mode == SearchMode::Path {
                selected_path_candidate(dialog, state).map(|candidate| &candidate.full_path)
            } else {
                selected_view(dialog)
                    .and_then(|view| state.everything.hits().get(view))
                    .map(|hit| &hit.full_path)
            };
            let Some(path) = path else {
                show(dialog, DETAIL_LABEL, false);
                show(dialog, DETAIL_VALUE, false);
                return Ok(());
            };
            show(dialog, DETAIL_LABEL, true);
            show(dialog, DETAIL_VALUE, true);
            set_text(dialog, DETAIL_LABEL, p(PageKey::JumpFullPath))?;
            set_text(dialog, DETAIL_VALUE, &path.display().to_string())
        }
    }
}

fn selected_view(dialog: HWND) -> Option<usize> {
    // SAFETY: LIST 来自本对话框模板且属于当前 UI 线程。
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.ok()?;
    // SAFETY: list 属于本对话框；LB_GETCURSEL 不写调用方缓冲区。
    let view = unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 };
    (view >= 0).then_some(view as usize)
}

fn selected_original(dialog: HWND, state: &State<'_>) -> Option<usize> {
    selected_view(dialog).and_then(|view| state.original_of(view))
}

fn selected_path_candidate<'a>(dialog: HWND, state: &'a State<'_>) -> Option<&'a PathCandidate> {
    selected_view(dialog).and_then(|view| state.path_candidates.get(view))
}

/// 确认当前选择（Enter / 打开按钮 / 列表双击）。路径模式下对目录区分「进入目录」与「直接打开」。
fn confirm_selection(dialog: HWND, state: &mut State<'_>, is_dblclk: bool) -> CommandOutcome {
    match state.mode {
        SearchMode::Everything => {
            state.selection =
                selected_view(dialog).and_then(|view| state.everything.selection(view));
            if state.selection.is_some() {
                CommandOutcome::Close {
                    owner: state.owner,
                    value: 1,
                }
            } else {
                CommandOutcome::Continue
            }
        }
        SearchMode::CurrentFolder => {
            if let Some(index) = selected_original(dialog, state) {
                state.selection = Some(JumpSelection::CurrentEntry(index));
                CommandOutcome::Close {
                    owner: state.owner,
                    value: index + 1,
                }
            } else {
                CommandOutcome::Continue
            }
        }
        SearchMode::Path => {
            if let Some(candidate) = selected_path_candidate(dialog, state).cloned() {
                if !candidate.is_dir {
                    state.selection = Some(JumpSelection::OpenPath(candidate.full_path));
                    return CommandOutcome::Close {
                        owner: state.owner,
                        value: 1,
                    };
                }
                if is_dblclk || !folder_has_direct_images(&candidate.full_path) {
                    return CommandOutcome::DescendPath(format_dir_path(&candidate.full_path));
                }
                state.selection = Some(JumpSelection::OpenPath(candidate.full_path));
                return CommandOutcome::Close {
                    owner: state.owner,
                    value: 1,
                };
            }
            if let Some(exact) = existing_trimmed_path(&state.query) {
                state.selection = Some(JumpSelection::OpenPath(exact));
                return CommandOutcome::Close {
                    owner: state.owner,
                    value: 1,
                };
            }
            CommandOutcome::Continue
        }
    }
}

/// 在不持有 `RefCell<State>` 借用的前提下切换模式标签、同步输入框文本并刷新列表。
fn switch_mode(
    dialog: HWND,
    next_mode: SearchMode,
    override_text: Option<String>,
    save_previous_query: bool,
) {
    let prepared = with_state(dialog, |state| {
        if !state.path_jump
            || (next_mode == SearchMode::Everything && state.everything.search.is_none())
        {
            return None;
        }
        if state.mode == next_mode && override_text.is_none() {
            return None;
        }
        if save_previous_query {
            state.remember_query();
        }
        if state.mode == SearchMode::Everything {
            state.everything.submit("");
        }
        // 全盘结果第二行显示父目录。切回普通目录时立即恢复原有行高，列表外框保持不动。
        if !state.two_line
            && (state.mode == SearchMode::Everything || next_mode == SearchMode::Everything)
        {
            state.metrics = measured_rows(
                state.name_font,
                state.hint_font,
                next_mode == SearchMode::Everything,
                state.dpi,
            );
            // SAFETY: LIST 来自当前对话框，LB_SETITEMHEIGHT 只接收新的像素高度。
            unsafe {
                if let Ok(list) = GetDlgItem(Some(dialog), i32::from(LIST)) {
                    SendMessageW(
                        list,
                        LB_SETITEMHEIGHT,
                        Some(WPARAM(0)),
                        Some(LPARAM(state.metrics.height as isize)),
                    );
                }
            }
        }
        state.mode = next_mode;
        let next_text = if let Some(text) = override_text {
            if next_mode == SearchMode::Path {
                state.path_initialized = true;
            }
            text
        } else {
            match next_mode {
                SearchMode::CurrentFolder => state.folder_query.clone(),
                SearchMode::Everything => state.everything.query.clone(),
                SearchMode::Path => {
                    if !state.path_initialized {
                        state.path_initialized = true;
                        state.path_query = state
                            .initial_dir
                            .as_deref()
                            .map(format_dir_path)
                            .unwrap_or_default();
                    }
                    state.path_query.clone()
                }
            }
        };
        state.query = next_text.clone();
        state.remember_query();
        state.suppress_en_change = true;
        state.row_cache.clear();
        state.ime.allow_enter();
        Some((next_mode, state.path_jump, next_text))
    })
    .flatten();
    let Some((mode, path_jump, next_text)) = prepared else {
        return;
    };
    // SAFETY: MODE_TABS 归本对话框所有；TCM_SETCURSEL 不会派发 TCN_SELCHANGE。
    if let Ok(tabs) = unsafe { GetDlgItem(Some(dialog), i32::from(MODE_TABS)) } {
        // SAFETY: tabs 为本对话框创建的 SysTabControl32。
        unsafe {
            SendMessageW(tabs, TCM_SETCURSEL, Some(WPARAM(mode as usize)), None);
        }
    }
    let chrome_err = update_filter_chrome(dialog, mode, path_jump).err();
    set_filter_text_and_caret_end(dialog, &next_text);
    // SAFETY: FILTER 来自本对话框模板；切模式后把焦点交回输入框便于连续键入。
    if let Ok(filter) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) } {
        // SAFETY: filter 属于当前 UI 线程的对话框。
        let _ = unsafe { SetFocus(Some(filter)) };
    }
    let failed = with_state(dialog, |state| {
        state.suppress_en_change = false;
        if let Some(error) = chrome_err {
            state.error = Some(error);
        } else if let Err(error) = refresh_active_mode(dialog, state) {
            state.error = Some(error);
        }
        state.error.is_some()
    })
    .unwrap_or(false);
    if failed {
        // SAFETY: RefCell 借用已释放；用取消值结束模态框。
        let _ = unsafe { EndDialog(dialog, 0) };
    }
}

/// 在路径模式下更新输入框文本（Tab 补全或进入子目录），移光标至末尾并刷新候选列表。
fn apply_path_text(dialog: HWND, text: &str) {
    let prepared = with_state(dialog, |state| {
        if !state.path_jump || state.mode != SearchMode::Path {
            return false;
        }
        state.query = text.to_owned();
        state.path_query = text.to_owned();
        state.path_initialized = true;
        state.suppress_en_change = true;
        state.ime.allow_enter();
        true
    })
    .unwrap_or(false);
    if !prepared {
        return;
    }
    set_filter_text_and_caret_end(dialog, text);
    // SAFETY: FILTER 来自本对话框模板且归当前 UI 线程所有。
    if let Ok(filter) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) } {
        // SAFETY: filter 归当前 UI 线程所有。
        let _ = unsafe { SetFocus(Some(filter)) };
    }
    let failed = with_state(dialog, |state| {
        state.suppress_en_change = false;
        if let Err(error) = refresh_path_candidates(dialog, state) {
            state.error = Some(error);
        }
        state.error.is_some()
    })
    .unwrap_or(false);
    if failed {
        // SAFETY: RefCell 借用已释放；用取消值结束模态框。
        let _ = unsafe { EndDialog(dialog, 0) };
    }
}

/// 在路径模式下对当前输入框执行一次 Tab 补全。
fn complete_active_path(dialog: HWND) {
    let completed = with_state(dialog, |state| {
        if !state.path_jump || state.mode != SearchMode::Path {
            return None;
        }
        read_query(dialog, state);
        let selected = selected_view(dialog);
        complete_path_input(&state.query, &state.path_candidates, selected)
    })
    .flatten();
    if let Some(next_text) = completed {
        apply_path_text(dialog, &next_text);
    }
}

/// 向筛选框写入文本并把光标移动到末尾（按真实 UTF-16 长度设置选区并滚动到光标处）。
fn set_filter_text_and_caret_end(dialog: HWND, text: &str) {
    let units = wide(text);
    // SAFETY: units 以 NUL 结尾并在同步调用期间有效。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(FILTER), PCWSTR(units.as_ptr())) };
    // SAFETY: FILTER 来自本对话框模板且归当前 UI 线程所有。
    if let Ok(filter) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) } {
        let len = units.len().saturating_sub(1).min(i32::MAX as usize);
        // SAFETY: 必须传真实 UTF-16 长度，避免截断为 -1 导致取消选区并回到 0。
        unsafe {
            let _ = SendMessageW(
                filter,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
            let _ = SendMessageW(filter, EM_SCROLLCARET, None, None);
        }
    }
}

/// 清空筛选框文本并归还焦点。调用前必须先释放 `RefCell<State>` 借用，因为 `SetDlgItemTextW`
/// 会同步派发 `EN_CHANGE` 重入 `dialog_proc`。
fn clear_filter_controls(dialog: HWND) {
    // SAFETY: FILTER 来自本对话框模板且属于当前 UI 线程。
    if let Ok(filter) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) } {
        let empty = wide("");
        // SAFETY: empty 在本调用期间存活；`EN_CHANGE` 同步执行时无外部借用。
        let _ = unsafe { SetDlgItemTextW(dialog, i32::from(FILTER), PCWSTR(empty.as_ptr())) };
        // SAFETY: filter 是本对话框的子控件，与当前线程一致。
        let _ = unsafe { SetFocus(Some(filter)) };
    }
}

fn set_text(dialog: HWND, id: u16, text: &str) -> Result<()> {
    let buffer = wide(text);
    // SAFETY: buffer 在本调用期间存活；SetDlgItemTextW 只复制文本。
    unsafe { SetDlgItemTextW(dialog, i32::from(id), PCWSTR(buffer.as_ptr())) }
        .with_context(|| format!("无法写入对话框文本控件 {id}"))
}

fn show(dialog: HWND, id: u16, visible: bool) {
    let Ok(control) = (unsafe { GetDlgItem(Some(dialog), i32::from(id)) }) else {
        return;
    };
    // SAFETY: 控件属于本对话框；ShowWindow 只切换可见性，不碰消息队列。
    unsafe {
        let _ = ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE });
    }
}

// --------------------------------------------------------------------------------------
// 筛选输入框子类：输入法合成与键盘首尾跳转
// --------------------------------------------------------------------------------------

/// 要转给列表的导航键（`wparam` 读出来的 `u32` 视图），编辑框子类按它判断是否接管按键。
const NAV_KEYS: [u32; 6] = [
    VK_UP.0 as u32,
    VK_DOWN.0 as u32,
    VK_PRIOR.0 as u32,
    VK_NEXT.0 as u32,
    VK_HOME.0 as u32,
    VK_END.0 as u32,
];

fn nav_step(key: u32, page: isize) -> isize {
    if key == VK_UP.0 as u32 {
        -1
    } else if key == VK_DOWN.0 as u32 {
        1
    } else if key == VK_PRIOR.0 as u32 {
        -page
    } else if key == VK_NEXT.0 as u32 {
        page
    } else if key == VK_HOME.0 as u32 {
        isize::MIN
    } else {
        isize::MAX
    }
}

fn key_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetKeyState 只读当前 UI 线程的键盘状态表，无指针与副作用。
    (unsafe { GetKeyState(key.0 as i32) } as u16 & 0x8000) != 0
}

fn mode_shortcut_target(current: SearchMode, key: u32, everything: bool) -> Option<SearchMode> {
    if key == VK_TAB.0 as u32 {
        SearchMode::from_index(current as isize + 1, everything).or(Some(SearchMode::CurrentFolder))
    } else if (u32::from(VK_1.0)..=u32::from(VK_3.0)).contains(&key) {
        SearchMode::from_index((key - u32::from(VK_1.0)) as isize, everything)
    } else {
        None
    }
}

fn dlgcode_key(wparam: WPARAM, lparam: LPARAM) -> u32 {
    if wparam.0 != 0 {
        return wparam.0 as u32;
    }
    if lparam.0 != 0 {
        // SAFETY: WM_GETDLGCODE 非空 lparam 指向对话框管理器即将派发的 MSG。
        let msg = unsafe { &*(lparam.0 as *const MSG) };
        if msg.message == WM_KEYDOWN {
            return msg.wParam.0 as u32;
        }
    }
    0
}

fn mode_shortcut(dialog: HWND, key: u32) -> Option<SearchMode> {
    with_state(dialog, |state| state.shortcut(key)).flatten()
}

/// 列表子类过程：接管双缓冲绘制、像素级平滑滚轮、`DwmFlush` VSync 节拍、32 位滚动条拖动与点击命中。
///
/// 原生 `LISTBOX` 仍保留条目数、选中下标与无障碍文本，只把视觉绘制与滚动交由平滑通道接管，
/// 让长列表（最高 20,000 条）在 60/120/144/240Hz 屏幕上都可以无闪烁流畅滚动。
unsafe extern "system" fn list_subclass(
    list: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _reference: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: 列表即将销毁，解除本模块挂接的子类回调再交还默认处理。
        let _ = unsafe { RemoveWindowSubclass(list, Some(list_subclass), id) };
        // SAFETY: 参数来自系统回调，原样转交默认子类过程。
        return unsafe { DefSubclassProc(list, message, wparam, lparam) };
    }
    // SAFETY: 子类只挂在列表存活期间，GetParent 只读父对话框句柄。
    let dialog = unsafe { GetParent(list) }.unwrap_or_default();
    match message {
        WM_GETDLGCODE => {
            // SAFETY: 列表及参数均来自本次回调，先交原控件处理。
            let mut code = unsafe { DefSubclassProc(list, message, wparam, lparam) }.0 as u32;
            if key_down(VK_CONTROL) && mode_shortcut(dialog, dlgcode_key(wparam, lparam)).is_some()
            {
                code |= DLGC_WANTMESSAGE;
            }
            return LRESULT(code as isize);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let painted = with_state(dialog, |state| paint_list(list, state)).is_some();
            if painted {
                return LRESULT(0);
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16) as i16;
            let handled = with_state(dialog, |state| {
                let view_h = list_client_height(list);
                state
                    .scroll
                    .set_bounds(state.active_row_count(), state.metrics.height, view_h);
                let animating = state
                    .scroll
                    .add_wheel_delta(delta, state.metrics.height, view_h);
                if animating {
                    if !ensure_pacer_active(list, state, true) {
                        // 隐藏测试窗口或无法启动 VSync 节拍器时立即落位，保证功能退路完整。
                        let target = state.scroll.target_px;
                        state.scroll.jump_to(target);
                    }
                } else {
                    ensure_pacer_active(list, state, false);
                }
                sync_scrollbar(list, state);
                // SAFETY: list 归本对话框所有，双缓冲绘制无需背景擦除。
                let _ = unsafe { InvalidateRect(Some(list), None, false) };
            })
            .is_some();
            if handled {
                return LRESULT(0);
            }
        }
        WM_APP_SCROLL_TICK => {
            let handled = with_state(dialog, |state| {
                if let Some(pacer) = &state.pacer {
                    pacer.mark_tick_consumed();
                }
                let still = state.scroll.advance_now();
                ensure_pacer_active(list, state, still);
                sync_scrollbar(list, state);
                // SAFETY: list 归本对话框所有，双缓冲帧立即提交到屏幕以贴合 DWM 垂直同步。
                let _ = unsafe { InvalidateRect(Some(list), None, false) };
                let _ = unsafe { UpdateWindow(list) };
            })
            .is_some();
            if handled {
                return LRESULT(0);
            }
        }
        WM_VSCROLL => {
            let code = (wparam.0 & 0xFFFF) as u32;
            let handled = with_state(dialog, |state| {
                let view_h = list_client_height(list).max(1);
                let row_h = state.metrics.height.max(1);
                state
                    .scroll
                    .set_bounds(state.active_row_count(), row_h, view_h);
                let current = state.scroll.current_px;
                let page = f64::from((view_h - row_h).max(row_h));
                let next = match code {
                    c if c == SB_LINEUP.0 as u32 => Some(current - f64::from(row_h)),
                    c if c == SB_LINEDOWN.0 as u32 => Some(current + f64::from(row_h)),
                    c if c == SB_PAGEUP.0 as u32 => Some(current - page),
                    c if c == SB_PAGEDOWN.0 as u32 => Some(current + page),
                    c if c == SB_TOP.0 as u32 => Some(0.0),
                    c if c == SB_BOTTOM.0 as u32 => Some(state.scroll.max_px),
                    c if c == SB_THUMBTRACK.0 as u32 || c == SB_THUMBPOSITION.0 as u32 => {
                        let mut info = SCROLLINFO {
                            cbSize: size_of::<SCROLLINFO>() as u32,
                            fMask: SIF_TRACKPOS,
                            ..Default::default()
                        };
                        // SAFETY: list 有效，info 已按 cbSize 初始化为本函数栈上可写结构体。
                        if unsafe { GetScrollInfo(list, SB_VERT, &raw mut info) }.is_ok() {
                            Some(f64::from(info.nTrackPos))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(pos) = next {
                    state.scroll.jump_to(pos);
                    ensure_pacer_active(list, state, false);
                    sync_scrollbar(list, state);
                    // SAFETY: list 归本对话框所有，拖动滚动条时同步刷帧保持跟手。
                    let _ = unsafe { InvalidateRect(Some(list), None, false) };
                    let _ = unsafe { UpdateWindow(list) };
                }
            })
            .is_some();
            if handled {
                return LRESULT(0);
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let y = ((lparam.0 >> 16) as u16) as i16 as i32;
            let hit = with_state(dialog, |state| {
                let row_h = state.metrics.height.max(1);
                let view_h = list_client_height(list);
                let abs_y = state.scroll.current_i32() + y;
                let row_count = state.active_row_count();
                if abs_y < 0 || row_count == 0 {
                    return false;
                }
                let view = (abs_y / row_h) as usize;
                if view >= row_count {
                    return false;
                }
                set_cursel_quietly(list, view);
                let anim = state.scroll.ensure_row_visible(view, row_h, view_h, true);
                if anim && !ensure_pacer_active(list, state, true) {
                    let target = state.scroll.target_px;
                    state.scroll.jump_to(target);
                }
                sync_scrollbar(list, state);
                if let Err(error) = show_selection(dialog, state) {
                    state.error = Some(error);
                }
                // SAFETY: list 归本对话框所有。
                let _ = unsafe { InvalidateRect(Some(list), None, false) };
                true
            })
            .unwrap_or(false);
            // SetFocus 与 LBN_DBLCLK 会同步触发焦点或关闭消息，必须在释放 RefCell 借用后再发。
            // SAFETY: list 为本对话框子控件，SetFocus 仅在对话框内切换焦点。
            let _ = unsafe { SetFocus(Some(list)) };
            if hit && message == WM_LBUTTONDBLCLK {
                let packed = ((LBN_DBLCLK as usize) << 16) | usize::from(LIST);
                // SAFETY: dialog 与 list 同属当前 UI 线程，触发标准双击确认命令。
                let _ = unsafe {
                    SendMessageW(
                        dialog,
                        WM_COMMAND,
                        Some(WPARAM(packed)),
                        Some(LPARAM(list.0 as isize)),
                    )
                };
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let key = wparam.0 as u32;
            if key_down(VK_CONTROL)
                && let Some(target) = mode_shortcut(dialog, key)
            {
                switch_mode(dialog, target, None, true);
                return LRESULT(0);
            }
            if NAV_KEYS.contains(&key) {
                let handled = with_state(dialog, |state| {
                    let page = page_rows(dialog, state);
                    shift_selection(dialog, state, nav_step(key, page));
                })
                .is_some();
                if handled {
                    return LRESULT(0);
                }
            }
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            // 抑制原生 LISTBOX 在焦点切换时绕过 WM_PAINT 的直绘，改由双缓冲重绘统一提交。
            // SAFETY: list 归本对话框所有，参数来自系统回调。
            let result = unsafe {
                SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
                let res = DefSubclassProc(list, message, wparam, lparam);
                SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
                let _ = InvalidateRect(Some(list), None, false);
                res
            };
            return result;
        }
        WM_SIZE => {
            // SAFETY: 先交默认过程更新客户区尺寸，再同步像素滚动边界。
            let result = unsafe { DefSubclassProc(list, message, wparam, lparam) };
            with_state(dialog, |state| {
                let view_h = list_client_height(list);
                state
                    .scroll
                    .set_bounds(state.active_row_count(), state.metrics.height, view_h);
                sync_scrollbar(list, state);
                // SAFETY: list 归本对话框所有。
                let _ = unsafe { InvalidateRect(Some(list), None, false) };
            });
            return result;
        }
        _ => {}
    }
    // SAFETY: 所有 RefCell 借用已释放，其余消息交还原生 LISTBOX 默认处理。
    unsafe { DefSubclassProc(list, message, wparam, lparam) }
}

unsafe extern "system" fn edit_subclass(
    filter: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _reference: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: 编辑框即将销毁，解除本模块挂接的子类回调，再交还默认处理。
        let _ = unsafe { RemoveWindowSubclass(filter, Some(edit_subclass), id) };
        // SAFETY: 参数来自系统回调，原样转交默认子类过程。
        return unsafe { DefSubclassProc(filter, message, wparam, lparam) };
    }
    if message == EM_GETCUEBANNER {
        // 跨进程 SendMessage 不会替这条消息搬缓冲区：wparam 很可能是发送方地址空间里的指针，
        // 编辑框照它写就把本进程写崩（实测退出码 0xC000041D）。先验这段地址在本进程里可写，
        // 不可写就按「取不到提示语」回 0，绝不让控件去写别人的地址。
        let capacity = (lparam.0 as usize).saturating_mul(size_of::<u16>());
        if !buffer_is_writable(wparam.0, capacity) {
            return LRESULT(0);
        }
        // SAFETY: 已确认缓冲区可写，交由编辑框默认处理。
        return unsafe { DefSubclassProc(filter, message, wparam, lparam) };
    }
    // SAFETY: 子类只挂在编辑框活着的这段时间，GetParent 只读本控件父对话框句柄。
    let dialog = unsafe { GetParent(filter) }.unwrap_or_default();
    let key = wparam.0 as u32;
    if message == WM_KEYDOWN
        && key_down(VK_CONTROL)
        && let Some(target) = mode_shortcut(dialog, key)
    {
        switch_mode(dialog, target, None, true);
        return LRESULT(0);
    }
    match message {
        WM_GETDLGCODE => {
            // SAFETY: 先向默认编辑框过程询问基础 dlgcode，再按当前模式补充按键接收位。
            let mut code = unsafe { DefSubclassProc(filter, message, wparam, lparam) }.0 as u32;
            let (path_jump, is_path_mode) = with_state(dialog, |state| {
                (state.path_jump, state.mode == SearchMode::Path)
            })
            .unwrap_or((false, false));
            if path_jump {
                let target_key = dlgcode_key(wparam, lparam);
                let ctrl = key_down(VK_CONTROL);
                let shift = key_down(VK_SHIFT);
                if ctrl && mode_shortcut(dialog, target_key).is_some() {
                    code |= DLGC_WANTMESSAGE;
                } else if is_path_mode && !ctrl && !shift && target_key == VK_TAB.0 as u32 {
                    code |= DLGC_WANTTAB;
                }
            }
            return LRESULT(code as isize);
        }
        WM_IME_STARTCOMPOSITION => {
            with_state(dialog, |state| state.ime.composition_started());
        }
        WM_IME_ENDCOMPOSITION => {
            enum ImeAction {
                None,
                AutoSwitchPath(String),
                Close(HWND),
            }
            let action = with_state(dialog, |state| {
                if state.ime.composition_ended() {
                    read_query(dialog, state);
                    if state.path_jump
                        && state.mode == SearchMode::CurrentFolder
                        && looks_like_disk_path(&state.query)
                    {
                        return ImeAction::AutoSwitchPath(state.query.clone());
                    }
                    state.remember_query();
                    if let Err(error) = refresh_active_mode(dialog, state) {
                        state.error = Some(error);
                        return ImeAction::Close(state.owner);
                    }
                }
                ImeAction::None
            })
            .unwrap_or(ImeAction::None);
            match action {
                ImeAction::None => {}
                ImeAction::AutoSwitchPath(typed) => {
                    switch_mode(dialog, SearchMode::Path, Some(typed), false);
                }
                ImeAction::Close(owner) => close_dialog(dialog, owner, 0),
            }
        }
        WM_KEYDOWN if key == VK_TAB.0 as u32 && !key_down(VK_CONTROL) && !key_down(VK_SHIFT) => {
            let in_path_mode = with_state(dialog, |state| {
                state.path_jump && state.mode == SearchMode::Path
            })
            .unwrap_or(false);
            if in_path_mode {
                complete_active_path(dialog);
                return LRESULT(0);
            }
        }
        WM_KEYDOWN if key == VK_RETURN.0 as u32 => {
            let swallow =
                with_state(dialog, |state| state.ime.take_pending_enter()).unwrap_or(false);
            if swallow {
                // 刚上屏的那次 Enter 属于输入法，不是「打开选中项」。
                return LRESULT(0);
            }
            // 没有合成残留时交回编辑框，由对话框按 IDOK 收尾。
        }
        WM_KEYDOWN if NAV_KEYS.contains(&key) => {
            // 输入框里有字且没按 Ctrl 时，Home/End 留给光标（设计稿 §10.3）。
            let ends = matches!(key, k if k == VK_HOME.0 as u32 || k == VK_END.0 as u32);
            let ctrl = key_down(VK_CONTROL);
            let handled = with_state(dialog, |state| {
                if ends && !state.query.is_empty() && !ctrl {
                    return false;
                }
                let page = page_rows(dialog, state);
                shift_selection(dialog, state, nav_step(key, page));
                true
            })
            .unwrap_or(false);
            if handled {
                return LRESULT(0);
            }
        }
        WM_MOUSEWHEEL => {
            // 焦点停在筛选框时滚轮同样直接驱动列表平滑滚动。
            // SAFETY: LIST 来自本对话框模板；仅在列表可见时转发原始滚轮消息。
            if let Ok(list) = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }
                && unsafe { IsWindowVisible(list) }.as_bool()
            {
                // SAFETY: list 归本对话框所有。
                return unsafe { SendMessageW(list, message, Some(wparam), Some(lparam)) };
            }
        }
        WM_CHAR => {
            if wparam.0 == usize::from(b'\t') {
                let swallow_tab = with_state(dialog, |state| {
                    state.path_jump && (key_down(VK_CONTROL) || state.mode == SearchMode::Path)
                })
                .unwrap_or(false);
                if swallow_tab {
                    // 单行 EDIT 收到 Tab 字符会发出提示音，路径补全/模式切换后在此吞掉。
                    return LRESULT(0);
                }
            }
            with_state(dialog, |state| state.ime.allow_enter());
        }
        _ => {}
    }
    // SAFETY: 所有 RefCell 借用已释放，除上面明确拦下的按键外一律走编辑框默认处理。
    unsafe { DefSubclassProc(filter, message, wparam, lparam) }
}

/// 这段地址是不是本进程里已提交且可写的内存。跨进程发来的指针通常落在保留或未提交的页上，
/// 直接交给控件写就是野指针写。
fn buffer_is_writable(pointer: usize, len: usize) -> bool {
    if pointer == 0 || len == 0 {
        return false;
    }
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: info 是本函数的可写局部量，size 与结构体大小一致；VirtualQuery 只填这张结构，
    // 不去读 pointer 指向的内容。
    let queried = unsafe {
        VirtualQuery(
            Some(pointer as *const core::ffi::c_void),
            &mut info as *mut MEMORY_BASIC_INFORMATION,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried != size_of::<MEMORY_BASIC_INFORMATION>() {
        return false;
    }
    let writable = [
        PAGE_READWRITE,
        PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY,
    ];
    info.State == MEM_COMMIT
        && writable.contains(&info.Protect)
        && info
            .RegionSize
            .saturating_sub(pointer - info.BaseAddress as usize)
            >= len
}

/// 可视行数，供 PageUp/PageDown 翻页。
fn page_rows(dialog: HWND, state: &State<'_>) -> isize {
    let Ok(list) = (unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }) else {
        return 1;
    };
    let mut rect = RECT::default();
    // SAFETY: list 有效，rect 是本函数栈上的可写结构。
    if unsafe { GetClientRect(list, &mut rect as *mut RECT) }.is_err() {
        return 1;
    }
    // 返回值给 shift_selection 当页长用，是 isize。
    (((rect.bottom - rect.top).max(0) / state.metrics.height.max(1)).max(1)) as isize
}

/// 在当前模式的视图集合上移动选中项。`step` 用 `isize::MIN`/`MAX` 表示跳到首/末项。
fn shift_selection(dialog: HWND, state: &mut State<'_>, step: isize) {
    let row_count = state.active_row_count();
    if row_count == 0 {
        return;
    }
    // SAFETY: LIST 来自本对话框模板且归当前 UI 线程所有。
    let Ok(list) = (unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }) else {
        return;
    };
    // SAFETY: list 归本对话框所有，LB_GETCURSEL 只读当前选中行。
    let current = unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 }.max(0) as isize;
    let last = row_count as isize - 1;
    let next = if step == isize::MAX {
        last
    } else if step == isize::MIN {
        0
    } else {
        (current + step).clamp(0, last)
    };
    let next_index = next as usize;
    set_cursel_quietly(list, next_index);
    let view_h = list_client_height(list);
    state
        .scroll
        .set_bounds(row_count, state.metrics.height, view_h);
    // 键盘步进与 Home/End 保持即时跟手，立刻停止滚轮滑行并落到目标行。
    state
        .scroll
        .ensure_row_visible(next_index, state.metrics.height, view_h, false);
    ensure_pacer_active(list, state, false);
    sync_scrollbar(list, state);
    // SAFETY: list 归本对话框所有，请求双缓冲重绘。
    let _ = unsafe { InvalidateRect(Some(list), None, false) };
    // LB_SETCURSEL 不产生 LBN_SELCHANGE，详情区得自己跟上。
    if let Err(error) = show_selection(dialog, state) {
        state.error = Some(error);
    }
}

// --------------------------------------------------------------------------------------
// 纯函数：按路径打开的盘符检测、路径拆分、目录缓存过滤与 Tab 补全
// --------------------------------------------------------------------------------------

/// 去掉前后空白以及 Windows 资源管理器「复制文件地址」常带的一对双引号。
fn trim_path_input(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(trimmed, str::trim)
}

/// 若输入框里是一段指向磁盘上已存在文件或目录的完整路径，返回该路径。
fn existing_trimmed_path(raw: &str) -> Option<PathBuf> {
    let trimmed = trim_path_input(raw);
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.exists().then_some(path)
}

/// 把目录路径格式化成带尾部 `\` 的字符串，供进入目录或预填起始目录使用。
fn format_dir_path(dir: &Path) -> String {
    let mut text = dir.to_string_lossy().into_owned();
    if !text.is_empty() && !text.ends_with('\\') && !text.ends_with('/') {
        text.push('\\');
    }
    text
}

/// 路径对应的文件是否属于 Pixstride 可直接打开的图片或压缩包（复用 `crate::image` 的既有判定）。
fn is_openable_path_file(path: &Path) -> bool {
    crate::image::is_supported_path(path) || crate::image::archive::is_archive_path(path)
}

/// 判断输入是否像绝对磁盘路径（盘符根目录、盘符加冒号或 UNC 路径），用于在「当前文件夹」下自动切到「按路径打开」。
fn looks_like_disk_path(raw: &str) -> bool {
    let trimmed = trim_path_input(raw);
    if trimmed.starts_with("\\\\") {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/');
    }
    false
}

/// 把路径输入拆成 `(父目录, 末段查询)`：
/// - 空串 → 退回 `fallback_dir`（无兜底时返回 `None` 列出逻辑盘符）；
/// - 单独盘符 `C:` → `(None, "c:")`，按盘符筛选逻辑卷；
/// - 以 `\` 或 `/` 结尾 → 列出该目录全量；
/// - 其余在最后一个分隔符处切分（无分隔符时按 `fallback_dir` 过滤）。
fn split_path_input(raw: &str, fallback_dir: Option<&Path>) -> (Option<PathBuf>, String) {
    let trimmed = trim_path_input(raw);
    if trimmed.is_empty() {
        return (fallback_dir.map(Path::to_path_buf), String::new());
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (None, trimmed.to_ascii_lowercase());
    }
    if trimmed.ends_with('\\') || trimmed.ends_with('/') {
        return (Some(PathBuf::from(trimmed)), String::new());
    }
    if let Some(sep) = trimmed.rfind(['\\', '/']) {
        let parent = &trimmed[..=sep];
        let leaf = &trimmed[sep + 1..];
        return (Some(PathBuf::from(parent)), leaf.to_owned());
    }
    (fallback_dir.map(Path::to_path_buf), trimmed.to_owned())
}

/// 枚举当前可用的 Windows 逻辑磁盘卷（按盘符位图 A 至 Z 生成根目录路径）。
fn list_logical_drives() -> Vec<PathCandidate> {
    // SAFETY: GetLogicalDrives 只读当前进程的逻辑驱动器位图，无指针参数与副作用。
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            let root = format!("{letter}:\\");
            drives.push(PathCandidate {
                display: root.clone(),
                full_path: PathBuf::from(root),
                is_dir: true,
                is_drive: true,
            });
        }
    }
    drives
}

/// 按 `leaf_query` 过滤候选：大小写与 NFC 无关，前缀命中排在子串命中之前，组内保持既有顺序。
fn filter_path_candidates(entries: &[PathCandidate], leaf_query: &str) -> Vec<PathCandidate> {
    if leaf_query.is_empty() {
        return entries.to_vec();
    }
    let needle = search_key(leaf_query);
    let mut prefix_hits = Vec::new();
    let mut substring_hits = Vec::new();
    for candidate in entries {
        let key = search_key(&candidate.display);
        if key.starts_with(&needle) {
            prefix_hits.push(candidate.clone());
        } else if key.contains(&needle) {
            substring_hits.push(candidate.clone());
        }
    }
    prefix_hits.extend(substring_hits);
    prefix_hits
}

/// 根据当前输入列出磁盘候选。同一父目录的条目缓存在 `cache` 中，单次扫描上限为 [`PATH_SCAN_LIMIT`]。
fn list_path_candidates(
    cache: &mut PathDirCache,
    raw: &str,
    fallback_dir: Option<&Path>,
) -> Vec<PathCandidate> {
    let (parent, leaf_query) = split_path_input(raw, fallback_dir);
    let Some(dir) = parent else {
        let drives = list_logical_drives();
        return filter_path_candidates(&drives, &leaf_query);
    };
    if cache.dir.as_deref() != Some(dir.as_path()) {
        let mut entries = Vec::new();
        if let Ok(read_dir) = fs::read_dir(&dir) {
            for entry in read_dir.take(PATH_SCAN_LIMIT).flatten() {
                let path = entry.path();
                let is_dir = entry
                    .file_type()
                    .map(|ft| {
                        if ft.is_symlink() {
                            path.is_dir()
                        } else {
                            ft.is_dir()
                        }
                    })
                    .unwrap_or(false);
                if !is_dir && !is_openable_path_file(&path) {
                    continue;
                }
                let display = entry.file_name().to_string_lossy().into_owned();
                entries.push(PathCandidate {
                    display,
                    full_path: path,
                    is_dir,
                    is_drive: false,
                });
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.display.to_lowercase().cmp(&b.display.to_lowercase()))
                .then_with(|| a.display.cmp(&b.display))
        });
        cache.dir = Some(dir);
        cache.entries = entries;
    }
    filter_path_candidates(&cache.entries, &leaf_query)
}

fn chars_eq_ignore_case(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    let mut text_chars = text.chars();
    for p in prefix.chars() {
        let Some(t) = text_chars.next() else {
            return false;
        };
        if !chars_eq_ignore_case(t, p) {
            return false;
        }
    }
    true
}

/// 计算多条候选名大小写无关的最长公共前缀，保留首条候选的原始大小写。
fn common_prefix_ignore_case<'a>(names: &[&'a str]) -> &'a str {
    let Some(&first) = names.first() else {
        return "";
    };
    let mut end_byte = first.len();
    for &other in &names[1..] {
        let mut matched_byte = 0;
        for ((byte_idx, fc), oc) in first[..end_byte].char_indices().zip(other.chars()) {
            if !chars_eq_ignore_case(fc, oc) {
                break;
            }
            matched_byte = byte_idx + fc.len_utf8();
        }
        end_byte = matched_byte;
        if end_byte == 0 {
            break;
        }
    }
    &first[..end_byte]
}

fn format_candidate_completion(candidate: &PathCandidate) -> String {
    let mut out = candidate.full_path.to_string_lossy().into_owned();
    if candidate.is_dir && !out.ends_with('\\') && !out.ends_with('/') {
        out.push('\\');
    }
    out
}

/// 计算一次 `Tab` 路径补全结果：
/// - 若存在多条前缀候选且公共前缀长于当前末段输入，补全到公共前缀并保留首条候选大小写；
/// - 否则采用当前选中项（缺省取首项），并在目录末尾补 `\`。
fn complete_path_input(
    raw: &str,
    candidates: &[PathCandidate],
    selected: Option<usize>,
) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let trimmed = trim_path_input(raw);
    let (explicit_parent, leaf_query) = if let Some(sep) = trimmed.rfind(['\\', '/']) {
        (Some(&trimmed[..=sep]), &trimmed[sep + 1..])
    } else {
        (None, trimmed)
    };
    let prefix_candidates: Vec<&PathCandidate> = candidates
        .iter()
        .filter(|cand| starts_with_ignore_case(&cand.display, leaf_query))
        .collect();
    if prefix_candidates.len() > 1 {
        let names: Vec<&str> = prefix_candidates
            .iter()
            .map(|cand| cand.display.as_str())
            .collect();
        let common = common_prefix_ignore_case(&names);
        if common.chars().count() > leaf_query.chars().count() {
            let parent_prefix = if let Some(parent) = explicit_parent {
                parent.to_owned()
            } else if prefix_candidates[0].is_drive {
                String::new()
            } else {
                prefix_candidates[0]
                    .full_path
                    .parent()
                    .map(format_dir_path)
                    .unwrap_or_default()
            };
            return Some(format!("{parent_prefix}{common}"));
        }
    }
    let chosen = selected
        .and_then(|index| candidates.get(index))
        .unwrap_or(&candidates[0]);
    Some(format_candidate_completion(chosen))
}

/// 检查目录下是否直接包含至少一张支持的图片或 ZIP/CBZ 压缩包，遇到首条即返回。
fn folder_has_direct_images(dir: &Path) -> bool {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return false;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        let is_file = entry
            .file_type()
            .map(|ft| {
                if ft.is_symlink() {
                    path.is_file()
                } else {
                    ft.is_file()
                }
            })
            .unwrap_or(false);
        if is_file && is_openable_path_file(&path) {
            return true;
        }
    }
    false
}

// --------------------------------------------------------------------------------------
// 纯函数：尾部保真折叠、同名目录折叠、千分位
// --------------------------------------------------------------------------------------

/// 超宽文本的「尾部保真」折叠：省略号在前，尾部至少留 [`MIN_TAIL`] 个字符。
///
/// `measure` 由调用方提供（真实绘制走 GDI，单测走等宽假函数），返回文本像素宽度。
/// 返回 `(显示文本, 是否折叠)`。宽度连最小尾部都装不下时仍然保住 `MIN_TAIL`，交给 DC 裁切——
/// 宁可截掉一点，也不能把扩展名折没。
pub(crate) fn fold_tail(
    text: &str,
    max_width: i32,
    measure: &mut impl FnMut(&str) -> i32,
) -> (String, bool) {
    if measure(text) <= max_width {
        return (text.to_owned(), false);
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MIN_TAIL {
        return (text.to_owned(), false);
    }
    // 尾部越长越宽，所以「能不能装下」对尾长单调，二分找最大可行值。
    let mut low = MIN_TAIL;
    let mut high = chars.len() - 1;
    while low < high {
        let middle = (low + high).div_ceil(2);
        if measure(&tail_with_ellipsis(&chars, middle)) <= max_width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    (tail_with_ellipsis(&chars, low), true)
}

fn tail_with_ellipsis(chars: &[char], tail: usize) -> String {
    let mut out = String::with_capacity(tail * 3 + ELLIPSIS.len_utf8());
    out.push(ELLIPSIS);
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// 最近文件夹的主行折叠，判据照搬设计稿 §11.2：从最后一段开始逐级加深 `depth`，
/// 该后缀在其它行中唯一就用它做主行，否则再加一级；全部并列就退回完整路径。
/// 分隔符是 ` › `。
pub(crate) fn fold_recent_rows(paths: &[&str]) -> Vec<String> {
    // `iter()` 交出的是 `&&str`，先 `copied()` 再喂给按段切分的函数；返回的段借用自入参。
    let segments: Vec<Vec<&str>> = paths
        .iter()
        .copied()
        .map(|path: &str| split_segments(path))
        .collect();
    let deepest = segments.iter().map(|parts| parts.len()).max().unwrap_or(0);
    segments
        .iter()
        .enumerate()
        .map(|(index, _)| {
            for depth in 1..=deepest {
                let candidate = suffix_of(&segments, index, depth);
                let unique = segments.iter().enumerate().all(|(other, _)| {
                    other == index || suffix_of(&segments, other, depth) != candidate
                });
                if unique {
                    return candidate;
                }
            }
            paths[index].to_owned()
        })
        .collect()
}

/// 按 `\` 与 `/` 切开路径，丢掉空段（`照片\a\b\` 与 `照片\a\b` 同形）。折叠只看分隔符与段名，
/// 与有没有盘符无关，所以夹具一律用不带盘符的合成路径。
fn split_segments(path: &str) -> Vec<&str> {
    path.split(['\\', '/'])
        .filter(|part| !part.is_empty())
        .collect()
}

/// 第 `index` 行深度为 `depth` 的后缀串；不足 `depth` 段就取整条。
fn suffix_of(segments: &[Vec<&str>], index: usize, depth: usize) -> String {
    let Some(parts) = segments.get(index) else {
        return String::new();
    };
    let start = parts.len().saturating_sub(depth);
    parts[start..].join(FOLDER_SEPARATOR)
}

/// 千分位分组。中英两侧都是三位一逗（`Intl.NumberFormat('zh-CN')` 也输出 `20,000`），
/// 与设计稿一致，所以不再按语言分叉。
pub(crate) fn group_thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(character);
    }
    out
}

/// 输入法门：把「合成期间不筛选、结束后补一次、刚上屏的那次 Enter 不算确认」这条判据从消息
/// 循环里剥出来，这样不需要真装输入法也能钉住它。两份状态只住在这一个结构里，`State` 不再另存
/// `composing` / `suppress_enter` 字段，判据不会出现第二处。
#[derive(Default)]
struct ImeGate {
    composing: bool,
    /// 合成结束后待吞掉的一次 Enter。
    pending_enter: bool,
}

impl ImeGate {
    fn composition_started(&mut self) {
        self.composing = true;
    }

    /// 返回是否需要立刻补一次筛选；同时把 Enter 门闸关上。
    fn composition_ended(&mut self) -> bool {
        if !self.composing {
            return false;
        }
        self.composing = false;
        self.pending_enter = true;
        true
    }

    /// 返回是否允许立刻筛选。
    fn text_changed(&self) -> bool {
        !self.composing
    }

    /// 真正的字符输入到达（`WM_CHAR`），Enter 门闸打开。
    fn allow_enter(&mut self) {
        self.pending_enter = false;
    }

    /// 这次 Enter 是否属于输入法上屏。取用即消耗，只拦一次。
    fn take_pending_enter(&mut self) -> bool {
        let pending = self.pending_enter;
        self.pending_enter = false;
        pending
    }
}

/// 字符串 → 以 NUL 结尾的 UTF-16 缓冲，交给 Win32 文本类 API。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Locale, with_locale};
    // 探针要直接问控件行数与行文本长度；这几个符号只在测试里用，不挤进主模块的 use。
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetWindowRect, LB_GETCOUNT, LB_GETITEMHEIGHT, LB_GETTEXTLEN,
    };

    #[test]
    #[ignore = "开真窗口量行区与行高，只作本轮回执证据"]
    fn probe_tmp_measures() -> Result<()> {
        use windows::Win32::UI::HiDpi::GetDpiForWindow;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetDlgItem};
        let ruler = Ruler::new();
        let mlog = font::message_font(96);
        let mface = String::from_utf16_lossy(
            &mlog.lfFaceName[..mlog.lfFaceName.iter().position(|&c| c == 0).unwrap_or(0)],
        );
        println!(
            "ruler base_x={} base_y={} points={} row@owner={:?} msg_font={mface} lfHeight={} lfWidth={} charset={}",
            ruler.base_x,
            ruler.base_y,
            window_dpi(HWND::default()),
            row_metrics_at(HWND::default(), false).height,
            mlog.lfHeight,
            mlog.lfWidth,
            mlog.lfCharSet.0
        );
        for (label, names, hints) in [
            (
                "jump3",
                [
                    "alpha-checkerboard-700x500.png",
                    "anim-4frame-120x90.gif",
                    "opaque-800x600.png",
                ]
                .as_slice(),
                false,
            ),
            (
                "recent12",
                ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"].as_slice(),
                true,
            ),
        ] {
            let built: Vec<ChoiceEntry> = names
                .iter()
                .map(|name| ChoiceEntry {
                    main: (*name).to_owned(),
                    hint: if hints {
                        Some(format!("照片库\\2026 春\\{name}"))
                    } else {
                        None
                    },
                    full: (*name).to_owned(),
                    current: true,
                })
                .collect();
            let request = ChoiceList {
                title: "跳转到图片",
                list_label: "图片",
                entries: &built,
                initial: 0,
                search: !hints,
                empty: None,
                count_template: PageKey::JumpTotal,
            };
            let detail = needs_detail(request.entries);
            let two_line = has_hint_line(&built);
            let design = ruler.design_rows(two_line);
            let state = RefCell::new(State::new(HWND::default(), &request, detail, two_line));
            let strings_mode = state.borrow().strings_mode;
            let template = build_template(
                &request,
                strings_mode,
                detail,
                design.height,
                design.name_line,
                &ruler,
            );
            let dialog = unsafe {
                template.create_hidden(
                    Some(dialog_proc),
                    LPARAM(std::ptr::from_ref(&state) as isize),
                )
            }?;
            pump();
            let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }?;
            let mut outer = RECT::default();
            let mut inner = RECT::default();
            let mut lr = RECT::default();
            unsafe {
                GetWindowRect(dialog, &mut outer)?;
                let _ = GetClientRect(dialog, &mut inner);
                GetWindowRect(list, &mut lr)?;
            }
            let height = unsafe { SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None) }.0;
            let probe_id = if hints { COUNT } else { FILTER };
            let control = unsafe { GetDlgItem(Some(dialog), i32::from(probe_id)) }?;
            let handle = unsafe { SendMessageW(control, WM_GETFONT, None, None) }.0;
            let mut log = LOGFONTW::default();
            let read = unsafe {
                GetObjectW(
                    HGDIOBJ(handle as *mut core::ffi::c_void),
                    size_of::<LOGFONTW>() as i32,
                    Some(&mut log as *mut LOGFONTW as *mut core::ffi::c_void),
                )
            };
            let face = String::from_utf16_lossy(
                &log.lfFaceName[..log.lfFaceName.iter().position(|&c| c == 0).unwrap_or(0)],
            );
            let dc = unsafe { GetDC(None) };
            let mem = unsafe { CreateCompatibleDC(Some(dc)) };
            let old = unsafe { SelectObject(mem, HGDIOBJ(handle as *mut core::ffi::c_void)) };
            let mut tm = TEXTMETRICW::default();
            let _ = unsafe { GetTextMetricsW(mem, &mut tm) };
            unsafe {
                SelectObject(mem, old);
                let _ = DeleteDC(mem);
                let _ = ReleaseDC(None, dc);
            }
            println!(
                "{label} font: read={read} face={face} lfHeight={} lfWidth={} lfWeight={} charset={} italic={} -> tmAve={} tmHeight={} tmAscent={} tmDescent={} tmInternalLeading={}",
                log.lfHeight,
                log.lfWidth,
                log.lfWeight,
                log.lfCharSet.0,
                log.lfItalic,
                tm.tmAveCharWidth,
                tm.tmHeight,
                tm.tmAscent,
                tm.tmDescent,
                tm.tmInternalLeading
            );
            let space = geometry(!hints, detail, names.len(), design.height, design.hint_line);
            println!(
                "{label}: dpi={} dlg_outer={}x{} dlg_client={}x{} list_screen=({},{})-({},{}) = {}x{} item_height={height} state_row_height={} design_height={} design_list={:?}",
                unsafe { GetDpiForWindow(dialog) },
                outer.right - outer.left,
                outer.bottom - outer.top,
                inner.right,
                inner.bottom,
                lr.left,
                lr.top,
                lr.right,
                lr.bottom,
                lr.right - lr.left,
                lr.bottom - lr.top,
                state.borrow().metrics.height,
                space.height,
                space.list,
            );
            unsafe { DestroyWindow(dialog) }?;
            pump();
        }
        Ok(())
    }

    /// 单行批次在 96 DPI 下的行高档位，够把布局判据跑一遍。
    const TEST_ROW: i32 = 29;
    /// 小号标签字体的行高档位（29 的 6/7，与 hint 字体同源）。
    const TEST_HINT: i32 = 25;

    /// 本轮判据一：列表高度按可见行数算，`min(行数, 上限) × 行高 + 上下内边距`。
    /// 三行必须远短于两万行；行数超过上限才钉在上限高度、由滚动条接手。
    #[test]
    fn list_height_follows_the_visible_row_count() {
        let row = TEST_ROW;
        let cap = visible_row_cap(row, 96);
        assert_eq!(cap, 8, "240 DIP 上限 / 29 DIP 行高 = 8 行");
        // 全程按 i32 算：list_height 的返回就是 i32，混进 usize 只会逼出一堆转换。
        for rows in [1i32, 2, 3, 5, 8, 9, 12, 20_000] {
            let rows_usize = usize::try_from(rows).unwrap();
            let visible = rows.min(cap);
            let want = visible * row + LIST_PAD_Y * 2;
            // 不能筛的列表（最近文件夹）没有空态下限，就是公式本身。
            assert_eq!(
                list_height(rows_usize, row, false, 96),
                want.max(if rows == 0 {
                    NOTICE_MIN_BODY + LIST_PAD_Y * 2
                } else {
                    0
                }),
                "{rows} 行的列表高度不是按行数算的"
            );
            // 能筛的列表随时可能筛到 0 条，行区有空态那一组的下限。
            assert_eq!(
                list_height(rows_usize, row, true, 96),
                want.max(NOTICE_MIN_BODY + LIST_PAD_Y * 2)
            );
        }
        let few = list_height(3, row, true, 96);
        let many = list_height(20_000, row, true, 96);
        assert!(
            few * 2 < many,
            "三行 ({few}) 的高度必须远小于两万行 ({many})"
        );
        // 行高随 DPI 放大，上限行数就跟着变少——同一份判据在两种口径下都成立。
        assert_eq!(
            list_height(3, row, false, 96) * 2,
            list_height(3, row * 2, false, 192),
            "192 DPI 下同一批行应该正好放大一档"
        );
        // 双行批次（最近文件夹）行高更大，钉住的行数更少。
        assert!(visible_row_cap(44, 96) < visible_row_cap(row, 96));
    }

    /// 本轮判据二：「当前」标记与文件名同基线。两款字体 ascent 不同，同顶边不等于同基线，
    /// 所以标记顶边按 ascent 差折算，两条基线之差必须为 0（判据线是 ≤ 2 px）。
    #[test]
    fn current_marker_sits_on_the_name_baseline() {
        for (name_line, name_ascent, hint_line, hint_ascent) in [
            (15, 12, 13, 10),
            (20, 16, 17, 14),
            (30, 24, 26, 21),
            (12, 10, 9, 8),
        ] {
            let metrics = RowMetrics {
                name_line,
                hint_line,
                name_ascent,
                hint_ascent,
                gap: HINT_GAP,
                height: name_line + HINT_GAP + hint_line + ROW_PAD_Y * 2,
            };
            for has_hint in [false, true] {
                let boxes = row_boxes(&metrics, 40, metrics.height, has_hint);
                let name_baseline = boxes.name_top + metrics.name_ascent;
                let marker_baseline = boxes.marker_top + metrics.hint_ascent;
                assert_eq!(
                    (name_baseline - marker_baseline).abs(),
                    0,
                    "行高 {name_line}/{hint_line} 双行={has_hint} 时基线差 {name_baseline} vs {marker_baseline}"
                );
                // 标记不许顶出这一行。
                assert!(
                    boxes.marker_top >= 40 && boxes.marker_top + hint_line <= 40 + metrics.height
                );
                // 单行批次里文字要居中。整数除法在余数为奇数时必然上 14 下 15，
                // 所以判据是"偏差不超过 1 px"，写死相等是在断一个做不到的事。
                if !has_hint {
                    let above = boxes.name_top - 40;
                    let below = 40 + metrics.height - (boxes.name_top + name_line);
                    assert!(
                        (above - below).abs() <= 1,
                        "行高 {name_line}/{hint_line} 单行居中偏了：上 {above} 下 {below}"
                    );
                }
            }
        }
    }

    /// 本轮判据三：筛选框上面有标签，且标签在框之上、框在列表之上。
    #[test]
    fn filter_label_sits_above_the_filter_box() {
        let space = geometry(true, true, 3, TEST_ROW, TEST_HINT);
        assert!(space.filter_label[1] < space.edit[1]);
        assert!(space.edit[1] + space.edit[3] <= space.list[1]);
        assert!(!p(PageKey::JumpFilterLabel).trim().is_empty());
        with_locale(Locale::En, || {
            assert!(!p(PageKey::JumpFilterLabel).trim().is_empty());
        });
        // 标签高度必须跟着字体行高走。这里以前是常量 15 DIP，而标签吃小号字体，
        // 15 装不下 tmHeight，底部被切掉一两像素——实拍看起来就是"字挤在一起"。
        // 断言两个不同行高算出两个不同标签高，任何退回写死的改法都会当场红。
        let tall = geometry(true, true, 3, TEST_ROW, 34).filter_label[3];
        let short = geometry(true, true, 3, TEST_ROW, 18).filter_label[3];
        assert!(
            tall > short,
            "标签高度没随字体行高变化（34 档得 {tall}，18 档得 {short}）—— 又写死了？"
        );
        assert!(
            tall >= 34 && short >= 18,
            "标签高度小于字体行高，文字会被切：{tall} / {short}"
        );
    }

    fn entries(names: &[&str]) -> Vec<ChoiceEntry> {
        names
            .iter()
            .map(|name| ChoiceEntry {
                main: (*name).to_owned(),
                hint: None,
                full: (*name).to_owned(),
                current: false,
            })
            .collect()
    }

    /// 等宽假测量：一个字符 8 像素。把折叠判据钉在纯逻辑层，不依赖 GDI。
    fn mono(text: &str) -> i32 {
        text.chars().count() as i32 * 8
    }

    #[test]
    fn filter_ignores_case_and_slash_style() {
        let names = [
            "第01卷\\封面.jpg",
            "第02卷/封面.JPG",
            "IMG_2043.jpg",
            "北侧山脊日照与林线记录.jpg",
        ];
        let keys = names
            .iter()
            .map(|name| search_key(name))
            .collect::<Vec<_>>();
        assert_eq!(
            filter_rows(&keys, "封面.jpg"),
            vec![0, 1],
            "斜杠两种写法必须等价"
        );
        // 查询侧也先过 `search_key`——`refilter` 就是这么喂的，大小写无关由这一步保证。
        assert_eq!(
            filter_rows(&keys, &search_key("img_2043")),
            vec![2],
            "大小写无关"
        );
        assert_eq!(
            filter_rows(&keys, &search_key("IMG_2043")),
            vec![2],
            "大写查询同样命中"
        );
        assert_eq!(filter_rows(&keys, ""), vec![0, 1, 2, 3], "空查询等于全量");
        assert_eq!(
            filter_rows(&keys, "不存在"),
            Vec::<u32>::new(),
            "无匹配是空集"
        );
        assert_eq!(filter_rows(&keys, "山脊"), vec![3]);
    }

    #[test]
    fn nfc_keys_match_precomposed_and_decomposed() {
        // 分解式 ぱ = は（U+306F）+ 半浊点 U+309A；U+3099 是浊点，合成出来是 ば，不是同一个字。
        let decomposed = "第\u{306f}\u{309a}卷.jpg";
        let composed = "第ぱ卷.jpg";
        assert_eq!(search_key(decomposed), search_key(composed));
        // 键与查询都过同一道归一化才谈得上命中——`refilter` 就是先把查询喂给 `search_key`。
        let keys = vec![search_key(decomposed)];
        assert_eq!(filter_rows(&keys, &search_key(composed)), vec![0]);
        assert_eq!(filter_rows(&keys, &search_key(decomposed)), vec![0]);
    }

    /// 视图行必须映射回原始下标：返回视图下标的那种错实现会让这条变红。
    #[test]
    fn rows_map_back_to_original_indices() {
        let built = entries(&["01.jpg", "02.jpg", "03-x.jpg", "04.jpg", "05-x.jpg"]);
        let keys = built
            .iter()
            .map(|entry| search_key(&entry.full))
            .collect::<Vec<_>>();
        let rows = filter_rows(&keys, "x.jpg");
        assert_eq!(rows, vec![2, 4], "命中的是原始第 3、第 5 条");
        assert_eq!(rows.first().map(|&index| index as usize), Some(2));
        assert_eq!(rows.get(1).map(|&index| index as usize), Some(4));
        assert_eq!(rows.get(2), None);
        let state_rows = rows;
        let view_of = |original: usize| {
            state_rows
                .iter()
                .position(|&index| index as usize == original)
        };
        assert_eq!(view_of(4), Some(1));
        assert_eq!(view_of(0), None, "被筛掉的原始项没有视图位置");
    }

    #[test]
    fn composition_blocks_filtering_until_it_ends() {
        let mut gate = ImeGate::default();
        assert!(gate.text_changed());
        gate.composition_started();
        assert!(!gate.text_changed(), "合成期间不得筛选");
        assert!(!gate.text_changed());
        assert!(gate.composition_ended(), "合成结束要补一次筛选");
        assert!(gate.text_changed());
        assert!(!gate.composition_ended(), "没在合成时结束事件不该触发筛选");
        // 合成结束后第一次 Enter 属于上屏，要吞掉；只吞一次。
        gate.composition_started();
        assert!(gate.composition_ended());
        assert!(gate.take_pending_enter(), "刚上屏的 Enter 不当成确认");
        assert!(!gate.take_pending_enter(), "第二次 Enter 交回对话框");
        gate.composition_started();
        assert!(gate.composition_ended());
        gate.allow_enter();
        assert!(!gate.take_pending_enter(), "有字符进来说明是正常输入");
    }

    #[test]
    fn tail_fold_keeps_extension_and_minimum_tail() {
        let long = "北侧山脊日照与林线记录晨光-00002.jpg";
        assert_eq!(long.chars().count(), 23);
        let (shown, folded) = fold_tail(long, 160, &mut mono);
        assert!(folded, "160px 装不下 23 个字符，必须折叠");
        assert!(shown.starts_with(ELLIPSIS), "省略号在开头：{shown}");
        assert!(shown.ends_with("晨光-00002.jpg"), "尾部必须完整：{shown}");
        assert_eq!(
            shown.chars().count() - 1,
            19,
            "160/8=20 槽位里省 1 格给省略号"
        );
        let (tight, folded) = fold_tail(long, 8 * 10, &mut mono);
        assert!(folded);
        assert_eq!(
            tight.chars().count() - 1,
            MIN_TAIL,
            "宽度不够也要保住 {MIN_TAIL} 个尾字符：{tight}"
        );
        assert!(
            tight.ends_with("晨光-00002.jpg"),
            "窄到只剩最小尾部时也要连着扩展名：{tight}"
        );
        let (short, folded) = fold_tail("01.jpg", 200, &mut mono);
        assert!(!folded && short == "01.jpg", "装得下就不折叠");
        let (bare, folded) = fold_tail("01.jpg", 8, &mut mono);
        assert!(!folded && bare == "01.jpg", "短于最小尾长就不插省略号");
        let long_tail = "第01卷/一个非常非常长的目录名字.jpg";
        let (kept, folded) = fold_tail(long_tail, 120, &mut mono);
        assert!(folded);
        assert!(kept.ends_with(".jpg"), "扩展名永远要在：{kept}");
    }

    #[test]
    fn recent_rows_collapse_to_the_shortest_unique_suffix() {
        // 夹具一律不带盘符：折叠只看分隔符与段名（AGENTS.md 禁止仓库内出现本地绝对路径）。
        // 1) 末段本来就唯一 → 只用末段。
        assert_eq!(
            fold_recent_rows(&["照片\\高山公路", "照片\\湖区步道"]),
            vec!["高山公路", "湖区步道"]
        );
        // 2) 末段撞名，加一级才唯一。
        assert_eq!(
            fold_recent_rows(&["照片\\a\\精选", "照片\\b\\精选"]),
            vec!["a › 精选", "b › 精选"]
        );
        // 3) 十二行同末段、各级都并列 → 全部退回完整路径。
        let twelve = (0..12)
            .map(|index| {
                if index % 2 == 0 {
                    String::from("归档\\照片\\第01次采集\\精选")
                } else {
                    String::from("备份\\照片\\第01次采集\\精选")
                }
            })
            .collect::<Vec<String>>();
        let borrowed = twelve.iter().map(String::as_str).collect::<Vec<_>>();
        let folded = fold_recent_rows(&borrowed);
        assert!(
            folded
                .iter()
                .enumerate()
                .all(|(index, main)| *main == twelve[index]),
            "全部并列时必须显示完整路径，实际：{folded:?}"
        );
        // 设计稿 `paths` 态：根目录交替、末段全同、上一级各不相同 → 两级后缀。
        let paths = (1..=12)
            .map(|index| {
                format!(
                    "{}\\照片\\山地踏查\\第{index:02}次采集\\精选",
                    if index % 2 == 0 { "归档" } else { "备份" }
                )
            })
            .collect::<Vec<String>>();
        let borrowed = paths.iter().map(String::as_str).collect::<Vec<_>>();
        let mains = fold_recent_rows(&borrowed);
        assert_eq!(mains[0], "第01次采集 › 精选");
        assert_eq!(mains[11], "第12次采集 › 精选");
        assert_eq!(
            mains.iter().collect::<std::collections::HashSet<_>>().len(),
            12
        );
        // 4) 单行。
        assert_eq!(
            fold_recent_rows(&["备份\\只有一个\\林线以北"]),
            vec!["林线以北"]
        );
        assert_eq!(fold_recent_rows(&[]), Vec::<String>::new());
    }

    #[test]
    fn two_empty_states_keep_two_different_messages() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                let no_match = (t(TextKey::JumpNoMatch), p(PageKey::JumpTryShorter));
                let no_images = (p(PageKey::JumpFolderEmpty), p(PageKey::JumpOpenOtherFolder));
                for (heading, detail) in [no_match, no_images] {
                    assert!(
                        !heading.trim().is_empty() && !detail.trim().is_empty(),
                        "{locale:?} 空态文案缺失"
                    );
                }
                assert_ne!(no_match.0, no_images.0, "{locale:?} 两种空态大标题撞了");
                assert_ne!(no_match.1, no_images.1, "{locale:?} 两种空态说明撞了");
                assert!(!p(PageKey::JumpClearFilter).trim().is_empty());
            });
        }
    }

    #[test]
    fn counts_group_by_thousands_in_both_languages() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(20000), "20,000");
        assert_eq!(group_thousands(1234567), "1,234,567");
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                let zh = locale == Locale::ZhCn;
                assert_eq!(
                    formatted(PageKey::JumpTotal, &[&group_thousands(20000)]),
                    if zh {
                        "共 20,000 张"
                    } else {
                        "20,000 in total"
                    }
                );
                assert_eq!(
                    formatted(PageKey::RecentTotal, &[&group_thousands(12)]),
                    if zh {
                        "共 12 个文件夹"
                    } else {
                        "12 folders total"
                    }
                );
                assert_eq!(
                    formatted(PageKey::JumpShown, &["0", &group_thousands(5)]),
                    if zh { "0 / 5 张" } else { "0 / 5 images" }
                );
            });
        }
    }

    #[test]
    fn detail_band_skips_ordinary_filenames_and_opens_for_long_ones() {
        let normal = entries(&[
            "alpha-checkerboard-700x500.png",
            "anim-4frame-120x90.gif",
            "opaque-800x600.png",
        ]);
        assert!(
            !needs_detail(&normal),
            "普通 30 字符以内文件名不该触发多余的完整名称区"
        );
        let long = entries(&["very-long-photograph-archive-export-2026-12-13-0001.png"]);
        assert!(needs_detail(&long), "超长文件名必须保留完整名称区");
    }

    #[test]
    fn hint_logfont_scales_proportionally_on_high_dpi() {
        let high_dpi = LOGFONTW {
            lfHeight: -21,
            ..Default::default()
        };
        let scaled = hint_logfont(&high_dpi);
        assert_eq!(
            scaled.lfHeight, -18,
            "高 DPI 下次要行字号应按 6/7 缩放到 -18，不应被反号夹成 -9"
        );
        let tiny = LOGFONTW {
            lfHeight: -8,
            ..Default::default()
        };
        assert_eq!(hint_logfont(&tiny).lfHeight, -HINT_MIN_PX);
        let positive = LOGFONTW {
            lfHeight: 21,
            ..Default::default()
        };
        assert_eq!(hint_logfont(&positive).lfHeight, 18);
    }

    #[test]
    fn layout_keeps_every_part_inside_the_dialog() {
        // 指定平均字宽，即使系统没有安装 MiSans，替代字体也能覆盖宽字形的换算。
        let with_width = |face: &str, width| {
            let mut log = font::message_font(96);
            log.lfWidth = width;
            log.lfFaceName.fill(0);
            for (slot, unit) in log.lfFaceName.iter_mut().zip(face.encode_utf16()) {
                *slot = unit;
            }
            Ruler::from_log(log)
        };
        let rulers = [
            Ruler::new(),
            with_width("Segoe UI", 7),
            with_width("MiSans", 12),
        ];
        assert!(rulers[1].base_x < rulers[2].base_x, "未覆盖两种平均字宽");
        for search in [true, false] {
            for detail in [true, false] {
                let space = geometry(search, detail, 3, TEST_ROW, TEST_HINT);
                assert!(space.width <= 440, "外壳宽度贴着设计稿的 436");
                assert!(space.open[1] + 24 <= space.height, "按钮不顶出对话框");
                assert!(space.cancel[0] > space.open[0] + 24, "取消在打开右边");
                assert!(
                    space.count[0] + space.count[2] < space.open[0],
                    "计数行不与按钮重叠"
                );
                assert!(
                    space.list[1] + space.list[3] <= space.count[1],
                    "列表不压计数行"
                );
                if detail {
                    assert!(space.list[1] + space.list[3] <= space.detail_label[1]);
                    assert!(space.detail_label[1] + space.detail_label[3] <= space.count[1]);
                } else {
                    // 没有长名条目就不预留详情带：底部只留一条呼吸间距，不留一整行空白。
                    let gap = space.count[1] - (space.list[1] + space.list[3]);
                    assert!(gap <= 20, "无详情带时底部空了 {gap} 像素");
                }
                // 同样的设计像素在宽字体下占用的 DLU 更少。按钮下限与换算误差分开检查。
                assert!(space.open[2] >= 60, "打开按钮不足 60 个设计像素");
                for ruler in &rulers {
                    for width in [space.width, space.open[2]] {
                        let back_x = i32::from(ruler.dlu_x(width)) * ruler.base_x / 4;
                        assert!(
                            (back_x - width).abs() <= ruler.base_x,
                            "横向换算偏 {} 像素（基准 {}）",
                            (back_x - width).abs(),
                            ruler.base_x
                        );
                    }
                    let back_y = i32::from(ruler.dlu_y(space.height)) * ruler.base_y / 8;
                    assert!(
                        (back_y - space.height).abs() <= ruler.base_y,
                        "纵向换算偏 {} 像素（基准 {}）",
                        (back_y - space.height).abs(),
                        ruler.base_y
                    );
                }
            }
        }
    }

    #[test]
    fn row_text_leads_with_the_visible_main_line() {
        let entry = ChoiceEntry {
            main: "第01次采集 › 精选".into(),
            hint: Some("归档\\照片\\第01次采集\\精选".into()),
            full: "归档\\照片\\第01次采集\\精选".into(),
            current: true,
        };
        let text = row_text(&entry);
        assert!(
            text.starts_with("第01次采集 › 精选"),
            "读屏文本要先念可见主行：{text}"
        );
        assert!(text.contains("精选"));
        with_locale(Locale::En, || {
            assert!(row_text(&entry).contains("Current"), "英文界面要念 Current");
        });
    }

    #[test]
    fn empty_request_short_circuits_without_a_window() {
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &[],
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        // 没有条目也没给空态文案：不开窗口，直接取消（调用方自己写标题栏提示）。
        assert_eq!(choose(HWND::default(), &request).unwrap(), None);
    }

    #[test]
    fn strings_mode_switches_at_the_accessibility_threshold() {
        let few = entries(&["a.jpg"]);
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &few,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        let state = State::new(
            HWND::default(),
            &request,
            needs_detail(request.entries),
            has_hint_line(request.entries),
        );
        assert!(
            state.strings_mode,
            "12 行的最近文件夹必须保留 LBS_HASSTRINGS"
        );
        assert_eq!(state.keys.len(), 1);
        assert_eq!(state.original_of(0), Some(0));
    }

    /// §2.4：较宽的中文文件名字符数虽未超过 36，只要像素宽超过列表可用宽度就必须打开详情带。
    #[test]
    fn detail_band_opens_for_wide_cjk_names_under_char_threshold() {
        let wide_cjk = entries(&["北侧山脊日照与林线记录晨光拍摄原图导出零一.jpg"]);
        assert!(wide_cjk[0].full.chars().count() < DETAIL_TRIGGER);
        // 模拟每个汉字 16px、ASCII 8px：24 个字符宽度 > 360px 列表内宽。
        let opens = needs_detail_measured(&wide_cjk, 360, 32, |text| {
            text.chars()
                .map(|ch| if ch.is_ascii() { 8 } else { 16 })
                .sum()
        });
        assert!(opens, "像素超宽的中文文件名必须启用完整名称详情带");
    }

    /// B10 与 §2.4：在带详情带的隐藏跳转对话框里，筛到 0 项后再点「清除筛选」触发同步 `EN_CHANGE`，
    /// 不能发生 `RefCell` 重入冲突，且详情带标签与只读框必须重新可见。
    #[test]
    fn clear_filter_reentry_restores_rows_and_detail_band_visibility() -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::WS_VISIBLE;

        let child_has_visible_style = |hwnd: HWND| -> bool {
            // 隐藏父对话框下 `IsWindowVisible` 恒为 false，直接检查子控件自身的 `WS_VISIBLE` 位。
            // SAFETY: hwnd 归本测试线程的隐藏对话框所有，只读其样式位。
            (unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_VISIBLE.0) != 0
        };

        struct HiddenDialog(HWND);
        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: 本测试线程创建并持有该隐藏对话框。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let long_entries = entries(&[
            "very-long-photograph-archive-export-2026-12-13-0001.png",
            "very-long-photograph-archive-export-2026-12-13-0002.png",
        ]);
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &long_entries,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        let ruler = Ruler::new();
        let detail = needs_detail_with_ruler(request.entries, &ruler);
        assert!(detail);
        let design = ruler.design_rows(false);
        let state = RefCell::new(State::new(HWND::default(), &request, detail, false));
        let strings_mode = state.borrow().strings_mode;
        let template = build_template(
            &request,
            strings_mode,
            detail,
            design.height,
            design.name_line,
            &ruler,
        );
        // SAFETY: state 存活至隐藏对话框销毁之后。
        let dialog = HiddenDialog(unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&state) as isize),
            )
        }?);
        // SAFETY: 三个控件号均属于本测试创建的隐藏对话框模板。
        let (detail_label, detail_value, list) = unsafe {
            (
                GetDlgItem(Some(dialog.0), i32::from(DETAIL_LABEL))?,
                GetDlgItem(Some(dialog.0), i32::from(DETAIL_VALUE))?,
                GetDlgItem(Some(dialog.0), i32::from(LIST))?,
            )
        };

        // 初始有选中项：详情带必须可见。
        assert!(child_has_visible_style(detail_label));
        assert!(child_has_visible_style(detail_value));

        // 先筛到 0 项：详情带应隐藏。
        let no_hit = wide("zzzz-no-such-file");
        // SAFETY: no_hit 以 NUL 结尾并活到同步 SetDlgItemTextW 返回。
        unsafe { SetDlgItemTextW(dialog.0, i32::from(FILTER), PCWSTR(no_hit.as_ptr())) }?;
        // SAFETY: list 为本对话框子控件，LB_GETCOUNT 只读行数。
        assert_eq!(unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0, 0);
        assert!(!child_has_visible_style(detail_label));
        assert!(!child_has_visible_style(detail_value));

        // 点击「清除筛选」：会先放开借用再触发同步 EN_CHANGE，全量恢复且详情带重新显示。
        // SAFETY: 同步发送 CLEAR 按钮命令并读取恢复后的列表行数，句柄归本测试线程所有。
        let restored_count = unsafe {
            SendMessageW(dialog.0, WM_COMMAND, Some(WPARAM(usize::from(CLEAR))), None);
            SendMessageW(list, LB_GETCOUNT, None, None).0
        };
        assert_eq!(restored_count, 2);
        assert!(
            child_has_visible_style(detail_label),
            "清除 0 匹配筛选后详情标签必须重新显示"
        );
        assert!(
            child_has_visible_style(detail_value),
            "清除 0 匹配筛选后完整名称框必须重新显示"
        );
        Ok(())
    }

    #[test]
    fn search_box_and_list_are_the_only_focus_start_points() {
        // 默认焦点判据：跳转 = 筛选框，最近 = 列表。这里钉住入参组合，真正的 SetFocus
        // 由 `initialize` 走，实测在本模块的对话框上（见 probe 与手工验收）。
        for search in [true, false] {
            let space = geometry(search, true, 3, TEST_ROW, TEST_HINT);
            let edit_first = space.edit[1] < space.list[1];
            assert_eq!(edit_first, search, "筛选框必须排在列表前面");
        }
    }

    #[test]
    fn smooth_scroll_converges_cleanly_at_120hz_and_clamps_bounds() {
        let mut scroll = SmoothScroll::new(Some(3));
        scroll.set_bounds(20_000, 34, 420);
        assert_eq!(scroll.max_px, (20_000 * 34 - 420) as f64);

        // 向下滚动两格（2 * 120），目标应推进 2 * 3 * 34 = 204 像素。
        assert!(scroll.add_wheel_delta(-120, 34, 420));
        assert!(scroll.add_wheel_delta(-120, 34, 420));
        assert!((scroll.target_px - 204.0).abs() < 0.01);

        // 按 120Hz 步长推进，位置单调递增并在约 350ms（≤ 45 帧）内收敛落位。
        let mut prev = scroll.current_px;
        let mut frames = 0;
        while scroll.step_dt(1.0 / 120.0) {
            assert!(scroll.current_px >= prev, "单向平滑滚动不得回跳");
            prev = scroll.current_px;
            frames += 1;
            assert!(frames < 60, "120Hz 滚动收敛过慢：{frames} 帧");
        }
        assert!(
            frames >= 10,
            "120Hz 下应产出多帧逐帧插值而非一步跳变，实得 {frames} 帧"
        );
        assert_eq!(scroll.current_i32(), 204);

        // 滑行中途反向滚动应立刻以当前位置为起点折返，不拖泥带水。
        assert!(scroll.add_wheel_delta(-240, 34, 420));
        scroll.step_dt(1.0 / 120.0);
        let mid = scroll.current_px;
        assert!(scroll.add_wheel_delta(120, 34, 420));
        assert!(
            scroll.target_px < mid,
            "反向滚轮后目标必须立即落到当前位置上方"
        );

        // 系统设为「一次滚动一屏」（WHEEL_PAGESCROLL）时按整页步进并正确夹紧上限。
        scroll.set_wheel_lines(None);
        scroll.jump_to(scroll.max_px - 100.0);
        scroll.add_wheel_delta(-120, 34, 420);
        assert_eq!(scroll.target_px, scroll.max_px);
    }

    #[test]
    fn list_subclass_wheel_and_click_hit_testing_preserve_accessibility_and_selection() -> Result<()>
    {
        struct HiddenDialog(HWND);
        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: 本测试线程创建并持有该隐藏对话框。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let names: Vec<String> = (0..120).map(|i| format!("photo-{i:04}.jpg")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let list_entries = entries(&refs);
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &list_entries,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        let ruler = Ruler::new();
        let detail = needs_detail_with_ruler(request.entries, &ruler);
        let design = ruler.design_rows(false);
        let state = RefCell::new(State::new(HWND::default(), &request, detail, false));
        let strings_mode = state.borrow().strings_mode;
        assert!(strings_mode, "120 行列表必须保持 LBS_HASSTRINGS 无障碍可读");
        let template = build_template(
            &request,
            strings_mode,
            detail,
            design.height,
            design.name_line,
            &ruler,
        );
        // SAFETY: state 存活至隐藏对话框销毁之后。
        let dialog = HiddenDialog(unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&state) as isize),
            )
        }?);
        // SAFETY: LIST 来自本测试创建的隐藏对话框模板。
        let list = unsafe { GetDlgItem(Some(dialog.0), i32::from(LIST)) }?;
        // SAFETY: list 归本测试所有，LB_GETCOUNT / LB_GETTEXTLEN 仅读取条目计数与文本长度。
        assert_eq!(
            unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0,
            120
        );
        // SAFETY: list 归本测试所有且处于 LBS_HASSTRINGS 模式，索引 50 在 120 条范围内。
        assert!(
            unsafe { SendMessageW(list, LB_GETTEXTLEN, Some(WPARAM(50)), None) }.0 > 0,
            "子类接管后仍须保留 LBS_HASSTRINGS 条目文本供读屏读取"
        );

        // 向下滚动 3 格滚轮（每格 -120）。
        let wheel_down = WPARAM(((-360i16 as u16) as usize) << 16);
        // SAFETY: 向本测试线程列表发送标准滚轮消息。
        unsafe { SendMessageW(list, WM_MOUSEWHEEL, Some(wheel_down), None) };
        let scrolled_px = state.borrow().scroll.current_i32();
        let row_h = state.borrow().metrics.height.max(1);
        assert!(scrolled_px > 0, "滚轮下滚后像素偏移必须大于 0");

        let mut si = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            ..Default::default()
        };
        // SAFETY: list 归本测试所有，si 为栈上可写结构。
        unsafe { GetScrollInfo(list, SB_VERT, &raw mut si) }?;
        assert_eq!(si.nPos, scrolled_px, "滚动条位置必须与像素滚动状态一致");

        // 点击可见区域第一行中点，命中结果必须对应滚屏后的真实行而非第 0 行。
        let click_y = row_h / 2;
        let expected_row = ((scrolled_px + click_y) / row_h) as usize;
        assert!(expected_row > 0);
        let lparam = LPARAM(((click_y as u16 as usize) << 16) as isize | 12);
        // SAFETY: 向本测试线程列表发送左键按下消息验证像素级命中测试。
        unsafe { SendMessageW(list, WM_LBUTTONDOWN, None, Some(lparam)) };
        let cursel = unsafe { SendMessageW(list, LB_GETCURSEL, None, None) }.0 as usize;
        assert_eq!(cursel, expected_row, "滚屏后点击必须精确选中视口内对应行");

        // 滚到底部再按 Home，应立即回到第 0 行且滚回顶部。
        // SAFETY: list 归本测试所有。
        unsafe {
            SendMessageW(list, WM_VSCROLL, Some(WPARAM(SB_BOTTOM.0 as usize)), None);
        }
        assert!(state.borrow().scroll.current_i32() > scrolled_px);
        // SAFETY: list 归本测试所有。
        unsafe {
            SendMessageW(list, WM_KEYDOWN, Some(WPARAM(VK_HOME.0 as usize)), None);
        }
        assert_eq!(unsafe { SendMessageW(list, LB_GETCURSEL, None, None) }.0, 0);
        assert_eq!(state.borrow().scroll.current_i32(), 0);
        Ok(())
    }

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Result<Self> {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "pixstride-choice-{tag}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 回归测试：绝对磁盘路径检测、输入拆段、目录缓存过滤（排除非图片文件且前缀优先于子串）
    /// 与公共前缀/目录斜杠 Tab 补全。
    #[test]
    fn path_input_splits_and_autocompletes_common_prefix_and_directory_slash() -> Result<()> {
        let c_root = format!("{}:\\", 'C');
        let c_slash = format!("{}:/", 'c');
        let d_file = format!("{}:\\Photos\\cover.png", 'D');
        let quoted_c_file = format!("\"{}:\\Photos\\cover.png\"", 'C');
        assert!(looks_like_disk_path(&c_root));
        assert!(looks_like_disk_path(&c_slash));
        assert!(looks_like_disk_path(&d_file));
        assert!(looks_like_disk_path("C:"));
        assert!(looks_like_disk_path("\\\\server\\share"));
        assert!(looks_like_disk_path(&quoted_c_file));
        assert!(!looks_like_disk_path("photo.jpg"));
        assert!(!looks_like_disk_path("第01卷\\封面.jpg"));
        assert!(!looks_like_disk_path(""));
        assert!(!looks_like_disk_path("   "));
        assert!(!looks_like_disk_path("1:\\invalid"));

        let temp = TempDirGuard::new("path-complete")?;
        let root = temp.path();
        fs::create_dir(root.join("AlphaOne"))?;
        fs::create_dir(root.join("AlphaTwo"))?;
        fs::create_dir(root.join("my_alpha"))?;
        fs::create_dir(root.join("EmptyOnlyTxt"))?;
        fs::write(root.join("EmptyOnlyTxt").join("readme.txt"), b"txt")?;
        fs::write(root.join("alpha_shot.png"), b"png")?;
        fs::write(root.join("beta_alpha.jpg"), b"jpg")?;
        fs::write(root.join("comic.cbz"), b"cbz")?;
        fs::write(root.join("notes.txt"), b"txt")?;
        fs::write(root.join("readme.md"), b"md")?;

        // split_path_input：空串、单盘符、尾斜杠、带末段查询。
        assert_eq!(split_path_input("   ", None), (None, String::new()));
        assert_eq!(
            split_path_input("", Some(root)),
            (Some(root.to_path_buf()), String::new())
        );
        assert_eq!(split_path_input("C:", Some(root)), (None, "c:".to_owned()));
        let root_slash = format_dir_path(root);
        assert_eq!(
            split_path_input(&root_slash, None),
            (Some(PathBuf::from(&root_slash)), String::new())
        );
        assert_eq!(
            split_path_input(&format!("{root_slash}al"), None),
            (Some(PathBuf::from(&root_slash)), "al".to_owned())
        );

        // list_path_candidates：排除非图片/非压缩包文件，目录排在文件前，且命中缓存。
        let mut cache = PathDirCache::default();
        let all = list_path_candidates(&mut cache, &root_slash, None);
        let names: Vec<&str> = all.iter().map(|c| c.display.as_str()).collect();
        assert!(
            !names.contains(&"notes.txt") && !names.contains(&"readme.md"),
            "非图片/压缩包文件不应出现在路径候选中：{names:?}"
        );
        assert!(
            names.contains(&"alpha_shot.png")
                && names.contains(&"beta_alpha.jpg")
                && names.contains(&"comic.cbz"),
            "支持的图片与 CBZ 压缩包必须保留：{names:?}"
        );
        let first_file = all
            .iter()
            .position(|c| !c.is_dir)
            .expect("应包含可打开的文件");
        assert!(
            all[..first_file].iter().all(|c| c.is_dir),
            "目录必须排在文件前面：{names:?}"
        );
        assert_eq!(cache.dir.as_deref(), Some(Path::new(&root_slash)));

        // 前缀命中必须严格排在子串命中之前。
        let filtered = list_path_candidates(&mut cache, &format!("{root_slash}al"), None);
        let filtered_names: Vec<&str> = filtered.iter().map(|c| c.display.as_str()).collect();
        assert_eq!(
            filtered_names,
            vec![
                "AlphaOne",
                "AlphaTwo",
                "alpha_shot.png",
                "my_alpha",
                "beta_alpha.jpg",
            ],
            "前缀命中（目录优先）必须排在子串命中之前"
        );

        // 公共前缀补全保留首条候选原始大小写。
        let common = complete_path_input(&format!("{root_slash}al"), &filtered, Some(0));
        assert_eq!(
            common.as_deref(),
            Some(format!("{root_slash}Alpha").as_str()),
            "多条前缀候选应先补全到最长公共前缀并保留首条大小写"
        );

        // 公共前缀不再变长时，按选中项补全并在目录末尾补 `\`。
        let dir_complete = complete_path_input(&format!("{root_slash}Alpha"), &filtered, Some(0));
        assert_eq!(
            dir_complete,
            Some(format!("{}\\", root.join("AlphaOne").display())),
            "选中目录补全后必须带尾部反斜杠"
        );
        let second_dir = complete_path_input(&format!("{root_slash}Alpha"), &filtered, Some(1));
        assert_eq!(
            second_dir,
            Some(format!("{}\\", root.join("AlphaTwo").display())),
            "显式选中第二项时应补全第二项"
        );

        // 文件补全不追加反斜杠。
        let cbz_only = list_path_candidates(&mut cache, &format!("{root_slash}co"), None);
        assert_eq!(
            complete_path_input(&format!("{root_slash}co"), &cbz_only, Some(0)),
            Some(root.join("comic.cbz").display().to_string()),
            "文件补全末尾不应追加反斜杠"
        );
        assert_eq!(complete_path_input(&root_slash, &[], None), None);

        // 目录直接含图检查。
        assert!(folder_has_direct_images(root));
        assert!(!folder_has_direct_images(&root.join("AlphaOne")));
        assert!(!folder_has_direct_images(&root.join("EmptyOnlyTxt")));
        Ok(())
    }

    #[test]
    fn jump_shortcuts_cycle_only_through_available_tabs() {
        use SearchMode::{CurrentFolder, Everything, Path};
        let tab = u32::from(VK_TAB.0);
        for enabled in [false, true] {
            assert_eq!(
                mode_shortcut_target(CurrentFolder, tab, enabled),
                Some(Path)
            );
            assert_eq!(
                mode_shortcut_target(Path, tab, enabled),
                Some(if enabled { Everything } else { CurrentFolder })
            );
            assert_eq!(
                mode_shortcut_target(CurrentFolder, u32::from(VK_3.0), enabled),
                enabled.then_some(Everything)
            );
        }
        assert_eq!(
            mode_shortcut_target(Everything, tab, true),
            Some(CurrentFolder)
        );
        assert_eq!(
            mode_shortcut_target(Everything, u32::from(VK_1.0), true),
            Some(CurrentFolder)
        );
        assert_eq!(
            mode_shortcut_target(Everything, u32::from(VK_1.0) + 1, true),
            Some(Path)
        );
    }

    #[test]
    fn new_query_invalidates_the_selected_everything_path_immediately() {
        use crate::search::everything::EverythingHit;
        let mut page = EverythingPage {
            reply: Some(EverythingEvent::Results {
                total_found: 2,
                hits: ["first", "second"]
                    .map(|dir| EverythingHit {
                        file_name: "page.png".into(),
                        parent_dir: dir.into(),
                        full_path: Path::new(dir).join("page.png"),
                    })
                    .into(),
            }),
            ..Default::default()
        };
        assert_eq!(
            page.selection(1),
            Some(JumpSelection::OpenPath(
                Path::new("second").join("page.png")
            ))
        );
        assert_eq!(page.selection(2), None);
        page.submit("another");
        assert_eq!(page.selection(1), None);
        assert!(page.hits().is_empty());
    }

    /// 检查跳转框原生标签、输入框留白、快捷键及绝对路径自动切换。
    #[test]
    fn jump_dialog_switches_modes_with_ctrl_tab_and_pads_edit_margins() -> Result<()> {
        use windows::Win32::UI::{
            Controls::{EM_GETMARGINS, EM_GETRECT},
            Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState},
        };

        struct HiddenDialog(HWND);
        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: 本测试线程创建并持有该隐藏对话框。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        struct CtrlHoldGuard([u8; 256]);
        impl CtrlHoldGuard {
            fn press() -> Result<Self> {
                let mut saved = [0u8; 256];
                // SAFETY: GetKeyboardState 只读当前线程键盘状态表写入栈上 256 字节数组。
                unsafe { GetKeyboardState(&mut saved) }?;
                let mut pressed = saved;
                pressed[VK_CONTROL.0 as usize] = 0x80;
                // SAFETY: SetKeyboardState 只修改当前测试线程的键盘状态表，Drop 时恢复原表。
                unsafe { SetKeyboardState(&pressed) }?;
                Ok(Self(saved))
            }
        }
        impl Drop for CtrlHoldGuard {
            fn drop(&mut self) {
                // SAFETY: 恢复 press() 前保存的本线程键盘状态表。
                let _ = unsafe { SetKeyboardState(&self.0) };
            }
        }

        let temp = TempDirGuard::new("dual-jump")?;
        let root = temp.path();
        fs::create_dir(root.join("SubFolderA"))?;
        fs::write(root.join("sample.png"), b"png")?;
        fs::write(root.join("ignore.txt"), b"txt")?;

        let list_entries = entries(&[
            "very-long-photograph-archive-export-2026-12-13-0001.png",
            "very-long-photograph-archive-export-2026-12-13-0002.png",
        ]);
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &list_entries,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        ensure_tab_control_class();
        let ruler = Ruler::new();
        let detail = needs_detail_with_ruler(request.entries, &ruler);
        assert!(detail);
        let design = ruler.design_rows(false);
        let state = RefCell::new(State::new_with_mode(
            HWND::default(),
            &request,
            detail,
            false,
            true,
            Some(root),
        ));
        let strings_mode = state.borrow().strings_mode;
        let template = build_template_with_mode(
            &request,
            strings_mode,
            detail,
            true,
            design.height,
            design.name_line,
            &ruler,
        );
        // SAFETY: state 存活至隐藏对话框销毁之后。
        let dialog = HiddenDialog(unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&state) as isize),
            )
        }?);
        // SAFETY: 各控件号均属于本测试创建的双模式隐藏对话框。
        let (tabs, filter, list, detail_value) = unsafe {
            (
                GetDlgItem(Some(dialog.0), i32::from(MODE_TABS))?,
                GetDlgItem(Some(dialog.0), i32::from(FILTER))?,
                GetDlgItem(Some(dialog.0), i32::from(LIST))?,
                GetDlgItem(Some(dialog.0), i32::from(DETAIL_VALUE))?,
            )
        };

        // 1. 验证单行 FILTER 左右内边距非零，且多行 DETAIL_VALUE 排版矩形已内缩。
        // SAFETY: filter 归本测试线程所有，EM_GETMARGINS 只读边距值。
        let margins = unsafe { SendMessageW(filter, EM_GETMARGINS, None, None) }.0 as u32;
        let left_margin = margins & 0xFFFF;
        let right_margin = (margins >> 16) & 0xFFFF;
        assert!(
            left_margin > 0 && right_margin > 0,
            "筛选框必须应用非零左右内边距，实得 left={left_margin} right={right_margin}"
        );
        let mut detail_rect = RECT::default();
        // SAFETY: detail_value 归本测试线程所有，EM_GETRECT 写入栈上 RECT。
        unsafe {
            let _ = SendMessageW(
                detail_value,
                EM_GETRECT,
                None,
                Some(LPARAM((&raw mut detail_rect) as isize)),
            );
        }
        assert!(
            detail_rect.left > 0 && detail_rect.top > 0,
            "完整路径多行框应应用正向内边距，实得 {detail_rect:?}"
        );

        // 初始处于 CurrentFolder 模式。
        assert_eq!(state.borrow().mode, SearchMode::CurrentFolder);
        // SAFETY: tabs 归本测试线程所有。
        assert_eq!(
            unsafe { SendMessageW(tabs, TCM_GETCURSEL, None, None) }.0,
            0
        );

        // 当前文件夹模式下裸 Tab 不拦截 DLGC_WANTTAB。
        // SAFETY: filter 归本测试线程所有。
        let folder_dlgcode =
            unsafe { SendMessageW(filter, WM_GETDLGCODE, Some(WPARAM(VK_TAB.0 as usize)), None) }.0
                as u32;
        assert_eq!(
            folder_dlgcode & DLGC_WANTTAB,
            0,
            "当前文件夹模式下的裸 Tab 不应阻止焦点切换"
        );

        // 2. 按 Ctrl+Tab 遍历可用的标签。
        {
            let _ctrl = CtrlHoldGuard::press()?;
            // SAFETY: filter 归本测试线程所有，验证 Ctrl+Tab 请求 DLGC_WANTMESSAGE。
            let ctrl_dlgcode = unsafe {
                SendMessageW(filter, WM_GETDLGCODE, Some(WPARAM(VK_TAB.0 as usize)), None)
            }
            .0 as u32;
            assert_ne!(
                ctrl_dlgcode & DLGC_WANTMESSAGE,
                0,
                "Ctrl+Tab 必须向对话框管理器声明 DLGC_WANTMESSAGE"
            );
            // SAFETY: 向筛选框发送 Ctrl+Tab 切到路径模式。
            unsafe {
                let _ = SendMessageW(filter, WM_KEYDOWN, Some(WPARAM(VK_TAB.0 as usize)), None);
            }
            assert_eq!(state.borrow().mode, SearchMode::Path);
            // SAFETY: tabs 归本测试线程所有。
            assert_eq!(
                unsafe { SendMessageW(tabs, TCM_GETCURSEL, None, None) }.0,
                1
            );
            // SAFETY: list 归本测试线程所有。
            assert_eq!(
                unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0,
                2,
                "切到路径模式后应列出临时目录中的 1 个子目录与 1 张图片"
            );

            if state.borrow().everything.search.is_some() {
                // SAFETY: filter 与 tabs 均属于测试线程的隐藏窗口，切到空查询不发起搜索。
                unsafe {
                    SendMessageW(filter, WM_KEYDOWN, Some(WPARAM(VK_TAB.0 as usize)), None);
                    assert_eq!(SendMessageW(tabs, TCM_GETCURSEL, None, None).0, 2);
                }
                assert_eq!(state.borrow().mode, SearchMode::Everything);
                assert_eq!(state.borrow().active_row_count(), 0);
            }
            // SAFETY: 向本测试持有的筛选框发送 Ctrl+Tab 切回当前文件夹模式。
            unsafe {
                let _ = SendMessageW(filter, WM_KEYDOWN, Some(WPARAM(VK_TAB.0 as usize)), None);
            }
            assert_eq!(state.borrow().mode, SearchMode::CurrentFolder);
            // SAFETY: tabs 归本测试线程所有。
            assert_eq!(
                unsafe { SendMessageW(tabs, TCM_GETCURSEL, None, None) }.0,
                0
            );
        }

        // 3. 在当前文件夹模式直接输入绝对磁盘路径，应自动切到 Path 模式并加载对应目录候选。
        let typed_path = wide(&format_dir_path(root));
        // SAFETY: typed_path 以 NUL 结尾并活到同步 SetDlgItemTextW 返回。
        unsafe { SetDlgItemTextW(dialog.0, i32::from(FILTER), PCWSTR(typed_path.as_ptr())) }?;
        assert_eq!(
            state.borrow().mode,
            SearchMode::Path,
            "在当前文件夹模式键入绝对磁盘路径时应自动切换到路径模式"
        );
        // SAFETY: tabs 归本测试线程所有。
        assert_eq!(
            unsafe { SendMessageW(tabs, TCM_GETCURSEL, None, None) }.0,
            1
        );
        // SAFETY: list 归本测试线程所有。
        assert_eq!(unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0, 2);

        // 路径模式下裸 Tab 必须声明 DLGC_WANTTAB 以执行路径补全。
        // SAFETY: filter 归本测试线程所有。
        let path_dlgcode =
            unsafe { SendMessageW(filter, WM_GETDLGCODE, Some(WPARAM(VK_TAB.0 as usize)), None) }.0
                as u32;
        assert_ne!(
            path_dlgcode & DLGC_WANTTAB,
            0,
            "路径模式下的裸 Tab 必须声明 DLGC_WANTTAB"
        );

        // 4. 验证双模式几何预留 26 DIP 顶部标签条且单行输入框高度为 23 DIP。
        let dual_space = geometry_for(true, true, true, 3, TEST_ROW, TEST_HINT);
        assert_eq!(dual_space.mode_tabs[3], 26);
        assert!(dual_space.mode_tabs[1] + dual_space.mode_tabs[3] < dual_space.filter_label[1]);
        assert_eq!(dual_space.edit[3], 23);
        Ok(())
    }

    /// 本轮回执要的规模实测：真开一个对话框，两万条（含同名、80 字长名、包内目录），
    /// 量初始化、三字符筛选、End 到末项的下标映射，并打印虚拟化证据。
    ///
    /// 跑法：`cargo test --locked -- --ignored choice --nocapture`。不进 CI。
    #[test]
    #[ignore = "开真窗口压两万行，只作本轮回执证据"]
    fn probe_jump_twenty_thousand() -> Result<()> {
        use std::time::Instant;

        let total = 20000usize;
        let mut entries = Vec::with_capacity(total);
        for index in 0..total {
            let full = match index {
                // 5 条同名，靠包内目录区分。
                3 | 401 | 7_002 | 12_345 | 19_999 => format!("第{index:03}卷/封面.jpg"),
                // 3 条 80 字符长名。
                7..=9 => {
                    format!(
                        "北侧山脊日照与林线记录{}{}",
                        "顺带一段用来撑宽的行军备注".repeat(2),
                        index
                    )
                    .chars()
                    .take(80)
                    .collect::<String>()
                        + ".jpg"
                }
                0 => "01-valley.jpg".to_owned(),
                _ => format!("第{:02}卷/晨光-{:05}.jpg", index % 40, index),
            };
            entries.push(ChoiceEntry {
                main: full.clone(),
                hint: None,
                full,
                current: index == 0,
            });
        }
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &entries,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        let opened = Instant::now();
        let state = RefCell::new(State::new(
            HWND::default(),
            &request,
            needs_detail(request.entries),
            has_hint_line(request.entries),
        ));
        let built = opened.elapsed();
        let strings_mode = state.borrow().strings_mode;
        assert!(!strings_mode, "两万行必须走虚拟化");
        assert_eq!(state.borrow().keys.len(), total);
        let ruler = Ruler::new();
        let design = ruler.design_rows(has_hint_line(request.entries));
        let template = build_template(
            &request,
            strings_mode,
            needs_detail(request.entries),
            design.height,
            design.name_line,
            &ruler,
        );
        // SAFETY: 状态由本测试的栈帧持有，窗口在函数末尾销毁；owner 为空句柄，
        // 本探针不走 EndDialog，只走 DestroyWindow。
        let dialog = unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&state) as isize),
            )
        }?;
        let listed = Instant::now();
        pump();
        let initialized = listed.elapsed();
        let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }?;
        let count = unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0;
        // 虚拟化证据：控件里没有行文本，读屏因此取不到行名。
        let text_length =
            unsafe { SendMessageW(list, LB_GETTEXTLEN, Some(WPARAM(19_999)), None) }.0;
        println!(
            "probe: 建状态与检索键 {built:?}, 对话框与首帧 {initialized:?}, 行数 {count}, WM_MEASUREITEM {} 次, LB_GETTEXTLEN(19999) = {text_length}",
            state.borrow().measure_requests
        );
        assert_eq!(count as usize, total, "LB_SETCOUNT 少给了行");
        // 取句柄只为确认筛选框建出来了，写文本走 SetDlgItemTextW 按控件号定位。
        let _filter = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }?;
        let typed = wide("晨光-123");
        // SAFETY: typed 在本调用期间存活；写入文本会同步触发 EN_CHANGE，筛选就在这一次里完成。
        let filtered = Instant::now();
        // 写文本失败 = 筛选根本没跑过，后面的命中数断言就会指着「筛选没生效」这条误导性文案报错，
        // 所以这里把失败如实上报，而不是丢掉返回值。
        unsafe { SetDlgItemTextW(dialog, i32::from(FILTER), PCWSTR(typed.as_ptr())) }
            .context("无法向筛选框写入查询文本")?;
        let filter_time = filtered.elapsed();
        let hits = unsafe { SendMessageW(list, LB_GETCOUNT, None, None) }.0;
        println!("probe: 输入 5 字符筛选 {filter_time:?}, 命中 {hits} 行");
        assert!(hits > 0 && (hits as usize) < total, "筛选没生效");
        // 回到全量再按 End，检查末项映射回原始下标。
        let cleared = wide("");
        // SAFETY: cleared 在本调用期间存活。
        // 同上：清空失败会让筛选还挂着，末项映射那条断言就会报出与实际原因无关的错，故上报失败。
        unsafe { SetDlgItemTextW(dialog, i32::from(FILTER), PCWSTR(cleared.as_ptr())) }
            .context("无法清空筛选框")?;
        // SAFETY: 直接向列表送一次 End 按键，等价于用户在列表上按 End。
        unsafe {
            SendMessageW(list, WM_KEYDOWN, Some(WPARAM(VK_END.0 as usize)), None);
        }
        let view = unsafe { SendMessageW(list, LB_GETCURSEL, None, None) }.0;
        let original = state.borrow().original_of(view.max(0) as usize);
        println!("probe: End → 视图行 {view} → 原始下标 {original:?}");
        assert_eq!(original, Some(total - 1), "末项没有映射回原始第 20000 条");
        // SAFETY: 本测试创建并持有该隐藏窗口。
        unsafe { DestroyWindow(dialog) }?;
        pump();
        Ok(())
    }

    /// 让挂着的控件有机会走一遍 WM_MEASUREITEM / WM_DRAWITEM。
    fn pump() {
        // 0.62 把 MSG 放在 WindowsAndMessaging（不在 Foundation）。
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_NOYIELD, PM_REMOVE, PeekMessageW, TranslateMessage, WM_QUIT,
        };
        let start = std::time::Instant::now();
        let mut message = MSG::default();
        while start.elapsed() < std::time::Duration::from_millis(400) {
            // SAFETY: message 是本函数的可写局部量；PM_REMOVE 会把取出的消息从队列里摘掉。
            // PM_NOYIELD：探针自己转消息，别让系统在本线程空转时抢着让出时间片。
            let found = unsafe {
                PeekMessageW(&mut message as *mut MSG, None, 0, 0, PM_REMOVE | PM_NOYIELD)
            }
            .as_bool();
            if !found {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            if message.message == WM_QUIT {
                break;
            }
            // SAFETY: 消息已从队列取出，两个调用只做惯常的分发。
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}
