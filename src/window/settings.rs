//! 设置窗口：外观和语言 / 浏览习惯 / 默认应用（定稿规格 §7、§8）。
//!
//! 形态：全项目只有这一个设置窗口。三个入口（菜单条「设置」、Alt+S、画布入口）在 `src/app.rs`
//! 汇聚成 `WindowAction::OpenSettings` 后调用 [`show`]，不存在第二种窗口或第二种形态。
//!
//! 生效时机：窗口里**没有「确定」按钮**。主题、语言与四个偏好项一改动就立刻写盘并自绘本窗口，
//! 关掉窗口也不回滚。返回值只用于告知主控哪些「跨窗口影响」需要落地（主窗口菜单与标题、
//! 画布渲染快照，以及要不要接着开键鼠对话框——两层模态嵌套会把看图本身挡住）。
//!
//! 线程归属：窗口过程、`Surface`、`ResolvedAppearance` 一律只在 UI 线程。默认应用页的归属查询
//! 可能慢（注册表 + shell 解析），放到一次性后台线程执行，结果用 `PostMessageW` 送回对话框；
//! 那条线程只持有窗口句柄的数值副本，不碰任何对话框状态，投递前先判活。
//!
//! 排版：模板只负责建控件——控件类、样式、以及按创建顺序排好的 Tab 环，坐标不当真。真实位置与
//! 尺寸在 `WM_INITDIALOG`（字体应用之后）按三页各自的 DIP 几何表做一次 `SetWindowPos` 落位，
//! 换算只走一次 `px = dip * dpi / 96`（`dpi` 取 `GetDpiForWindow`，取不到按 96），此后不再二次
//! 缩放；窗口高度随页走。排版逻辑（三页导航、每页分组顺序、行节奏、说明位置、按钮落位）照稿子 §7，
//! 尺寸与颜色跟原生走：字号交给系统消息字体，层级靠加粗与行距，行高用实测字高加原生留白。
//!
//! 颜色：本文件不出现任何硬编码色值，取色全部走 `Palette` 角色 + `Surface` 的六类着色消息。
//! 高对比度下 `hint == text` 由 `src/theme.rs` 保证，次要说明因此不会靠变灰表达。

use std::ffi::c_void;

use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        CreateFontIndirectW, DeleteObject, GetDC, GetObjectW, GetTextExtentPoint32W, HDC, HFONT,
        HGDIOBJ, InvalidateRect, LOGFONTW, ReleaseDC, SelectObject, SetTextColor,
    },
    UI::{
        Controls::{BST_CHECKED, BST_UNCHECKED},
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CB_ADDSTRING,
            CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
            EndDialog, GWLP_USERDATA, GetClientRect, GetDlgCtrlID, GetDlgItem, GetWindowLongPtrW,
            GetWindowRect, IDCANCEL, IsWindow, LB_ADDSTRING, LB_GETCURSEL, LB_GETITEMHEIGHT,
            LB_RESETCONTENT, LB_SETCURSEL, LBN_DBLCLK, LBN_SELCHANGE, LBS_NOINTEGRALHEIGHT,
            LBS_NOTIFY, MSG, PM_REMOVE, PeekMessageW, PostMessageW, SW_HIDE, SW_SHOW,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendDlgItemMessageW, SendMessageW,
            SetDlgItemTextW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
            WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT,
            WM_CTLCOLORLISTBOX, WM_CTLCOLORMSGBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETFONT,
            WM_INITDIALOG, WM_SETFONT, WM_USER, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
        },
    },
};

