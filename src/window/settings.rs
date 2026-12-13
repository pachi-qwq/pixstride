//! 设置窗口：外观和语言 / 浏览习惯 / 默认应用。
//!
//! 形态：全项目只有这一个设置窗口。三个入口（菜单条「设置」、Alt+S、画布入口）在 `src/app.rs`
//! 汇聚成 `WindowAction::OpenSettings` 后调用 [`show`]，不存在第二种窗口或第二种形态。
//!
//! 生效时机：窗口里**没有「确定」按钮**。主题、语言、四个偏好勾选与「到目录首尾时」那三颗单选，
//! 一改动就立刻写盘并自绘本窗口，关掉窗口也不回滚。首尾做法不进 [`SettingsOutcome`]：
//! `src/window/boundary.rs` 每次弹窗前自己 `Preferences::load()`，没有第二个持有者要通知。
//! 返回值只用于告知主控哪些「跨窗口影响」需要落地（主窗口菜单与标题、画布渲染快照，
//! 以及要不要接着开键鼠对话框——两层模态嵌套会把看图本身挡住）。
//!
//! 线程归属：窗口过程、`Surface`、`ResolvedAppearance` 一律只在 UI 线程。默认应用页的归属查询
//! 可能慢（注册表 + shell 解析），放到一次性后台线程执行，结果用 `PostMessageW` 送回对话框；
//! 那条线程只持有窗口句柄的数值副本，不碰任何对话框状态，投递前先判活。
//!
//! 排版：照 Directory Opus 那类设置页的硬规矩排——同类项成组、组有半粗标题、一行一个决定、
//! 说明缩进到它那一行的值列、页脚一条带放实测宽度的按钮，组间只留白不画线（细则见下面的排版段）。
//! 模板只负责建控件——控件类、样式、以及按创建顺序排好的 Tab 环，坐标不当真。真实位置与
//! 尺寸在 `WM_INITDIALOG`（字体应用之后）按三页各自的 DIP 几何表做一次 `SetWindowPos` 落位，
//! 换算只走一次 `px = dip * dpi / 96`（`dpi` 取 `GetDpiForWindow`，取不到按 96），此后不再二次
//! 缩放；窗口高度随页走，每页高度由正文最后一段的下边界推出，不是先定框再把内容吊进去。
//! 字号交给系统消息字体，层级只靠加粗与间距（同 `src/window/info.rs`）。
//!
//! 颜色：本文件不出现任何硬编码色值，取色全部走 `Palette` 角色 + `Surface` 的六类着色消息，
//! 自绘的那条页脚分隔线也一样走 `palette.divider`。高对比度下 `hint == text` 由 `src/theme.rs`
//! 保证，次要说明因此不会靠变灰表达。

use std::ffi::c_void;

use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        BeginPaint, CreateFontIndirectW, CreateSolidBrush, DT_CALCRECT, DT_EDITCONTROL,
        DT_NOPREFIX, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetObjectW,
        GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, PAINTSTRUCT,
        ReleaseDC, SelectObject, SetTextColor,
    },
    UI::{
        Controls::{BST_CHECKED, BST_UNCHECKED},
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON,
            BS_DEFPUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL,
            CBN_SELCHANGE, CBS_DROPDOWNLIST, EndDialog, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
            GetDlgItem, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
            IDCANCEL, IsWindow, LB_ADDSTRING, LB_GETCURSEL, LB_GETITEMHEIGHT, LB_RESETCONTENT,
            LB_SETCURSEL, LBN_DBLCLK, LBN_SELCHANGE, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, MSG,
            PM_REMOVE, PeekMessageW, PostMessageW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOZORDER, SendDlgItemMessageW, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW,
            SetWindowPos, SetWindowTextW, ShowWindow, WM_ACTIVATE, WM_CLOSE, WM_COMMAND,
            WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORMSGBOX,
            WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETFONT, WM_INITDIALOG, WM_PAINT, WM_SETFONT,
            WM_USER, WS_BORDER, WS_GROUP, WS_TABSTOP, WS_VSCROLL,
        },
    },
};

use crate::{
    i18n::{self, TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    settings::{BoundaryMode, Preference, Preferences},
    theme::{self, LanguageChoice, ResolvedAppearance, ThemeMode},
    window::{
        associations::{self, AssociationProbe},
        dialog_template::{BUTTON, COMBOBOX, DialogTemplate, LISTBOX, STATIC},
        surface::{self, Surface},
    },
};

/// 设置窗口关闭后需要落到主窗口的影响。字段为真表示该项在窗口里被改过并且已经写盘。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SettingsOutcome {
    pub(crate) language_changed: bool,
    pub(crate) appearance_changed: bool,
    pub(crate) startup_view_changed: bool,
    pub(crate) nearest_changed: bool,
    /// 用户在设置页点了「键盘和鼠标…」：设置窗口已返回，由主控接着开键鼠对话框，避免两层模态。
    pub(crate) open_input_dialog: bool,
}

/// 同步模态设置窗口。`owner` 是主窗口。窗口内改动立即写盘并立即自绘（无「确定」按钮），
/// 返回时告诉主控哪些跨窗口影响需要落地。
pub(crate) fn show(owner: HWND, preferences: &mut Preferences) -> anyhow::Result<SettingsOutcome> {
    let before = *preferences;
    let mut session = Session::new(owner, preferences);
    let sheet = template();
    // SAFETY: owner 属于当前 UI 线程（在主窗口过程内调用）；session 在同步模态调用返回前一直在栈上，
    // 对话框的整个消息周期不会超出这次调用。
    let result = unsafe {
        sheet.run(
            owner,
            Some(handle),
            LPARAM((&mut session as *mut Session<'_>) as isize),
        )
    };
    // 先把要读的字段取成局部值：`session` 借用了 `*preferences`，把这些读取排在它之后会撞借用检查。
    let open_input_dialog = session.open_input_dialog;
    let language_changed = session.preferences.language != before.language;
    let appearance_changed = session.preferences.theme != before.theme;
    let startup_view_changed = session.preferences.startup_view != before.startup_view;
    let nearest_changed = session.preferences.nearest != before.nearest;
    drop(session);
    // 窗口已经不存在，无论成功还是失败都把焦点交还主窗口，否则键盘焦点会掉进「没有焦点窗口」的空档。
    // SAFETY: owner 由主控在窗口过程里传入，此刻仍然存活。
    let _ = unsafe { SetFocus(Some(owner)) };
    result?;
    Ok(SettingsOutcome {
        language_changed,
        appearance_changed,
        startup_view_changed,
        nearest_changed,
        open_input_dialog,
    })
}

// ---------------------------------------------------------------------------
// 排版：照 Directory Opus 那类设置页的硬规矩排，不靠装饰
//
// 五条规矩贯穿三页：
// 1. 同类项成组，组有半粗标题；组间只靠「留白 + 组标题」分隔，不画线（画线与留白二选一）。
// 2. 一行一个决定：标签列左对齐到正文左边界，控件左边界统一落在值列（`CONTROL_X_DIP`）。
// 3. 说明文字缩进到它所解释那一行的值列起点、跟它贴着，不顶到最左变成孤立段落。
// 4. 页脚是一条带：1px 分隔线加右侧按钮，按钮宽按 `GetTextExtentPoint32W` 实测，不做等宽大方块。
// 5. 没有用途的面板和小字一律删掉；同一句提示只说一处。
//
// 口径：模板只负责「建出控件」——控件类、样式、以及按创建顺序排好的 Tab 环，坐标一律不当真。
// 真实落位在 `WM_INITDIALOG`（字体应用之后）做一次 `SetWindowPos`：三页各有一张 DIP 几何表，
// 换算只发生一次，`px = dip * dpi / 96`，`dpi` 取 `GetDpiForWindow`（取不到按 96）。
// 上一版把像素折成对话框单位（`dlu`）交给模板排版，而对话框单位取决于模板字体的真实基准，
// 168 DPI 下基准与假设的 8 单位/像素不符，整套几何被统一拉伸。那条换算已删除，不留两套口径。
//
// 尺寸跟原生走、排版逻辑跟规矩走：行高用实测字高 + 原生留白，字号一律交给系统消息字体，
// 层级只靠加粗与间距（同 `src/window/info.rs`）；说明折几行、按钮多宽都从窗口真正在用的字体上量。
// ---------------------------------------------------------------------------

/// 外壳宽（DIP）。
const SHEET_WIDTH_DIP: i32 = 630;
/// 左导航宽（DIP）。稿子是 135，但那是 `Appearance & language` 的宽度；本页文案写成
/// `Appearance and language`（实测 139 DIP），照 135 摆会把第一项截成「Appearance and languag」。
/// 导航宽属于「尺寸跟原生走」那一档，这里让文案而不是画布说话，取 150。
const NAV_WIDTH_DIP: i32 = 150;
/// 正文左右内边距。
const CONTENT_PAD_DIP: i32 = 19;
/// 正文上边距（稿子 17px；原生没有自绘标题栏那一行，收到 14）。
const CONTENT_TOP_DIP: i32 = 14;
/// 组与组之间的空档。组间**只**靠这一段留白加上下组的标题分隔，不再画线（画线和留白二选一）。
const BLOCK_DIP: i32 = 8;
/// 行内上下留白：行高 = 实测字高 + 这一档，三页共用同一个数，翻页时行节奏不跳。
const ROW_GAP_DIP: i32 = 9;
/// 标题（页标题与组标题）与它管的第一行之间的留白。比行距小，标题就贴着它那一组。
const HEAD_GAP_DIP: i32 = 6;
/// 说明行下缘与下一行之间的留白（等于行距，说明因此不算「多出来的一段」而是它那一行的延续）。
const NOTE_TAIL_DIP: i32 = ROW_GAP_DIP;
/// 动作按钮下缘与紧随说明之间的留白：说明要贴着它能行动的地方，这里 6 DIP。
const BUTTON_TAIL_DIP: i32 = 6;
/// 正文最后一段到页脚分隔线之间的留白（DIP）。加上说明自带的那档行内留白（9），
/// 文字下缘到分隔线实测 21 DIP 一档——验收要求这段 ≤ 24 DIP，留白常数再大就会超。
const FOOT_TOP_PAD_DIP: i32 = 8;
/// 页脚带高度：分隔线以下放按钮，按钮垂直居中，上下各留一半。
const FOOT_H_DIP: i32 = 46;
/// 原生按钮高与下拉选择行高（DIP）。
const CONTROL_H_DIP: i32 = 24;
/// 值列宽（DIP）。标签列实测最长文案 90（`Display language`）留到 130，其余给值列：
/// 下拉、勾选、说明行、归属表都以这条竖线为左边界，说明折行也就落在 300 DIP 里。
const CONTROL_W_DIP: i32 = 300;
/// 标签列与值列的间隙。
const COL_GAP_DIP: i32 = 12;
/// 同一行里两个控件之间的间隙（DIP）。
const WIDE_GAP_DIP: i32 = 10;
/// 按钮左右各留的内边距，与 Windows 原生按钮同量级（同 `src/window/boundary.rs`）。
const BUTTON_PAD_DIP: i32 = 14;
/// 按钮的最小宽度：文案再短也不缩成小方块（同 `src/window/boundary.rs` 的 64）。
const BUTTON_MIN_DIP: i32 = 64;
/// 勾选框 / 单选圆点连同它前面的留白占掉的宽度（DIP，同 `src/window/boundary.rs` 的 22 一档）。
/// 用它把「自带文案」那一列的起点算准，行宽才不会把文案截掉。
const BULLET_DIP: i32 = 22;
/// 列表边框与行文字之间的内缩（DIP）：列头要跟列表里的行文字对齐，不是跟列表控件的左边对齐。
const LIST_TEXT_INSET_DIP: i32 = 3;
/// 列表行里后缀列的字符数（含补齐用的空格，见 [`row_text`]）。列头的「打开方式」要落在这段之后。
const EXTENSION_COLUMN_CHARS: usize = 9;
/// 列表/下拉边框占掉的那一档（DIP），给滚动条与描边留余量。
const LIST_FRAME_DIP: i32 = 6;
/// 量不到字体时的兜底制式（DIP）：96 DPI 下系统消息字体的常规字高与列表行高。
const FALLBACK_LINE_DIP: i32 = 16;
const FALLBACK_ITEM_DIP: i32 = 18;

/// 正文左边界：导航列之后再加一份内边距。标题（页标题与组标题）贴这条线。
const CONTENT_X_DIP: i32 = NAV_WIDTH_DIP + CONTENT_PAD_DIP;
/// 正文宽度。
const CONTENT_W_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_X_DIP - CONTENT_PAD_DIP;
/// 值列左边界：同页所有行的控件与说明都从这条竖线起（一行一个决定，两列各自成线）。
const CONTROL_X_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_PAD_DIP - CONTROL_W_DIP;
/// 标签列宽度。
const LABEL_W_DIP: i32 = CONTROL_X_DIP - COL_GAP_DIP - CONTENT_X_DIP;
/// 正文右边界。
const RIGHT_EDGE_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_PAD_DIP;

/// 三页各自的高度锚点（DIP）与允许偏差（百分比）。版式按实测字高与实测文案折行推出来，
/// 这三个数是「这一版排到什么」的记录，不是画布上的样稿；用例拿它钉住别把窗口做跑偏。
/// 默认应用页那一档还被 [`template`] 当占位高度用，所以它不带 `cfg(test)`。
#[cfg(test)]
const DESIGN_APPEARANCE_DIP: i32 = 264;
#[cfg(test)]
const DESIGN_BROWSING_DIP: i32 = 462;
const DESIGN_DEFAULTS_DIP: i32 = 565;
#[cfg(test)]
const DESIGN_TOLERANCE: i32 = 12;
#[cfg(test)]
/// 内容底部到页脚分隔线的空白上限（DIP）——验收判据同一条，写进用例免得靠肉眼复查。
const MAX_BOTTOM_GAP_DIP: i32 = 24;

/// 模板阶段的占位矩形：控件先建在左上角同一块小格子里，位置完全交给 [`relayout`]。
/// 这里刻意不给每页真实坐标——模板里的 DLU 取决于模板字体的真实基准，拿它排版就是上一版的坑。
const PLACEHOLDER: [u16; 4] = [0, 0, 80, 24];

/// DIP → 该 DPI 下的像素。全文件唯一的缩放出口：几何表是 DIP，只有经过这里才变成像素。
fn sc(dpi: i32, dip: i32) -> i32 {
    dip * dpi / 96
}

/// 像素 → DIP（向上取整）。实测值折回 DIP 时宁可多让一像素，也不能让整数除法把第 11 行裁掉半行。
fn dip_up(px: i32, dpi: i32) -> i32 {
    (px * 96 + dpi - 1) / dpi
}

/// 窗口 DPI。`GetDpiForWindow` 取不到（回 0）时按 96 算，并以 96 为下限，
/// 与 `src/window/info.rs`、`src/window/choice.rs` 同一口径。
fn window_dpi(dialog: HWND) -> i32 {
    // SAFETY: 只查询本线程已创建窗口的 DPI，不读写窗口内容、不改窗口状态。
    unsafe { GetDpiForWindow(dialog) }.max(96) as i32
}

/// 版式必须从窗口自己身上量的三样东西，量完立刻折成 DIP 交给纯排版函数。
///
/// 为什么不能写死：同一句说明，中文在值列里折一行、英文折两行；按钮按最长文案留宽就会把
/// 「关闭」做成大方块；列头「打开方式」要落在列表里归属文字的起点，那一段又取决于后缀列的
/// 字符宽。这三个数都跟当前语言、当前字体绑定，只有窗口知道。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Probe {
    /// 每条说明在它那一列的宽度里实际折成几行（按控件号查，查不到按一行）。
    notes: Vec<(u16, i32)>,
    /// 每个控件自带文案的单行宽度（DIP，按控件号查，查不到按最小宽度处理）。
    captions: Vec<(u16, i32)>,
    /// 归属列表里「打开方式」那一列的起点，从列表行文字的左边界算起（DIP）。
    owner_indent: i32,
}

impl Probe {
    fn note_lines(&self, id: u16) -> i32 {
        self.notes
            .iter()
            .find(|(probe_id, _)| *probe_id == id)
            .map_or(1, |(_, lines)| *lines)
            .max(1)
    }

    fn caption(&self, id: u16) -> i32 {
        self.captions
            .iter()
            .find(|(probe_id, _)| *probe_id == id)
            .map_or(0, |(_, width)| *width)
            .max(0)
    }
}

/// 一次实测推出的排版制式，全部以 DIP 记。像素只在这里出现一次（量完立刻折回 DIP），
/// 落位时再由 [`sc`] 乘回 DPI，因此不存在第二次缩放。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Metrics {
    /// 正文行高（对话框字体的实测字高）。
    line: i32,
    /// 行距 = 字高 + 行内留白。三页共用这一个数，翻页时行节奏不会跳。
    row: i32,
    /// 列表/下拉的一行高度。
    item: i32,
    /// 归属列表装下全部后缀所需的高度。
    list: i32,
    /// 折行数、文案宽与列位置这些只能现场量的东西。
    probe: Probe,
}

