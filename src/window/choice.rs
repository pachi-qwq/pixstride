//! 跳转到图片与最近文件夹共用的单选列表对话框。
//!
//! 两条入口共用一套外壳（DESIGN-SPEC §10 / §11）：跳转列表带筛选框、可以开到两万条成员；
//! 最近文件夹不筛选，靠「上级目录 › 目录名」把同名目录区分开。
//!
//! 规模是怎么扛住的：列表用 `LBS_NODATA | LBS_OWNERDRAWVARIABLE` 虚拟化，条目文本一直留在
//! 本模块的 [`State`] 里，控件只保存「视图行 → 原始下标」这一层映射（`rows`）。筛选因此
//! 退化成一次 `LB_SETCOUNT`，不再有两万次 `LB_ADDSTRING`。Home/End/PageUp/PageDown/↑/↓
//! 仍由原生 listbox 处理，作用域天然就是过滤后的集合。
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

use std::mem::size_of;

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM},
        Globalization::{NORM_FORM, NormalizeString},
        // DrawTextW / 字体与画刷一类 GDI 调用只在这里出现；DT_* 与 LOGFONTW 同属 Gdi 命名空间。
        Graphics::Gdi::{
            CreateFontIndirectW, CreateSolidBrush, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
            DeleteObject, DrawTextW, GetObjectW, GetTextExtentPoint32W, HBRUSH, HDC, HFONT,
            HGDIOBJ, InvalidateRect, LOGFONTW, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        UI::{
            // EM_SETCUEBANNER、ODS_SELECTED 与控件结构体在 0.62 归 Controls，不在 WindowsAndMessaging。
            Controls::{DRAWITEMSTRUCT, EM_SETCUEBANNER, MEASUREITEMSTRUCT, ODS_SELECTED},
            HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_END, VK_HOME, VK_NEXT,
                VK_PRIOR, VK_RETURN, VK_UP,
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{
                BS_DEFPUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL, ES_MULTILINE, ES_READONLY, EndDialog,
                GWLP_USERDATA, GetClientRect, GetDlgItem, GetParent, GetWindowLongPtrW, IDCANCEL,
                IDOK, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCOUNT, LB_SETCURSEL,
                LBN_DBLCLK, LBN_SELCHANGE, LBS_HASSTRINGS, LBS_NODATA, LBS_NOINTEGRALHEIGHT,
                LBS_NOTIFY, LBS_OWNERDRAWFIXED, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS,
                SW_HIDE, SW_SHOW, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW, SetWindowTextW,
                ShowWindow, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DRAWITEM, WM_GETFONT,
                WM_GETTEXT, WM_GETTEXTLENGTH, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
                WM_INITDIALOG, WM_KEYDOWN, WM_MEASUREITEM, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
            },
        },
    },
    core::PCWSTR,
};

use super::dialog_template::{BUTTON, DialogTemplate, EDIT, LISTBOX, STATIC};
use super::surface::Surface;
use crate::i18n::{TextKey, t};
use crate::page_text::{PageKey, formatted, p};
use crate::settings::Preferences;
use crate::theme::{Palette, Rgb, SystemAppearance, contrast_ratio, readable_text_on};

const LIST: u16 = 100;
const FILTER: u16 = 101;
const CLEAR: u16 = 102;
const COUNT: u16 = 103;
const DETAIL_LABEL: u16 = 104;
const DETAIL_VALUE: u16 = 105;
const NOTICE_TITLE: u16 = 106;
const NOTICE_HINT: u16 = 107;

/// 静态文本居中（`SS_CENTER`）。windows 0.62 把它和其余 `SS_*` 放在
/// `Win32::System::SystemServices::STATIC_STYLES` 里，而该 feature 没在本项目开启，Cargo.toml
/// 又不许动，所以按 Winuser.h 的常量值就地定义（值 1，与 crate 内 `STATIC_STYLES(1u32)` 一致）。
const SS_CENTER: u32 = 0x0001;

/// 行文本会存进控件、屏幕阅读器可以逐行朗读的行数上限。超过它才虚拟化。
const ACCESSIBLE_ROW_LIMIT: usize = 512;

/// 尾部保真时至少完整保留的字符数（设计稿 §10.1-5「尾段保底 12 字符」）。
const MIN_TAIL: usize = 12;

/// 主行长过这个字符数就值得把完整名称摊到详情区（设计稿 §10.1-6）。
const DETAIL_TRIGGER: usize = 22;

/// 折叠时的省略号，放在开头表示「前面还有，尾部是完整的」。
const ELLIPSIS: char = '…';

/// 同名目录靠上级区分时的分隔符：U+203A 两侧空格（设计稿 §11.2）。
pub(crate) const FOLDER_SEPARATOR: &str = " › ";

/// 行内左右留白（像素）。
const PAD_X: i32 = 8;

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