use crate::{
    i18n::{self, TextKey, WideString, t},
    page_text::{PageKey, p},
    settings::{Preference, Preferences},
    theme::{self, LanguageChoice, ResolvedAppearance, ThemeMode},
    window::{
        associations::{self, AssociationProbe},
        dialog_template::{BUTTON, COMBOBOX, DialogTemplate, LISTBOX, STATIC},
        surface::Surface,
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
// 排版（DESIGN-SPEC §7：外壳 630 宽、左导航 135、正文内边距 17×19、行两端对齐）
//
// 口径：模板只负责「建出控件」——控件类、样式、以及按创建顺序排好的 Tab 环，坐标一律不当真。
// 真实落位在 `WM_INITDIALOG`（字体应用之后）做一次 `SetWindowPos`：三页各有一张 DIP 几何表，
// 换算只发生一次，`px = dip * dpi / 96`，`dpi` 取 `GetDpiForWindow`（取不到按 96）。
// 上一版把像素折成对话框单位（`dlu`）交给模板排版，而对话框单位取决于模板字体的真实基准，
// 168 DPI 下基准与假设的 8 单位/像素不符，整套几何被统一拉伸。那条换算已删除，不留两套口径。
//
// 尺寸跟原生走、排版逻辑跟稿子走：三页的分组顺序、行节奏、说明文字位置、按钮落位照 §7，
// 行高用实测字高 + 原生留白，字号一律交给系统消息字体，层级靠加粗与间距（同 `src/window/info.rs`）。
// ---------------------------------------------------------------------------

/// 稿子 §7 的外壳宽（DIP）。
const SHEET_WIDTH_DIP: i32 = 630;
/// 左导航宽（DIP）。稿子是 135，但那是 `Appearance & language` 的宽度；本页文案写成
/// `Appearance and language`（实测 139 DIP），照 135 摆会把第一项截成「Appearance and languag」。
/// 导航宽属于「尺寸跟原生走」那一档，这里让文案而不是画布说话，取 150。
const NAV_WIDTH_DIP: i32 = 150;
/// 正文左右内边距（稿子 `.pref-content` 的 19px）。
const CONTENT_PAD_DIP: i32 = 19;
/// 正文上边距（稿子 17px；原生没有自绘标题栏那一行，收到 14）。
const CONTENT_TOP_DIP: i32 = 14;
/// 分组之间的空档（稿子 `h3 { margin-bottom: 12px }`，按原生观感收到 8）。
const BLOCK_DIP: i32 = 8;
/// 行内上下留白（稿子 `.pref-row { padding: 10px 0 }` 折到单侧 9）。
const ROW_GAP_DIP: i32 = 9;
/// 页脚带高度：关闭按钮 + 上下留白。
const FOOT_H_DIP: i32 = 46;
/// 原生按钮高与下拉选择行高（DIP）。
const CONTROL_H_DIP: i32 = 24;
/// 控件列宽（稿子 `max-width:57%` × 正文 457 ≈ 260）。
const CONTROL_W_DIP: i32 = 260;
/// 标签列与控件列的间隙（稿子 `.pref-row { gap: 12px }`）。
const COL_GAP_DIP: i32 = 12;
/// 同一行里两个控件之间的间隙（DIP）。
const WIDE_GAP_DIP: i32 = 10;
/// 页脚「关闭」宽度（DIP）。
const CLOSE_W_DIP: i32 = 88;
/// 普通动作按钮的宽度（DIP）。按最长文案取（「Confirm in Windows…」116、「Keyboard and mouse…」120
/// 再加左右留白），而不是把按钮拉成控件列那么宽——260 宽的「关闭」式大按钮是网页腔，不是原生腔。
const ACTION_W_DIP: i32 = 150;
/// 短动作按钮（「重新查询 / Check again」64 DIP + 留白）。
const SHORT_W_DIP: i32 = 110;
/// 右键入口两个动词按钮的宽度（DIP）：「移除入口 / Remove entry」实测 73。
const ENTRY_W_DIP: i32 = 96;
const REMOVE_ENTRY_W_DIP: i32 = 116;
/// 右键入口那一行左侧说明文字的宽度（DIP，实测 161）。
const ENTRY_LABEL_W_DIP: i32 = 175;
/// 列表/下拉边框占掉的那一档（DIP），给滚动条与描边留余量。
const LIST_FRAME_DIP: i32 = 6;
/// 量不到字体时的兜底制式（DIP）：96 DPI 下系统消息字体的常规字高与列表行高。
const FALLBACK_LINE_DIP: i32 = 16;
const FALLBACK_ITEM_DIP: i32 = 18;

/// 正文左边界：导航列之后再加一份内边距。
const CONTENT_X_DIP: i32 = NAV_WIDTH_DIP + CONTENT_PAD_DIP;
/// 正文宽度。
const CONTENT_W_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_X_DIP - CONTENT_PAD_DIP;
/// 控件列左边界（右对齐）。
const CONTROL_X_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_PAD_DIP - CONTROL_W_DIP;
/// 标签列宽度。
const LABEL_W_DIP: i32 = CONTROL_X_DIP - COL_GAP_DIP - CONTENT_X_DIP;
/// 正文右边界。
const RIGHT_EDGE_DIP: i32 = SHEET_WIDTH_DIP - CONTENT_PAD_DIP;

/// 稿子「默认应用」页的样稿高度。实现按实测字高排版，这个数只当模板的占位尺寸用。
const DESIGN_DEFAULTS_DIP: i32 = 341;
/// 稿子的两档样稿高度与允许偏差（百分比）。布局是量出来的、不是照抄稿子的，
/// 所以它们只在单测里钉住「别把窗口做跑偏」（±12%）。
#[cfg(test)]
const DESIGN_APPEARANCE_DIP: i32 = 286;
#[cfg(test)]
const DESIGN_TOLERANCE: i32 = 12;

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

/// 一次实测推出的排版制式，全部以 DIP 记。像素只在这里出现一次（量完立刻折回 DIP），
/// 落位时再由 [`sc`] 乘回 DPI，因此不存在第二次缩放。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Metrics {
    /// 正文行高（对话框字体的实测字高）。
    line: i32,
    /// 行距 = 字高 + 行内留白。三页共用这一个数，翻页时行节奏不会跳。
    row: i32,
    /// 列表/下拉的一行高度。
    item: i32,
    /// 归属列表装下全部后缀所需的高度。
    list: i32,
}

impl Metrics {
    /// 组合框要的窗口高度。实测：闭合时系统把窗口收到选择行那么高（请求 147px → 实际 38px），
    /// 展开高度才跟着请求走（请求 147px → 列表 147px），所以给足 `items` 行不会压到下面的控件。
    fn combo_drop(&self, items: usize) -> i32 {
        items.max(1) as i32 * self.item + LIST_FRAME_DIP
    }
}

/// 把实测到的像素制式折成 DIP 制式。像素只在这一步进布局，折回 DIP 之后只剩整数乘除，
/// 由 [`sc`] 一次乘回 DPI——抽成纯函数是为了让「窗口尺寸 = DIP × dpi / 96」能在没有窗口的情况下验。
///
/// 向上取整（[`dip_up`]）用在这里：字高少让一像素，行文字就被裁；列表少让一像素，
/// 第 11 行就退化成滚动条。
fn metrics_from_px(dpi: i32, line_px: i32, item_px: i32) -> Metrics {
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
    }
}