impl Metrics {
    /// 组合框要的窗口高度。实测：闭合时系统把窗口收到选择行那么高（请求 147px → 实际 38px），
    /// 展开高度才跟着请求走（请求 147px → 列表 147px），所以给足 `items` 行不会压到下面的控件。
    fn combo_drop(&self, items: usize) -> i32 {
        items.max(1) as i32 * self.item + LIST_FRAME_DIP
    }

    /// 说明行的高度：实测折行数 × 字高。量不到就按一行给——宁可让下一行躲远一点，也不压字。
    fn note_h(&self, id: u16) -> i32 {
        self.probe.note_lines(id) * self.line
    }

    /// 动作按钮的宽度：实测文案 + 左右内边距，不小于最小宽度，也不超过值列（超了就该改文案）。
    fn button_w(&self, id: u16) -> i32 {
        // 上下限是常数关系（64 < 300），clamp 不会 panic。
        (self.probe.caption(id) + 2 * BUTTON_PAD_DIP).clamp(BUTTON_MIN_DIP, CONTROL_W_DIP)
    }

    /// 勾选行的行宽：圆点/方框连同它前面的留白，再加实测文案，封顶在值列里。
    /// 不给整列宽是为了让点击区贴着文案——值列右侧那一段空白不属于这一行。
    fn option_w(&self, id: u16) -> i32 {
        (BULLET_DIP + self.probe.caption(id) + 2).min(CONTROL_W_DIP)
    }

    /// 「打开方式」列头相对值列的位置。取「后缀列实测宽」与「格式列头宽 + 间隙」里更宽的
    /// 那个，保证列头既不截字也不与第一个列头压格。
    fn owner_x(&self) -> i32 {
        LIST_TEXT_INSET_DIP
            + self
                .probe
                .owner_indent
                .max(self.probe.caption(COL_FORMAT) + 6)
    }
}

/// 把实测到的像素制式折成 DIP 制式。像素只在这一步进布局，折回 DIP 之后只剩整数乘除，
/// 由 [`sc`] 一次乘回 DPI——抽成纯函数是为了让「窗口尺寸 = DIP × dpi / 96」能在没有窗口的情况下验。
///
/// 向上取整（[`dip_up`]）用在这里：字高少让一像素，行文字就被裁；列表少让一像素，
/// 第 11 行就退化成滚动条。
fn metrics_from_px(dpi: i32, line_px: i32, item_px: i32, probe: Probe) -> Metrics {
    let line = if line_px > 0 {
        dip_up(line_px, dpi)
    } else {
        FALLBACK_LINE_DIP
    };
    let item_px = if item_px > 0 {
        item_px
    } else {
        sc(dpi, FALLBACK_ITEM_DIP)
    };
    let rows = crate::image::ASSOCIATION_EXTENSIONS.len() as i32;
    Metrics {
        line,
        row: line + ROW_GAP_DIP,
        item: dip_up(item_px, dpi),
        // 整段一次折算再补边框：逐行取整会把 11 行顶高出一截空白。
        list: dip_up(rows * item_px, dpi) + LIST_FRAME_DIP,
        probe,
    }
}

/// 要实测折行的说明控件。它们全都落在值列（[`CONTROL_X_DIP`]）到正文右边界之间，
/// 所以量高度用的宽度就是 [`CONTROL_W_DIP`]——落位与测量共用这一个数，不会两处各算一套。
const NOTE_IDS: &[u16] = &[
    LANGUAGE_NOTE,
    ACCENT_NOTE,
    NATIVE_NOTE,
    NEAREST_NOTE,
    FILTER_NOTE,
    READONLY_NOTE,
    ASSOC_STATUS,
    EXPLORER_STATUS,
];

/// 要实测单行文案宽的控件：按钮用它定宽，勾选与单选用它定行宽。
const CAPTION_IDS: &[u16] = &[
    CLOSE_ID,
    INPUT_BUTTON,
    CONFIRM_WINDOWS,
    REQUERY,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    FILTER_OTHER,
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    COL_FORMAT,
];

/// 后缀列的补齐结果。列头的「打开方式」要和列表里的归属文字对上一条竖线，
/// 两处用的是这同一个函数，改补齐宽度不会让列头跑偏。
fn extension_column(extension: &str) -> String {
    format!(
        "{:<w$}",
        format!(".{extension}"),
        w = EXTENSION_COLUMN_CHARS
    )
}

/// 量一次排版制式。字高、列表行高、说明折行数、按钮文案宽都从窗口自己的字体和控件上读，
/// 不猜常量：猜错就会在行数明明装得下时多挂一根滚动条，或者把第 11 行裁掉半行。
fn measure_metrics(dialog: HWND) -> Metrics {
    let dpi = window_dpi(dialog);
    let mut line_px = 0;
    let mut item_px = 0;
    let mut notes: Vec<(u16, i32)> = Vec::with_capacity(NOTE_IDS.len());
    let mut captions: Vec<(u16, i32)> = Vec::with_capacity(CAPTION_IDS.len());
    let mut owner_indent = 0;
    // SAFETY: 查询本线程刚创建的对话框的 DC，只读；下面与 `ReleaseDC` 严格配对。
    let dc = unsafe { GetDC(Some(dialog)) };
    if !dc.0.is_null() {
        // 对话框字体由模板的 DS_SETFONT 按本窗口 DPI 放好；这里只借句柄，绝不释放。
        // SAFETY: dialog 属于当前线程，WM_GETFONT 只读字体句柄。
        let font = HFONT(unsafe { SendMessageW(dialog, WM_GETFONT, None, None) }.0 as *mut c_void);
        let probe: Vec<u16> = "Ag".encode_utf16().collect();
        let mut size = SIZE::default();
        // SAFETY: dc 有效，probe 活到调用结束，size 是本函数的可写局部量；字体选入后同处还原。
        let measured = unsafe {
            let previous = SelectObject(dc, HGDIOBJ(font.0));
            let measured = GetTextExtentPoint32W(dc, &probe, &raw mut size);
            SelectObject(dc, previous);
            measured
        };
        // 量失败（返回 FALSE）时 size 是初值，不能当真，交给下面的兜底。
        if measured.as_bool() {
            line_px = size.cy;
        }
        // 字高兜底：折行数按字高除，字高取不到就整段折行判据失真，宁可退到 96 DPI 的常规一档。
        let unit_px = line_px.max(sc(dpi, FALLBACK_LINE_DIP));
        for id in NOTE_IDS {
            let Some(child) = control(dialog, *id) else {
                continue;
            };
            // SAFETY: child 是本对话框的子控件，读的是它自己的标题。
            let text = control_text(child);
            // SAFETY: dc 与 font 的借用只到本次测量结束，缓冲区都是本函数局部量。
            let wrapped = unsafe { wrapped_px(dc, font, &text, sc(dpi, CONTROL_W_DIP)) };
            // 四舍五入到整行：DT_CALCRECT 给的是各行行高之和，与单行字高差一两像素属正常。
            notes.push((*id, ((wrapped + unit_px / 2) / unit_px).max(1)));
        }
        for id in CAPTION_IDS {
            let Some(child) = control(dialog, *id) else {
                continue;
            };
            // SAFETY: 同上，只读控件自己的标题与字宽。
            let width = unsafe { text_px(dc, font, &control_text(child)) };
            if width > 0 {
                captions.push((*id, dip_up(width, dpi)));
            }
        }
        // 后缀列取 11 个后缀里最宽的那个：列表按同一个补齐宽度排版，列头跟着最宽的一行走。
        for extension in crate::image::ASSOCIATION_EXTENSIONS {
            // SAFETY: 只读 DC 与本地字符串，字体选入后同处还原。
            let width = unsafe { text_px(dc, font, &extension_column(extension)) };
            owner_indent = owner_indent.max(width);
        }
        owner_indent = if owner_indent > 0 {
            dip_up(owner_indent, dpi)
        } else {
            0
        };
        // SAFETY: 列表控件由本对话框创建，LB_GETITEMHEIGHT 只读。
        item_px = control(dialog, ASSOC_LIST)
            .map(|list| unsafe { SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None) }.0)
            .unwrap_or(0) as i32;
        // SAFETY: 与上面的 GetDC 配对，此后不再使用该 DC。
        unsafe { ReleaseDC(Some(dialog), dc) };
    }
    metrics_from_px(
        dpi,
        line_px,
        item_px,
        Probe {
            notes,
            captions,
            owner_indent,
        },
    )
}

/// 读控件当前的文本。文案要么是建窗时按当前语言贴上去的，要么由 `refresh_texts` 与状态刷新
/// 重贴，所以「控件上写着什么」就是版式该按什么量的东西——包括点完「添加右键入口」之后那句。
fn control_text(child: HWND) -> String {
    // SAFETY: 只读本线程控件自己的标题文本，缓冲区由本函数持有。
    let length = unsafe { GetWindowTextLengthW(child) }.max(0) as usize;
    if length == 0 {
        return String::new();
    }
    let mut units = vec![0u16; length + 1];
    // SAFETY: units 是本函数局部缓冲，多留一格放结尾 0；written 由返回值给出且再截一次上限。
    let written = unsafe { GetWindowTextW(child, &mut units) }.max(0) as usize;
    String::from_utf16_lossy(&units[..written.min(units.len())])
}

/// 一行文字的像素宽度。量不到（空串、字体句柄无效或调用失败）一律回 0，由调用侧走兜底。
/// 调用方负责传入有效 DC，并保证它只在本次测量期间存在。
unsafe fn text_px(dc: HDC, font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    // SAFETY: dc 由调用方保证有效；units 是本地缓冲；字体选入后在同一作用域换回原对象，
    // 字体句柄本身不属于这里，绝不释放。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let measured = GetTextExtentPoint32W(dc, &units, &raw mut size).as_bool();
        SelectObject(dc, previous);
        if measured { size.cx.max(0) } else { 0 }
    }
}

/// 一段文字按给定宽度折行后的像素高度（`DT_CALCRECT` 只算不画）。
/// `DT_EDITCONTROL` 让换行规则与静态控件一致，量出来的高度才是控件真正会占的高度。
unsafe fn wrapped_px(dc: HDC, font: HFONT, text: &str, width: i32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut bounds = RECT {
        left: 0,
        top: 0,
        right: width.max(1),
        bottom: 0,
    };
    // SAFETY: dc 由调用方保证有效；units 与 bounds 都是本函数局部量；字体选入后同处还原。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        DrawTextW(
            dc,
            &mut units,
            &mut bounds,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(dc, previous);
    }
    bounds.bottom.max(0)
}

/// 一页的落位结果：客户区尺寸 + 每个控件的 DIP 矩形（客户区坐标）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PageLayout {
    width: i32,
    height: i32,
    slots: Vec<(u16, [i32; 4])>,
}

/// 控件在给定行高里垂直居中后的顶部位置。静态文本顶对齐、按钮自带居中，两者都要走这里，
/// 否则同一行里的标签会比控件低半档。
fn center_in(y: i32, row_height: i32, control_height: i32) -> i32 {
    y + (row_height - control_height) / 2
}

/// 正文排版游标：从页顶往下走，每落一个控件就按行制前进一次。
///
/// 页高由游标最后停下的位置推出，不是先定一个数再把内容吊进去——「内容底部离页脚分隔线只剩
/// 一档留白」这件事因此是结构保证，不靠事后调常数。
struct Cursor<'m> {
    m: &'m Metrics,
    y: i32,
    slots: Vec<(u16, [i32; 4])>,
}

impl<'m> Cursor<'m> {
    fn new(m: &'m Metrics) -> Self {
        Self {
            m,
            y: CONTENT_TOP_DIP,
            slots: Vec::new(),
        }
    }

    fn put(&mut self, id: u16, x: i32, y: i32, w: i32, h: i32) {
        self.slots.push((id, [x, y, w, h]));
    }

    /// 页标题与组标题：贴正文左边界，半粗字重，占一行；标题与它管的第一行之间只留 `HEAD_GAP`，
    /// 比行距还小，于是「这条标题管的是下面哪几行」不必画线也看得出来。
    fn heading(&mut self, id: u16) {
        self.put(id, CONTENT_X_DIP, self.y, CONTENT_W_DIP, self.m.line);
        self.y += self.m.line + HEAD_GAP_DIP;
    }

    /// 标签 + 值列控件同一行。整行占一档行高：标签按字高、控件按闭合高度各自垂直居中，
    /// 于是同一行的文字基线与控件中线对得上。`height` 可以大于 `closed`（下拉的展开高度），
    /// 系统会把闭合状态收回到 `closed` 那一档，实测不会压到下一行。
    fn field(&mut self, label: u16, control: u16, closed: i32, height: i32) {
        let row = self.m.row;
        self.put(
            label,
            CONTENT_X_DIP,
            center_in(self.y, row, self.m.line),
            LABEL_W_DIP,
            self.m.line,
        );
        self.put(
            control,
            CONTROL_X_DIP,
            center_in(self.y, row, closed),
            CONTROL_W_DIP,
            height,
        );
        self.y += row;
    }

    /// 勾选行与单选行：方框或圆点落在值列起点，自带文案紧随其后，整行占一档行高。
    /// 行宽按实测文案给——值列右边那段空白不属于这一行，做成整行宽只是看着像个面板。
    fn option(&mut self, id: u16, width: i32) {
        self.put(id, CONTROL_X_DIP, self.y, width, self.m.row);
        self.y += self.m.row;
    }

    /// 单独一行的动作按钮：左边界落在值列，宽度按实测文案给，下缘留一档紧贴说明的空白。
    fn action(&mut self, id: u16, width: i32) {
        self.put(id, CONTROL_X_DIP, self.y, width, CONTROL_H_DIP);
        self.y += CONTROL_H_DIP + BUTTON_TAIL_DIP;
    }

    /// 说明行：缩进到它所解释那一行的值列起点，高度按实测折行数给。下缘留行内留白，
    /// 读起来是那一行的延续，而不是顶到最左的孤立段落。
    fn note(&mut self, id: u16) {
        let height = self.m.note_h(id);
        self.put(id, CONTROL_X_DIP, self.y, CONTROL_W_DIP, height);
        self.y += height + NOTE_TAIL_DIP;
    }

    /// 组与组之间只靠这一档空白分隔，剩下交给下一组的标题。不画线——画线与留白二选一。
    fn gap(&mut self) {
        self.y += BLOCK_DIP;
    }
}

/// 整页布局：先摆当前页的正文，再补常驻的导航列与页脚那条带。
fn page_layout(page: Page, m: &Metrics) -> PageLayout {
    let mut body = match page {
        Page::Appearance => appearance_rows(m),
        Page::Browsing => browsing_rows(m),
        Page::Defaults => defaults_rows(m),
    };
    // 正文走完留一档再放页脚分隔线，分隔线以下整条是页脚带。
    let divider = body.y + FOOT_TOP_PAD_DIP;
    let height = divider + FOOT_H_DIP;
    // 导航列表吃到分隔线为止，不是「三行文本配一屏空白」。
    body.slots.push((NAV_ID, [0, 0, NAV_WIDTH_DIP, divider]));
    // 页脚带右侧的按钮从右往左按实测宽度排，共用同一行、同一条基线。整条带能用的横向空间
    // 就是值列到右边界那一格：挤不下时按比例收窄，但不许越过值列往左跑——那等于加第三条对齐线。
    let button_y = center_in(divider, FOOT_H_DIP, CONTROL_H_DIP);
    let buttons = footer_buttons(page);
    let budget =
        (CONTROL_W_DIP - WIDE_GAP_DIP * (buttons.len() as i32 - 1)) / buttons.len().max(1) as i32;
    let mut right = RIGHT_EDGE_DIP;
    for id in buttons {
        let width = m
            .button_w(*id)
            .clamp(BUTTON_MIN_DIP, budget.max(BUTTON_MIN_DIP));
        right -= width;
        body.slots
            .push((*id, [right, button_y, width, CONTROL_H_DIP]));
        right -= WIDE_GAP_DIP;
    }
    PageLayout {
        width: SHEET_WIDTH_DIP,
        height,
        slots: body.slots,
    }
}

/// 页脚带上的按钮，**从右往左**排：默认动作「关闭」贴右边界。浏览习惯页在它左边再加
/// 「键盘和鼠标…」入口——两者都是动作，不是这一页要做的决定，所以放进页脚而不混进正文的行里。
fn footer_buttons(page: Page) -> &'static [u16] {
    match page {
        Page::Browsing => &[CLOSE_ID, INPUT_BUTTON],
        Page::Appearance | Page::Defaults => &[CLOSE_ID],
    }
}

/// 外观和语言页：页标题 →「应用主题」与「界面语言」并列为头两行（中间不插组标题）→
/// 一条说明写清当前生效的是哪种语言 →「强调色」一组。
/// 原来页尾那句「改动立即生效，不需要点确定」与语言说明讲的是同一件事，收进语言那一处；
/// 强调色原来是「标题 + 两句小字」，现在并成一句：这一页没有能改强调色的控件，说清去向就够。
fn appearance_rows(m: &Metrics) -> Cursor<'_> {
    let mut c = Cursor::new(m);
    c.heading(APPEARANCE_HEADING);
    c.gap();
    c.field(
        THEME_LABEL,
        THEME_COMBO,
        CONTROL_H_DIP,
        m.combo_drop(theme_options().len()),
    );
    c.field(
        LANGUAGE_LABEL,
        LANGUAGE_COMBO,
        CONTROL_H_DIP,
        m.combo_drop(LanguageChoice::VALUES.len()),
    );
    c.note(LANGUAGE_NOTE);
    c.gap();
    c.heading(ACCENT_LABEL);
    c.note(ACCENT_NOTE);
    c
}