/// 打开对话框。返回选中项在**原始 entries** 里的下标；取消或空列表返回 `None`。
pub(crate) fn choose(owner: HWND, request: &ChoiceList<'_>) -> Result<Option<usize>> {
    if request.entries.is_empty() && request.empty.is_none() {
        return Ok(None);
    }
    // 外观本该由调用方传进来，但对外签名里没有，只能自己读一次已落盘的主题档位。
    // `Preferences::load()` 读的是几百字节的小文件，只在对话框打开时发生一次。
    let appearance = SystemAppearance::query().resolve(Preferences::load().theme);
    let mut state = State::new(owner, request, appearance.palette);
    let template = build_template(request, state.strings_mode);
    // SAFETY: owner 由当前消息循环持有。模态调用返回之前，state 与它借用的 request 都活在
    // 本栈帧上；指针只交给本线程的对话框过程读取，不外传、不留到 run 之后。
    let value = unsafe {
        template.run(
            owner,
            Some(dialog_proc),
            LPARAM(std::ptr::from_mut(&mut state) as isize),
        )
    }?;
    if let Some(error) = state.error.take() {
        return Err(error.context("选择列表中途出错"));
    }
    Ok(usize::try_from(value)
        .ok()
        .and_then(|value| value.checked_sub(1))
        .filter(|&index| index < request.entries.len()))
}

/// 对话框的绘制与筛选状态，生命周期跟着一次模态调用。
struct State<'a> {
    owner: HWND,
    request: &'a ChoiceList<'a>,
    /// 与 entries 同序的检索键（NFC + 小写 + `\`→`/`），打开时算一次。
    keys: Vec<String>,
    /// 视图行 → 原始下标。空筛选时就是 `0..entries.len()`。
    rows: Vec<u32>,
    query: String,
    /// 输入法合成与 Enter 的门控，判据见 [`ImeGate`]。
    ime: ImeGate,
    /// 是否用 `LBS_HASSTRINGS`（行数在 `ACCESSIBLE_ROW_LIMIT` 以内）。
    strings_mode: bool,
    surface: Surface,
    palette: Palette,
    dark: bool,
    name_font: HFONT,
    hint_font: HFONT,
    row_back: HBRUSH,
    row_select: HBRUSH,
    name_line: i32,
    hint_line: i32,
    row_height: i32,
    /// 实测用：本对话框收到多少次 WM_MEASUREITEM。两万行时这个数字决定选固定行高还是可变行高。
    measure_requests: usize,
    error: Option<anyhow::Error>,
}