/// 量一次排版制式。字高与列表行高都从窗口自己的字体和控件上读，不猜常量：
/// 猜错就会在行数明明装得下时多挂一根滚动条，或者把第 11 行裁掉半行。
fn measure_metrics(dialog: HWND) -> Metrics {
    let dpi = window_dpi(dialog);
    let mut line_px = 0;
    let mut item_px = 0;
    // SAFETY: 查询本线程刚创建的对话框的 DC，只读；下面与 `ReleaseDC` 严格配对。
    let dc = unsafe { GetDC(Some(dialog)) };
    if !dc.0.is_null() {
        // 对话框字体由模板的 DS_SETFONT 按本窗口 DPI 放好；这里只借句柄，绝不释放。
        // SAFETY: dialog 属于当前线程，WM_GETFONT 只读字体句柄。
        let font = HFONT(unsafe { SendMessageW(dialog, WM_GETFONT, None, None) }.0 as *mut c_void);
        // SAFETY: font 可能是空句柄，SelectObject 此时只是原样返回、不改变 DC。
        let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
        let probe: Vec<u16> = "Ag".encode_utf16().collect();
        let mut size = SIZE::default();
        // SAFETY: dc 有效，probe 活到调用结束，size 是本函数的可写局部量。
        let measured = unsafe { GetTextExtentPoint32W(dc, &probe, &raw mut size) };
        // 量失败（返回 FALSE）时 size 是初值，不能当真，交给下面的兜底。
        if measured.as_bool() {
            line_px = size.cy;
        }
        // SAFETY: 归还 DC 前把原字体选回去，别把借用留在系统 DC 上。
        unsafe { SelectObject(dc, previous) };
        // SAFETY: 列表控件由本对话框创建，LB_GETITEMHEIGHT 只读。
        item_px = control(dialog, ASSOC_LIST)
            .map(|list| unsafe { SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None) }.0)
            .unwrap_or(0) as i32;
        // SAFETY: 与上面的 GetDC 配对，此后不再使用该 DC。
        unsafe { ReleaseDC(Some(dialog), dc) };
    }
    metrics_from_px(dpi, line_px, item_px)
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