/// 浏览习惯页：页标题 → 四个组。原来四颗复选框等距竖排，看不出哪几条是一回事，所以按语义分开：
/// 「打开图片时」管两张取样策略，「窗口」管窗口记忆，「删除文件」管回收站确认，
/// 「到目录首尾时」是三颗单选——选了「直接循环」或「停在这张」以后边界弹窗不再出现，
/// 没有这一组的入口，用户就只能手工编辑 settings.ini 才改得回来。
fn browsing_rows(m: &Metrics) -> Cursor<'_> {
    let mut c = Cursor::new(m);
    c.heading(BROWSING_HEADING);
    c.gap();
    c.heading(GROUP_VIEWING);
    c.option(PREF_NATIVE, m.option_w(PREF_NATIVE));
    c.note(NATIVE_NOTE);
    c.option(PREF_NEAREST, m.option_w(PREF_NEAREST));
    c.note(NEAREST_NOTE);
    c.gap();
    c.heading(GROUP_WINDOW);
    c.option(PREF_REMEMBER, m.option_w(PREF_REMEMBER));
    c.gap();
    c.heading(GROUP_DELETING);
    c.option(PREF_RECYCLE, m.option_w(PREF_RECYCLE));
    c.gap();
    c.heading(GROUP_BOUNDARY);
    for (_, id, _) in BOUNDARY_RADIOS {
        c.option(id, m.option_w(id));
    }
    c
}

/// 默认应用页。这一页只能看不能改：谁是默认程序由 Windows 决定，所以「这里只读」那句贴在
/// 「在 Windows 中确认…」正下方——说明要挨着它能行动的地方，而不是顶在页标题下面说一句泛泛的话。
/// 归属表与资源管理器右键入口是两件不同的事，各自成组；归属表加列头，两列不必让用户猜。
fn defaults_rows(m: &Metrics) -> Cursor<'_> {
    let mut c = Cursor::new(m);
    c.heading(DEFAULTS_HEADING);
    c.gap();
    // 列头：「打开方式」落在列表里归属文字实际开始的那条竖线上（实测后缀列宽推出）。
    let owner_x = m.owner_x();
    c.put(
        COL_FORMAT,
        CONTROL_X_DIP + LIST_TEXT_INSET_DIP,
        c.y,
        (owner_x - LIST_TEXT_INSET_DIP - 6).max(m.line),
        m.line,
    );
    c.put(
        COL_APP,
        CONTROL_X_DIP + owner_x,
        c.y,
        (CONTROL_W_DIP - owner_x).max(m.line),
        m.line,
    );
    c.y += m.line + HEAD_GAP_DIP;
    c.put(ASSOC_LIST, CONTROL_X_DIP, c.y, CONTROL_W_DIP, m.list);
    c.y += m.list + 2;
    c.note(ASSOC_STATUS);
    // 「重新查询」单占一行、左边界落在值列：把按钮甩到行尾就等于给这一页加了第三条对齐线。
    c.action(REQUERY, m.button_w(REQUERY));
    c.option(FILTER_OTHER, m.option_w(FILTER_OTHER));
    c.note(FILTER_NOTE);
    c.gap();
    c.heading(GROUP_CHANGE);
    c.action(CONFIRM_WINDOWS, m.button_w(CONFIRM_WINDOWS));
    c.note(READONLY_NOTE);
    c.gap();
    c.heading(EXPLORER_GROUP);
    // 添加 / 移除是同一个入口的两面，并排放；实测宽度装不进值列那一格时各自换一行，
    // 宁可高一点也不把按钮挤扁或让出值列。
    let add_w = m.button_w(EXPLORER_ADD);
    let remove_w = m.button_w(EXPLORER_REMOVE);
    if add_w + remove_w + WIDE_GAP_DIP <= CONTROL_W_DIP {
        c.put(EXPLORER_ADD, CONTROL_X_DIP, c.y, add_w, CONTROL_H_DIP);
        c.put(
            EXPLORER_REMOVE,
            CONTROL_X_DIP + add_w + WIDE_GAP_DIP,
            c.y,
            remove_w,
            CONTROL_H_DIP,
        );
        c.y += CONTROL_H_DIP + BUTTON_TAIL_DIP;
    } else {
        c.action(EXPLORER_ADD, add_w);
        c.action(EXPLORER_REMOVE, remove_w);
    }
    c.note(EXPLORER_STATUS);
    c
}

/// 尾部省略号（`SS_ENDELLIPSIS`）。windows 0.62 把它与其余 `SS_*` 放在
/// `Win32::System::SystemServices::STATIC_STYLES` 里，而该 feature 没在本项目开启、Cargo.toml
/// 又不许动，所以按 winuser.h 的常量就地定义（与 crate 内 `STATIC_STYLES(16384u32)` 同值）。
/// 用法同 `src/window/choice.rs` 的 `SS_CENTER`。
const SS_ENDELLIPSIS: u32 = 0x4000;

const NAV_ID: u16 = 100;
const CLOSE_ID: u16 = 101;

// 控件号按页分段：外观 110 起、浏览 120 起、默认应用 140 起。120 那一段被浏览页新加的组标题、
// 说明行与三颗单选填满，所以默认应用页整段挪到 140——132/133/134 这三号是「到目录首尾时」的
// 三颗单选，取证脚本 tools/bnd-pref.ps1 也按这三个号读 `BM_GETCHECK`，别随手改。
const APPEARANCE_HEADING: u16 = 110;
const THEME_LABEL: u16 = 111;
const THEME_COMBO: u16 = 112;
const LANGUAGE_LABEL: u16 = 113;
const LANGUAGE_COMBO: u16 = 114;
/// 「当前：简体中文。这里的改动立即生效，不用点确定。」——运行期按真正生效的语言填。
const LANGUAGE_NOTE: u16 = 115;
/// 「强调色」这一组的组标题（这一页没有改强调色的控件，说清它取自哪里就够）。
const ACCENT_LABEL: u16 = 116;
const ACCENT_NOTE: u16 = 117;

const BROWSING_HEADING: u16 = 120;
const PREF_REMEMBER: u16 = 121;
const PREF_NATIVE: u16 = 122;
const PREF_NEAREST: u16 = 123;
const PREF_RECYCLE: u16 = 124;
const INPUT_BUTTON: u16 = 125;
const GROUP_VIEWING: u16 = 126;
const GROUP_WINDOW: u16 = 127;
const GROUP_DELETING: u16 = 128;
const GROUP_BOUNDARY: u16 = 129;
const NATIVE_NOTE: u16 = 130;
const NEAREST_NOTE: u16 = 131;
const BND_ASK: u16 = 132;
const BND_WRAP: u16 = 133;
const BND_STAY: u16 = 134;

const DEFAULTS_HEADING: u16 = 140;
const ASSOC_LIST: u16 = 141;
const ASSOC_STATUS: u16 = 142;
const FILTER_OTHER: u16 = 143;
const FILTER_NOTE: u16 = 144;
const CONFIRM_WINDOWS: u16 = 145;
const READONLY_NOTE: u16 = 146;
const REQUERY: u16 = 147;
const GROUP_CHANGE: u16 = 148;
const EXPLORER_GROUP: u16 = 149;
const EXPLORER_ADD: u16 = 150;
const EXPLORER_REMOVE: u16 = 151;
const EXPLORER_STATUS: u16 = 152;
const COL_FORMAT: u16 = 153;
const COL_APP: u16 = 154;

// `WM_COMMAND` 的通知码在 windows 0.62 里是 `u32` 常量，而这里匹配的是 `u16`，
// 先落成同类型常量才能用在模式位上（模式位不接受表达式）。
const CLICKED: u16 = BN_CLICKED as u16;
const SELECTION_CHANGED: u16 = CBN_SELCHANGE as u16;
const LIST_CHANGED: u16 = LBN_SELCHANGE as u16;
/// 导航列表的双击通知。它与 `LBN_SELCHANGE` 走同一条换页判断：用户点同一行时列表不再送
/// `LBN_SELCHANGE`（选中没变），双击是唯一的补救入口。
const LIST_DBLCLK: u16 = LBN_DBLCLK as u16;
/// 按 Esc 时对话框管理器送来的伪按钮号。
const CANCEL_COMMAND: u16 = IDCANCEL.0 as u16;

/// 后台查询结果送回对话框的消息。载荷是 `Box<Vec<AssociationProbe>>` 的裸指针，
/// 接收方（或对话框析构时的清队）负责收回所有权——两条路只有一条会拿到它。
const WM_PROBE_DONE: u32 = WM_USER + 0x51;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Appearance,
    Browsing,
    Defaults,
}

/// 导航项顺序即页面顺序，同时也是列表下标与 `LB_SETCURSEL` 的含义。
const PAGES: &[Page; 3] = &[Page::Appearance, Page::Browsing, Page::Defaults];

const PAGE_TITLES: &[TextKey; 3] = &[
    TextKey::SettingsPageAppearance,
    TextKey::SettingsPageBrowsing,
    TextKey::SettingsPageDefaults,
];

/// 列表下标 → 页面。越界（列表被填进了多余的行，或外部只改了选中）给 `None`，
/// 由 [`nav_outcome`] 决定把选中收回当前页，而不是让「界面 A 页 / 列表 B 行」并存。
fn page_for_selection(index: usize) -> Option<Page> {
    PAGES.get(index).copied()
}

/// 页面 → 列表下标，即 `LB_SETCURSEL` 的参数。`PAGES` 的顺序就是导航项顺序，两者同源。
fn selection_for_page(page: Page) -> usize {
    PAGES
        .iter()
        .position(|&candidate| candidate == page)
        .unwrap_or(0)
}

/// 收到导航通知之后应当发生的状态迁移。抽成纯函数是为了能在单测里直接喂下标，
/// 不必开真窗口去验证「选中第 3 项 → 当前页是默认应用」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavOutcome {
    /// 下标可用且指向别的页：换到那一页。
    Switch(Page),
    /// 下标就是当前页：什么都不做（避免多余的重绘与重复查询）。
    Stay,
    /// 下标不可用：把列表选中收回当前页，界面与选中重新对齐。
    Resync,
}

/// `selected` 是从导航列表读回的 `LB_GETCURSEL`（读失败为 `None`）。
fn nav_outcome(selected: Option<usize>, current: Page) -> NavOutcome {
    match selected.and_then(page_for_selection) {
        Some(page) if page != current => NavOutcome::Switch(page),
        Some(_) => NavOutcome::Stay,
        None => NavOutcome::Resync,
    }
}

/// 每页要显示/隐藏的控件。切页只改可见性：控件不销毁重建，切换语言时同一批控件改文本即可。
/// 这里列的顺序就是版式从上到下的顺序（`every_page_control_is_placed_in_order` 钉住这一点），
/// 加一颗控件却忘了排版，或者反过来排了版没列进来（翻页时藏不掉），都会当场红。
const APPEARANCE_CONTROLS: &[u16] = &[
    APPEARANCE_HEADING,
    THEME_LABEL,
    THEME_COMBO,
    LANGUAGE_LABEL,
    LANGUAGE_COMBO,
    LANGUAGE_NOTE,
    ACCENT_LABEL,
    ACCENT_NOTE,
];
const BROWSING_CONTROLS: &[u16] = &[
    BROWSING_HEADING,
    GROUP_VIEWING,
    PREF_NATIVE,
    NATIVE_NOTE,
    PREF_NEAREST,
    NEAREST_NOTE,
    GROUP_WINDOW,
    PREF_REMEMBER,
    GROUP_DELETING,
    PREF_RECYCLE,
    GROUP_BOUNDARY,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    INPUT_BUTTON,
];
const DEFAULTS_CONTROLS: &[u16] = &[
    DEFAULTS_HEADING,
    COL_FORMAT,
    COL_APP,
    ASSOC_LIST,
    ASSOC_STATUS,
    REQUERY,
    FILTER_OTHER,
    FILTER_NOTE,
    GROUP_CHANGE,
    CONFIRM_WINDOWS,
    READONLY_NOTE,
    EXPLORER_GROUP,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    EXPLORER_STATUS,
];

/// 次要说明：只换 `hint` 色，不换字号。高对比度下 `hint` 等于正文色，由 `src/theme.rs` 保证，
/// 所以次要信息永远不会靠「变灰」这一条腿说话。列头也走这一档：它是标签，不是内容。
const HINT_IDS: &[u16] = &[
    LANGUAGE_NOTE,
    ACCENT_NOTE,
    NATIVE_NOTE,
    NEAREST_NOTE,
    FILTER_NOTE,
    READONLY_NOTE,
    ASSOC_STATUS,
    EXPLORER_STATUS,
    COL_FORMAT,
    COL_APP,
];
/// 标题：与正文同族同字号，只把字重提到半粗。层级靠加粗与间距，不靠第二套字号。
const HEADING_IDS: &[u16] = &[
    APPEARANCE_HEADING,
    BROWSING_HEADING,
    DEFAULTS_HEADING,
    GROUP_VIEWING,
    GROUP_WINDOW,
    GROUP_DELETING,
    GROUP_BOUNDARY,
    GROUP_CHANGE,
    EXPLORER_GROUP,
    ACCENT_LABEL,
];

/// 需要贴深浅子主题的通用控件（列表、下拉、按钮）；纯文本静态控件不吃主题。
const THEMED_CONTROL_IDS: &[u16] = &[
    NAV_ID,
    CLOSE_ID,
    THEME_COMBO,
    LANGUAGE_COMBO,
    // 四颗浏览页复选框以前不在这里，深色档下它们的文字是 uxtheme 按浅色画的深灰，
    // 压在深色对话框底上几乎读不出来（用户实拍）。`SetWindowTheme` 管得住 BUTTON 的
    // 字色；`WM_CTLCOLORBTN` 改不了主题画的字，加那条属于假修。新加的三颗单选同理。
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    INPUT_BUTTON,
    ASSOC_LIST,
    FILTER_OTHER,
    CONFIRM_WINDOWS,
    REQUERY,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
];

fn page_controls(page: Page) -> &'static [u16] {
    match page {
        Page::Appearance => APPEARANCE_CONTROLS,
        Page::Browsing => BROWSING_CONTROLS,
        Page::Defaults => DEFAULTS_CONTROLS,
    }
}

/// 主题下拉的四项。顺序直接由 `ThemeMode::VALUES` 推出——那一列就是写进 settings.ini 的键，
/// 在下拉里换序等于把用户已存的键读成另一档，所以这里不给独立排序的机会。
fn theme_options() -> [(ThemeMode, TextKey); ThemeMode::VALUES.len()] {
    let mut options = [(ThemeMode::System, TextKey::SettingsThemeSystem); ThemeMode::VALUES.len()];
    for (index, (mode, _)) in ThemeMode::VALUES.iter().enumerate() {
        options[index] = (*mode, theme_label(*mode));
    }
    options
}

fn theme_label(mode: ThemeMode) -> TextKey {
    match mode {
        ThemeMode::System => TextKey::SettingsThemeSystem,
        ThemeMode::Light => TextKey::SettingsThemeLight,
        ThemeMode::Dark => TextKey::SettingsThemeDark,
        ThemeMode::HighContrast => TextKey::SettingsThemeContrast,
    }
}

fn language_label(choice: LanguageChoice) -> TextKey {
    match choice {
        LanguageChoice::System => TextKey::SettingsLanguageSystem,
        LanguageChoice::ZhCn => TextKey::SettingsLanguageZh,
        LanguageChoice::En => TextKey::SettingsLanguageEn,
    }
}

/// 浏览习惯页的四行，按组排：打开图片时（原始像素、最近邻）→ 窗口 → 删除文件。
/// 第 3 列是对应的控件号，勾一下就直接走 `Preferences::toggle` 落盘；分组顺序由
/// [`browsing_rows`] 落位，这两处的组序由 `preferences_groups_match_the_layout` 钉在一起。
const PREFERENCES: [(Preference, TextKey, u16); 4] = [
    (
        Preference::NativePixels,
        TextKey::SettingsStartupNative,
        PREF_NATIVE,
    ),
    (
        Preference::Nearest,
        TextKey::SettingsDefaultNearest,
        PREF_NEAREST,
    ),
    (
        Preference::RememberWindow,
        TextKey::SettingsRememberWindow,
        PREF_REMEMBER,
    ),
    (
        Preference::ConfirmRecycle,
        TextKey::SettingsConfirmRecycle,
        PREF_RECYCLE,
    ),
];