impl<'a> State<'a> {
    fn new(owner: HWND, request: &'a ChoiceList<'a>, palette: Palette) -> Self {
        let keys = request
            .entries
            .iter()
            .map(|entry| search_key(&entry.full))
            .collect();
        let rows = (0..request.entries.len().min(u32::MAX as usize) as u32).collect();
        Self {
            owner,
            request,
            keys,
            rows,
            query: String::new(),
            ime: ImeGate::default(),
            strings_mode: request.entries.len() <= ACCESSIBLE_ROW_LIMIT,
            surface: Surface::new(),
            palette,
            dark: palette_is_dark(palette),
            name_font: HFONT::default(),
            hint_font: HFONT::default(),
            row_back: HBRUSH::default(),
            row_select: HBRUSH::default(),
            name_line: 0,
            hint_line: 0,
            row_height: row_geometry(owner).2,
            measure_requests: 0,
            error: None,
        }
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

/// 用页面底色亮度判断深浅：高对比度下 `window` 就是系统窗口色，判断同样成立。
fn palette_is_dark(palette: Palette) -> bool {
    let window = palette.window;
    u32::from(window.red) + u32::from(window.green) + u32::from(window.blue) < 384
}

// --------------------------------------------------------------------------------------
// 布局
// --------------------------------------------------------------------------------------

/// 对话框几何（96 DPI 基准像素）。`DialogTemplate` 收 DLU，换算集中在 [`dlu`]，
/// 这样这些数字可以直接对着设计稿读。
struct Geometry {
    width: i32,
    height: i32,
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

fn geometry(search: bool) -> Geometry {
    let width = 436;
    let margin = 16;
    let inner = width - margin * 2;
    let top = 14;
    let edit_height = 26;
    let list_height = if search { 190 } else { 214 };
    let list_top = top + if search { edit_height + 6 } else { 0 };
    let detail_top = list_top + list_height + 8;
    let detail_height = 34;
    let foot_top = detail_top + detail_height + 8;
    let button_height = 26;
    let button_width = 78;
    let height = foot_top + button_height + 12;
    Geometry {
        width,
        height,
        edit: [margin, top, inner, edit_height],
        list: [margin, list_top, inner, list_height],
        notice_title: [margin, list_top + 44, inner, 20],
        notice_hint: [margin, list_top + 70, inner, 36],
        clear: [(width - 110) / 2, list_top + 118, 110, button_height],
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

/// 像素 → DLU。模板字体是 9pt 系统消息字体，横竖都约 1.5 像素一档；缩放交给系统按 DPI 处理。
fn dlu(px: i32) -> u16 {
    u16::try_from((px * 2 / 3).max(1)).unwrap_or(u16::MAX)
}

fn dlu_rect(rect: [i32; 4]) -> [u16; 4] {
    [dlu(rect[0]), dlu(rect[1]), dlu(rect[2]), dlu(rect[3])]
}

fn build_template(request: &ChoiceList<'_>, strings_mode: bool) -> DialogTemplate {
    let space = geometry(request.search);
    let mut template = DialogTemplate::new(request.title, dlu(space.width), dlu(space.height));
    if request.search {
        template.add(
            EDIT,
            FILTER,
            "",
            dlu_rect(space.edit),
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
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
    template.add(LISTBOX, LIST, "", dlu_rect(space.list), list_style);
    // 覆盖层排在列表之后创建，压得住下面的静态文本不会被列表擦掉。
    template.add(
        STATIC,
        NOTICE_TITLE,
        "",
        dlu_rect(space.notice_title),
        SS_CENTER,
    );
    template.add(
        STATIC,
        NOTICE_HINT,
        "",
        dlu_rect(space.notice_hint),
        SS_CENTER,
    );
    template.add(
        BUTTON,
        CLEAR,
        p(PageKey::JumpClearFilter),
        dlu_rect(space.clear),
        WS_TABSTOP.0,
    );
    template.add(STATIC, DETAIL_LABEL, "", dlu_rect(space.detail_label), 0);
    template.add(
        EDIT,
        DETAIL_VALUE,
        "",
        dlu_rect(space.detail_value),
        ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOHSCROLL as u32 | WS_BORDER.0,
    );
    template.add(STATIC, COUNT, "", dlu_rect(space.count), 0);
    template.add(
        BUTTON,
        IDCANCEL.0 as u16,
        t(TextKey::DialogCancel),
        dlu_rect(space.cancel),
        WS_TABSTOP.0,
    );
    template.add(
        BUTTON,
        IDOK.0 as u16,
        t(TextKey::DialogOpen),
        dlu_rect(space.open),
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    template
}

// --------------------------------------------------------------------------------------
// 消息处理
// --------------------------------------------------------------------------------------

/// 取回 `choose` 放在窗口槽位里的状态。
///
/// # Safety
/// 只能在模态调用期间（或非模态探针窗口销毁之前）调用：槽位在 `WM_INITDIALOG` 安装，
/// 指向的状态由其栈帧持有到窗口销毁，且只有创建该窗口的线程会读它。
unsafe fn state_of<'a>(dialog: HWND) -> Option<&'a mut State<'a>> {
    // SAFETY: 查询本对话框自己的窗口长；没装过就是 0。指针的寿命由下面返回的引用继承，
    // 不写成 `State<'static>`——`State<'a>` 在 `&'a mut State<'a>` 里是不变的，写死静态会逼出
    // `'a: 'static` 这条不成立的约束。
    let pointer = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *mut State<'a>;
    (!pointer.is_null()).then(|| unsafe { &mut *pointer })
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // SAFETY: DialogTemplate::run 把 choose 的栈上状态原样交回，此刻指针有效。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            let Some(state) = (unsafe { state_of(dialog) }) else {
                return 1;
            };
            if let Err(error) = initialize(dialog, state) {
                state.error = Some(error);
                // SAFETY: 对话框还在本线程的模态调用里。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_MEASUREITEM => {
            let Some(item) = (unsafe { item_ref::<MEASUREITEMSTRUCT>(lparam) }) else {
                return 0;
            };
            // DRAWITEMSTRUCT/MEASUREITEMSTRUCT 的 CtlID 是 u32，控件号常量按 u16 定义。
            if item.CtlID != u32::from(LIST) {
                return 0;
            }
            // 行高只依赖窗口 DPI 与系统消息字体，创建期第一条 WM_MEASUREITEM 时状态还没装上，
            // 所以这里用同一个函数现算，保证测量与绘制永远同一口径。
            let height = unsafe { state_of(dialog) }.map_or_else(
                || row_geometry(dialog).2,
                |state| {
                    state.measure_requests += 1;
                    state.row_height
                },
            );
            // SAFETY: 系统随消息交来可写的 MEASUREITEMSTRUCT，本条消息内有效。
            unsafe {
                let item = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
                item.itemHeight = height as u32;
            }
            1
        }
        WM_DRAWITEM => {
            let Some(item) = (unsafe { item_ref::<DRAWITEMSTRUCT>(lparam) }) else {
                return 0;
            };
            // DRAWITEMSTRUCT/MEASUREITEMSTRUCT 的 CtlID 是 u32，控件号常量按 u16 定义。
            if item.CtlID != u32::from(LIST) {
                return 0;
            }
            let Some(state) = (unsafe { state_of(dialog) }) else {
                return 0;
            };
            if let Err(error) = draw_row(state, item) {
                state.error = Some(error);
            }
            1
        }
        WM_COMMAND => {
            let id = wparam.0 as u16;
            let notification = (wparam.0 >> 16) as u32;
            let Some(state) = (unsafe { state_of(dialog) }) else {
                return 0;
            };
            let mut value: Option<usize> = None;
            if id == IDCANCEL.0 as u16 {
                value = Some(0);
            } else if id == IDOK.0 as u16 {
                value = selected_original(dialog, state).map(|index| index + 1);
            } else if id == CLEAR {
                clear_filter(dialog, state);
            } else if id == LIST && notification == LBN_SELCHANGE {
                if let Err(error) = show_selection(dialog, state) {
                    state.error = Some(error);
                }
            } else if id == LIST && notification == LBN_DBLCLK {
                value = selected_original(dialog, state).map(|index| index + 1);
            } else if id == FILTER && notification == EN_CHANGE {
                if !state.ime.text_changed() {
                    // 输入法还在合成，这一版文本不算数（设计稿 §0.4-7）。
                    return 1;
                }
                read_query(dialog, state);
                if let Err(error) = refilter(dialog, state) {
                    state.error = Some(error);
                }
            } else {
                return 0;
            }
            if state.error.is_some() {
                // SAFETY: 本线程的模态对话框，用取消值结束，错误由 choose 交回调用方。
                let _ = unsafe { EndDialog(dialog, 0) };
                return 1;
            }
            if let Some(value) = value {
                close(dialog, state, value);
            }
            1
        }
        WM_CLOSE => {
            if let Some(state) = unsafe { state_of(dialog) } {
                close(dialog, state, 0);
            } else {
                // SAFETY: 本线程的模态对话框。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_DESTROY => {
            if let Some(state) = unsafe { state_of(dialog) } {
                release_gdi(state);
                // SAFETY: 槽位里的状态由它自己的栈上所有者析构，这里只断开引用。
                unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            }
            0
        }
        _ => {
            // 静态文本、编辑框、按钮、对话框底色一律走 Surface，三套外观同一条分发。
            let answer = unsafe { state_of(dialog) }
                .and_then(|state| state.surface.paint_message(message, wparam, &state.palette));
            answer.map_or(0, |answer| answer.0)
        }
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
fn close(dialog: HWND, state: &mut State<'_>, value: usize) {
    // SAFETY: owner 与对话框同属当前 UI 线程；SetFocus 只改焦点，不抢前台。
    // 刻意不调 SetForegroundWindow——主窗口一直是本对话框的所有者。
    let _ = unsafe { SetFocus(Some(state.owner)) };
    // SAFETY: 模态对话框由本线程结束，value 是「原始下标 + 1」或取消值 0。
    let _ = unsafe { EndDialog(dialog, value as isize) };
}

fn initialize(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.context("无法打开选择列表")?;
    // 三个主题调用是安全封装（内部自判无效句柄），只改标题栏与控件外观，不碰消息队列。
    crate::theme::apply_title_bar(dialog, state.dark);
    crate::theme::apply_control_theme(dialog, state.dark);
    crate::theme::apply_control_theme(list, state.dark);
    let (name_line, hint_line, row_height) = row_geometry(dialog);
    state.name_line = name_line;
    state.hint_line = hint_line;
    state.row_height = row_height;
    // SAFETY: WM_GETFONT 返回控件正在使用的字体句柄，由控件持有，这里只取不释放。
    let handle = unsafe { SendMessageW(list, WM_GETFONT, None, None).0 };
    state.name_font = HFONT(handle as *mut core::ffi::c_void);
    state.hint_font = create_hint_font(state.name_font, hint_line)?;
    // SAFETY: 两个颜色来自本模块自己的调色板；创建失败返回空句柄并被下面的检查抓住。
    unsafe {
        state.row_back = CreateSolidBrush(COLORREF(state.palette.control.to_colorref()));
        state.row_select = CreateSolidBrush(COLORREF(state.palette.selection.to_colorref()));
    }
    if state.row_back.is_invalid() || state.row_select.is_invalid() {
        bail!("无法创建列表行底色画刷");
    }
    if state.request.search {
        install_filter_box(dialog, state)?;
    }
    // 列表的无障碍名：listbox 不绘制自己的窗口文本，MSAA 拿它当 accName。
    let label = wide(state.request.list_label);
    // SAFETY: label 在本调用期间存活；listbox 不用窗口文本渲染任何内容。
    let _ = unsafe { SetWindowTextW(list, PCWSTR(label.as_ptr())) };
    state.rows = filter_rows(&state.keys, "");
    sync_rows(dialog, state)?;
    let initial = state
        .view_of(
            state
                .request
                .initial
                .min(state.request.entries.len().saturating_sub(1)),
        )
        .unwrap_or(0);
    // SAFETY: list 属于本线程的对话框，initial 已经过 view_of 校验。
    unsafe { SendMessageW(list, LB_SETCURSEL, Some(WPARAM(initial)), None) };
    show_selection(dialog, state)?;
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
    Ok(())
}

/// 装筛选框的占位文案与子类过程。子类是为了拿到只发给焦点控件的 IME 消息。
fn install_filter_box(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let filter =
        unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }.context("无法打开筛选框")?;
    let placeholder = wide(p(PageKey::JumpFilter));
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
    // SAFETY: 子类过程与编辑框同属当前线程；回调只通过父窗口取状态，不另存裸指针。
    let _ = unsafe { SetWindowSubclass(filter, Some(edit_subclass), usize::from(FILTER), 0) };
    // 同上：安全封装，只改这个编辑框的主题名。
    crate::theme::apply_control_theme(filter, state.dark);
    Ok(())
}

/// 主行/副行的行高（像素）。磅值取系统消息字体，与 `DialogTemplate` 同一份字体；
/// 像素按窗口 DPI 放大，避免和设计稿的 CSS 像素各算一遍。
fn row_geometry(window: HWND) -> (i32, i32, i32) {
    // SAFETY: 查询本窗口 DPI，不读写窗口内容。
    let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    let name = (message_font_points() * dpi + 36) / 72;
    let hint = (name * 6 + 4).div_euclid(7);
    let name_line = (name * 135) / 100;
    let hint_line = (hint * 140) / 100;
    let pad = 6;
    (name_line, hint_line, pad * 2 + name_line + 2 + hint_line)
}

/// 系统消息字体的磅值（96 DPI 基准），与 `dialog_template` 装进模板的是同一份字体。
fn message_font_points() -> i32 {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: metrics 是本函数的可写局部量，cbSize 与其大小一致。固定问 96 DPI 的基准字号，
    // 真正的像素高度再由窗口 DPI 放大，避免和设计稿的 CSS 像素两处各算一次。
    let available = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
            0,
            96,
        )
    };
    let height = available
        .map(|()| metrics.lfMessageFont.lfHeight)
        .unwrap_or(-12);
    // lfHeight 是 i32（负值=字符高度），取绝对值仍按 i32 走，别让返回值退成 u32。
    let height = if height == 0 { 12 } else { height.abs() };
    ((height * 72) + 48) / 96
}

/// 次要行字体：与主行同一字体族，高度按次要行字号缩一档。
fn create_hint_font(name_font: HFONT, height: i32) -> Result<HFONT> {
    let mut log = LOGFONTW {
        lfHeight: -height.max(9),
        lfCharSet: windows::Win32::Graphics::Gdi::DEFAULT_CHARSET,
        ..Default::default()
    };
    for (slot, unit) in log.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *slot = unit;
    }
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
    if read == size_of::<LOGFONTW>() as i32 {
        // 只换高度与字重，字体族和字符集跟着主行，两种语言的行宽才对得上。
        log.lfFaceName = probe.lfFaceName;
        log.lfCharSet = probe.lfCharSet;
    }
    log.lfHeight = -height.max(9);
    log.lfWeight = 400;
    // SAFETY: log 是本函数局部量，CreateFontIndirectW 会把定义复制进新字体对象。
    let font = unsafe { CreateFontIndirectW(&raw const log) };
    if font.is_invalid() {
        bail!("无法创建次要行字体");
    }
    Ok(font)
}

fn release_gdi(state: &mut State<'_>) {
    if !state.hint_font.is_invalid() {
        // SAFETY: 该句柄由本模块 CreateFontIndirectW 创建，窗口已在销毁、不会再绘制。
        let _ = unsafe { DeleteObject(HGDIOBJ(state.hint_font.0)) };
    }
    for brush in [state.row_back, state.row_select] {
        if !brush.is_invalid() {
            // SAFETY: 画刷同样由本模块创建；HBRUSH 与 HGDIOBJ 是同一句柄的两个视图。
            let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        }
    }
    state.hint_font = HFONT::default();
    state.row_back = HBRUSH::default();
    state.row_select = HBRUSH::default();
    state.name_font = HFONT::default();
    // SAFETY: 画刷由 Surface 持有，此刻窗口正在销毁，之后不会再有任何绘制。
    state.surface.clear();
}

/// 画一行。取色一律走 `Palette`，浅色/深色/高对比度共用同一条路径。
fn draw_row(state: &State<'_>, item: &DRAWITEMSTRUCT) -> Result<()> {
    let Some(original) = state.original_of(item.itemID as usize) else {
        return Ok(());
    };
    let entry = &state.request.entries[original];
    let dc = item.hDC;
    if dc.0.is_null() {
        bail!("选择列表拿不到绘制设备上下文");
    }
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let background = if selected {
        state.palette.selection
    } else {
        state.palette.control
    };
    let brush = if selected {
        state.row_select
    } else {
        state.row_back
    };
    if brush.is_invalid() {
        bail!("选择列表的行底色画刷已失效");
    }
    // 正文色与次要行同一口径：先认调色板给的配对，对比度不够 4.5 就按底色重挑。
    // 高对比度下这两个颜色来自系统 COLOR_HIGHLIGHT / COLOR_HIGHLIGHTTEXT，本机实测只有 3.19:1
    // （橙底白字），照抄会把选中行读糊——`theme.rs` 那边的配色缺口已在回执里点名。
    let wanted = if selected {
        state.palette.selection_text
    } else {
        state.palette.text
    };
    let text_color = if contrast_ratio(wanted, background) >= 4.5 {
        wanted
    } else {
        readable_text_on(background)
    };
    let hint_color = hint_color(state.palette, background, selected);
    let left = item.rcItem.left + PAD_X;
    let right = item.rcItem.right - PAD_X;
    let body = state.name_line + 2 + state.hint_line;
    // 0.62 的 RECT 没有 height() 辅助方法，自己按 bottom-top 算，再夹掉负值。
    let row = (item.rcItem.bottom - item.rcItem.top).max(0);
    let top = item.rcItem.top + ((row - body) / 2).max(0);
    let current = p(PageKey::JumpCurrent);
    let marker_width = if entry.current {
        text_width(dc, state.hint_font, current)
    } else {
        0
    };
    let gap = if entry.current { 8 } else { 0 };
    let room = (right - left - marker_width - gap).max(24);
    let (main, _) = fold_tail(&entry.main, room, &mut |text| {
        text_width(dc, state.name_font, text)
    });
    draw_line(
        dc,
        [left, top, left + room, top + state.name_line],
        &main,
        text_color,
        state.name_font,
    );
    if entry.current {
        draw_line(
            dc,
            [right - marker_width, top, right, top + state.name_line],
            current,
            hint_color,
            state.hint_font,
        );
    }
    if let Some(hint) = entry.hint.as_deref().filter(|hint| !hint.is_empty()) {
        let hint_top = top + state.name_line + 2;
        let (hint, _) = fold_tail(hint, right - left, &mut |text| {
            text_width(dc, state.hint_font, text)
        });
        draw_line(
            dc,
            [left, hint_top, right, hint_top + state.hint_line],
            &hint,
            hint_color,
            state.hint_font,
        );
    }
    Ok(())
}

/// 次要行文字色：先够对比度，再谈层次。高对比度下 `hint` 等于正文色，自然通过。
fn hint_color(palette: Palette, background: Rgb, selected: bool) -> Rgb {
    let want = if selected {
        palette.selection_text
    } else {
        palette.hint
    };
    if contrast_ratio(want, background) >= 4.5 {
        want
    } else {
        readable_text_on(background)
    }
}

fn draw_line(dc: HDC, bounds: [i32; 4], text: &str, color: Rgb, font: HFONT) {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: bounds[0],
        top: bounds[1],
        right: bounds[2],
        bottom: bounds[3],
    };
    // SAFETY: dc 只在本条 WM_DRAWITEM 里使用；units 与 rect 都是本函数的局部量，
    // 字体在同一个函数里选入并还原，previous 是调用前已经在 DC 里的对象。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, COLORREF(color.to_colorref()));
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut units,
            &mut rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX,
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

/// 把当前查询落到控件上：重建视图、换行集、刷计数与空态。
fn refilter(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let query = search_key(state.query.trim());
    state.rows = filter_rows(&state.keys, &query);
    sync_rows(dialog, state)
}

/// 把 `rows` 灌进 listbox。虚拟化只发两条 `LB_SETCOUNT`；字符串模式重建 ≤512 条文本。
fn sync_rows(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.context("无法打开选择列表")?;
    let keep = state
        .original_of(unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 }.max(0) as usize);
    if state.strings_mode {
        // SAFETY: list 由本对话框持有，LB_RESETCONTENT 没有参数。
        unsafe { SendMessageW(list, LB_RESETCONTENT, None, None) };
        let mut buffer: Vec<u16> = Vec::new();
        for &index in &state.rows {
            let entry = &state.request.entries[index as usize];
            buffer.clear();
            buffer.extend(row_text(entry).encode_utf16().chain([0]));
            // SAFETY: 带串列表会同步复制这份以 NUL 结尾的文本，缓冲区活到下一条消息之前。
            let added = unsafe {
                SendMessageW(
                    list,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(buffer.as_ptr() as isize)),
                )
            };
            if added.0 < 0 {
                bail!("选择列表无法容纳全部项目（第 {} 行写入失败）", index);
            }
        }
    } else {
        // 先置 0 再设回：条数没变、内容变了的情况下，单发 LB_SETCOUNT 不会让 listbox
        // 重发 WM_DRAWITEM，屏幕上会留着上一批筛选结果的行。
        for count in [0usize, state.rows.len()] {
            // SAFETY: LB_SETCOUNT 只接受一个计数；虚拟化列表不持有 per-item 内存，
            // 所以两万行也不会耗尽控件堆。
            let result = unsafe { SendMessageW(list, LB_SETCOUNT, Some(WPARAM(count)), None) };
            if result.0 < 0 {
                bail!(
                    "虚拟列表无法容纳 {} 个项目（LB_SETCOUNT 返回 {}）",
                    state.rows.len(),
                    result.0
                );
            }
        }
    }
    let target = keep
        .and_then(|original| state.view_of(original))
        .unwrap_or(0);
    let cursor = if state.rows.is_empty() {
        usize::MAX
    } else {
        target
    };
    // SAFETY: cursor 要么是 -1（清除选中），要么落在当前行集之内；LB_SETCURSEL 会把它滚进视野。
    unsafe { SendMessageW(list, LB_SETCURSEL, Some(WPARAM(cursor)), None) };
    // SAFETY: list 属于本线程的对话框，InvalidateRect 只提出重绘请求。
    let _ = unsafe { InvalidateRect(Some(list), None, true) };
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
    set_text(dialog, COUNT, &counting)?;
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
    set_text(dialog, NOTICE_TITLE, &title)?;
    set_text(dialog, NOTICE_HINT, &hint)?;
    show(dialog, LIST, !nothing);
    show(dialog, NOTICE_TITLE, nothing);
    show(dialog, NOTICE_HINT, nothing);
    show(dialog, CLEAR, nothing && filtering);
    let open = unsafe { GetDlgItem(Some(dialog), IDOK.0) }.ok();
    if let Some(open) = open.filter(|hwnd| !hwnd.is_invalid()) {
        // SAFETY: 打开按钮是本对话框的子控件，EnableWindow 只改可用状态。
        let _ = unsafe { EnableWindow(open, !nothing) };
    }
    show_selection(dialog, state)
}

/// 选中行变化时刷新「完整名称 / 完整路径」。
fn show_selection(dialog: HWND, state: &State<'_>) -> Result<()> {
    let entry = selected_original(dialog, state).map(|index| &state.request.entries[index]);
    let Some(entry) = entry else {
        show(dialog, DETAIL_LABEL, false);
        show(dialog, DETAIL_VALUE, false);
        return Ok(());
    };
    let long = entry.full.chars().count() > DETAIL_TRIGGER
        || entry.main != entry.full
        || entry.hint.as_deref().is_some_and(|hint| !hint.is_empty());
    show(dialog, DETAIL_LABEL, long);
    show(dialog, DETAIL_VALUE, long);
    if !long {
        return Ok(());
    }
    let key = if entry.full.contains('/') || entry.full.contains('\\') || entry.main.contains('›')
    {
        PageKey::JumpFullPath
    } else {
        PageKey::JumpFullName
    };
    set_text(dialog, DETAIL_LABEL, p(key))?;
    set_text(dialog, DETAIL_VALUE, &entry.full)
}

fn selected_original(dialog: HWND, state: &State<'_>) -> Option<usize> {
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.ok()?;
    // SAFETY: list 属于本对话框；LB_GETCURSEL 不写调用方缓冲区。
    let view = unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 };
    (view >= 0).then(|| state.original_of(view as usize))?
}

fn clear_filter(dialog: HWND, state: &mut State<'_>) {
    state.query.clear();
    // 清除筛选是鼠标动作，不该把下一次 Enter 当成输入法残留。
    state.ime.allow_enter();
    if let Ok(filter) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) } {
        let empty = wide("");
        // SAFETY: empty 在本调用期间存活。写入文本会再触发一次 EN_CHANGE，
        // 那时按空查询全量回填，不需要在这里手动重建。
        let _ = unsafe { SetDlgItemTextW(dialog, i32::from(FILTER), PCWSTR(empty.as_ptr())) };
        // SAFETY: filter 是本对话框的子控件，与当前线程一致。
        let _ = unsafe { SetFocus(Some(filter)) };
    }
    if let Err(error) = refilter(dialog, state) {
        state.error = Some(error);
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

unsafe extern "system" fn edit_subclass(
    filter: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _reference: usize,
) -> LRESULT {
    // SAFETY: 子类只挂在编辑框活着的这段时间，父对话框的状态槽位在它销毁前一直有效。
    let dialog = unsafe { GetParent(filter) }.unwrap_or_default();
    let Some(state) = (unsafe { state_of(dialog) }) else {
        // SAFETY: 没有状态可改，交回编辑框默认处理。
        return unsafe { DefSubclassProc(filter, message, wparam, lparam) };
    };
    let key = wparam.0 as u32;
    match message {
        WM_IME_STARTCOMPOSITION => state.ime.composition_started(),
        WM_IME_ENDCOMPOSITION => {
            if state.ime.composition_ended() {
                read_query(dialog, state);
                if let Err(error) = refilter(dialog, state) {
                    state.error = Some(error);
                    close(dialog, state, 0);
                }
            }
        }
        WM_KEYDOWN if key == VK_RETURN.0 as u32 => {
            if state.ime.take_pending_enter() {
                // 刚上屏的那次 Enter 属于输入法，不是「打开选中项」。
                return LRESULT(0);
            }
            // 没有合成残留时交回编辑框，由对话框按 IDOK 收尾。
        }
        WM_KEYDOWN if NAV_KEYS.contains(&key) => {
            let page = page_rows(dialog, state);
            let step = if key == VK_UP.0 as u32 {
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
            };
            // 输入框里有字且没按 Ctrl 时，Home/End 留给光标（设计稿 §10.3）。
            let ends = matches!(key, k if k == VK_HOME.0 as u32 || k == VK_END.0 as u32);
            // GetKeyState 收 i32 虚拟键码、返回 i16：按位与之前先转 u16，负数也只留低 16 位。
            let ctrl = (unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0;
            if ends && !state.query.is_empty() && !ctrl {
                // SAFETY: 这两种情况交回编辑框自己移动光标。
                return unsafe { DefSubclassProc(filter, message, wparam, lparam) };
            }
            shift_selection(dialog, state, step);
            // SAFETY: 列表键已在本子类里处理完，编辑框不需要再响应一次。
            return LRESULT(0);
        }
        WM_CHAR => state.ime.allow_enter(),
        _ => {}
    }
    // SAFETY: 除上面明确拦下的按键之外，一律走编辑框默认处理。
    unsafe { DefSubclassProc(filter, message, wparam, lparam) }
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
    (((rect.bottom - rect.top).max(0) / state.row_height.max(1)).max(1)) as isize
}

/// 在过滤后的集合上移动选中项。`step` 用 `isize::MIN`/`MAX` 表示跳到首/末项。
fn shift_selection(dialog: HWND, state: &mut State<'_>, step: isize) {
    if state.rows.is_empty() {
        return;
    }
    let Ok(list) = (unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }) else {
        return;
    };
    let current = unsafe { SendMessageW(list, LB_GETCURSEL, None, None).0 }.max(0) as isize;
    let last = state.rows.len() as isize - 1;
    let next = if step == isize::MAX {
        last
    } else if step == isize::MIN {
        0
    } else {
        (current + step).clamp(0, last)
    };
    // SAFETY: next 已夹进行集范围内；LB_SETCURSEL 会把该行滚进视野。
    unsafe { SendMessageW(list, LB_SETCURSEL, Some(WPARAM(next as usize)), None) };
    // LB_SETCURSEL 不产生 LBN_SELCHANGE，详情区得自己跟上。
    if let Err(error) = show_selection(dialog, state) {
        state.error = Some(error);
    }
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
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, LB_GETCOUNT, LB_GETTEXTLEN};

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
    fn selected_row_text_stays_readable_in_every_appearance() {
        let accent = Rgb::hex("#0075ff");
        for (label, palette) in [
            ("浅色", crate::theme::build_palette(false, false, accent)),
            ("深色", crate::theme::build_palette(true, false, accent)),
            ("高对比", crate::theme::build_palette(false, true, accent)),
        ] {
            assert!(
                contrast_ratio(palette.selection_text, palette.selection) >= 4.5,
                "{label} 选中行正文对比度不足"
            );
            let hint = hint_color(palette, palette.selection, true);
            assert!(
                contrast_ratio(hint, palette.selection) >= 4.5,
                "{label} 选中行次要行对比度不足"
            );
            let plain = hint_color(palette, palette.control, false);
            assert!(
                contrast_ratio(plain, palette.control) >= 4.5,
                "{label} 未选中行次要行对比度不足"
            );
        }
    }

    #[test]
    fn layout_keeps_every_part_inside_the_dialog() {
        for search in [true, false] {
            let space = geometry(search);
            assert!(space.width <= 440, "外壳宽度贴着设计稿的 436");
            assert!(space.list[1] + space.list[3] <= space.detail_label[1]);
            assert!(space.detail_label[1] + space.detail_label[3] <= space.count[1]);
            assert!(space.open[1] + 26 <= space.height);
            assert!(space.cancel[0] > space.open[0] + 26, "取消在打开右边");
            assert!(
                space.count[0] + space.count[2] < space.open[0],
                "计数行不与按钮重叠"
            );
            assert!(dlu(space.open[2]) >= 40, "按钮宽度换算后不能塌成 0");
            // dlu 是向下取整的换算，允许 1 DLU 的舍入误差（3 档里少 2 档）。
            assert!(
                dlu(space.width) * 3 + 2 >= (space.width as u16) * 2,
                "宽度换算的误差不得超过 1 DLU"
            );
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
        let palette = crate::theme::build_palette(false, false, Rgb::hex("#0075ff"));
        let request = ChoiceList {
            title: "跳转到图片",
            list_label: "图片",
            entries: &few,
            initial: 0,
            search: true,
            empty: None,
            count_template: PageKey::JumpTotal,
        };
        let state = State::new(HWND::default(), &request, palette);
        assert!(
            state.strings_mode,
            "12 行的最近文件夹必须保留 LBS_HASSTRINGS"
        );
        assert_eq!(state.keys.len(), 1);
        assert_eq!(state.original_of(0), Some(0));
    }

    #[test]
    fn search_box_and_list_are_the_only_focus_start_points() {
        // 默认焦点判据：跳转 = 筛选框，最近 = 列表。这里钉住入参组合，真正的 SetFocus
        // 由 `initialize` 走，实测在本模块的对话框上（见 probe 与手工验收）。
        for search in [true, false] {
            let space = geometry(search);
            let edit_first = space.edit[1] < space.list[1];
            assert_eq!(edit_first, search, "筛选框必须排在列表前面");
        }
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
        let appearance = SystemAppearance::query().resolve(Preferences::load().theme);
        let mut state = State::new(HWND::default(), &request, appearance.palette);
        let built = opened.elapsed();
        assert!(!state.strings_mode, "两万行必须走虚拟化");
        assert_eq!(state.keys.len(), total);
        let template = build_template(&request, state.strings_mode);
        // SAFETY: 状态由本测试的栈帧持有，窗口在函数末尾销毁；owner 为空句柄，
        // 本探针不走 EndDialog，只走 DestroyWindow。
        let dialog = unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_mut(&mut state) as isize),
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
            state.measure_requests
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
        let original = state.original_of(view.max(0) as usize);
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