/// 整页布局：先摆当前页的正文，再补上常驻的导航列与页脚按钮。
fn page_layout(page: Page, m: &Metrics) -> PageLayout {
    let height = page_dip_height(page, m);
    let mut slots = match page {
        Page::Appearance => appearance_slots(m),
        Page::Browsing => browsing_slots(m, height),
        Page::Defaults => defaults_slots(m, &defaults_rows(m)),
    };
    // 导航列表吃满内容区（稿子 §7.2 的左栏），不是「三行文本配一屏空白」。
    slots.push((NAV_ID, [0, 0, NAV_WIDTH_DIP, height - FOOT_H_DIP]));
    slots.push((
        CLOSE_ID,
        [
            RIGHT_EDGE_DIP - CLOSE_W_DIP,
            center_in(height - FOOT_H_DIP, FOOT_H_DIP, CONTROL_H_DIP),
            CLOSE_W_DIP,
            CONTROL_H_DIP,
        ],
    ));
    PageLayout {
        width: SHEET_WIDTH_DIP,
        height,
        slots,
    }
}

/// 外观页与浏览页同高（稿子两页一样），默认应用页更高——归属列表那 11 行必须整段装下。
fn page_dip_height(page: Page, m: &Metrics) -> i32 {
    match page {
        Page::Appearance | Page::Browsing => appearance_height(m),
        Page::Defaults => defaults_rows(m).height,
    }
}

/// 外观页高度：标题、主题、界面语言、强调色标题、两条说明各占一行，强调色那段说明占两行正文，
/// 另加两处分组空档与页脚带。与 [`appearance_slots`] 用的是同一套行位置——高度由行的下边界推出，
/// 不是先定一个数再把内容吊进去。
fn appearance_height(m: &Metrics) -> i32 {
    CONTENT_TOP_DIP + m.row * 6 + hint_block(m) + BLOCK_DIP * 2 + FOOT_H_DIP
}

/// 强调色说明那一整段：两行正文 + 一次行距。按正文行数而不是按「两个整行」给高度，
/// 段落之后的空档才与其余行距相等，不会凭空多出一档。
fn hint_block(m: &Metrics) -> i32 {
    m.line * HINT_LINES + ROW_GAP_DIP
}

/// 强调色说明在正文宽度下要折的行数（实测英文 549 DIP / 正文 442 DIP）。
const HINT_LINES: i32 = 2;

/// 默认应用页的行位置。列表页天生比表单页密，行高按控件类型给，但顺序与分组照稿子 §7.3/§8。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DefaultsRows {
    heading: i32,
    heading_h: i32,
    note: i32,
    note_h: i32,
    actions: i32,
    list: i32,
    status: i32,
    status_h: i32,
    explorer: i32,
    footer: i32,
    height: i32,
}

fn defaults_rows(m: &Metrics) -> DefaultsRows {
    let heading_h = m.line + 6;
    let note_h = m.line + 4;
    let action_h = CONTROL_H_DIP + 2;
    let status_h = m.line + 4;
    let heading = CONTENT_TOP_DIP - 6;
    let note = heading + heading_h;
    let actions = note + note_h;
    let list = actions + action_h + 2;
    let status = list + m.list + 2;
    let explorer = status + status_h + 2;
    let footer = explorer + action_h;
    DefaultsRows {
        heading,
        heading_h,
        note,
        note_h,
        actions,
        list,
        status,
        status_h,
        explorer,
        footer,
        height: footer + FOOT_H_DIP,
    }
}

/// 外观和语言页（稿子 §7.1：标题 → 主题 → 界面语言 → 强调色一段 → 两条说明）。
fn appearance_slots(m: &Metrics) -> Vec<(u16, [i32; 4])> {
    let row = m.row;
    let heading = CONTENT_TOP_DIP;
    let theme = heading + row + BLOCK_DIP;
    let language = theme + row;
    let accent = language + row + BLOCK_DIP;
    let hint = accent + row;
    let note = hint + hint_block(m);
    let apply = note + row;
    let label = |y: i32, width: i32| [CONTENT_X_DIP, center_in(y, row, m.line), width, m.line];
    vec![
        (APPEARANCE_HEADING, label(heading, CONTENT_W_DIP)),
        (THEME_LABEL, label(theme, LABEL_W_DIP)),
        (
            THEME_COMBO,
            [
                CONTROL_X_DIP,
                center_in(theme, row, CONTROL_H_DIP),
                CONTROL_W_DIP,
                m.combo_drop(theme_options().len()),
            ],
        ),
        (LANGUAGE_LABEL, label(language, LABEL_W_DIP)),
        (
            LANGUAGE_COMBO,
            [
                CONTROL_X_DIP,
                center_in(language, row, CONTROL_H_DIP),
                CONTROL_W_DIP,
                m.combo_drop(LanguageChoice::VALUES.len()),
            ],
        ),
        (ACCENT_LABEL, label(accent, CONTENT_W_DIP)),
        // 强调色说明在英文下要折两行（实测 549 DIP / 正文 442 DIP），按两行正文给高度。
        (
            ACCENT_HINT,
            [
                CONTENT_X_DIP,
                center_in(hint, row, m.line),
                CONTENT_W_DIP,
                m.line * HINT_LINES,
            ],
        ),
        (ACCENT_NOTE, label(note, CONTENT_W_DIP)),
        (APPLY_NOTE, label(apply, CONTENT_W_DIP)),
    ]
}