/// 「到目录首尾时」的三颗单选：落盘档 ↔ 控件号 ↔ 文案键。
///
/// 档序照 `BoundaryMode::VALUES`，也就是 `settings.ini` 里 `boundary` 的键序 `ask|wrap|stay`——
/// 换序等于把用户存好的档读成另一档，由 `boundary_radios_match_the_persisted_modes` 钉住。
/// 第三列**必须与 `src/window/boundary.rs` 里那三颗单选用的是同一批 `TextKey`**：同一个意图
/// 在两处只留一份说法，改弹窗的措辞这里自动跟着走；另写一句就会让那条用例当场变红。
const BOUNDARY_RADIOS: [(BoundaryMode, u16, TextKey); 3] = [
    (BoundaryMode::Ask, BND_ASK, TextKey::BoundaryAskRadio),
    (BoundaryMode::Wrap, BND_WRAP, TextKey::BoundaryWrapRadio),
    (BoundaryMode::Stay, BND_STAY, TextKey::BoundaryStayRadio),
];

/// 一颗单选在当前偏好下该不该勾上。三颗共用这一条判据，所以「恒有且仅有一颗勾着」由
/// [`BOUNDARY_RADIOS`] 与 `BoundaryMode` 的一一对应保证，不在三处各写一遍比较。
fn radio_checked(mode: BoundaryMode, current: BoundaryMode) -> bool {
    mode == current
}

/// 界面上正在生效的语言名。说明行要说的是「现在到底是哪套文案在跑」，所以取运行期真正生效的
/// locale，而不是下拉里那个配置键——选「跟随系统」时键是 `system`，生效的却是简体中文。
fn effective_language_name() -> &'static str {
    let choice = match i18n::current_locale() {
        i18n::Locale::ZhCn => LanguageChoice::ZhCn,
        i18n::Locale::En => LanguageChoice::En,
    };
    t(language_label(choice))
}

