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
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Globalization::{NORM_FORM, NormalizeString},
        // DrawTextW / 字体与画刷一类 GDI 调用只在这里出现；DT_* 与 LOGFONTW 同属 Gdi 命名空间。
        Graphics::Gdi::{
            CreateCompatibleDC, CreateFontIndirectW, CreateSolidBrush, DEFAULT_CHARSET, DT_LEFT,
            DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject, DrawTextW, GetDC,
            GetObjectW, GetTextExtentPoint32W, GetTextMetricsW, HBRUSH, HDC, HFONT, HGDIOBJ,
            InvalidateRect, LOGFONTW, ReleaseDC, ScreenToClient, SelectObject, SetBkMode,
            SetTextColor, TEXTMETRICW, TRANSPARENT, UpdateWindow,
        },
        System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
            PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
        },
        UI::{
            // EM_SETCUEBANNER、ODS_SELECTED 与控件结构体在 0.62 归 Controls，不在 WindowsAndMessaging。
            Controls::{
                DRAWITEMSTRUCT, EM_GETCUEBANNER, EM_SETCUEBANNER, MEASUREITEMSTRUCT, ODS_SELECTED,
            },
            HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
            Input::KeyboardAndMouse::{
                EnableWindow, GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_END, VK_HOME, VK_NEXT,
                VK_PRIOR, VK_RETURN, VK_UP,
            },
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{
                BS_DEFPUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL, ES_MULTILINE, ES_READONLY, EndDialog,
                GWL_STYLE, GWLP_USERDATA, GetClientRect, GetDlgItem, GetParent, GetWindowLongPtrW,
                GetWindowRect, IDCANCEL, IDOK, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT,
                LB_SETCOUNT, LB_SETCURSEL, LB_SETITEMHEIGHT, LBN_DBLCLK, LBN_SELCHANGE,
                LBS_HASSTRINGS, LBS_NODATA, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED,
                MoveWindow, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW,
                SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW,
                SetWindowPos, SetWindowTextW, ShowWindow, WM_CHAR, WM_CLOSE, WM_COMMAND,
                WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_GETFONT, WM_GETTEXT,
                WM_GETTEXTLENGTH, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_INITDIALOG,
                WM_KEYDOWN, WM_MEASUREITEM, WM_SETFONT, WS_BORDER, WS_CLIPCHILDREN, WS_TABSTOP,
                WS_VSCROLL,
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
const FILTER_LABEL: u16 = 108;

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

/// 行内左右留白（DIP，按窗口 DPI 放大后使用）。
const PAD_X: i32 = 8;

/// 行内上下留白（DIP）。行高判据是「字体高度 + 上下各 6~8 DIP」，取中档 7：
/// 单行文件名按 36 DIP 一档排下来，三行底下就空出整整一屏的白。
const ROW_PAD_Y: i32 = 7;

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

/// 打开对话框。返回选中项在**原始 entries** 里的下标；取消或空列表返回 `None`。
pub(crate) fn choose(owner: HWND, request: &ChoiceList<'_>) -> Result<Option<usize>> {
    if request.entries.is_empty() && request.empty.is_none() {
        return Ok(None);
    }
    // 外观本该由调用方传进来，但对外签名里没有，只能自己读一次已落盘的主题档位。
    // `Preferences::load()` 读的是几百字节的小文件，只在对话框打开时发生一次。
    let appearance = SystemAppearance::query().resolve(Preferences::load().theme);
    let detail = needs_detail(request.entries);
    let two_line = has_hint_line(request.entries);
    let ruler = Ruler::new();
    // 模板那一版行高按 96 DPI 现量（与模板字体同源）；真实 DPI 下的行高由 `initialize`
    // 用列表控件实际在用的字体再量一次，并把行区落位到实测像素。
    let design = ruler.design_rows(two_line);
    let mut state = State::new(owner, request, appearance.palette, detail, two_line);
    let template = build_template(
        request,
        state.strings_mode,
        detail,
        design.height,
        design.hint_line,
        &ruler,
    );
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
    /// 本对话框自身。`WM_INITDIALOG` 里装上，销毁阶段还要靠它找子控件归还 GDI 对象。
    dialog: HWND,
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
    /// 这一批条目是否需要「完整名称 / 完整路径」那一行；模板里没有这两块控件时为 false。
    detail_band: bool,
    surface: Surface,
    palette: Palette,
    dark: bool,
    name_font: HFONT,
    hint_font: HFONT,
    row_back: HBRUSH,
    row_select: HBRUSH,
    /// 这一批条目要不要给次要行留高度：最近文件夹与压缩包成员是双行，普通跳转列表是单行。
    two_line: bool,
    /// 列表控件所在显示器的 DPI；行内留白与行距都由它换算，不写死物理像素。
    dpi: i32,
    /// 行排版尺寸（物理像素，`initialize` 里按控件真实字体实测）。
    metrics: RowMetrics,
    /// 实测用：本对话框收到多少次 WM_MEASUREITEM。两万行时这个数字决定选固定行高还是可变行高。
    measure_requests: usize,
    error: Option<anyhow::Error>,
}

impl<'a> State<'a> {
    fn new(
        owner: HWND,
        request: &'a ChoiceList<'a>,
        palette: Palette,
        detail_band: bool,
        two_line: bool,
    ) -> Self {
        let keys = request
            .entries
            .iter()
            .map(|entry| search_key(&entry.full))
            .collect();
        let rows = (0..request.entries.len().min(u32::MAX as usize) as u32).collect();
        Self {
            owner,
            dialog: HWND::default(),
            request,
            keys,
            rows,
            query: String::new(),
            ime: ImeGate::default(),
            strings_mode: request.entries.len() <= ACCESSIBLE_ROW_LIMIT,
            detail_band,
            surface: Surface::new(),
            palette,
            dark: palette_is_dark(palette),
            name_font: HFONT::default(),
            hint_font: HFONT::default(),
            row_back: HBRUSH::default(),
            row_select: HBRUSH::default(),
            two_line,
            dpi: window_dpi(owner),
            // 先按所有者 DPI 估一版，`initialize` 拿到列表控件的真实字体后换成实测值。
            metrics: row_metrics_at(owner, two_line),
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
// 首帧
// --------------------------------------------------------------------------------------

/// 对话框与它的每个子控件都同步画一遍。
///
/// 新建的窗口各自带一条待画请求，系统是按队列一条条派发的，窗口在这之前就已经可见；
/// 于是在刚打开的那一瞬取图会拿到半张画（先建的控件有内容、后建的只剩底色）。这里把父窗
/// 和模板里所有控件按覆盖顺序补画一次，让第一帧就是完整的一帧。
fn paint_first_frame(dialog: HWND) {
    let controls = [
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
fn needs_detail(entries: &[ChoiceEntry]) -> bool {
    entries.iter().any(|entry| {
        entry.full.chars().count() > DETAIL_TRIGGER
            || entry.main != entry.full
            || entry.hint.as_deref().is_some_and(|hint| !hint.is_empty())
    })
}

// --------------------------------------------------------------------------------------
// 布局
// --------------------------------------------------------------------------------------

/// 对话框几何（96 DPI 基准像素）。`DialogTemplate` 收 DLU，换算集中在 [`dlu`]，
/// 这样这些数字可以直接对着设计稿读。
struct Geometry {
    width: i32,
    height: i32,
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
fn geometry(search: bool, detail: bool, rows: usize, row_height: i32, label_line: i32) -> Geometry {
    let width = 436;
    let margin = 16;
    let inner = width - margin * 2;
    let top = 14;
    // 标签高度用现量的字体行高，不写死。这里以前是常量 15 DIP，而标签吃的是小号字体：
    // 15 装不下它的 tmHeight，底部被切掉一两像素，实拍看起来就是"字挤在一起"。
    let label_height = label_line.max(12);
    let edit_height = 26;
    let list_box_height = list_height(rows, row_height, search, 96);
    let list_top = top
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
    let button_width = 78;
    let height = foot_top + button_height + 14;
    // 空态那一组在行区里垂直居中：行区收到多短，它就跟着挪多高，不会顶到列表外。
    let notice_top = list_top + ((list_box_height - NOTICE_BLOCK) / 2).max(0);
    Geometry {
        width,
        height,
        filter_label: [margin, top, inner, label_height],
        edit: [margin, top + label_height + 4, inner, edit_height],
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
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: metrics 是本函数的可写局部量，cbSize 与其大小一致；只问 96 DPI 的基准字体，
        // 目标 DPI 的放大交给系统，避免同一份字号在两个地方各算一遍。
        let available = unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
                0,
                96,
            )
        };
        let mut log = available
            .map(|()| metrics.lfMessageFont)
            .unwrap_or_default();
        if log.lfHeight == 0 || log.lfFaceName[0] == 0 {
            // 取不到系统消息字体时的兜底：与 `dialog_template.rs` 的兜底同一档。
            log = LOGFONTW {
                lfHeight: -12,
                lfWeight: 400,
                lfCharSet: DEFAULT_CHARSET,
                ..Default::default()
            };
            for (slot, unit) in log.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
                *slot = unit;
            }
        }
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

fn build_template(
    request: &ChoiceList<'_>,
    strings_mode: bool,
    detail: bool,
    row_height: i32,
    label_line: i32,
    ruler: &Ruler,
) -> DialogTemplate {
    let space = geometry(
        request.search,
        detail,
        request.entries.len(),
        row_height,
        label_line,
    );
    let mut template = DialogTemplate::new(
        request.title,
        ruler.dlu_x(space.width),
        ruler.dlu_y(space.height),
    );
    if request.search {
        // 筛选框上面先给一行小标签说明按什么筛：框里的占位文案会在输入后消失，
        // 只有这一行一直讲得清「这里筛的是文件名」。
        template.add(
            STATIC,
            FILTER_LABEL,
            p(PageKey::JumpFilterLabel),
            ruler.rect(space.filter_label),
            0,
        );
        template.add(
            EDIT,
            FILTER,
            "",
            ruler.rect(space.edit),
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
            state.dialog = dialog;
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
            // 所以这里用同一个函数现算，保证测量与绘制永远同一口径。状态装上之后 `initialize`
            // 会用控件真实字体再量一次并 `LB_SETITEMHEIGHT` 落回控件，兜底值不会留下。
            let height = unsafe { state_of(dialog) }.map_or_else(
                || row_metrics_at(dialog, false).height,
                |state| {
                    state.measure_requests += 1;
                    state.metrics.height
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
            if let (Some(answer), Some(state)) = (answer, unsafe { state_of(dialog) }) {
                // 筛选框上面那行小标签要读得比正文轻一档：Surface 把静态文字一律配成正文色，
                // 这里在同一个 DC 上把颜色降到 hint（对比度仍由 `hint_color` 兜底）。
                // 本轮不许动 `surface.rs`，所以是「先按通用路径答，再补一次颜色」。
                if message == WM_CTLCOLORSTATIC
                    && HWND(lparam.0 as *mut core::ffi::c_void)
                        == unsafe { GetDlgItem(Some(dialog), i32::from(FILTER_LABEL)) }
                            .unwrap_or_default()
                {
                    let color = hint_color(state.palette, state.palette.window, false);
                    // SAFETY: wparam 是系统随本条消息交来的 DC，只在本条消息内使用。
                    let _ = unsafe {
                        SetTextColor(HDC(wparam.0 as *mut _), COLORREF(color.to_colorref()))
                    };
                }
                return answer.0;
            }
            0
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
    // 父窗擦背景不许盖住子控件：模板建出来的对话框没有 WS_CLIPCHILDREN，一次整窗擦除就会把
    // 已经画好的按钮还原成底色，取图时看到的是「控件在、画面空」。
    // SAFETY: dialog 属于当前线程，只读写它自己的样式位。
    let style = unsafe { GetWindowLongPtrW(dialog, GWL_STYLE) };
    unsafe { SetWindowLongPtrW(dialog, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize) };
    let list = unsafe { GetDlgItem(Some(dialog), i32::from(LIST)) }.context("无法打开选择列表")?;
    // 三个主题调用是安全封装（内部自判无效句柄），只改标题栏与控件外观，不碰消息队列。
    crate::theme::apply_title_bar(dialog, state.dark);
    crate::theme::apply_control_theme(dialog, state.dark);
    crate::theme::apply_control_theme(list, state.dark);
    // SAFETY: WM_GETFONT 返回控件正在使用的字体句柄，由控件持有，这里只取不释放。
    let handle = unsafe { SendMessageW(list, WM_GETFONT, None, None).0 };
    state.name_font = HFONT(handle as *mut core::ffi::c_void);
    state.dpi = window_dpi(list);
    state.hint_font = create_hint_font(state.name_font, state.dpi)?;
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
    // 首帧必须在窗口可见之前画完整。对话框是 WM_INITDIALOG 返回后才显示，子控件的首次
    // WM_PAINT 排在后面的队列里一条条走；取图（或人眼）落在这一串中间，就会拿到「先建的控件
    // 有内容、后建的打开/取消只是一块底色」的半张画——台账里 found=True / inkShare=0 即此。
    // 这里逐个控件同步补画：先父窗底色，再列表、编辑框与三个按钮，顺序即覆盖顺序。
    paint_first_frame(dialog);
    Ok(())
}

/// 装筛选框的小标签、占位文案与子类过程。子类是为了拿到只发给焦点控件的 IME 消息。
fn install_filter_box(dialog: HWND, state: &mut State<'_>) -> Result<()> {
    let filter =
        unsafe { GetDlgItem(Some(dialog), i32::from(FILTER)) }.context("无法打开筛选框")?;
    if let Ok(label) = unsafe { GetDlgItem(Some(dialog), i32::from(FILTER_LABEL)) } {
        // 标签用次要行那一款字体，比正文小一档；颜色在 `WM_CTLCOLORSTATIC` 里降到 hint。
        // SAFETY: label 是本对话框的静态文本，hint_font 由本状态持有且活到 WM_DESTROY，
        // 那里会先把字体摘回系统默认再删对象，不会留下选入已删字体的控件。
        let _ = unsafe {
            SendMessageW(
                label,
                WM_SETFONT,
                Some(WPARAM(state.hint_font.0 as usize)),
                Some(LPARAM(1)),
            )
        };
    }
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
    let want = list_height(
        state.request.entries.len(),
        state.metrics.height,
        state.request.search,
        state.dpi,
    );
    let delta = want - have;
    if delta == 0 {
        return;
    }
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
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: metrics 是本函数的可写局部量，cbSize 与其大小一致。
    unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
            0,
            dpi,
        )
    }
    .map(|()| metrics.lfMessageFont)
    .unwrap_or_default()
}

/// 次要行/「当前」标记那一款字体：主行字体缩一档（6/7），族名、字符集、字距一概不动。
/// 早先这里把「次要行的行高」当成了字号，结果次要行比正文还大一号——标记看着比文件名粗重
/// 就是从这来的。
fn hint_logfont(name: &LOGFONTW) -> LOGFONTW {
    let mut hint = *name;
    let scaled = (name.lfHeight * HINT_SIZE_NUM) / HINT_SIZE_DEN;
    // lfHeight 为负表示按字符高取，为正表示按单元高取，缩档时保持原符号。
    hint.lfHeight = if name.lfHeight <= 0 {
        (-HINT_MIN_PX).max(scaled)
    } else {
        HINT_MIN_PX.min(scaled)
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
    if !state.hint_font.is_invalid() {
        // 小标签把这款字体选进了自己（WM_SETFONT）。父窗的 WM_DESTROY 早于子控件销毁，
        // 此刻直接 DeleteObject 会因「仍被选入」失败并漏掉一个 GDI 对象，所以先把标签换回
        // 系统默认字体。句柄失效也没关系：GetDlgItem 取不到就是跳过。
        if let Ok(label) = unsafe { GetDlgItem(Some(state.dialog), i32::from(FILTER_LABEL)) } {
            // SAFETY: label 是本对话框的静态文本；传 NULL 让它退回默认字体。
            let _ = unsafe { SendMessageW(label, WM_SETFONT, Some(WPARAM(0)), Some(LPARAM(0))) };
        }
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
    let pad = dip(PAD_X, state.dpi);
    let left = item.rcItem.left + pad;
    let right = item.rcItem.right - pad;
    // 0.62 的 RECT 没有 height() 辅助方法，自己按 bottom-top 算，再夹掉负值。
    let row = (item.rcItem.bottom - item.rcItem.top).max(0);
    let hint = entry
        .hint
        .as_deref()
        .filter(|hint| !hint.is_empty())
        .unwrap_or("");
    let boxes = row_boxes(&state.metrics, item.rcItem.top, row, !hint.is_empty());
    let current = p(PageKey::JumpCurrent);
    let marker_width = if entry.current {
        text_width(dc, state.hint_font, current)
    } else {
        0
    };
    let gap = if entry.current {
        dip(MARKER_GAP, state.dpi)
    } else {
        0
    };
    let room = (right - left - marker_width - gap).max(24);
    let (main, _) = fold_tail(&entry.main, room, &mut |text| {
        text_width(dc, state.name_font, text)
    });
    draw_line(
        dc,
        [
            left,
            boxes.name_top,
            left + room,
            boxes.name_top + state.metrics.name_line,
        ],
        &main,
        text_color,
        state.name_font,
    );
    if entry.current {
        // 与文件名同一基线、同一列右对齐，右边距就是行内留白 `pad`。
        draw_line(
            dc,
            [
                right - marker_width,
                boxes.marker_top,
                right,
                boxes.marker_top + state.metrics.hint_line,
            ],
            current,
            hint_color,
            state.hint_font,
        );
    }
    if !hint.is_empty() {
        let (hint, _) = fold_tail(hint, right - left, &mut |text| {
            text_width(dc, state.hint_font, text)
        });
        draw_line(
            dc,
            [
                left,
                boxes.hint_top,
                right,
                boxes.hint_top + state.metrics.hint_line,
            ],
            hint.as_str(),
            hint_color,
            state.hint_font,
        );
    }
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
    // 没有详情带时这两块控件根本不存在，写文本会失败并被当成对话框错误。
    if !state.detail_band {
        return Ok(());
    }
    let entry = selected_original(dialog, state).map(|index| &state.request.entries[index]);
    let Some(entry) = entry else {
        show(dialog, DETAIL_LABEL, false);
        show(dialog, DETAIL_VALUE, false);
        return Ok(());
    };
    // 详情带存在时一直留着，不再按选中行的长短开关：开关会让底部在选中行移动时闪动，
    // 也让读屏在有些行上取不到完整名称。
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
        EM_GETCUEBANNER => {
            // 跨进程 SendMessage 不会替这条消息搬缓冲区：wparam 很可能是发送方地址空间里的指针，
            // 编辑框照它写就把本进程写崩（实测退出码 0xC000041D）。先验这段地址在本进程里可写，
            // 不可写就按「取不到提示语」回 0，绝不让控件去写别人的地址。
            let capacity = (lparam.0 as usize).saturating_mul(size_of::<u16>());
            if !buffer_is_writable(wparam.0, capacity) {
                return LRESULT(0);
            }
        }
        WM_CHAR => state.ime.allow_enter(),
        _ => {}
    }
    // SAFETY: 除上面明确拦下的按键之外，一律走编辑框默认处理。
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
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetWindowRect, LB_GETCOUNT, LB_GETITEMHEIGHT, LB_GETTEXTLEN,
    };

    #[test]
    #[ignore = "开真窗口量行区与行高，只作本轮回执证据"]
    fn probe_tmp_measures() -> Result<()> {
        use crate::settings::Preferences;
        use crate::theme::SystemAppearance;
        use windows::Win32::UI::HiDpi::GetDpiForWindow;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetDlgItem};
        let ruler = Ruler::new();
        let mut mm = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let _ = unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                mm.cbSize,
                Some(&mut mm as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
                0,
                96,
            )
        };
        // 直接绑定，不要"先 default 再整体覆盖"——那会让首行赋值永远读不到。
        let mlog = mm.lfMessageFont;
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
            let appearance = SystemAppearance::query().resolve(Preferences::load().theme);
            let detail = needs_detail(request.entries);
            let two_line = has_hint_line(&built);
            let design = ruler.design_rows(two_line);
            let mut state = State::new(
                HWND::default(),
                &request,
                appearance.palette,
                detail,
                two_line,
            );
            let template = build_template(
                &request,
                state.strings_mode,
                detail,
                design.height,
                design.hint_line,
                &ruler,
            );
            let dialog = unsafe {
                template.create_hidden(
                    Some(dialog_proc),
                    LPARAM(std::ptr::from_mut(&mut state) as isize),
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
                state.metrics.height,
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
        let ruler = Ruler::new();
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
                assert!(ruler.dlu_x(space.open[2]) >= 40, "按钮宽度换算后不能塌成 0");
                // 换算回设计像素的误差不得超过一个基准单位：写死 1.5 像素一档时纵向差 4 成。
                let back_x = i32::from(ruler.dlu_x(space.width)) * ruler.base_x / 4;
                let back_y = i32::from(ruler.dlu_y(space.height)) * ruler.base_y / 8;
                assert!(
                    (back_x - space.width).abs() <= ruler.base_x,
                    "横向换算偏 {} 像素（基准 {}",
                    (back_x - space.width).abs(),
                    ruler.base_x
                );
                assert!(
                    (back_y - space.height).abs() <= ruler.base_y,
                    "纵向换算偏 {} 像素（基准 {}",
                    (back_y - space.height).abs(),
                    ruler.base_y
                );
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
        let state = State::new(
            HWND::default(),
            &request,
            palette,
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
        let mut state = State::new(
            HWND::default(),
            &request,
            appearance.palette,
            needs_detail(request.entries),
            has_hint_line(request.entries),
        );
        let built = opened.elapsed();
        assert!(!state.strings_mode, "两万行必须走虚拟化");
        assert_eq!(state.keys.len(), total);
        let ruler = Ruler::new();
        let design = ruler.design_rows(has_hint_line(request.entries));
        let template = build_template(
            &request,
            state.strings_mode,
            needs_detail(request.entries),
            design.height,
            design.hint_line,
            &ruler,
        );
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