/// 浏览习惯页（稿子 §7.2：标题 → 四个勾选 → 正文底部一个入口按钮）。
fn browsing_slots(m: &Metrics, height: i32) -> Vec<(u16, [i32; 4])> {
    let row = m.row;
    let heading = CONTENT_TOP_DIP;
    let first = heading + row + BLOCK_DIP;
    let mut slots = vec![(
        BROWSING_HEADING,
        [
            CONTENT_X_DIP,
            center_in(heading, row, m.line),
            CONTENT_W_DIP,
            m.line,
        ],
    )];
    for (index, (_, _, id)) in PREFERENCES.iter().copied().enumerate() {
        // 勾选框自带方框，不需要另开标签列：整行宽度给它，长文案才不会截字。
        slots.push((
            id,
            [
                CONTENT_X_DIP,
                first + index as i32 * row,
                CONTENT_W_DIP,
                row,
            ],
        ));
    }
    // 稿子把入口放在正文底部：贴住页脚带上沿，与「关闭」同一套左右留白、同一个右边界。
    let foot_pad = (FOOT_H_DIP - CONTROL_H_DIP) / 2;
    slots.push((
        INPUT_BUTTON,
        [
            RIGHT_EDGE_DIP - ACTION_W_DIP,
            height - FOOT_H_DIP - foot_pad - CONTROL_H_DIP,
            ACTION_W_DIP,
            CONTROL_H_DIP,
        ],
    ));
    slots
}

/// 默认应用页（稿子 §7.3 / §8：标题 → 说明 → 操作行 → 11 行列表 → 状态行 → 右键入口 → 页脚）。
fn defaults_slots(m: &Metrics, r: &DefaultsRows) -> Vec<(u16, [i32; 4])> {
    let label = |y: i32, row_h: i32, width: i32| {
        [CONTENT_X_DIP, center_in(y, row_h, m.line), width, m.line]
    };
    // 宽度都按实测文案取（见上面几个 `*_W_DIP`），不留「拉平控件列」那种网页式大按钮。
    let confirm_w = ACTION_W_DIP;
    let filter_w = ACTION_W_DIP;
    let requery_w = SHORT_W_DIP;
    let entry_label_w = ENTRY_LABEL_W_DIP;
    let entry_w = ENTRY_W_DIP;
    let remove_w = REMOVE_ENTRY_W_DIP;
    let action_h = CONTROL_H_DIP + 2;
    let action_y = center_in(r.actions, action_h, CONTROL_H_DIP);
    let entry_y = center_in(r.explorer, action_h, CONTROL_H_DIP);
    vec![
        (
            DEFAULTS_HEADING,
            label(r.heading, r.heading_h, CONTENT_W_DIP),
        ),
        (DEFAULTS_NOTE, label(r.note, r.note_h, CONTENT_W_DIP)),
        // 操作行：去 Windows 里确认（左）｜筛选（右二）｜重新查询（右）。
        (
            CONFIRM_WINDOWS,
            [CONTENT_X_DIP, action_y, confirm_w, CONTROL_H_DIP],
        ),
        (
            FILTER_OTHER,
            [
                RIGHT_EDGE_DIP - requery_w - WIDE_GAP_DIP - filter_w,
                action_y,
                filter_w,
                CONTROL_H_DIP,
            ],
        ),
        (
            REQUERY,
            [
                RIGHT_EDGE_DIP - requery_w,
                action_y,
                requery_w,
                CONTROL_H_DIP,
            ],
        ),
        (ASSOC_LIST, [CONTENT_X_DIP, r.list, CONTENT_W_DIP, m.list]),
        (
            ASSOC_STATUS,
            label(r.status, r.status_h, CONTENT_W_DIP - requery_w),
        ),
        // 右键入口自成一行：说明在左，登记/撤销两个动作在右（§8 把它与「谁是默认应用」分开讲）。
        (
            EXPLORER_HEADING,
            [
                CONTENT_X_DIP,
                center_in(r.explorer, action_h, m.line),
                entry_label_w,
                m.line,
            ],
        ),
        (
            EXPLORER_ADD,
            [
                RIGHT_EDGE_DIP - remove_w - COL_GAP_DIP - entry_w,
                entry_y,
                entry_w,
                CONTROL_H_DIP,
            ],
        ),
        (
            EXPLORER_REMOVE,
            [RIGHT_EDGE_DIP - remove_w, entry_y, remove_w, CONTROL_H_DIP],
        ),
        // 入口的操作结果与「关闭」共用页脚那一行：说明在左，动作在右。
        (
            EXPLORER_STATUS,
            [
                CONTENT_X_DIP,
                center_in(r.footer, FOOT_H_DIP, m.line),
                CONTENT_W_DIP - CLOSE_W_DIP - COL_GAP_DIP,
                m.line,
            ],
        ),
    ]
}