/// 搭控件。**创建顺序就是 Z 序与 Tab 序**，因此这里的排列就是 §7.4 的 Tab 环：
/// 关闭 → 导航 → 外观页 → 浏览页 → 默认应用页（隐藏的其他页控件不进环）。这段顺序不许动。
///
/// 矩形全部是 [`PLACEHOLDER`]：模板只负责建出控件（类、样式、Tab 序），真实位置与尺寸由
/// [`relayout`] 在 `WM_INITDIALOG` 里按 DIP 表用 `SetWindowPos` 落一次。
fn template() -> DialogTemplate {
    let dip = |value: i32| u16::try_from(value).unwrap_or(u16::MAX);
    let mut sheet = DialogTemplate::new(
        t(TextKey::SettingsTitle),
        dip(SHEET_WIDTH_DIP),
        dip(DESIGN_DEFAULTS_DIP),
    );
    // 页脚「关闭」最先创建才落在 Tab 环第一位；Esc 由对话框管理器送 CANCEL_COMMAND。
    sheet.add(
        BUTTON,
        CLOSE_ID,
        t(TextKey::DialogClose),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    sheet.add(
        LISTBOX,
        NAV_ID,
        "",
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_BORDER.0 | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
    );

    // 外观和语言：页标题 →「应用主题」「界面语言」并列为头两行 → 一条说明写清当前生效的语言
    // →「强调色」一组。说明行都不加 `SS_ENDELLIPSIS`：值列装不下时让它折行，折几行由实测给出。
    sheet.add(
        STATIC,
        APPEARANCE_HEADING,
        t(TextKey::SettingsPageAppearance),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        THEME_LABEL,
        p(PageKey::SettingsAppTheme),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        COMBOBOX,
        THEME_COMBO,
        "",
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
    );
    sheet.add(
        STATIC,
        LANGUAGE_LABEL,
        p(PageKey::SettingsDisplayLanguage),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        COMBOBOX,
        LANGUAGE_COMBO,
        "",
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
    );
    // 这句里的语言名取运行期真正生效的那一套，不是配置键（选「跟随系统」时键是 `system`）。
    sheet.add(
        STATIC,
        LANGUAGE_NOTE,
        &formatted(
            PageKey::SettingsLanguageCurrent,
            &[effective_language_name()],
        ),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ACCENT_LABEL,
        t(TextKey::SettingsAccent),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ACCENT_NOTE,
        p(PageKey::SettingsAccentFromWindows),
        PLACEHOLDER,
        0,
    );

    // 浏览习惯：四个组，每组一个半粗标题，组内一行一个决定。
    sheet.add(
        STATIC,
        BROWSING_HEADING,
        t(TextKey::SettingsPageBrowsing),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        GROUP_VIEWING,
        p(PageKey::SettingsGroupViewing),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        PREF_NATIVE,
        t(TextKey::SettingsStartupNative),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
    );
    sheet.add(
        STATIC,
        NATIVE_NOTE,
        p(PageKey::SettingsNativeHint),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        PREF_NEAREST,
        t(TextKey::SettingsDefaultNearest),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
    );
    sheet.add(
        STATIC,
        NEAREST_NOTE,
        p(PageKey::SettingsNearestHint),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        GROUP_WINDOW,
        p(PageKey::SettingsGroupWindow),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        PREF_REMEMBER,
        t(TextKey::SettingsRememberWindow),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
    );
    sheet.add(
        STATIC,
        GROUP_DELETING,
        p(PageKey::SettingsGroupDeleting),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        PREF_RECYCLE,
        t(TextKey::SettingsConfirmRecycle),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
    );
    // 「到目录首尾时」自成一组：三颗 `BS_AUTORADIOBUTTON` 对应 `boundary` 的三档。
    // 首颗开 `WS_GROUP` 起组，紧接其后创建的 `INPUT_BUTTON` 也开 `WS_GROUP` 收口
    // （数组顺序 = 创建顺序 = Z 序），于是这一组不会与上下任何一组串成一个组。
    sheet.add(
        STATIC,
        GROUP_BOUNDARY,
        p(PageKey::SettingsGroupBoundary),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        BND_ASK,
        t(TextKey::BoundaryAskRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32 | WS_GROUP.0,
    );
    sheet.add(
        BUTTON,
        BND_WRAP,
        t(TextKey::BoundaryWrapRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32,
    );
    sheet.add(
        BUTTON,
        BND_STAY,
        t(TextKey::BoundaryStayRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32,
    );
    // `WS_GROUP` 在这里的作用是给上面那三颗单选收口，与它自己是不是分组控件无关。
    sheet.add(
        BUTTON,
        INPUT_BUTTON,
        t(TextKey::SettingsInputButton),
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_GROUP.0,
    );

    // 默认应用：列头 + 归属表 + 筛选（各带一句说明）+ 两个组。标题下面那句泛泛说明删掉了，
    // 「这里只读」改贴在「在 Windows 中确认…」正下方——说明要挨着它能行动的地方。
    sheet.add(
        STATIC,
        DEFAULTS_HEADING,
        p(PageKey::SettingsDefaultsHeading),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        COL_FORMAT,
        p(PageKey::SettingsColumnFormat),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        COL_APP,
        p(PageKey::SettingsColumnApp),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        LISTBOX,
        ASSOC_LIST,
        "",
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_BORDER.0 | WS_VSCROLL.0 | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
    );
    // 状态行只有一格宽，长错误摘要用省略号收口，别把字硬生生切掉半截。
    sheet.add(STATIC, ASSOC_STATUS, "", PLACEHOLDER, SS_ENDELLIPSIS);
    sheet.add(
        BUTTON,
        FILTER_OTHER,
        p(PageKey::SettingsFilterOther),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
    );
    sheet.add(
        STATIC,
        FILTER_NOTE,
        p(PageKey::SettingsFilterHint),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        REQUERY,
        t(TextKey::SettingsAssociationRefresh),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    sheet.add(
        STATIC,
        GROUP_CHANGE,
        p(PageKey::SettingsGroupChangeDefault),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        CONFIRM_WINDOWS,
        p(PageKey::SettingsConfirmInWindows),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    sheet.add(
        STATIC,
        READONLY_NOTE,
        p(PageKey::SettingsReadOnlyHint),
        PLACEHOLDER,
        0,
    );
    // 资源管理器右键入口单独成组：登记右键命令和「谁是默认应用」是两件事。
    sheet.add(
        STATIC,
        EXPLORER_GROUP,
        t(TextKey::SettingsExplorerEntry),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        BUTTON,
        EXPLORER_ADD,
        t(TextKey::SettingsExplorerAdd),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    sheet.add(
        BUTTON,
        EXPLORER_REMOVE,
        t(TextKey::SettingsExplorerRemove),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    // 建窗口时就把初值填上：这句说明「这个入口是干什么的」，空着会让整组读不通。
    sheet.add(
        STATIC,
        EXPLORER_STATUS,
        p(PageKey::SettingsExplorerNote),
        PLACEHOLDER,
        SS_ENDELLIPSIS,
    );
    sheet
}

// ---------------------------------------------------------------------------
// 归属三态（纯逻辑：单元测试直接喂字符串，既不需要窗口也不需要注册表）
// ---------------------------------------------------------------------------

/// 一个后缀当前的归属。三态之外没有第四种取值：读不到就是未知，绝不猜。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OwnerState {
    /// 归属本应用（ProgID 与登记的 `Pixstride.Image` 一致）。
    Pixstride,
    /// 归属其他程序。`friendly` 是系统给的友好名（如「照片」/`Photos`），`prog_id` 是兜底事实。
    Other {
        friendly: Option<String>,
        prog_id: Option<String>,
    },
    /// 查询失败或什么都读不到。
    Unknown,
}

/// 一个后缀在界面上的一行。
#[derive(Clone, Debug, PartialEq, Eq)]
struct AssociationRow {
    extension: &'static str,
    state: OwnerState,
}

/// 三态判定。输入是原始事实（ProgID、友好名、是否读失败），输出是界面状态。
///
/// 判据顺序是有意为之：
/// 1. `read_failed` 一票否决——读坏的后缀显示成任何具体应用都是撒谎，只能未知；
/// 2. ProgID 命中登记的 `Pixstride.Image` 才算本应用，空 ProgID 不算（空值等于没登记）；
/// 3. 其余都算「其他应用」，界面优先显示友好名，没有友好名才退到 ProgID。
fn classify(prog_id: Option<&str>, friendly: Option<&str>, read_failed: bool) -> OwnerState {
    let prog_id = prog_id.map(str::trim).filter(|value| !value.is_empty());
    let friendly = friendly.map(str::trim).filter(|value| !value.is_empty());
    if read_failed {
        return OwnerState::Unknown;
    }
    if prog_id.is_some_and(|value| value.eq_ignore_ascii_case(associations::PROG_ID)) {
        return OwnerState::Pixstride;
    }
    if friendly.is_some() || prog_id.is_some() {
        return OwnerState::Other {
            friendly: friendly.map(str::to_owned),
            prog_id: prog_id.map(str::to_owned),
        };
    }
    OwnerState::Unknown
}

/// 把后台查询的原始事实转成界面行。行数等于探针数——一一对应由 `probe_all` 与
/// `ASSOCIATION_EXTENSIONS` 保证，这里既不补齐也不丢弃。
fn rows_from_probes(probes: &[AssociationProbe]) -> Vec<AssociationRow> {
    probes
        .iter()
        .map(|probe| AssociationRow {
            extension: probe.extension,
            state: classify(
                probe.prog_id.as_deref(),
                probe.friendly_app.as_deref(),
                probe.read_failed,
            ),
        })
        .collect()
}

/// 还没查到结果时的初始状态：全部未知。这是「不得猜」的落点，也是查询出错时的驻留状态。
fn unknown_rows() -> Vec<AssociationRow> {
    crate::image::ASSOCIATION_EXTENSIONS
        .iter()
        .copied()
        .map(|extension| AssociationRow {
            extension,
            state: OwnerState::Unknown,
        })
        .collect()
}

/// 「仅看其他或未知」= 滤掉归属 Pixstride 的行；不过滤时原样给出。
fn visible_rows(rows: &[AssociationRow], only_other_or_unknown: bool) -> Vec<&AssociationRow> {
    rows.iter()
        .filter(|row| !only_other_or_unknown || !matches!(row.state, OwnerState::Pixstride))
        .collect()
}

/// 一行的显示文本：定宽的后缀列 + 归属。归属文字全部来自文案表或系统给的友好名。
fn row_text(row: &AssociationRow) -> String {
    let owner = match &row.state {
        OwnerState::Pixstride => t(TextKey::SettingsAssociationUs).to_owned(),
        OwnerState::Unknown => t(TextKey::SettingsAssociationUnknown).to_owned(),
        OwnerState::Other { friendly, prog_id } => friendly
            .clone()
            .or_else(|| prog_id.clone())
            .unwrap_or_else(|| t(TextKey::SettingsAssociationOther).to_owned()),
    };
    // 后缀列固定宽度，11 行的归属才成列；用于对齐的空格不属于文案内容。列头「打开方式」按
    // 同一条补齐规则量出来（见 [`extension_column`]），改这里不会让列头跑偏。
    format!("{}{owner}", extension_column(row.extension))
}

/// 真正交给 `LB_ADDSTRING` 的那批行文本，顺序就是列表行序。
/// 归属列表必须与 `ASSOCIATION_EXTENSIONS` 一一对应：不过滤时这里是唯一的行数出处，
/// 单测直接断言它的长度，任何「少两行」在这里就会红。
fn association_lines(rows: &[AssociationRow], only_other_or_unknown: bool) -> Vec<String> {
    visible_rows(rows, only_other_or_unknown)
        .into_iter()
        .map(row_text)
        .collect()
}

// ---------------------------------------------------------------------------
// 资源管理器右键入口的状态（只记语义，文本按当前语言现取）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExplorerFeedback {
    /// 什么都没做过，只解释这个入口是干什么的。
    Note,
    Added,
    Removed,
    /// 操作出错时的摘要。它不是文案键，所以自带一份字符串。
    Message(String),
}

/// 资源管理器入口的操作结果转成界面一行。失败时直接给错误摘要——`associations` 的报错本身
/// 就是完整中文句子（含「某个后缀上的同名入口属于其他程序，未改动它」这类 §8 情形），
/// 再套一层文案反而会把真正的原因挤掉。
fn explorer_feedback(outcome: anyhow::Result<()>, adding: bool) -> ExplorerFeedback {
    match outcome {
        Ok(()) => {
            if adding {
                ExplorerFeedback::Added
            } else {
                ExplorerFeedback::Removed
            }
        }
        Err(error) => ExplorerFeedback::Message(error.root_cause().to_string()),
    }
}

impl ExplorerFeedback {
    fn text(&self) -> String {
        match self {
            Self::Note => p(PageKey::SettingsExplorerNote).to_owned(),
            Self::Added => p(PageKey::SettingsExplorerAdded).to_owned(),
            Self::Removed => p(PageKey::SettingsExplorerRemoved).to_owned(),
            // 同名入口属于别的程序时，`associations` 的报错里点明了后缀，这里保留摘要原文。
            Self::Message(message) => message.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// 窗口状态与消息处理
// ---------------------------------------------------------------------------

struct Session<'a> {
    /// 主窗口：首帧落位时按它居中（模板的 `DS_CENTER` 是按整块工作区摆的，尺寸一改就会偏）。
    owner: HWND,
    preferences: &'a mut Preferences,
    page: Page,
    appearance: ResolvedAppearance,
    surface: Surface,
    rows: Vec<AssociationRow>,
    /// 后台查询在途标记。为真时不再起第二条线程，「重新查询」也直接吞掉。
    probing: bool,
    only_other_or_unknown: bool,
    explorer: ExplorerFeedback,
    open_input_dialog: bool,
    heading_font: HFONT,
    /// 是否已经落过一次位。首帧要按主窗口居中，之后翻页只改尺寸、保留用户拖过去的位置。
    placed: bool,
    /// 页脚分隔线在客户区里的位置与粗细（像素），由 [`relayout`] 记下，`WM_PAINT` 照着画。
    /// 没落位之前是 `None`——那一帧还没有版式可依据，宁可不画也不画在错的地方。
    divider: Option<(i32, i32)>,
}

impl<'a> Session<'a> {
    fn new(owner: HWND, preferences: &'a mut Preferences) -> Self {
        // 外观要在 `preferences` 移进结构体之前读，否则结构体字面量里就出现「先借走再读」。
        let appearance = ResolvedAppearance::current(preferences.theme);
        // `src/window/boundary.rs` 改这一档时用的是它自己 load 出来的副本，主控手里的
        // `preferences` 可能还停在旧值。开窗时先按盘上的值对齐一次：否则用户在设置里点回
        // 「还问我」会因为内存值已经等于目标档而跳过写盘，正好落在「改得出去、回不来」那个坑上。
        let on_disk = Preferences::load().boundary;
        if preferences.boundary != on_disk {
            preferences.boundary = on_disk;
        }
        Self {
            owner,
            preferences,
            page: Page::Appearance,
            appearance,
            surface: Surface::new(),
            rows: unknown_rows(),
            probing: false,
            only_other_or_unknown: false,
            explorer: ExplorerFeedback::Note,
            open_input_dialog: false,
            heading_font: HFONT::default(),
            placed: false,
            divider: None,
        }
    }
}

unsafe extern "system" fn handle(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        // SAFETY: 模态初始化参数指向 show 栈上的 Session，模态调用返回前一直有效。
        unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
        // SAFETY: 上一行刚把同一个指针装进窗口槽位，Session 仍归 show 的栈帧所有。
        let session = unsafe { &mut *(lparam.0 as *mut Session<'_>) };
        initialize(dialog, session);
        return 1;
    }
    // SAFETY: 槽位在 WM_INITDIALOG 由本回调安装，模态调用未返回前 Session 仍在 show 的栈帧上。
    let state = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *mut Session<'_>;
    if state.is_null() {
        return 0;
    }
    // 后台查询线程只发这一条消息，载荷是它自己 `Box::into_raw` 出来的 Vec。
    if message == WM_PROBE_DONE {
        // SAFETY: 指针来自本文件的 `Box::into_raw`，每条消息只被取走一次；窗口若已在析构，
        // WM_DESTROY 的清队会先回收它，两条路互斥。
        let probes = *unsafe { Box::from_raw(lparam.0 as *mut Vec<AssociationProbe>) };
        // SAFETY: 消息在创建该窗口的线程派发，Session 仍归 show 的栈帧所有。
        let session = unsafe { &mut *state };
        session.probing = false;
        // 线程一个结果都没交回来（意外退出或被中止）时退回全未知，而不是把列表清空装作查过了。
        session.rows = if probes.is_empty() {
            unknown_rows()
        } else {
            rows_from_probes(&probes)
        };
        refresh_association_view(dialog, session);
        return 1;
    }
    match message {
        // 六类着色消息一律先问 Surface；漏一类就是深色外观下的一块白。
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT
        | WM_CTLCOLORBTN | WM_CTLCOLORMSGBOX => {
            // SAFETY: 见上，槽位由本回调安装。
            let session = unsafe { &mut *state };
            let Some(answer) =
                session
                    .surface
                    .paint_message(message, wparam, &session.appearance.palette)
            else {
                return 0;
            };
            if message == WM_CTLCOLORSTATIC && is_hint_control(lparam) {
                // 次要说明换成 `hint`：浅/深两档确有淡化，高对比度下 `hint == text` 因此不会变灰。
                // SAFETY: wparam 是系统随本条消息交来的 DC，只在本条消息处理期间使用。
                unsafe {
                    SetTextColor(
                        HDC(wparam.0 as *mut _),
                        COLORREF(session.appearance.palette.hint.to_colorref()),
                    );
                }
            }
            answer.0
        }
        WM_PAINT => {
            // 页脚那条带只自绘一样东西：分隔线。1px（高对比度 2px），取 `palette.divider`，
            // 落点由 `relayout` 记下。它正好在导航列与正文的下边界、又在页脚控件的上边界之外，
            // 所以不压任何子窗口——不必为这条线改窗口样式。
            // SAFETY: 槽位由本回调安装，Session 仍归 show 的栈帧所有；这里只读。
            let session = unsafe { &*state };
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: dialog 属于当前线程；paint 是本函数局部量；BeginPaint 与 EndPaint 成对。
            let dc = unsafe { BeginPaint(dialog, &mut paint) };
            if let Some((top, thickness)) = session.divider {
                let mut bounds = RECT::default();
                // SAFETY: bounds 是本函数可写局部量，只查询客户区尺寸。
                if unsafe { GetClientRect(dialog, &mut bounds) }.is_ok() {
                    let rule = RECT {
                        left: 0,
                        top,
                        right: bounds.right,
                        bottom: top + thickness,
                    };
                    // SAFETY: dc 只在本条绘制消息内使用；画刷由这一行创建、从未选入任何 DC，
                    // 填完立刻删除，失败时是 NULL 句柄，`FillRect` 按「不填」处理。
                    unsafe {
                        let brush = CreateSolidBrush(COLORREF(
                            session.appearance.palette.divider.to_colorref(),
                        ));
                        let _ = FillRect(dc, &rule, brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                }
            }
            // SAFETY: 与上面的 BeginPaint 配对，此后不再使用该 DC。
            let _ = unsafe { EndPaint(dialog, &paint) };
            1
        }
        WM_ACTIVATE => {
            // 从 Windows 设置页（或任何别的程序）切回来时重查一次归属：用户在系统里改过默认程序，
            // 界面必须跟上新事实，而不是继续显示打开窗口时那份快照。
            let activated = (wparam.0 as u16) != 0;
            // SAFETY: 同上。
            let session = unsafe { &mut *state };
            if activated && session.page == Page::Defaults {
                start_probe(dialog, session);
            }
            0
        }
        WM_COMMAND => {
            // SAFETY: 同上。
            let session = unsafe { &mut *state };
            command(dialog, session, wparam)
        }
        WM_CLOSE => {
            // SAFETY: 对话框正处于本线程的模态调用中。
            let _ = unsafe { EndDialog(dialog, 0) };
            1
        }
        WM_DESTROY => {
            // SAFETY: 同上。
            let session = unsafe { &mut *state };
            // 在途查询可能已经把结果投进队列，而不会再有人来取；就地摘走并回收载荷，
            // 否则那份 Vec 会随消息一起泄漏。
            let mut pending = MSG::default();
            while unsafe {
                PeekMessageW(
                    &mut pending,
                    Some(dialog),
                    WM_PROBE_DONE,
                    WM_PROBE_DONE,
                    PM_REMOVE,
                )
            }
            .as_bool()
            {
                // SAFETY: 队列里这条消息的 lParam 是本文件投递的 Box 指针，只被取出一次。
                drop(unsafe { Box::from_raw(pending.lParam.0 as *mut Vec<AssociationProbe>) });
            }
            session.surface.clear();
            if !session.heading_font.is_invalid() {
                // SAFETY: 该句柄由本文件的 CreateFontIndirectW 创建，窗口正在析构，不再有人绘制。
                let _ = unsafe { DeleteObject(session.heading_font.into()) };
            }
            session.heading_font = HFONT::default();
            // SAFETY: 窗口即将消失，槽位清零，后续消息不会再解引用已出栈的 Session。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            1
        }
        _ => 0,
    }
}

fn command(dialog: HWND, session: &mut Session<'_>, wparam: WPARAM) -> isize {
    let control = wparam.0 as u16;
    let notification = (wparam.0 >> 16) as u16;
    match (control, notification) {
        (CLOSE_ID, CLICKED) | (CANCEL_COMMAND, _) => {
            // SAFETY: 对话框在本线程的模态调用中。
            let _ = unsafe { EndDialog(dialog, 0) };
            1
        }
        // 单击改选中送 `LBN_SELCHANGE`，双击同一行送 `LBN_DBLCLK`：两条都要认，否则选中已经
        // 落在别的行（例如外部脚本只发了 `LB_SETCURSEL`）时，用户再点同一行再也换不了页。
        (NAV_ID, LIST_CHANGED) | (NAV_ID, LIST_DBLCLK) => {
            match nav_outcome(list_selection(dialog, NAV_ID), session.page) {
                NavOutcome::Switch(page) => {
                    session.page = page;
                    apply_page(dialog, session);
                    // 窗口高度随页走：外观/浏览一个高度，默认应用页要装下 11 行归属列表。
                    relayout(dialog, session);
                    if page == Page::Defaults {
                        start_probe(dialog, session);
                    }
                }
                NavOutcome::Stay => {}
                // 读不到可用下标：不是「忽略」，而是把列表收回当前页，界面与选中不许各说各话。
                NavOutcome::Resync => sync_nav_selection(dialog, session),
            }
            1
        }
        (THEME_COMBO, SELECTION_CHANGED) => {
            let Some(index) = combo_selection(dialog, THEME_COMBO) else {
                return 1;
            };
            let Some(&(mode, _)) = theme_options().get(index) else {
                return 1;
            };
            // 先落盘再自绘。写盘失败时 `set_theme` 不改内存值，界面按同一个值继续显示，
            // 不会出现「看着生效了其实没存」。
            let _ = session.preferences.set_theme(mode);
            refresh_appearance(dialog, session);
            1
        }
        (LANGUAGE_COMBO, SELECTION_CHANGED) => {
            let Some(index) = combo_selection(dialog, LANGUAGE_COMBO) else {
                return 1;
            };
            let Some(&(choice, _)) = LanguageChoice::VALUES.get(index) else {
                return 1;
            };
            let _ = session.preferences.set_language(choice);
            // 语言是全进程状态：先切 locale，再逐控件重贴文本（销毁重建窗口会丢 Tab 环与滚动位置）。
            apply_locale(choice);
            refresh_texts(dialog, session);
            1
        }
        (INPUT_BUTTON, CLICKED) => {
            session.open_input_dialog = true;
            // SAFETY: 设置窗口先退出，键鼠对话框由主控接着开，避免两层模态嵌套。
            let _ = unsafe { EndDialog(dialog, 1) };
            1
        }
        (CONFIRM_WINDOWS, CLICKED) => {
            // 这一步跳去 Windows 设置。用户在系统里取消时归属保持实际值不变——本窗口从头到尾
            // 没写过注册表（见 `associations::probe_all` 的只读边界），回到本窗口时 WM_ACTIVATE 再查一遍。
            let _ = associations::open_settings(dialog);
            1
        }
        (REQUERY, CLICKED) => {
            start_probe(dialog, session);
            1
        }
        (FILTER_OTHER, CLICKED) => {
            session.only_other_or_unknown =
                button_check(dialog, FILTER_OTHER).unwrap_or(!session.only_other_or_unknown);
            refresh_association_list(dialog, session);
            1
        }
        (EXPLORER_ADD, CLICKED) => {
            session.explorer = explorer_feedback(associations::add_explorer_verb(), true);
            set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
            // 这句状态文案比初值长，折几行也跟着变，不重排就会把下一段压住或者留出一大截空白。
            relayout(dialog, session);
            1
        }
        (EXPLORER_REMOVE, CLICKED) => {
            session.explorer = explorer_feedback(associations::remove_explorer_verb(), false);
            set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
            relayout(dialog, session);
            1
        }
        (PREF_REMEMBER, CLICKED)
        | (PREF_NATIVE, CLICKED)
        | (PREF_NEAREST, CLICKED)
        | (PREF_RECYCLE, CLICKED) => {
            let Some(preference) = PREFERENCES
                .iter()
                .find(|entry| entry.2 == control)
                .map(|entry| entry.0)
            else {
                return 0;
            };
            // `toggle` 既写盘也改内存；写盘失败时偏好值不动，下面的同步就把勾退回原样。
            let _ = session.preferences.toggle(preference);
            sync_preferences(dialog, session);
            1
        }
        // 「到目录首尾时」的三颗单选。`BS_AUTORADIOBUTTON` 自己会把点中的那颗勾上、同组其余取消，
        // 通知码仍是 `BN_CLICKED`；这里接着落盘并按内存值回读，语义与上面四个勾选完全一致——
        // 没有「确定」按钮，写盘失败时用户刚点的那颗会被退回去。
        (BND_ASK, CLICKED) | (BND_WRAP, CLICKED) | (BND_STAY, CLICKED) => {
            let Some(&(mode, _, _)) = BOUNDARY_RADIOS.iter().find(|(_, id, _)| *id == control)
            else {
                return 0;
            };
            let _ = session.preferences.set_boundary_mode(mode);
            sync_preferences(dialog, session);
            1
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// 初始化与各部分的刷新
// ---------------------------------------------------------------------------

fn initialize(dialog: HWND, session: &mut Session<'_>) {
    session.heading_font = create_heading_font(dialog);
    apply_fonts(dialog, session);
    fill_navigation(dialog, session);
    fill_comboboxes(dialog, session);
    sync_preferences(dialog, session);
    refresh_association_view(dialog, session);
    apply_page(dialog, session);
    // 字体应用之后才落位：行制要从对话框真正在用的字体上量，早一步量到的是模板默认字体。
    relayout(dialog, session);
    refresh_title_bar(dialog, session);
    // §7.4：默认焦点是 sheet 本身。原生对话框里就是窗口自己，按 Tab 才落到第一个控件（关闭）。
    // SAFETY: dialog 是本线程正在初始化的模态对话框。
    let _ = unsafe { SetFocus(Some(dialog)) };
}

/// 分区标题换字重，正文与次要说明都沿用模板里的系统消息字体。
/// 层级靠加粗和行距拉开，不再引入 12/16px 那套网页字号（同 `src/window/info.rs`）；
/// 次要说明的淡化由 `WM_CTLCOLORSTATIC` 的 `hint` 色负责，高对比度下自动等于正文色。
fn apply_fonts(dialog: HWND, session: &Session<'_>) {
    if session.heading_font.is_invalid() {
        return;
    }
    for id in HEADING_IDS {
        // SAFETY: WM_SETFONT 只接受一个字体句柄；句柄由本 Session 创建，在 WM_DESTROY 删除。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(*id),
                WM_SETFONT,
                WPARAM(session.heading_font.0 as usize),
                LPARAM(1),
            );
        }
    }
}

/// 分区标题字体：与对话框字体同族同字号，只把字重提到半粗（稿子 §0.1 的 `h3` = 600）。
/// 字号完全交给系统——模板的 `DS_SETFONT` 已经把磅值按本窗口 DPI 放好了，这里再乘一次就是二次缩放。
/// 取不到对话框字体时返回空句柄，`apply_fonts` 会跳过，标题退回正文字重（只是少一档层级）。
fn create_heading_font(dialog: HWND) -> HFONT {
    // SAFETY: dialog 属于当前线程；WM_GETFONT 回的是控件正在持有的字体句柄，只借不释放。
    let base = HFONT(unsafe { SendMessageW(dialog, WM_GETFONT, None, None) }.0 as *mut c_void);
    let mut descriptor = LOGFONTW::default();
    // SAFETY: descriptor 是本函数的可写局部量，第三个参数与它的大小一致；base 可能是空句柄，
    // 那时 GetObjectW 直接返回 0，被下面的长度检查挡住，不会读到半截结构。
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(base.0),
            std::mem::size_of::<LOGFONTW>() as i32,
            Some(&raw mut descriptor as *mut c_void),
        )
    };
    if read != std::mem::size_of::<LOGFONTW>() as i32 {
        return HFONT::default();
    }
    descriptor.lfWeight = 600;
    // SAFETY: descriptor 是本次调用期间有效的栈结构，返回的句柄由 Session 负责删除。
    unsafe { CreateFontIndirectW(&descriptor) }
}

// ---------------------------------------------------------------------------
// 落位：DIP 表 × 窗口 DPI → 一次 `SetWindowPos`
// ---------------------------------------------------------------------------

/// 按 [`page_layout`] 把每个控件与对话框本身落到真实像素。换算只做一次：
/// `px = dip * dpi / 96`（`dpi` 取 `GetDpiForWindow`，取不到按 96），此后没有任何地方再乘缩放系数。
///
/// 首帧按主窗口居中（模板的 `DS_CENTER` 以整块工作区为基准，一改尺寸就会偏）；
/// 翻页时只改尺寸、保留用户拖过去的位置，窗口不会一跳一跳。
fn relayout(dialog: HWND, session: &mut Session<'_>) {
    let dpi = window_dpi(dialog);
    let layout = page_layout(session.page, &measure_metrics(dialog));
    let (extra_w, extra_h) = non_client(dialog);
    let width = sc(dpi, layout.width) + extra_w;
    let height = sc(dpi, layout.height) + extra_h;
    // 页脚分隔线：页脚带上沿那一条。粗细跟其他自绘描边同一档（高对比度加粗到 2px），
    // 颜色走 `palette.divider`，本文件不出现硬编码色值。
    session.divider = Some((
        sc(dpi, layout.height - FOOT_H_DIP),
        surface::border_width(session.appearance.high_contrast),
    ));
    // SAFETY: 这些句柄都是本对话框自己与它自己的子控件（同一线程、模板刚创建），
    // 只改位置与尺寸：不激活、不改 Z 序，Tab 环与创建顺序因此不受影响。
    unsafe {
        for &(id, rect) in &layout.slots {
            let Some(child) = control(dialog, id) else {
                continue;
            };
            let _ = SetWindowPos(
                child,
                None,
                sc(dpi, rect[0]),
                sc(dpi, rect[1]),
                sc(dpi, rect[2]).max(1),
                sc(dpi, rect[3]).max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        if session.placed {
            let _ = SetWindowPos(
                dialog,
                None,
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        } else {
            match centered_over(session.owner, width, height) {
                Some((x, y)) => {
                    let _ = SetWindowPos(dialog, None, x, y, width, height, SWP_NOZORDER);
                }
                None => {
                    let _ = SetWindowPos(
                        dialog,
                        None,
                        0,
                        0,
                        width,
                        height,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            session.placed = true;
        }
    }
    // 尺寸一改，旧版式的像素还贴在窗口上；整窗重画把它抹掉。
    // SAFETY: dialog 属于当前线程。
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

/// 按主窗口居中后的左上角。主窗口问不到时返回 `None`，调用方保持原位。
fn centered_over(owner: HWND, width: i32, height: i32) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    // SAFETY: rect 是本函数的可写局部量；owner 是创建本对话框的主窗口。
    unsafe { GetWindowRect(owner, &mut rect) }.ok()?;
    let left = rect.left + ((rect.right - rect.left) - width) / 2;
    let top = rect.top + ((rect.bottom - rect.top) - height) / 2;
    Some((left.max(0), top.max(0)))
}

/// 标题栏 + 边框占掉的像素：窗口尺寸与客户区尺寸之差。几何表说的是客户区，
/// 落位到窗口时必须补上这一段——实测差值，不用常量猜。
fn non_client(dialog: HWND) -> (i32, i32) {
    let mut window = RECT::default();
    let mut client = RECT::default();
    // SAFETY: 两个 RECT 是本函数的可写局部量，大小与接口约定一致；只查询窗口几何。
    let read = unsafe { GetWindowRect(dialog, &mut window) }.is_ok()
        && unsafe { GetClientRect(dialog, &mut client) }.is_ok();
    if !read {
        return (0, 0);
    }
    (
        ((window.right - window.left) - client.right).max(0),
        ((window.bottom - window.top) - client.bottom).max(0),
    )
}

fn fill_navigation(dialog: HWND, session: &Session<'_>) {
    // 选中条交给原生列表自绘（`LBS_*` 默认绘制 + 系统 highlight），这里只填文本与当前页。
    dialog_message(dialog, NAV_ID, LB_RESETCONTENT, 0, 0);
    for title in PAGE_TITLES.iter().copied() {
        let text = WideString::new(t(title));
        // SAFETY: 普通列表同步复制以 NUL 结尾的字符串，text 缓冲活到本次调用结束。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(NAV_ID),
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.pcwstr().0 as isize),
            );
        }
    }
    // 行数只由 `PAGE_TITLES` 决定：`reset` 在前，重复调用（换语言）也不会累积出多余的行。
    sync_nav_selection(dialog, session);
}

/// 把导航列表的选中对齐到 `session.page`。`LB_SETCURSEL` 不会送 `LBN_SELCHANGE`，
/// 所以这条不会反过来触发换页，不存在自激。
fn sync_nav_selection(dialog: HWND, session: &Session<'_>) {
    let index = selection_for_page(session.page);
    dialog_message(dialog, NAV_ID, LB_SETCURSEL, index, 0);
}

fn fill_comboboxes(dialog: HWND, session: &Session<'_>) {
    let theme = theme_options();
    let theme_index = theme
        .iter()
        .position(|(mode, _)| *mode == session.preferences.theme)
        .unwrap_or(0);
    let theme_labels = theme.iter().map(|(_, key)| t(*key)).collect::<Vec<_>>();
    fill_combo(dialog, THEME_COMBO, &theme_labels, theme_index);
    let language = LanguageChoice::VALUES;
    let language_index = language
        .iter()
        .position(|(choice, _)| *choice == session.preferences.language)
        .unwrap_or(0);
    let language_labels = language
        .iter()
        .map(|(choice, _)| t(language_label(*choice)))
        .collect::<Vec<_>>();
    fill_combo(dialog, LANGUAGE_COMBO, &language_labels, language_index);
}

fn fill_combo(dialog: HWND, id: u16, items: &[&'static str], selected: usize) {
    dialog_message(dialog, id, CB_RESETCONTENT, 0, 0);
    for item in items {
        let text = WideString::new(item);
        // SAFETY: 组合框同步复制以 NUL 结尾的字符串，text 缓冲活到本次调用结束。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(id),
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.pcwstr().0 as isize),
            );
        }
    }
    dialog_message(dialog, id, CB_SETCURSEL, selected, 0);
}

/// 换页只改可见性。隐藏控件不进 Tab 环，所以三页各自的环序天然正确（§7.4）。
fn apply_page(dialog: HWND, session: &Session<'_>) {
    for page in PAGES.iter().copied() {
        let show = page == session.page;
        for id in page_controls(page) {
            let Some(control) = control(dialog, *id) else {
                continue;
            };
            // SAFETY: 控件由本对话框的模板创建。
            let _ = unsafe { ShowWindow(control, if show { SW_SHOW } else { SW_HIDE }) };
        }
    }
    // 换页的同一处把列表选中对齐到 `session.page`：显示的是哪页，列表就得勾哪一项。
    // 外部只改 `LB_SETCURSEL` 而不发通知造成的漂移，也从这里被收回。
    sync_nav_selection(dialog, session);
    // SAFETY: dialog 属于当前线程；整窗重画以套用新的页面底色。
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

/// 语言切换后的刷新：逐控件 `SetWindowTextW`，不销毁重建窗口。
fn refresh_texts(dialog: HWND, session: &mut Session<'_>) {
    let title = WideString::new(t(TextKey::SettingsTitle));
    // SAFETY: dialog 是本线程的活动对话框，title 缓冲活到调用结束。
    let _ = unsafe { SetWindowTextW(dialog, title.pcwstr()) };
    let keyed = [
        (APPEARANCE_HEADING, TextKey::SettingsPageAppearance),
        (BROWSING_HEADING, TextKey::SettingsPageBrowsing),
        (EXPLORER_GROUP, TextKey::SettingsExplorerEntry),
        (CLOSE_ID, TextKey::DialogClose),
        (ACCENT_LABEL, TextKey::SettingsAccent),
        (INPUT_BUTTON, TextKey::SettingsInputButton),
        (REQUERY, TextKey::SettingsAssociationRefresh),
        (EXPLORER_ADD, TextKey::SettingsExplorerAdd),
        (EXPLORER_REMOVE, TextKey::SettingsExplorerRemove),
    ];
    for (id, key) in keyed {
        set_text(dialog, id, t(key));
    }
    let pages = [
        (GROUP_VIEWING, PageKey::SettingsGroupViewing),
        (GROUP_WINDOW, PageKey::SettingsGroupWindow),
        (GROUP_DELETING, PageKey::SettingsGroupDeleting),
        (GROUP_BOUNDARY, PageKey::SettingsGroupBoundary),
        (GROUP_CHANGE, PageKey::SettingsGroupChangeDefault),
        (NATIVE_NOTE, PageKey::SettingsNativeHint),
        (NEAREST_NOTE, PageKey::SettingsNearestHint),
        (ACCENT_NOTE, PageKey::SettingsAccentFromWindows),
        (FILTER_NOTE, PageKey::SettingsFilterHint),
        (READONLY_NOTE, PageKey::SettingsReadOnlyHint),
        (COL_FORMAT, PageKey::SettingsColumnFormat),
        (COL_APP, PageKey::SettingsColumnApp),
        (THEME_LABEL, PageKey::SettingsAppTheme),
        (LANGUAGE_LABEL, PageKey::SettingsDisplayLanguage),
        (DEFAULTS_HEADING, PageKey::SettingsDefaultsHeading),
        (FILTER_OTHER, PageKey::SettingsFilterOther),
        (CONFIRM_WINDOWS, PageKey::SettingsConfirmInWindows),
    ];
    for (id, key) in pages {
        set_text(dialog, id, p(key));
    }
    // 语言说明里的语言名跟着运行期生效的那一套走，换语言时这一句自己也要换。
    set_text(
        dialog,
        LANGUAGE_NOTE,
        &formatted(
            PageKey::SettingsLanguageCurrent,
            &[effective_language_name()],
        ),
    );
    for &(_, key, id) in PREFERENCES.iter() {
        set_text(dialog, id, t(key));
    }
    for &(_, id, key) in BOUNDARY_RADIOS.iter() {
        set_text(dialog, id, t(key));
    }
    set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
    fill_navigation(dialog, session);
    fill_comboboxes(dialog, session);
    refresh_association_list(dialog, session);
    // 文案换语言就换宽度：说明折几行、按钮多宽都跟着变，不重排就会截字或压格。
    relayout(dialog, session);
    // 主窗口的菜单条由主控在窗口关闭后重建，见 `src/app.rs` 的 `apply_settings_outcome`。
}

/// 主题切换后的刷新：重解析外观、重贴标题栏与控件子主题、换 `Surface` 调色板并整窗重绘。
fn refresh_appearance(dialog: HWND, session: &mut Session<'_>) {
    session.appearance = ResolvedAppearance::current(session.preferences.theme);
    refresh_title_bar(dialog, session);
    refresh_association_view(dialog, session);
    // SAFETY: dialog 属于当前线程。
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

fn refresh_title_bar(dialog: HWND, session: &Session<'_>) {
    let dark = session.appearance.dark;
    theme::apply_title_bar(dialog, dark);
    // 通用控件的子主题要逐个窗口贴：父窗口上的主题名不会自动作用到已经存在的子窗口。
    for id in THEMED_CONTROL_IDS {
        if let Some(control) = control(dialog, *id) {
            theme::apply_control_theme(control, dark);
        }
    }
    theme::apply_control_theme(dialog, dark);
}

/// 把偏好回读到窗口上的控件：四个勾选加「到目录首尾时」那三颗单选。
///
/// 三颗单选逐颗回读（而不是只勾当前那颗）：`set_boundary_mode` 写盘失败时内存值不变，
/// 这里就把用户刚点的那颗退回原档，界面不会显示一个没存下来的选择。打开窗口时同样走这里，
/// 所以初始态必定有一颗勾着，不会出现三颗全空。
fn sync_preferences(dialog: HWND, session: &Session<'_>) {
    for (preference, _, id) in PREFERENCES.iter().copied() {
        set_check(dialog, id, session.preferences.enabled(preference));
    }
    for (mode, id, _) in BOUNDARY_RADIOS {
        set_check(
            dialog,
            id,
            radio_checked(mode, session.preferences.boundary),
        );
    }
}

fn refresh_association_view(dialog: HWND, session: &Session<'_>) {
    let status = if session.probing {
        p(PageKey::SettingsAssociationLoading)
    } else if !session.rows.is_empty()
        && session
            .rows
            .iter()
            .all(|row| row.state == OwnerState::Unknown)
    {
        // 一次都没查到：明说，别把空列表留成一串没有解释的「未知」。
        p(PageKey::SettingsAssociationFailed)
    } else {
        ""
    };
    set_text(dialog, ASSOC_STATUS, status);
    refresh_association_list(dialog, session);
}

fn refresh_association_list(dialog: HWND, session: &Session<'_>) {
    let lines = association_lines(&session.rows, session.only_other_or_unknown);
    let previous = list_selection(dialog, ASSOC_LIST);
    dialog_message(dialog, ASSOC_LIST, LB_RESETCONTENT, 0, 0);
    for line in &lines {
        let text = WideString::new(line);
        // SAFETY: 列表同步复制以 NUL 结尾的字符串，text 缓冲活到本次调用结束。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(ASSOC_LIST),
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.pcwstr().0 as isize),
            );
        }
    }
    if let Some(index) = previous.filter(|&index| index < lines.len()) {
        dialog_message(dialog, ASSOC_LIST, LB_SETCURSEL, index, 0);
    }
    // 勾选态回显，否则用户分不清「被滤掉了」还是「被清空了」。
    set_check(dialog, FILTER_OTHER, session.only_other_or_unknown);
}

/// 起一次后台归属查询。查询只读，慢也不怕：期间界面显示「正在查询」和全未知。
fn start_probe(dialog: HWND, session: &mut Session<'_>) {
    if session.probing {
        return;
    }
    session.probing = true;
    session.rows = unknown_rows();
    refresh_association_view(dialog, session);
    // 线程只带走句柄的数值形式（`HWND` 不是 `Send`），不带 Session 的任何引用，也不带 Box。
    let target = dialog.0 as usize;
    let spawned = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || probe_off_thread(target));
    if spawned.is_err() {
        // 起线程失败也要有诚实的界面：撤掉在途标记，列表留在「未知」，状态行由刷新给出。
        session.probing = false;
        refresh_association_view(dialog, session);
    }
}

fn probe_off_thread(target: usize) {
    // 工作线程里任何意外都必须留下可交付的结果：不投递的话对话框会永远停在「正在查询」，
    // 用户既看不到归属也按不动「重新查询」。空结果在接收侧会退回全未知。
    let probes = std::panic::catch_unwind(std::panic::AssertUnwindSafe(associations::probe_all))
        .unwrap_or_default();
    let dialog = HWND(target as *mut c_void);
    // SAFETY: 只判断窗口是否还存在；句柄值由 UI 线程交出，判定之后不再引用它。
    if !unsafe { IsWindow(Some(dialog)) }.as_bool() {
        return;
    }
    let payload = Box::into_raw(Box::new(probes));
    // SAFETY: 载荷是刚转交出站的 Box，所有权随消息交给窗口过程；投递失败说明没人接手，
    // 由下面的分支就地收回，不会留在队列里。
    let posted = unsafe {
        PostMessageW(
            Some(dialog),
            WM_PROBE_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        )
    };
    if posted.is_err() {
        drop(unsafe { Box::from_raw(payload) });
    }
}

// ---------------------------------------------------------------------------
// 控件读写小工具
// ---------------------------------------------------------------------------

fn control(dialog: HWND, id: u16) -> Option<HWND> {
    // SAFETY: 只查询本对话框模板里的控件，不改动窗口状态。
    unsafe { GetDlgItem(Some(dialog), i32::from(id)).ok() }
}

/// 不带字符串指针参数的 `SendDlgItemMessageW`；本文件的整数消息都走这里。
fn dialog_message(dialog: HWND, id: u16, message: u32, wparam: usize, lparam: i32) -> isize {
    // SAFETY: 参数全是整数，控件由本对话框创建。
    unsafe {
        SendDlgItemMessageW(
            dialog,
            i32::from(id),
            message,
            WPARAM(wparam),
            LPARAM(lparam as isize),
        )
    }
    .0
}

fn is_hint_control(lparam: LPARAM) -> bool {
    // SAFETY: lparam 是着色消息附带的控件句柄，这里只读它的对话框 ID。
    let id = unsafe { GetDlgCtrlID(HWND(lparam.0 as *mut _)) };
    HINT_IDS.iter().any(|&hint| i32::from(hint) == id)
}

fn set_text(dialog: HWND, id: u16, text: &str) {
    let wide = WideString::new(text);
    // SAFETY: id 来自本文件的模板，wide 缓冲活到调用结束。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(id), wide.pcwstr()) };
}

fn set_check(dialog: HWND, id: u16, checked: bool) {
    let state = if checked {
        BST_CHECKED.0
    } else {
        BST_UNCHECKED.0
    };
    dialog_message(dialog, id, BM_SETCHECK, state as usize, 0);
}

fn button_check(dialog: HWND, id: u16) -> Option<bool> {
    let state = dialog_message(dialog, id, BM_GETCHECK, 0, 0);
    Some(state == BST_CHECKED.0 as isize)
}

fn list_selection(dialog: HWND, id: u16) -> Option<usize> {
    usize::try_from(dialog_message(dialog, id, LB_GETCURSEL, 0, 0)).ok()
}

fn combo_selection(dialog: HWND, id: u16) -> Option<usize> {
    usize::try_from(dialog_message(dialog, id, CB_GETCURSEL, 0, 0)).ok()
}

/// 与 `src/app.rs` 的 `apply_language` 同一条解析：跟随系统时取系统首选语言。
/// 设置窗口要「改了就立刻换文案」，所以自己先切；主控在窗口关闭后再切一次，两边幂等。
fn apply_locale(choice: LanguageChoice) {
    i18n::set_locale(match choice {
        LanguageChoice::System => i18n::system_locale(),
        LanguageChoice::ZhCn => i18n::Locale::ZhCn,
        LanguageChoice::En => i18n::Locale::En,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取某个控件的落位矩形。找不到就是布局漏了它——用例直接 panic，而不是拿 `None` 继续算。
    fn slot_of(layout: &PageLayout, id: u16) -> (u16, [i32; 4]) {
        *layout
            .slots
            .iter()
            .find(|(slot, _)| *slot == id)
            .unwrap_or_else(|| panic!("布局里没有控件 {id}"))
    }

    /// 落位表用的制式：喂一组像素值走生产代码里同一条折算（`metrics_from_px`），
    /// 用例因此钉的是「像素 → DIP → 像素」这条换算关系，而不是我手抄的数。
    /// `17 * dpi / 96` 是系统消息字体在各档 DPI 下的字高量级（本机 168 DPI 实测 30px）。
    fn metrics_at(dpi: i32) -> Metrics {
        metrics_with(dpi, real_probe())
    }

    /// 把任意一组实测替身喂给生产代码里同一条折算：像素 → DIP → 像素这条换算关系不分替身，
    /// 几何关系（谁压谁、离分隔线多远）也不该分——所以几何用例两组替身都要跑。
    fn metrics_with(dpi: i32, probe: Probe) -> Metrics {
        let px = 17 * dpi / 96;
        metrics_from_px(dpi, px, px, probe)
    }

    /// 下拉的两颗要排除在「不压格」与「内容底部」之外：实测它的窗口高度是**展开高度**，
    /// 闭合时系统把窗口收到选择行那一档（请求 147px → 窗口 38px），压不到下面的控件。
    const DROPDOWNS: [u16; 2] = [THEME_COMBO, LANGUAGE_COMBO];

    /// 实测替身：折行数与文案宽都取**英文**那一档（同一句话英文更长，是坏的一侧），数值来自
    /// 96 DPI Segoe UI 9pt 的一次实测（量具 `tools/measure-strings-96.ps1`，后缀列 44 DIP 是
    /// `.webp` 补齐到 9 个字符的宽度）。现场真正用的数由 `measure_metrics` 在窗口上量，
    /// 这里喂同量级的数，是为了让「折两行的说明会不会压到下一行」「按实测宽给的按钮会不会
    /// 越出值列」这些几何关系在单测里就真的走到，而不是拿 1 行 0 宽绕过去。
    fn real_probe() -> Probe {
        Probe {
            notes: vec![
                (LANGUAGE_NOTE, 2),
                (ACCENT_NOTE, 2),
                (NATIVE_NOTE, 2),
                (NEAREST_NOTE, 2),
                (FILTER_NOTE, 1),
                (READONLY_NOTE, 1),
                (ASSOC_STATUS, 1),
                (EXPLORER_STATUS, 2),
            ],
            captions: vec![
                (CLOSE_ID, 29),
                (INPUT_BUTTON, 121),
                (CONFIRM_WINDOWS, 118),
                (REQUERY, 65),
                (EXPLORER_ADD, 52),
                (EXPLORER_REMOVE, 73),
                (FILTER_OTHER, 123),
                (PREF_REMEMBER, 194),
                (PREF_NATIVE, 122),
                (PREF_NEAREST, 165),
                (PREF_RECYCLE, 177),
                (BND_ASK, 97),
                (BND_WRAP, 143),
                (BND_STAY, 97),
                (COL_FORMAT, 38),
            ],
            owner_indent: 44,
        }
    }

    /// 最坏一侧的替身：每条说明都折三行、每颗按钮都撑到值列那么宽。
    /// 有它钉着，「页脚跟着内容走、内容不互相压格」就不能只在好看的那组数上成立。
    fn roomy_probe() -> Probe {
        Probe {
            notes: NOTE_IDS.iter().map(|id| (*id, 3)).collect(),
            captions: CAPTION_IDS
                .iter()
                .map(|id| (*id, CONTROL_W_DIP - 2 * BUTTON_PAD_DIP))
                .collect(),
            owner_indent: CONTROL_W_DIP / 2,
        }
    }

    /// 三页 × 两组实测替身 × 四档 DPI，用例都跑一遍。
    const PROBES: [fn() -> Probe; 2] = [real_probe, roomy_probe];

    /// 尺寸换算：窗口客户区 = `DIP × dpi / 96`，且只换算这一次。
    /// 判据不止一条式子对得上——几何表本身必须还是 DIP 口径：任何一条矩形越出稿子的
    /// 630 宽画布或本页高度，就说明表里混进了已经乘过缩放系数的像素（即二次缩放）。
    #[test]
    fn window_pixels_are_dip_scaled_exactly_once() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
                let layout = page_layout(page, &m);
                assert_eq!(
                    layout.width, SHEET_WIDTH_DIP,
                    "{page:?} 的表宽不是 DIP 口径（dpi={dpi}）"
                );
                assert_eq!(sc(dpi, layout.width), layout.width * dpi / 96);
                assert_eq!(sc(dpi, layout.height), layout.height * dpi / 96);
                for &(id, rect) in &layout.slots {
                    let [x, y, w, h] = rect;
                    assert!(
                        x >= 0 && y >= 0 && w > 0 && h > 0,
                        "{page:?} 控件 {id} 的 DIP 矩形不合法：{rect:?}"
                    );
                    assert!(
                        x + w <= SHEET_WIDTH_DIP,
                        "{page:?} 控件 {id} 横向越出 630 画布（{x}+{w}）——表里混进了缩放后的像素",
                    );
                    assert!(
                        y + h <= layout.height,
                        "{page:?} 控件 {id} 纵向越出页高 {height}（{y}+{h}）——多半是缩了两遍",
                        height = layout.height,
                    );
                }
            }
        }
    }

    /// 三页高度各按自己的内容排：外观 < 浏览 < 默认应用，且都落在本版排版的锚点 ±12% 之内
    /// （每档 DPI 都查）。锚点不是画布样稿，而是「这一版排到什么」的记录——版式改了要一起改，
    /// 但日常改动把页高推离锚点一成以上，这条就拦下来让人核对是不是多排或漏排了一段。
    #[test]
    fn page_heights_follow_the_page_and_stay_near_the_sheet() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            let appearance = page_layout(Page::Appearance, &m).height;
            let browsing = page_layout(Page::Browsing, &m).height;
            let defaults = page_layout(Page::Defaults, &m).height;
            assert!(
                browsing > appearance,
                "浏览页有四个组、外观页只有两组，应该更高：{browsing} vs {appearance}"
            );
            assert!(
                defaults > browsing,
                "默认应用页要整段装下 11 行归属表：{defaults} vs {browsing}"
            );
            for (label, got, target) in [
                ("外观", appearance, DESIGN_APPEARANCE_DIP),
                ("浏览", browsing, DESIGN_BROWSING_DIP),
                ("默认应用", defaults, DESIGN_DEFAULTS_DIP),
            ] {
                let slack = target * DESIGN_TOLERANCE / 100;
                assert!(
                    (got - target).abs() <= slack,
                    "dpi={dpi} 时{label}页 {got} DIP 超出本版排版锚点 {target} ±{DESIGN_TOLERANCE}%"
                );
            }
        }
    }

    /// 内容底部到页脚分隔线只剩一档留白：这就是验收那条「≤ 24 DIP」的判据，写进用例而不是
    /// 事后靠肉眼复查。页高由游标最后停下的位置推出，跑偏只有两种来路——漏排一段，
    /// 或者留白常数被改大。两组实测替身都要过，坏的一侧不算数。
    #[test]
    fn content_ends_close_above_the_footer_rule() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
                let layout = page_layout(page, &m);
                let rule = layout.height - FOOT_H_DIP;
                let foot = footer_buttons(page);
                let bottom = layout
                    .slots
                    .iter()
                    .filter(|(id, _)| {
                        *id != NAV_ID && !DROPDOWNS.contains(id) && !foot.contains(id)
                    })
                    .map(|(_, rect)| rect[1] + rect[3])
                    .max()
                    .expect("这一页一个控件都没排");
                assert!(
                    rule > bottom,
                    "{page:?}：正文底部 {bottom} 压到分隔线 {rule} 上或以下了"
                );
                assert!(
                    rule - bottom <= MAX_BOTTOM_GAP_DIP,
                    "{page:?}：内容底部离分隔线 {} DIP，超过 {MAX_BOTTOM_GAP_DIP} DIP——\
                     要么多留了一段空白，要么得写清这一页为什么留白",
                    rule - bottom
                );
            }
        }
    }

    /// 两条竖线撑起整页：标题与标签贴正文左边界，控件与说明一律贴值列，同页所有行的值列 x 相同。
    /// 有意的例外只有列头的第二列与「移除入口」——它们接在同一行的后头，不许自开第三条对齐线。
    #[test]
    fn decisions_and_notes_share_one_value_column() {
        let left_edges = [
            APPEARANCE_HEADING,
            BROWSING_HEADING,
            DEFAULTS_HEADING,
            THEME_LABEL,
            LANGUAGE_LABEL,
        ];
        for build in PROBES {
            let m = metrics_with(168, build());
            for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
                let layout = page_layout(page, &m);
                for id in page_controls(page) {
                    let (slot, [x, rect_y, rect_w, _]) = slot_of(&layout, *id);
                    if footer_buttons(page).contains(id) {
                        // 页脚那颗是动作、从右边界往左排，不属于正文那两条竖线。
                        assert!(
                            x >= CONTROL_X_DIP && x + rect_w <= RIGHT_EDGE_DIP,
                            "{page:?}：页脚按钮 {slot} 没落在值列与右边界之间（{x}..{}）",
                            x + rect_w
                        );
                        if *id == CLOSE_ID {
                            assert_eq!(
                                x + rect_w,
                                RIGHT_EDGE_DIP,
                                "{page:?}：「关闭」没贴正文右边界"
                            );
                        }
                    } else if left_edges.contains(id) || HEADING_IDS.contains(id) {
                        assert_eq!(
                            x, CONTENT_X_DIP,
                            "{page:?}：标题/标签 {slot} 没贴正文左边界"
                        );
                    } else if *id == COL_FORMAT {
                        assert_eq!(
                            x,
                            CONTROL_X_DIP + LIST_TEXT_INSET_DIP,
                            "{page:?}：列头「格式」没跟列表里的行文字同一条竖线"
                        );
                    } else if matches!(*id, COL_APP | EXPLORER_REMOVE) {
                        // 这两颗是「接在同一行的后头」的：列头要对齐列表里的实际文字列，
                        // 「移除入口」跟着「添加右键入口」。值列装不下时它换行，换行后必须回值列。
                        let leader = if *id == COL_APP {
                            COL_FORMAT
                        } else {
                            EXPLORER_ADD
                        };
                        let (_, [leader_x, leader_y, leader_w, _]) = slot_of(&layout, leader);
                        if rect_y == leader_y {
                            assert!(
                                x >= leader_x + leader_w,
                                "{page:?}：{slot} 与 {leader} 同行却没让出它占的宽度"
                            );
                        } else {
                            assert!(rect_y > leader_y, "{page:?}：{slot} 排到了 {leader} 上面");
                            assert_eq!(
                                x, CONTROL_X_DIP,
                                "{page:?}：{slot} 换行之後没回到值列（x={x}）"
                            );
                        }
                    } else {
                        assert_eq!(
                            x, CONTROL_X_DIP,
                            "{page:?}：控件 {slot} 的值列左边界不齐（x={x}，应为 {CONTROL_X_DIP}）"
                        );
                    }
                }
            }
        }
    }

    /// 页面控件表里列了就必须真的排上，而且表序 = 版面从上到下的顺序。漏排一颗，它会留在模板
    /// 的占位格里跟别的控件叠在一起；版式挪了顺序而表里没跟着挪，「哪几颗是一组」就两处各说各话。
    #[test]
    fn every_page_control_is_placed_top_to_bottom() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
                let layout = page_layout(page, &m);
                let mut previous = 0;
                for id in page_controls(page) {
                    let (slot, rect) = slot_of(&layout, *id);
                    // 同一行里的标签与控件各自垂直居中，起点最多差半档（(24-17)/2 = 3 DIP）；
                    // 真排错一行会差出整个行距（26 DIP 起），这一档容差把两者分得开。
                    let jitter = (CONTROL_H_DIP - m.line) / 2 + 1;
                    assert!(
                        rect[1] + jitter >= previous,
                        "{page:?}：控件 {slot} 的 y={} 比上一颗（y={previous}）早了一整段，\
                         页面控件表的顺序与版式不一致",
                        rect[1]
                    );
                    previous = rect[1].max(previous);
                }
            }
        }
    }

    /// 浏览页的分组归属：对照表的行序必须与版面的行序一致，组标题必须排在它管的那一颗之前。
    #[test]
    fn preferences_groups_match_the_layout() {
        let m = metrics_at(168);
        let layout = page_layout(Page::Browsing, &m);
        let top_of = |id: u16| slot_of(&layout, id).1[1];
        for pair in PREFERENCES.iter().zip(PREFERENCES.iter().skip(1)) {
            assert!(
                top_of(pair.0.2) <= top_of(pair.1.2),
                "对照表里 {:?} 排在 {:?} 前面，版面上却靠下",
                pair.0.0,
                pair.1.0
            );
        }
        for (group, first) in [
            (GROUP_VIEWING, PREF_NATIVE),
            (GROUP_WINDOW, PREF_REMEMBER),
            (GROUP_DELETING, PREF_RECYCLE),
            (GROUP_BOUNDARY, BND_ASK),
        ] {
            assert!(
                top_of(group) < top_of(first),
                "组标题 {group} 没排在它管的 {first} 之前（{} vs {}）",
                top_of(group),
                top_of(first)
            );
        }
    }

    /// 归属列表那一格必须整段装下 11 行（不靠滚动），导航列表吃满内容区而不是吊着一屏空白。
    #[test]
    fn association_list_slot_holds_every_extension() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            let layout = page_layout(Page::Defaults, &m);
            let rows = crate::image::ASSOCIATION_EXTENSIONS.len() as i32;
            let (_, list) = slot_of(&layout, ASSOC_LIST);
            assert!(
                list[3] >= rows * m.item,
                "dpi={dpi}：归属列表 {} DIP 装不下 {rows} 行（每行 {} DIP）",
                list[3],
                m.item,
            );
            let (_, nav) = slot_of(&layout, NAV_ID);
            assert_eq!(nav, [0, 0, NAV_WIDTH_DIP, layout.height - FOOT_H_DIP]);
            assert!(nav[3] >= 3 * m.item, "导航列表连三行都放不下：{}", nav[3]);
        }
    }

    /// 同一页的控件不许互相压格：分组之后每组各有标题、勾选与说明，纵向容易挤在一起。
    /// 下拉的两颗除外——见 [`DROPDOWNS`] 的说明。两组实测替身都要过：说明全折三行、
    /// 按钮全撑到最宽时也不许压格，不然「按实测给高」就只是在好看的那组数上成立。
    #[test]
    fn controls_on_a_page_do_not_overlap() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
                let layout = page_layout(page, &m);
                let boxes: Vec<_> = layout
                    .slots
                    .iter()
                    .filter(|(id, _)| !DROPDOWNS.contains(id))
                    .collect();
                for (index, (left_id, left)) in boxes.iter().enumerate() {
                    for (right_id, right) in &boxes[index + 1..] {
                        let apart = left[0] + left[2] <= right[0]
                            || right[0] + right[2] <= left[0]
                            || left[1] + left[3] <= right[1]
                            || right[1] + right[3] <= left[1];
                        assert!(
                            apart,
                            "{page:?}：控件 {left_id} {left:?} 与 {right_id} {right:?} 压格"
                        );
                    }
                }
            }
        }
    }

    fn probe(
        extension: &'static str,
        prog_id: Option<&str>,
        friendly: Option<&str>,
    ) -> AssociationProbe {
        AssociationProbe {
            extension,
            prog_id: prog_id.map(str::to_owned),
            friendly_app: friendly.map(str::to_owned),
            read_failed: prog_id.is_none() && friendly.is_none(),
        }
    }

    /// 三态判定的正向表：本应用 / 友好名 / ProgID 兜底 / 读失败一律未知。
    #[test]
    fn classify_covers_the_three_states() {
        assert_eq!(
            classify(Some(associations::PROG_ID), Some("Pixstride"), false),
            OwnerState::Pixstride
        );
        // ProgID 比较不分大小写：shell 在个别路径下会回写不同大小写。
        assert_eq!(
            classify(Some("pixstride.image"), None, false),
            OwnerState::Pixstride
        );
        assert_eq!(
            classify(
                Some("AppX43hnxtbyyps62jhe9sqpdzxn1790zetc"),
                Some("照片"),
                false
            ),
            OwnerState::Other {
                friendly: Some("照片".to_owned()),
                prog_id: Some("AppX43hnxtbyyps62jhe9sqpdzxn1790zetc".to_owned()),
            }
        );
        assert_eq!(
            classify(Some("IrfanView.Image"), None, false),
            OwnerState::Other {
                friendly: None,
                prog_id: Some("IrfanView.Image".to_owned()),
            }
        );
        assert_eq!(classify(None, None, false), OwnerState::Unknown);
        // 读失败时即使手里攥着 ProgID 和友好名也不许显示——未知就是未知。
        assert_eq!(
            classify(Some("Whatever"), Some("照片"), true),
            OwnerState::Unknown
        );
    }

    /// 否证用例：空 ProgID 绝不能算成本应用。把第一条断言改成 `== OwnerState::Pixstride`
    /// 会立刻变红，说明这条判据真的有牙，不是恒真。
    #[test]
    fn blank_prog_id_is_never_pixstride() {
        assert_ne!(classify(Some(""), None, false), OwnerState::Pixstride);
        assert_eq!(classify(Some("   "), Some(""), false), OwnerState::Unknown);
        // 只有友好名叫 Pixstride、ProgID 缺失时也不算本应用：判定只认 ProgID。
        assert_ne!(
            classify(None, Some("Pixstride"), false),
            OwnerState::Pixstride
        );
    }

    /// 每一颗会自己画字的按钮/列表/下拉都必须在受主题清单里。
    ///
    /// 这条是被真实事故逼出来的：浏览页四颗复选框以前不在清单里，深色档下它们的文字由
    /// uxtheme 按浅色画成深灰，压在深色对话框底上几乎读不出来——用户实拍才发现。
    /// 本轮新加的三颗单选与页脚那颗按钮同样会自画字，一张表管住。清单完整性写成断言，
    /// 是为了以后**新增控件时漏加**会当场红，而不是等下一轮截图。
    #[test]
    fn every_self_themed_control_is_in_the_themed_list() {
        // 会自画字或自画底的控件。纯文本 STATIC 不吃主题（字色走 HINT_IDS / WM_CTLCOLORSTATIC），
        // 所以不在这里，别把它混进来凑数。
        let needs_theme: &[u16] = &[
            NAV_ID,
            CLOSE_ID,
            THEME_COMBO,
            LANGUAGE_COMBO,
            PREF_REMEMBER,
            PREF_NATIVE,
            PREF_NEAREST,
            PREF_RECYCLE,
            BND_ASK,
            BND_WRAP,
            BND_STAY,
            INPUT_BUTTON,
            ASSOC_LIST,
            FILTER_OTHER,
            CONFIRM_WINDOWS,
            REQUERY,
            EXPLORER_ADD,
            EXPLORER_REMOVE,
        ];
        for id in needs_theme {
            assert!(
                THEMED_CONTROL_IDS.contains(id),
                "控件 {id} 会自画字/底，却不在 THEMED_CONTROL_IDS 里 —— 深色档下它会用浅色字色"
            );
        }
        // 反向也钉：清单里不许出现不存在的号（漏删会让 refresh 静默少贴一个窗口）。
        for id in THEMED_CONTROL_IDS {
            assert!(
                needs_theme.contains(id),
                "THEMED_CONTROL_IDS 里的 {id} 不在已知控件表里，检查是不是漏删或写错号"
            );
        }
    }

    /// 11 个后缀必须与 `ASSOCIATION_EXTENSIONS` 一一对应：漏一个、多一个、换序都算红。
    #[test]
    fn rows_cover_every_association_extension() {
        let expected = [
            "jpg", "jpeg", "png", "bmp", "gif", "webp", "apng", "ico", "cur", "tif", "tiff",
        ];
        assert_eq!(crate::image::ASSOCIATION_EXTENSIONS, expected);
        let rows = unknown_rows();
        assert_eq!(rows.len(), expected.len());
        for (row, extension) in rows.iter().zip(expected) {
            assert_eq!(row.extension, extension);
            assert_eq!(
                row.state,
                OwnerState::Unknown,
                ".{extension} 初始必须是未知"
            );
        }
    }

    /// 行数的最终判据：不过滤时交给 `LB_ADDSTRING` 的正好是 11 行，逐行对上一个后缀，且没有空行。
    /// 以前为什么绿：`rows_cover_every_association_extension` 只比模型 `unknown_rows()` 的键序，
    /// 旧的过滤用例也只数模型行数——两者都不看真正进列表的那批字符串，所以「少两行」不会红。
    #[test]
    fn association_lines_are_exactly_one_line_per_extension() {
        let rows = unknown_rows();
        let lines = association_lines(&rows, false);
        assert_eq!(lines.len(), crate::image::ASSOCIATION_EXTENSIONS.len());
        assert_eq!(lines.len(), 11, "归属列表必须恰好 11 行");
        for (line, extension) in lines.iter().zip(crate::image::ASSOCIATION_EXTENSIONS) {
            assert!(
                line.starts_with(&format!(".{extension}")),
                "行 `{line}` 没对上 .{extension}"
            );
            assert!(!line.trim().is_empty(), "归属列表不许出现空行");
        }
        // 11 行全未知时勾上过滤也不该掉行——滤的是归属 Pixstride 的行。
        assert_eq!(association_lines(&rows, true).len(), 11);
    }

    /// 下标 ↔ 页面的双向映射。「选中第 3 项 → 当前页必须是默认应用」这条迁移就在这里判。
    #[test]
    fn nav_selection_points_at_the_page_it_selects() {
        assert_eq!(page_for_selection(0), Some(Page::Appearance));
        assert_eq!(page_for_selection(1), Some(Page::Browsing));
        assert_eq!(page_for_selection(2), Some(Page::Defaults));
        // 越界一律 `None`：列表要是被填进多余的行，第 4 行不许被当成某一页。
        assert_eq!(page_for_selection(3), None);
        assert_eq!(page_for_selection(4), None);
        for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
            assert_eq!(page_for_selection(selection_for_page(page)), Some(page));
        }
        assert_eq!(
            nav_outcome(Some(2), Page::Appearance),
            NavOutcome::Switch(Page::Defaults),
            "从外观页选中第 3 项，当前页必须变成默认应用"
        );
        assert_eq!(
            nav_outcome(Some(1), Page::Defaults),
            NavOutcome::Switch(Page::Browsing)
        );
        assert_eq!(nav_outcome(Some(0), Page::Appearance), NavOutcome::Stay);
    }

    /// 选中读不到或越界时，必须把列表收回当前页。修复前为什么红：`command()` 只有
    /// `if let Some(&page) = PAGES.get(index) { … }` 一条分支，`None` 时既不换页也不对齐选中，
    /// 界面停在 A 页而列表停在 B 行——这个「收回」的动作当时根本不存在，下面的 `Resync` 断言必然红。
    #[test]
    fn unusable_nav_selection_reconciles_instead_of_being_ignored() {
        for current in [Page::Appearance, Page::Browsing, Page::Defaults] {
            assert_eq!(nav_outcome(None, current), NavOutcome::Resync);
            assert_eq!(nav_outcome(Some(3), current), NavOutcome::Resync);
            assert_eq!(nav_outcome(Some(9), current), NavOutcome::Resync);
            assert!(
                !matches!(nav_outcome(None, current), NavOutcome::Stay),
                "不可用的选中不能当成「已经在这一页」"
            );
        }
    }

    /// 导航列表的行数出处：`PAGE_TITLES` 的长度就是 `fill_navigation` 加进去的行数。
    #[test]
    fn navigation_has_exactly_one_row_per_page() {
        assert_eq!(PAGES.len(), 3);
        assert_eq!(PAGE_TITLES.len(), PAGES.len(), "多一个标题就是多一行空导航");
        assert_ne!(PAGE_TITLES[0], PAGE_TITLES[1]);
        assert_ne!(PAGE_TITLES[1], PAGE_TITLES[2]);
        assert_ne!(PAGE_TITLES[0], PAGE_TITLES[2]);
    }

    /// 三页控件互不相交、不含常驻控件，而且**版式排到的每一颗都列进了它那一页**——
    /// 撞号会让 `GetDlgItem` 只回第一个匹配窗口（「翻页后界面不变」的一类真实成因）；
    /// 排了版却没列进来，`apply_page` 就藏不掉它，它会穿过三页一直露着。
    #[test]
    fn page_control_sets_are_disjoint_and_complete() {
        let sets = [APPEARANCE_CONTROLS, BROWSING_CONTROLS, DEFAULTS_CONTROLS];
        assert_eq!(sets[0].len(), 8);
        assert_eq!(sets[1].len(), 15);
        assert_eq!(sets[2].len(), 15);
        for (left, right) in [(0, 1), (0, 2), (1, 2)] {
            for id in sets[left] {
                assert!(!sets[right].contains(id), "控件号 {id} 同时属于两页");
            }
        }
        for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
            assert_eq!(
                page_controls(page).len(),
                sets[selection_for_page(page)].len()
            );
            let layout = page_layout(page, &metrics_at(168));
            for (id, _) in &layout.slots {
                assert!(
                    *id == NAV_ID
                        || page_controls(page).contains(id)
                        || footer_buttons(page).contains(id),
                    "{page:?} 排了控件 {id}，但它不在这一页的清单里，翻页时不会被藏掉"
                );
            }
        }
        for set in sets {
            assert!(!set.contains(&NAV_ID) && !set.contains(&CLOSE_ID));
        }
    }

    /// 过滤规则（§7.3 实测）：11 行里 3 行归 Pixstride，勾上「仅看其他或未知」剩 8 行，
    /// 留下的正是 `.bmp` 起的那 8 个后缀。这里数的是交给 `LB_ADDSTRING` 的字符串，不只是模型行。
    #[test]
    fn filter_drops_pixstride_rows_and_counts() {
        let probes = [
            probe("jpg", Some(associations::PROG_ID), Some("Pixstride")),
            probe("jpeg", Some(associations::PROG_ID), Some("Pixstride")),
            probe("png", Some(associations::PROG_ID), Some("Pixstride")),
            probe("bmp", Some("App.Photos"), Some("照片")),
            probe("gif", Some("App.Photos"), Some("照片")),
            probe("webp", Some("App.Photos"), Some("照片")),
            probe("apng", Some("App.Photos"), Some("照片")),
            probe("ico", Some("App.Photos"), Some("照片")),
            probe("cur", None, None),
            probe("tif", None, None),
            probe("tiff", None, None),
        ];
        let rows = rows_from_probes(&probes);
        assert_eq!(visible_rows(&rows, false).len(), 11);
        let filtered = visible_rows(&rows, true);
        assert_eq!(filtered.len(), 8);
        assert_eq!(
            filtered.iter().map(|row| row.extension).collect::<Vec<_>>(),
            vec!["bmp", "gif", "webp", "apng", "ico", "cur", "tif", "tiff"]
        );
        assert!(
            !filtered
                .iter()
                .any(|row| row.state == OwnerState::Pixstride),
            "过滤后不该再有归属本应用的行"
        );
        // 同一个判据搬到「交给 LB_ADDSTRING 的字符串」这一层：模型对得上但少送两行，这里照样红。
        assert_eq!(association_lines(&rows, false).len(), 11);
        let lines = association_lines(&rows, true);
        assert_eq!(lines.len(), 8);
        for (line, extension) in lines
            .iter()
            .zip(["bmp", "gif", "webp", "apng", "ico", "cur", "tif", "tiff"])
        {
            assert!(
                line.starts_with(&format!(".{extension}")),
                "过滤后的行序不对：期望 .{extension} 开头，实际 `{line}`"
            );
            assert!(!line.trim().is_empty(), "过滤后不许留下空行");
        }
    }

    #[test]
    fn other_rows_prefer_friendly_name_over_prog_id() {
        let rows = rows_from_probes(&[
            probe("jpg", Some("Other.Viewer"), Some("其他看图器")),
            AssociationProbe {
                extension: "png",
                prog_id: None,
                friendly_app: None,
                read_failed: false,
            },
        ]);
        assert_eq!(
            rows[0].state,
            OwnerState::Other {
                friendly: Some("其他看图器".to_owned()),
                prog_id: Some("Other.Viewer".to_owned()),
            }
        );
        // 友好名和 ProgID 都没有、又没报错：仍然判未知，不去编一个「其他应用」出来。
        assert_eq!(rows[1].state, OwnerState::Unknown);
    }

    /// 下拉项顺序 = 写进 settings.ini 的键序。顺序变了要红——那是在改老用户配置的解释方式。
    #[test]
    fn dropdown_order_matches_persisted_keys() {
        let theme = theme_options();
        assert_eq!(theme.len(), ThemeMode::VALUES.len());
        assert_eq!(
            theme
                .iter()
                .map(|(mode, _)| mode.key())
                .collect::<Vec<_>>()
                .as_slice(),
            ["system", "light", "dark", "contrast"]
        );
        assert_eq!(
            i18n::with_locale(i18n::Locale::ZhCn, || theme
                .iter()
                .map(|(_, key)| t(*key))
                .collect::<Vec<_>>())
            .as_slice(),
            ["跟随系统", "浅色", "深色", "高对比度"]
        );
        assert_eq!(
            LanguageChoice::VALUES
                .iter()
                .map(|(_, key)| *key)
                .collect::<Vec<_>>()
                .as_slice(),
            ["system", "zh-CN", "en"]
        );
        assert_eq!(
            i18n::with_locale(i18n::Locale::En, || LanguageChoice::VALUES
                .iter()
                .map(|(choice, _)| t(language_label(*choice)))
                .collect::<Vec<_>>())
            .as_slice(),
            ["Use system language", "简体中文", "English"]
        );
    }

    /// 「到目录首尾时」的三档 ↔ 三颗单选：一一对应、文案与边界弹窗同源、任何一档下
    /// **有且仅有一颗**处于选中态，并且默认档就落在第一颗上。
    ///
    /// 反向也是判据：把某颗的 `TextKey` 换成另写的一句、把某颗的号对到另一档、或者让这一组
    /// 之外再多出一颗单选，这条都会当场变红——而不是等用户看出「设置里说的和弹窗里说的
    /// 不是一回事」，或者三颗全空点不动。
    #[test]
    fn boundary_radios_match_the_persisted_modes() {
        // 档序 = `settings.ini` 里 `BoundaryMode::VALUES` 的键序 `ask|wrap|stay`。
        assert_eq!(BOUNDARY_RADIOS.len(), BoundaryMode::VALUES.len());
        for (index, (mode, _, key)) in BOUNDARY_RADIOS.iter().copied().enumerate() {
            assert_eq!(
                mode,
                BoundaryMode::VALUES[index].0,
                "第 {index} 颗单选对应的档与落盘键序不一致"
            );
            // 同源证明：这一颗显示的就是 `src/window/boundary.rs` 那三颗在用的同一个 `TextKey`。
            let expected = match mode {
                BoundaryMode::Ask => TextKey::BoundaryAskRadio,
                BoundaryMode::Wrap => TextKey::BoundaryWrapRadio,
                BoundaryMode::Stay => TextKey::BoundaryStayRadio,
            };
            assert_eq!(
                key, expected,
                "{mode:?} 那颗单选的文案与边界弹窗不同源，同一意图出现了两套说法"
            );
        }
        for (index, left) in BOUNDARY_RADIOS.iter().enumerate() {
            for right in &BOUNDARY_RADIOS[index + 1..] {
                assert_ne!(left.0, right.0, "两颗单选对应同一档，会互相抢选中态");
                assert_ne!(
                    left.1, right.1,
                    "两颗单选共用控件号，`GetDlgItem` 只回第一个"
                );
            }
        }
        for &(_, id, _) in BOUNDARY_RADIOS.iter() {
            assert!(
                BROWSING_CONTROLS.contains(&id),
                "单选 {id} 没列进浏览习惯页，翻页时藏不掉"
            );
            assert!(
                THEMED_CONTROL_IDS.contains(&id),
                "单选 {id} 没贴控件子主题，深色下会是深灰字压深底"
            );
            assert!(
                !HINT_IDS.contains(&id),
                "单选 {id} 是可点的控件，不该被当成次要说明换色"
            );
        }
        // 取证脚本 tools/bnd-pref.ps1 按 132–134 读 `BM_GETCHECK`：改号必须同时改量具，
        // 这里先钉住，别让两边悄悄分叉。
        assert_eq!(
            BOUNDARY_RADIOS
                .iter()
                .map(|(_, id, _)| *id)
                .collect::<Vec<_>>(),
            vec![132, 133, 134],
            "三颗单选的控件号变了，取证脚本要跟着改"
        );

        // 任何一档下都恰好一颗选中——`sync_preferences` 就是把这张判据逐颗发给 `BM_SETCHECK`，
        // 所以开窗时的初始态也一定有一颗勾着。
        for (current, _) in BoundaryMode::VALUES {
            let checked: Vec<u16> = BOUNDARY_RADIOS
                .iter()
                .filter(|(mode, _, _)| radio_checked(*mode, current))
                .map(|(_, id, _)| *id)
                .collect();
            assert_eq!(checked.len(), 1, "{current:?} 档下有 {checked:?} 颗选中");
        }
        let default = Preferences::default().boundary;
        assert_eq!(default, BoundaryMode::Ask);
        assert_eq!(
            BOUNDARY_RADIOS
                .iter()
                .filter(|(mode, _, _)| radio_checked(*mode, default))
                .map(|(_, id, _)| *id)
                .collect::<Vec<_>>(),
            vec![BND_ASK],
            "默认档必须一打开窗口就落在第一颗上"
        );
    }

    /// 语言说明要说的是「现在到底哪套文案在跑」：取运行期生效的 locale，不是下拉里那个配置键。
    /// 选「跟随系统」时键是 `system`，这句里出现的必须是简体中文 / English 本身。
    #[test]
    fn language_note_names_the_effective_language_not_the_key() {
        let zh = i18n::with_locale(i18n::Locale::ZhCn, effective_language_name);
        let en = i18n::with_locale(i18n::Locale::En, effective_language_name);
        assert_eq!(zh, "简体中文");
        assert_eq!(en, "English");
        // 这两串都不是落盘键，也不许把占位符原样留在界面上。
        assert!(!zh.contains("system") && !en.contains("system"));
        for locale in [i18n::Locale::ZhCn, i18n::Locale::En] {
            let sentence = i18n::with_locale(locale, || {
                formatted(
                    PageKey::SettingsLanguageCurrent,
                    &[effective_language_name()],
                )
            });
            assert!(!sentence.contains('{'), "占位符没填上：{sentence}");
            assert!(
                sentence.contains(if locale == i18n::Locale::ZhCn { zh } else { en }),
                "这句没点明生效的语言：{sentence}"
            );
        }
    }

    #[test]
    fn outcome_defaults_to_nothing_changed() {
        assert_eq!(
            SettingsOutcome::default(),
            SettingsOutcome {
                language_changed: false,
                appearance_changed: false,
                startup_view_changed: false,
                nearest_changed: false,
                open_input_dialog: false,
            }
        );
    }

    /// 显示文本要带前导点；Pixstride 行用品牌名（不译），未知行跟随当前语言。
    #[test]
    fn row_text_carries_the_dotted_extension() {
        let ours = AssociationRow {
            extension: "jpeg",
            state: OwnerState::Pixstride,
        };
        let text = i18n::with_locale(i18n::Locale::En, || row_text(&ours));
        assert!(text.starts_with(".jpeg"), "实际文本：{text}");
        assert!(text.contains("Pixstride"), "实际文本：{text}");
        let unknown = AssociationRow {
            extension: "cur",
            state: OwnerState::Unknown,
        };
        let text = i18n::with_locale(i18n::Locale::En, || row_text(&unknown));
        assert!(text.starts_with(".cur"), "实际文本：{text}");
        assert!(text.contains("Unknown"), "实际文本：{text}");
    }
}