/// 尾部省略号（`SS_ENDELLIPSIS`）。windows 0.62 把它与其余 `SS_*` 放在
/// `Win32::System::SystemServices::STATIC_STYLES` 里，而该 feature 没在本项目开启、Cargo.toml
/// 又不许动，所以按 winuser.h 的常量就地定义（与 crate 内 `STATIC_STYLES(16384u32)` 同值）。
/// 用法同 `src/window/choice.rs` 的 `SS_CENTER`。
const SS_ENDELLIPSIS: u32 = 0x4000;

const NAV_ID: u16 = 100;
const CLOSE_ID: u16 = 101;

const APPEARANCE_HEADING: u16 = 110;
const THEME_LABEL: u16 = 111;
const THEME_COMBO: u16 = 112;
const LANGUAGE_LABEL: u16 = 113;
const LANGUAGE_COMBO: u16 = 114;
const ACCENT_LABEL: u16 = 115;
const ACCENT_HINT: u16 = 116;
const ACCENT_NOTE: u16 = 117;
const APPLY_NOTE: u16 = 118;

const BROWSING_HEADING: u16 = 120;
const PREF_REMEMBER: u16 = 121;
const PREF_NATIVE: u16 = 122;
const PREF_NEAREST: u16 = 123;
const PREF_RECYCLE: u16 = 124;
const INPUT_BUTTON: u16 = 125;

const DEFAULTS_HEADING: u16 = 130;
const DEFAULTS_NOTE: u16 = 131;
const ASSOC_LIST: u16 = 132;
const ASSOC_STATUS: u16 = 133;
const FILTER_OTHER: u16 = 134;
const CONFIRM_WINDOWS: u16 = 135;
const REQUERY: u16 = 136;
const EXPLORER_HEADING: u16 = 137;
const EXPLORER_ADD: u16 = 138;
const EXPLORER_REMOVE: u16 = 139;
const EXPLORER_STATUS: u16 = 140;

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
const APPEARANCE_CONTROLS: &[u16] = &[
    APPEARANCE_HEADING,
    THEME_LABEL,
    THEME_COMBO,
    LANGUAGE_LABEL,
    LANGUAGE_COMBO,
    ACCENT_LABEL,
    ACCENT_HINT,
    ACCENT_NOTE,
    APPLY_NOTE,
];
const BROWSING_CONTROLS: &[u16] = &[
    BROWSING_HEADING,
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
    INPUT_BUTTON,
];
const DEFAULTS_CONTROLS: &[u16] = &[
    DEFAULTS_HEADING,
    DEFAULTS_NOTE,
    ASSOC_LIST,
    ASSOC_STATUS,
    FILTER_OTHER,
    CONFIRM_WINDOWS,
    REQUERY,
    EXPLORER_HEADING,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    EXPLORER_STATUS,
];

/// 次要说明：只换 `hint` 色，不换字号（§0.1）。高对比度下 `hint` 等于正文色，由 theme 保证，
/// 所以次要信息永远不会靠「变灰」这一条腿说话。
const HINT_IDS: &[u16] = &[
    ACCENT_HINT,
    ACCENT_NOTE,
    APPLY_NOTE,
    DEFAULTS_NOTE,
    ASSOC_STATUS,
    EXPLORER_STATUS,
];
/// 分区标题：与正文同族同字号，只把字重提到半粗（§0.1 的 `h3` = 600）。
const HEADING_IDS: &[u16] = &[
    APPEARANCE_HEADING,
    BROWSING_HEADING,
    DEFAULTS_HEADING,
    EXPLORER_HEADING,
];

/// 需要贴深浅子主题的通用控件（列表、下拉、按钮）；纯文本静态控件不吃主题。
const THEMED_CONTROL_IDS: &[u16] = &[
    NAV_ID,
    CLOSE_ID,
    THEME_COMBO,
    LANGUAGE_COMBO,
    // 四颗浏览页复选框以前不在这里，深色档下它们的文字是 uxtheme 按浅色画的深灰，
    // 压在深色对话框底上几乎读不出来（用户实拍）。`SetWindowTheme` 管得住 BUTTON 的
    // 字色；`WM_CTLCOLORBTN` 改不了主题画的字，加那条属于假修。
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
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

/// 浏览习惯页的四行。顺序与设计稿一致：记住窗口 → 原始像素 → 最近邻 → 回收站确认。
/// 第 3 列是对应的控件号，勾一下就直接走 `Preferences::toggle` 落盘。
const PREFERENCES: [(Preference, TextKey, u16); 4] = [
    (
        Preference::RememberWindow,
        TextKey::SettingsRememberWindow,
        PREF_REMEMBER,
    ),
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
        Preference::ConfirmRecycle,
        TextKey::SettingsConfirmRecycle,
        PREF_RECYCLE,
    ),
];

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

    // 外观和语言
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
    sheet.add(
        STATIC,
        ACCENT_LABEL,
        t(TextKey::SettingsAccent),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ACCENT_HINT,
        t(TextKey::SettingsAccentHint),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ACCENT_NOTE,
        p(PageKey::SettingsAccentNote),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        APPLY_NOTE,
        p(PageKey::SettingsApplyNote),
        PLACEHOLDER,
        0,
    );

    // 浏览习惯
    sheet.add(
        STATIC,
        BROWSING_HEADING,
        t(TextKey::SettingsPageBrowsing),
        PLACEHOLDER,
        0,
    );
    for (_, key, id) in PREFERENCES.iter().copied() {
        sheet.add(
            BUTTON,
            id,
            t(key),
            PLACEHOLDER,
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        );
    }
    sheet.add(
        BUTTON,
        INPUT_BUTTON,
        t(TextKey::SettingsInputButton),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );

    // 默认应用
    sheet.add(
        STATIC,
        DEFAULTS_HEADING,
        p(PageKey::SettingsDefaultsHeading),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        DEFAULTS_NOTE,
        p(PageKey::SettingsDefaultsNote),
        PLACEHOLDER,
        0,
    );
    // 创建顺序就是 Tab 环（§7.4：在 Windows 中确认… → 仅看其他或未知 → 列表 → 重新查询 → 右键入口）。
    // 位置全部交给 `relayout`，所以这里换序不影响版面——但换序会改环序，别顺手改。
    sheet.add(
        BUTTON,
        CONFIRM_WINDOWS,
        p(PageKey::SettingsConfirmInWindows),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    sheet.add(
        BUTTON,
        FILTER_OTHER,
        p(PageKey::SettingsFilterOther),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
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
        REQUERY,
        t(TextKey::SettingsAssociationRefresh),
        PLACEHOLDER,
        WS_TABSTOP.0,
    );
    // 资源管理器右键入口单独成区（§8）：登记右键命令和「谁是默认应用」是两件事。
    sheet.add(
        STATIC,
        EXPLORER_HEADING,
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
    let label = format!(".{}", row.extension);
    // 后缀列固定宽度，11 行的归属才成列；用于对齐的空格不属于文案内容。
    format!("{label:<7}{owner}")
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
}

impl<'a> Session<'a> {
    fn new(owner: HWND, preferences: &'a mut Preferences) -> Self {
        // 外观要在 `preferences` 移进结构体之前读，否则结构体字面量里就出现「先借走再读」。
        let appearance = ResolvedAppearance::current(preferences.theme);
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
            1
        }
        (EXPLORER_REMOVE, CLICKED) => {
            session.explorer = explorer_feedback(associations::remove_explorer_verb(), false);
            set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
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
        (EXPLORER_HEADING, TextKey::SettingsExplorerEntry),
        (CLOSE_ID, TextKey::DialogClose),
        (ACCENT_LABEL, TextKey::SettingsAccent),
        (ACCENT_HINT, TextKey::SettingsAccentHint),
        (INPUT_BUTTON, TextKey::SettingsInputButton),
        (REQUERY, TextKey::SettingsAssociationRefresh),
        (EXPLORER_ADD, TextKey::SettingsExplorerAdd),
        (EXPLORER_REMOVE, TextKey::SettingsExplorerRemove),
    ];
    for (id, key) in keyed {
        set_text(dialog, id, t(key));
    }
    set_text(dialog, THEME_LABEL, p(PageKey::SettingsAppTheme));
    set_text(dialog, LANGUAGE_LABEL, p(PageKey::SettingsDisplayLanguage));
    set_text(dialog, ACCENT_NOTE, p(PageKey::SettingsAccentNote));
    set_text(dialog, APPLY_NOTE, p(PageKey::SettingsApplyNote));
    for &(_, key, id) in PREFERENCES.iter() {
        set_text(dialog, id, t(key));
    }
    set_text(
        dialog,
        DEFAULTS_HEADING,
        p(PageKey::SettingsDefaultsHeading),
    );
    set_text(dialog, DEFAULTS_NOTE, p(PageKey::SettingsDefaultsNote));
    set_text(dialog, FILTER_OTHER, p(PageKey::SettingsFilterOther));
    set_text(
        dialog,
        CONFIRM_WINDOWS,
        p(PageKey::SettingsConfirmInWindows),
    );
    set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
    fill_navigation(dialog, session);
    fill_comboboxes(dialog, session);
    refresh_association_list(dialog, session);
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

fn sync_preferences(dialog: HWND, session: &Session<'_>) {
    for (preference, _, id) in PREFERENCES.iter().copied() {
        set_check(dialog, id, session.preferences.enabled(preference));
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
        let px = 17 * dpi / 96;
        metrics_from_px(dpi, px, px)
    }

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

    /// 三页高度：外观与浏览同高、默认应用页更高，且都落在稿子样稿的 ±12% 之内（每档 DPI 都查）。
    #[test]
    fn page_heights_follow_the_page_and_stay_near_the_sheet() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            let appearance = page_dip_height(Page::Appearance, &m);
            let browsing = page_dip_height(Page::Browsing, &m);
            let defaults = page_dip_height(Page::Defaults, &m);
            assert_eq!(appearance, browsing, "外观页与浏览页共用一个高度");
            assert!(
                defaults > appearance,
                "默认应用页要更高才装得下归属列表：{defaults} vs {appearance}"
            );
            for (label, got, target) in [
                ("外观", appearance, DESIGN_APPEARANCE_DIP),
                ("默认应用", defaults, DESIGN_DEFAULTS_DIP),
            ] {
                let slack = target * DESIGN_TOLERANCE / 100;
                assert!(
                    (got - target).abs() <= slack,
                    "dpi={dpi} 时{label}页 {got} DIP 超出稿子 {target} ±{DESIGN_TOLERANCE}%"
                );
            }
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

    /// 同一页的控件不许互相压格。组合框除外：实测它的窗口高度是「下拉展开高度」，
    /// 闭合时系统把窗口收到选择行那一档（请求 147px → 窗口 38px），压不到下面的控件。
    #[test]
    fn controls_on_a_page_do_not_overlap() {
        let m = metrics_at(168);
        let dropdowns = [THEME_COMBO, LANGUAGE_COMBO];
        for page in [Page::Appearance, Page::Browsing, Page::Defaults] {
            let layout = page_layout(page, &m);
            let boxes: Vec<_> = layout
                .slots
                .iter()
                .filter(|(id, _)| !dropdowns.contains(id))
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
    /// 清单完整性写成断言，是为了以后**新增控件时漏加**会当场红，而不是等下一轮截图。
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

    /// 三页控件互不相交，且不含常驻控件。撞号会让 `GetDlgItem` 只回第一个匹配窗口，
    /// 另一页的控件既显示不出来也隐藏不掉——「翻页后界面不变」的一类真实成因，在常量层先判住。
    #[test]
    fn page_control_sets_are_disjoint_and_complete() {
        let sets = [APPEARANCE_CONTROLS, BROWSING_CONTROLS, DEFAULTS_CONTROLS];
        assert_eq!(sets[0].len(), 9);
        assert_eq!(sets[1].len(), 6);
        assert_eq!(sets[2].len(), 11);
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
