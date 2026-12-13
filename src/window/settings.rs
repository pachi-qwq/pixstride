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
//! 排版：向 Snipaste 的设置对话框看齐（设计稿 `DESIGN-snipaste-ui-20261213.md`，
//! 在基准目录 `pixstride-bench` 下，下称「稿子」）。
//! 顶部一条自绘标签条换页，页面内容一律装进组框，组标题压在框线上沿；组框由**父窗口自绘**
//! （`WM_PAINT` 里画框线 + 断线让位给标题），不再用 `BS_GROUPBOX` 子窗口——那种窗口内部透明，
//! 与 `WS_CLIPCHILDREN` 一起会把父窗口的铺底裁掉，组内永远没人画（鬼影与黑块的根因）；
//! 一行一个决定，标签列与值列各成一条竖线，标签列宽**按当前页实测**；长说明搬进 `ⓘ` 的 tooltip
//! （判据见稿子 §4：只有「解释为什么」的句子才搬，「说要做什么」留在正文，原文一个字不改）。
//! 窗口尺寸随页走：高度 = 内容自然高度，超过监视器工作区预算才压该页指定的 flex 控件
//! （默认应用页是归属列表），压到下限仍超就返回溢出信号——任何其它控件都不许被压、不许裁字。
//! 宽度同理，夹在 `SHEET_MIN_W_DIP..SHEET_MAX_W_DIP` 之间，标签条放不下就整窗加宽。
//!
//! 上一轮的 Directory Opus 式排版（左导航列表 + 页标题 + 全窗共用一条写死的值列）整体作废：
//! 导航列表换成标签条，页标题删掉（标签本身就是标题），值列改成每页自己量。
//!
//! 模板只负责建控件——控件类、样式、以及按创建顺序排好的 Tab 环，坐标不当真。真实位置与
//! 尺寸在 `WM_INITDIALOG`（字体应用之后）按各页 DIP 几何表做一次 `SetWindowPos` 落位，
//! 换算只走一次 `px = dip * dpi / 96`（`dpi` 取 `GetDpiForWindow`，取不到按 96），此后不再二次
//! 缩放；页高由游标最后停下的位置推出，不是先定框再把内容吊进去。
//! 字号交给系统消息字体（`src/window/font.rs`，Win11 上是 Segoe UI Variable Text），
//! 层级只靠加粗与间距（同 `src/window/info.rs`）；组框标题、标签条文字、`ⓘ` 里那个 `i`
//! 都从这一个来源取，不出现第二套面名。
//!
//! 标签条为什么自绘（稿子 §2.2）：原生 `SysTabControl32` 在深色对话框里画不出深色条——本仓库
//! 已记录 ComboBox 没有深色 UxTheme 变体，同类限制，而探针（`tools/probe-tab-dark.ps1`）四组里
//! 三组 `PrintWindow` 回全黑，没有测出结论。自绘按钮是两个主题都可控、像素可验的那条路。
//! 代价照实说明：每颗标签是 `BUTTON` + `BS_OWNERDRAW`，**不是** `ROLE_SYSTEM_PAGETAB`，读屏只能
//! 念出按钮名字；左右方向键与 Home/End 切页由本文件自己接（`WM_KEYDOWN`，见 [`tab_step`]），
//! 焦点框由 `WM_DRAWITEM` 自己画（`DrawFocusRect`）；悬停靠给这五颗按钮装 comctl32 子类
//! （[`install_tab_subclass`]）收 `WM_MOUSEMOVE` / `WM_MOUSELEAVE`。没有新建窗口类。
//!
//! 颜色：本文件不出现任何硬编码色值，取色全部走 `Palette` 角色 + `Surface` 的六类着色消息，
//! 自绘的那条页脚分隔线也一样走 `palette.divider`。高对比度下 `hint == text` 由 `src/theme.rs`
//! 保证，次要说明因此不会靠变灰表达。

use std::ffi::c_void;

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BACKGROUND_MODE, BeginPaint, CreatePen, CreateSolidBrush, DT_CALCRECT, DT_CENTER,
            DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
            DeleteObject, DrawFocusRect, DrawTextW, Ellipse, EndPaint, FillRect, GetDC,
            GetMonitorInfoW, GetStockObject, HDC, HFONT, HGDIOBJ, InvalidateRect,
            MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, NULL_BRUSH, PAINTSTRUCT,
            PS_SOLID, Rectangle, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        UI::{
            Controls::{
                BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, INITCOMMONCONTROLSEX,
                INITCOMMONCONTROLSEX_ICC, InitCommonControlsEx, ODS_FOCUS, TASKDIALOGCONFIG,
                TASKDIALOGCONFIG_0, TD_WARNING_ICON, TDCBF_NO_BUTTON, TDCBF_YES_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TOOLTIPS_CLASS,
                TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOL, TTM_DELTOOL, TTM_POPUP,
                TTM_SETMAXTIPWIDTH, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW, TaskDialogIndirect,
                WM_MOUSELEAVE,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_END,
                VK_HOME, VK_LEFT, VK_RIGHT,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW},
            WindowsAndMessaging::{
                BM_CLICK, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BN_SETFOCUS, BS_AUTOCHECKBOX,
                BS_AUTORADIOBUTTON, BS_NOTIFY, BS_OWNERDRAW, CB_ADDSTRING, CB_GETCOUNT,
                CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_RESETCONTENT, CB_SETCURSEL,
                CBN_SELCHANGE, CBS_DROPDOWNLIST, CW_USEDEFAULT, CreateWindowExW, ES_AUTOHSCROLL,
                ES_READONLY, EndDialog, GWLP_USERDATA, GetClientRect, GetDlgCtrlID, GetDlgItem,
                GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
                HWND_TOPMOST, IDCANCEL, IDNO, IDYES, IsWindow, LB_ADDSTRING, LB_GETCOUNT,
                LB_GETCURSEL, LB_GETITEMHEIGHT, LB_GETTEXT, LB_GETTEXTLEN, LB_RESETCONTENT,
                LB_SETCURSEL, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, MB_ICONERROR, MB_OK, MSG,
                MessageBoxW, PM_REMOVE, PeekMessageW, PostMessageW, SW_HIDE, SW_SHOW,
                SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SendDlgItemMessageW, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW,
                SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE,
                WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
                WM_CTLCOLORMSGBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_GETFONT,
                WM_INITDIALOG, WM_KEYDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETFONT, WM_USER, WS_BORDER,
                WS_EX_TOPMOST, WS_GROUP, WS_POPUP, WS_TABSTOP, WS_VSCROLL,
            },
        },
    },
    core::{PCWSTR, PWSTR},
};

use crate::{
    checker::{self, CHECKER_CELL_SCREEN_PX},
    i18n::{self, TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    settings::{BoundaryMode, PrefField, Preference, Preferences, RestoreScope},
    theme::{self, LanguageChoice, Palette, ResolvedAppearance, ThemeMode},
    window::{
        associations::{self, AssociationProbe},
        dialog_template::{BUTTON, COMBOBOX, DialogTemplate, EDIT, LISTBOX, STATIC},
        font::{self, FontSet, measure_text_in_dc},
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
// 排版：向 Snipaste 的设置对话框看齐，不靠装饰
//
// 六条规矩贯穿五页：
// 1. 同类项成组，组用框线画出来，组标题（半粗）压在框线上沿——Snipaste 就是这一读法，
//    比「留白 + 一行小标题」更明确，也不额外吃高度。框线由**父窗口**在 `WM_PAINT` 里画
//    （[`paint_group_frames`]），`GROUP_*` 只是版式槽位号，不是窗口。
// 2. 一行一个决定：标签列左对齐到组内第一条竖线，控件左边界统一落在这一页的值列（[`field_x`]）。
// 3. 标签列宽按**当前页实测**（[`label_column_w`]），不共用全窗写死的一条竖线。
// 4. 说明文字缩进到它所解释那一行的值列起点、跟它贴着；只有「解释为什么」的长说明搬进 `ⓘ` 的
//    tooltip，「说要做什么」留在正文，搬走的句子复用既有文案键，一个字不改。
// 5. 页脚只在**这一页真有动作**时存在：1px 分隔线 + 左侧页面动作 + 右侧收尾动作，
//    按钮宽按实测文案给，不做等宽大方块。没有动作的页连分隔线一起撤掉。
// 6. 没有用途的面板和小字一律删掉；同一句提示只说一处。
//
// 窗口尺寸随页走（稿子 §3）：自然高度装得下就用自然高度，装不下只压这一页指定的 flex 控件，
// 压到下限仍超就回报溢出——宁可列表出滚动条，也不裁任何一处文字。
//
// 口径：模板只负责「建出控件」——控件类、样式、以及按创建顺序排好的 Tab 环，坐标一律不当真。
// 真实落位在 `WM_INITDIALOG`（字体应用之后）做一次 `SetWindowPos`：每页各有一张 DIP 几何表，
// 换算只发生一次，`px = dip * dpi / 96`，`dpi` 取 `GetDpiForWindow`（取不到按 96）。
// 上一版把像素折成对话框单位（`dlu`）交给模板排版，而对话框单位取决于模板字体的真实基准，
// 168 DPI 下基准与假设的 8 单位/像素不符，整套几何被统一拉伸。那条换算已删除，不留两套口径。
//
// 尺寸跟原生走、排版逻辑跟规矩走：行高用 `GetTextMetricsW` 的实测行高（`font::line_height`）
// 加原生留白，字号一律交给系统消息字体（`src/window/font.rs`），层级只靠加粗与间距；
// 说明折几行、按钮多宽、标签条多长都从窗口真正在用的字体上量（`GetTextExtentPoint32W`）。
// ---------------------------------------------------------------------------

/// 稿子 §2.4 的版式常数，单位全是 DIP。
///
/// 上一轮那套「全窗共用一条写死的值列」的常数整体删除，因为它们的前提（固定 630 宽画布 +
/// 左导航列）已经不成立：`SHEET_WIDTH_DIP`、`NAV_WIDTH_DIP`、`CONTENT_PAD_DIP`、`CONTENT_TOP_DIP`、
/// `CONTENT_X_DIP`、`CONTENT_W_DIP`、`CONTROL_X_DIP`、`CONTROL_W_DIP`、`LABEL_W_DIP`、
/// `RIGHT_EDGE_DIP`，以及记录旧排版结果的 `DESIGN_APPEARANCE_DIP` / `DESIGN_BROWSING_DIP` /
/// `DESIGN_DEFAULTS_DIP`。替代它们的是「每页自己量」的 [`label_column_w`]、[`field_column_w`]
/// 与 [`page_layout`]——值列位置与页宽都是推导出来的，不再是常数。
/// 仍留着的 `ROW_GAP_DIP`、`HEAD_GAP_DIP`、`BLOCK_DIP`、`COL_GAP_DIP`、`CONTROL_H_DIP`、
/// `FOOT_H_DIP`、`FOOT_TOP_PAD_DIP`、`WIDE_GAP_DIP`、`BUTTON_PAD_DIP`、`BUTTON_MIN_DIP`、
/// `BULLET_DIP`、`LIST_TEXT_INSET_DIP`、`EXTENSION_COLUMN_CHARS`、`LIST_FRAME_DIP`、
/// `FALLBACK_*_DIP` 按稿子改了数值或沿用原值，逐条注明。
/// 外壳最小宽（稿子 §2.4）。
const SHEET_MIN_W_DIP: i32 = 480;
/// 外壳最大宽（稿子 §2.4）。
const SHEET_MAX_W_DIP: i32 = 720;
/// 外壳最大高（稿子 §3.1）：绝对上限，取不到监视器信息时预算就是它——**不许**退回屏幕全高。
const MAX_SHEET_H_DIP: i32 = 720;
/// 预算要从工作区里再让出的一段（DIP）：任务栏之外的窗框阴影与「别贴着屏幕边」的余量。
/// 稿子 §3.1 只写了 `MARGIN_DIP` 没给数值，这里取 24（与非客户区实测同量级）。
const MARGIN_DIP: i32 = 24;
/// 内容区左右内缩。稿子的 30 含组框自己的内缩，原生这一层取 18（稿子 §2.4）。
const PANE_PAD_DIP: i32 = 18;
/// 组框框线与它包的行之间的距离（稿子 §2.4）。
const GROUP_INSET_DIP: i32 = 12;
/// 组标题压在框线上沿占掉的高度（= 半粗档实测行高的一半，稿子 §2.4 取 7）。
/// 排版用的是 [`Metrics::group_head`]（实测 `line / 2`），这个常数只在量不到字体时兜底。
const GROUP_HEAD_OVER: i32 = 7;
/// 组内最后一行到框线下缘的距离（DIP）。
const GROUP_BOTTOM_DIP: i32 = 8;
/// 正文第一行到标签条底边的距离（DIP）。
const STRIP_BODY_GAP_DIP: i32 = 10;
/// 行内上下留白：行高 = 实测字高 + 这一档，五页共用同一个数，翻标签时行节奏不跳（稿子 8）。
const ROW_GAP_DIP: i32 = 8;
/// 组标题线/列头与它管的第一行之间的留白（稿子 §2.4 的 6）。
const HEAD_GAP_DIP: i32 = 6;
/// 组框与组框之间的空档。组间靠组框本身分隔，这一段只是让框线之间不贴死（稿子 §2.4 的 10）。
const BLOCK_DIP: i32 = 10;
/// 说明行下缘与下一行之间的留白（等于行距，说明因此不算「多出来的一段」而是它那一行的延续）。
const NOTE_TAIL_DIP: i32 = ROW_GAP_DIP;
/// 动作按钮下缘与紧随说明之间的留白：说明要贴着它能行动的地方。
const BUTTON_TAIL_DIP: i32 = 6;
/// 正文最后一段到页脚分隔线之间的留白（稿子 §2.4 的 10）。没有页脚按钮的页也用它当底边留白，
/// 那段页脚带整条撤掉——留着一条没有动作的带就是稿子 §2.5 说的「没有用途的面板」。
const FOOT_TOP_PAD_DIP: i32 = 10;
/// 页脚带高度（稿子 §2.4 的 44）。
const FOOT_H_DIP: i32 = 44;
/// 原生按钮高、下拉闭合行高、编辑框高、标签条里按钮高（稿子 §2.4 的 24）。
const CONTROL_H_DIP: i32 = 24;
/// 标签列下限/上限（稿子 §2.4）。上限存在是为了别让一句长标签把值列挤到没地方放——
/// 超过上限的标签该折行或改文案，不该整页让位。
const LABEL_MIN_DIP: i32 = 70;
const LABEL_MAX_DIP: i32 = 210;
/// 标签列与值列的间隙（稿子 §2.4 的 12）。
const COL_GAP_DIP: i32 = 12;
/// 值列下限/上限（稿子 §2.4）。上限给长说明留出折行宽度，同时把窗口钉在 720 以内。
const FIELD_MIN_DIP: i32 = 180;
const FIELD_MAX_DIP: i32 = 380;
/// `ⓘ` 按钮边长（稿子 §2.4 的 16）。
const INFO_BOX_DIP: i32 = 16;
/// 标签条整条高度（稿子 §2.2 的 28）。
const TAB_STRIP_H_DIP: i32 = 28;
/// 标签左右各留的内边距：标签宽 = 实测文字宽 + 2×这一档，即稿子说的「+24，不许截字」。
const TAB_PAD_DIP: i32 = 12;
/// 标签之间的间距（稿子 §2.2 的 4）。
const TAB_GAP_DIP: i32 = 4;
/// 选中标签顶部那条强调色横带的高度（稿子 §2.2 的 2px）。
const TAB_ACCENT_H_DIP: i32 = 2;
/// 归属列表被压时的下限（稿子 §3.1 的 96）：低于这一档列表就没法看了，宁可让窗口溢出预算。
const LIST_MIN_H_DIP: i32 = 96;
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
/// 下拉箭头连同它两侧的留白占掉的宽度（DIP）：把实测到的**内容**宽换成控件宽时补这一段。
const COMBO_ARROW_DIP: i32 = 24;
/// 编辑框边框与文字两侧的留白（DIP），同 `COMBO_ARROW_DIP` 的用途。
const EDIT_INSET_DIP: i32 = 10;
/// 竖向滚动条占掉的宽度（DIP 一档）：算列表内容宽时要把它扣出来，不然最后一列被条盖住。
const SCROLLBAR_DIP: i32 = 17;
/// 预算的下限：工作区折成 DIP 再扣掉非客户区与 `MARGIN_DIP` 之后连这一档都不剩，
/// 说明这块屏幕装不下这个对话框，此时按绝对上限走（宁可让窗口超出工作区也不做一条缝）。
const MIN_ROOM_DIP: i32 = 200;
/// tooltip 的宽度上限（稿子 §4 的 360 DIP，再与工作区宽减 40 取小）。
const TOOLTIP_MAX_W_DIP: i32 = 360;
/// 棋盘预览块的格数（稿子 §2.3 的 4×2）。格宽不在这儿——它取 `checker::CHECKER_CELL_SCREEN_PX`。
const CHECKER_COLS: i32 = 4;
const CHECKER_ROWS: i32 = 2;
/// 量不到字体时的兜底制式（DIP）：96 DPI 下系统消息字体的常规字高与列表行高。
const FALLBACK_LINE_DIP: i32 = 16;
const FALLBACK_ITEM_DIP: i32 = 18;

/// 五页各自排到的自然高度（DIP，96 DPI、简体中文、无 flex 压缩时的实测推导值）。
/// 这一组数是用例 [`page_heights_follow_the_page_and_stay_near_the_sheet`] 的锚点，也是
/// [`TEMPLATE_HEIGHT_DIP`] 的出处；版式一改就要重量并同步（测法见该用例的注释）。
#[cfg(test)]
// 常规与界面两页的锚点各 +54 DIP：这两页以前没有页脚带（`footer_right` 空、`footer_left` 空 →
// `has_footer` 为假，只留 `FOOT_TOP_PAD_DIP` 那一档底边留白），本轮页脚右槽放上「恢复默认」之后
// 才第一次有了一条真正的带（`FOOT_TOP_PAD_DIP + FOOT_H_DIP` = 10 + 44）。正文一格没动，
// 所以新锚点 = 旧锚点 - 10 + 54，不是拍脑袋给的数（用例 `page_heights...` 会实测比对）。
const DESIGN_GENERAL_DIP: i32 = 275;
#[cfg(test)]
const DESIGN_INTERFACE_DIP: i32 = 357;
#[cfg(test)]
const DESIGN_BROWSING_DIP: i32 = 337;
#[cfg(test)]
const DESIGN_DEFAULTS_DIP: i32 = 590;
#[cfg(test)]
const DESIGN_ABOUT_DIP: i32 = 260;
#[cfg(test)]
/// 锚点允许的偏差（百分比）。锚点不是样稿，是「这一版排到什么」的记录。
const DESIGN_TOLERANCE: i32 = 12;
#[cfg(test)]
/// 内容底部到页脚分隔线（或底边留白）的空白上限（DIP）——验收判据同一条，写进用例。
const MAX_BOTTOM_GAP_DIP: i32 = 24;

/// 模板阶段的窗口高度（DIP）：首帧就按「最挤的那一页」给，`relayout` 在 `WM_INITDIALOG` 里
/// 立刻收到当前页真实高度。给小了会在第一帧闪一下滚动条，给大了只会有一次多余的收缩。
const TEMPLATE_HEIGHT_DIP: i32 = 520;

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

/// 版式必须从窗口自己身上量的四样东西，量完立刻折成 DIP 交给纯排版函数。
///
/// 为什么不能写死：同一句说明，中文在值列里折一行、英文折两行；按钮按最长文案留宽就会把
/// 「重新查询」做成大方块；标签条五颗按钮的宽度决定整窗最小宽，截一个字就是界面缺陷；
/// 列头「打开方式」要落在列表里归属文字的起点，那一段又取决于后缀列的字符宽。
/// 这四样都跟当前语言、当前字体绑定，只有窗口知道。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Probe {
    /// 每条说明在它那一页的折行宽度（[`note_wrap_w`]）下实际折成几行（按控件号查，查不到按一行）。
    notes: Vec<(u16, i32)>,
    /// 每个自带文案的控件的单行**文案**宽（DIP，按控件号查，查不到按 0）：
    /// 标签、按钮、勾选、单选、列头，以及标签条那五颗自绘按钮——它们只有文案宽，没有控件底。
    captions: Vec<(u16, i32)>,
    /// 每个「内容决定宽度」的控件需要的**内容**宽（DIP）：下拉最宽的一项、列表最宽的一行、
    /// 只读编辑框里那串路径。与 `captions` 分开是因为后者还要补箭头、边框、圆点这些控件自带的量。
    contents: Vec<(u16, i32)>,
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

    fn content(&self, id: u16) -> i32 {
        self.contents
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
    /// 正文行高（对话框字体的实测字高，`GetTextMetricsW` 的 `tmHeight + tmExternalLeading`）。
    /// 稿子 §6.6：行高一律实测，不再用 16/20 这种常数相加。
    line: i32,
    /// 行距 = 字高 + 行内留白。五页共用这一个数，翻标签时行节奏不会跳。
    row: i32,
    /// 组标题压在框线上沿占掉的高度：实测半粗行高的一半（稿子 §2.4 的 `GROUP_HEAD_OVER` 是兜底值）。
    group_head: i32,
    /// 列表/下拉的一行高度。
    item: i32,
    /// 归属列表装下全部后缀所需的高度（自然高度，flex 压缩前的值）。
    list: i32,
    /// 棋盘预览块的自然尺寸（DIP）：`CHECKER_COLS × CHECKER_ROWS` 格，每格
    /// `CHECKER_CELL_SCREEN_PX` **物理**像素——与画布同一口径（画布也是屏幕空间），
    /// 所以高 DPI 下这块的 DIP 尺寸会变小，格子的观感才和真正看图时一致。
    checker: [i32; 2],
    /// 折行数、文案宽、内容宽与列位置这些只能现场量的东西。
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

    /// 动作按钮的宽度：实测文案 + 左右内边距，不小于最小宽度，也不超过值列上限
    /// （超了就该改文案，而不是把按钮压扁）。
    fn button_w(&self, id: u16) -> i32 {
        // 上下限是常数关系（64 < 380），clamp 不会 panic。
        (self.probe.caption(id) + 2 * BUTTON_PAD_DIP).clamp(BUTTON_MIN_DIP, FIELD_MAX_DIP)
    }

    /// 勾选行的行宽：方框/圆点连同它前面的留白，再加实测文案，封顶在值列上限。
    /// 不给整列宽是为了让点击区贴着文案——值列右侧那一段空白不属于这一行。
    fn option_w(&self, id: u16) -> i32 {
        (BULLET_DIP + self.probe.caption(id) + 2).min(FIELD_MAX_DIP)
    }

    /// 标签条上第 `index` 颗按钮的宽度：实测标签宽 + 左右各 `TAB_PAD_DIP`（稿子 §2.2 的
    /// 「文字宽 + 24」）。**下限不给**——这一档存在的意义就是不截字。
    fn tab_w(&self, index: usize) -> i32 {
        match TABS.get(index) {
            Some(tab) => self.probe.caption(tab_button(*tab)) + 2 * TAB_PAD_DIP,
            None => 0,
        }
    }

    /// 整条标签条需要的宽度：五颗按钮 + 四段间距（稿子 §2.2 的间距 4）。
    fn tab_strip_w(&self) -> i32 {
        let buttons: i32 = (0..TABS.len()).map(|index| self.tab_w(index)).sum();
        buttons + TAB_GAP_DIP * (TABS.len() as i32 - 1).max(0)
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
    // 棋盘预览块：格宽是**物理像素**，所以这里从像素折回 DIP（一次），落位时再由 `sc` 乘回去。
    let checker = [
        dip_up(CHECKER_COLS * CHECKER_CELL_SCREEN_PX as i32, dpi),
        dip_up(CHECKER_ROWS * CHECKER_CELL_SCREEN_PX as i32, dpi),
    ];
    Metrics {
        line,
        row: line + ROW_GAP_DIP,
        // 组标题压在框线上沿：稿子取「line/2 取整」（96 DPI 实测 15px 行高 → 7 DIP）。
        // 量不到字高时才用常数 `GROUP_HEAD_OVER` 兜底，两种来源都不给 0（0 会让第一行压上框线）。
        group_head: if line_px > 0 {
            (line / 2).max(1)
        } else {
            GROUP_HEAD_OVER
        },
        item: dip_up(item_px, dpi),
        // 整段一次折算再补边框：逐行取整会把 11 行顶高出一截空白。
        list: dip_up(rows * item_px, dpi) + LIST_FRAME_DIP,
        checker,
        probe,
    }
}

/// 要实测折行的说明控件——**留在正文**的那几条。判据是稿子 §4：只有「解释为什么」的长说明才搬进
/// `ⓘ` 的 tooltip（`LANGUAGE_NOTE`、`ACCENT_NOTE`、`NEAREST_NOTE` 三条本轮搬走，控件随之删除），
/// 「说要做什么」的留在正文：`NATIVE_NOTE`（勾上以后新图怎么显示）、`FILTER_NOTE`（勾上以后滤掉谁）、
/// `READONLY_NOTE`（这里改不了、要去哪儿改）、两条状态行、棋盘那句说明。
///
/// 折行宽度由 [`note_wrap_w`] 给出，测量与落位共用同一个函数，不会两处各算一套。
/// 「关于」页那两行事实文本也在这一列里：编译目标加内部版本那句在窄窗口里会折成两行，
/// 按一行给高就会把后半句压掉——它不是标题，是会被折的正文。
const NOTE_IDS: &[u16] = &[
    TRANSPARENT_NOTE,
    NATIVE_NOTE,
    FILTER_NOTE,
    READONLY_NOTE,
    ASSOC_STATUS,
    EXPLORER_STATUS,
    ABOUT_VERSION,
    ABOUT_BUILD,
];

/// 要实测单行文案宽的**控件**：按钮用它定宽，勾选与单选用它定行宽，标签用它定**这一页**的标签列宽，
/// 标签条那五颗用它定条宽（稿子 §2.2「不许截字」）。
///
/// **组框标题不在这里**：组框已经不是窗口（父窗口自绘），没有控件文本可读，
/// 宽度只能从 [`group_title`] 的文案自己量——见 [`measure_frame`] 里那段 `GROUP_IDS` 循环。
/// 那一段用**画它的那支半粗字体**量，所以「量的宽」与「画的宽」是同一个数；
/// 以前用 `BS_GROUPBOX` 时量的是常规字重、画的是半粗字重，框线断在哪由系统算，
/// 两个宽度对不上，实拍就出现「配置文件存储位置」这类长标题被自己的框线穿过。
const CAPTION_IDS: &[u16] = &[
    // 标签条
    TAB_GENERAL,
    TAB_INTERFACE,
    TAB_BROWSING,
    TAB_DEFAULTS,
    TAB_ABOUT,
    // 标签列
    LANGUAGE_LABEL,
    CONFIG_PATH_LABEL,
    THEME_LABEL,
    ACCENT_LABEL,
    ABOUT_REPO_LABEL,
    ABOUT_LICENSE_LABEL,
    // 自带文案的行与按钮
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    FILTER_OTHER,
    CONFIG_OPEN_FOLDER,
    INPUT_BUTTON,
    CONFIRM_WINDOWS,
    REQUERY,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    ABOUT_OPEN_REPO,
    ABOUT_OPEN_LICENSE,
    RESTORE_GENERAL,
    RESTORE_INTERFACE,
    RESTORE_BROWSING,
    // 列头
    COL_FORMAT,
    // 「关于」页的三行事实与两行链接值：名称、仓库地址、许可证标识。
    // 版本行与编译目标行**不**在这里——它们参与折行（`NOTE_IDS`）但不参与撑宽，
    // 一句长路径不该把整窗拉宽，折行才是它的正解。
    ABOUT_NAME,
    ABOUT_REPO_VALUE,
    ABOUT_LICENSE_VALUE,
];

/// 要实测**内容**宽的控件：值列至少要装得下它们各自的内容。下拉取最宽一项，列表取最宽一行，
/// 只读编辑框取那一串路径全文（路径不该被省略号收口——用户要看的就是完整路径）。
const CONTENT_IDS: &[u16] = &[LANGUAGE_COMBO, THEME_COMBO, ASSOC_LIST, CONFIG_PATH_EDIT];

/// 后缀列的补齐结果。列头的「打开方式」要和列表里的归属文字对上一条竖线，
/// 两处用的是这同一个函数，改补齐宽度不会让列头跑偏。
fn extension_column(extension: &str) -> String {
    format!(
        "{:<w$}",
        format!(".{extension}"),
        w = EXTENSION_COLUMN_CHARS
    )
}

/// 量一次排版制式，分两段，中间插一次纯排版计算——这就是稿子 §2.4「标签列宽按当前页实测」的落点：
/// 说明折几行取决于值列在**这一页**有多宽，而值列宽取决于实测文案，所以先把与折行无关的那一半
/// 量完、算出本页的折行宽度，再回来量折行数。两段的宽度口径都由 [`note_wrap_w`] 给出，
/// 不会出现「按一个宽度量、按另一个宽度排」。
///
/// 不猜常量：猜错就会在行数明明装得下时多挂一根滚动条、把第 11 行裁掉半截，或者把标签截字。
///
/// `heading` 是画组标题用的那支半粗字体（`session.fonts` 的 semibold 档）。组框由父窗口自绘之后，
/// 断线的位置取决于**我们自己量出的**标题宽，量字用的字体必须与画字用的是同一支，
/// 否则「量的宽」与「画的宽」差几像素，框线就会从标题中间穿过去（实拍缺陷）。
/// 拿不到（还没建字体）就退回对话框字体，只是兜底，不参与排版判定。
fn measure_metrics(dialog: HWND, tab: Tab, heading: Option<HFONT>) -> Metrics {
    let dpi = window_dpi(dialog);
    // SAFETY: 查询本线程刚创建的对话框的 DC，只读；下面与 `ReleaseDC` 严格配对。
    let dc = unsafe { GetDC(Some(dialog)) };
    if dc.0.is_null() {
        // 连 DC 都取不到：所有实测退到兜底制式（`metrics_from_px` 里处理），排版仍能出声。
        return metrics_from_px(dpi, 0, 0, Probe::default());
    }
    // 对话框字体由模板的 DS_SETFONT 按本窗口 DPI 放好；这里只借句柄，绝不释放。
    // SAFETY: dialog 属于当前线程，WM_GETFONT 只读字体句柄。
    let font = HFONT(unsafe { SendMessageW(dialog, WM_GETFONT, None, None) }.0 as *mut c_void);
    // SAFETY: dc 与 font 的借用只到本次测量结束，缓冲区都是本函数局部量。
    let (line_px, item_px, frame) = unsafe { measure_frame(dialog, dc, font, heading, dpi) };
    let without_notes = metrics_from_px(dpi, line_px, item_px, frame);
    // SAFETY: 同上；`note_wrap_w` 只吃 `without_notes` 里与折行无关的那部分，结果稳定。
    let notes = unsafe {
        measure_note_lines(
            dialog,
            dc,
            font,
            dpi,
            sc(dpi, note_wrap_w(tab, &without_notes)),
        )
    };
    // SAFETY: 与上面的 GetDC 配对，此后不再使用该 DC。
    unsafe { ReleaseDC(Some(dialog), dc) };
    Metrics {
        probe: Probe {
            notes,
            ..without_notes.probe
        },
        ..without_notes
    }
}

/// 第一段：实测行高、列表行高、每条文案的单行宽、**每个组标题**的单行宽、
/// 每个内容控件 needed 的内容宽、后缀列宽。返回的 `Probe.notes` 是空的——折行数在第二段量。
///
/// 组标题这一档与其余 caption 不同源：其余的读的是窗口自己的文本（`control_text`），
/// 组框已经不是窗口，只能从 [`group_title`] 取文案、用 [`paint_group_frames`] 那支半粗字体量。
/// 两个字体句柄都只借不删（归 `session.fonts` 的 `FontSet` 所有）。
///
/// # Safety
/// `dc` 必须在本次调用期间有效且属于 `dialog`；`font` 与 `heading` 由调用方持有，这里只选入再还原。
unsafe fn measure_frame(
    dialog: HWND,
    dc: HDC,
    font: HFONT,
    heading: Option<HFONT>,
    dpi: i32,
) -> (i32, i32, Probe) {
    // 行高取 `GetTextMetricsW` 的 tmHeight + tmExternalLeading（稿子 §6.6），
    // 不再是「Ag」那串字符的包围盒——后者会把外挂部分（如 `g` 的尾巴之外）算漏。
    // SAFETY: 由调用方保证 dc 有效、font 只借不删。
    let line_px = unsafe { font::line_height_in_dc(dc, font) };
    let mut captions: Vec<(u16, i32)> = Vec::with_capacity(CAPTION_IDS.len());
    for id in CAPTION_IDS {
        let Some(child) = control(dialog, *id) else {
            continue;
        };
        // SAFETY: child 是本对话框的子控件，读的是它自己的标题。
        let text = control_text(child);
        // SAFETY: 只读 DC 与本地字符串，字体选入后同处还原。
        let width = unsafe { text_px(dc, font, &text) };
        if width > 0 {
            captions.push((*id, dip_up(width, dpi)));
        }
    }
    // 组标题：按**槽位号**记进同一张 captions，宽度地板（[`group_title_floor`]）与
    // `WM_PAINT` 里断线留的缺口都读这一档。用的是半粗字体——与画标题那支同一个（见上），
    // 所以「窗口为该标题留出的宽」和「框线让出的缺口」是同一个量出来的数。
    let heading = heading.unwrap_or(font);
    for id in GROUP_IDS {
        let Some(title) = group_title(*id) else {
            continue;
        };
        // SAFETY: 只读 DC 与本地字符串；`heading` 只选入再还原。
        let units: Vec<u16> = title.encode_utf16().collect();
        let width = unsafe { measure_text_in_dc(dc, heading, &units) };
        if width > 0 {
            captions.push((*id, dip_up(width, dpi)));
        }
    }
    let mut contents: Vec<(u16, i32)> = Vec::with_capacity(CONTENT_IDS.len());
    for id in CONTENT_IDS {
        let Some(child) = control(dialog, *id) else {
            continue;
        };
        // 下拉与列表的行文本是运行期填进去的（换语言、归属查询回来都会变），逐行实测最宽的那一行；
        // 只读编辑框取它自己那一串路径。补上控件自带的量（箭头 / 滚动条 / 边框）才是控件宽。
        let list = *id == ASSOC_LIST;
        let extra = match *id {
            ASSOC_LIST => LIST_TEXT_INSET_DIP * 2 + LIST_FRAME_DIP + SCROLLBAR_DIP,
            CONFIG_PATH_EDIT => 2 * EDIT_INSET_DIP,
            _ => COMBO_ARROW_DIP,
        };
        let items = if *id == CONFIG_PATH_EDIT {
            // SAFETY: 只读控件自己的文本与字宽。
            let text = control_text(child);
            unsafe { text_px(dc, font, &text) }
        } else {
            // SAFETY: 同上。
            unsafe { widest_item_px(child, dc, font, list) }
        };
        if items > 0 {
            contents.push((*id, dip_up(items, dpi) + extra));
        }
    }
    // 后缀列取 11 个后缀里最宽的那个：列表按同一个补齐宽度排版，列头跟着最宽的一行走。
    let mut owner_indent = 0;
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        // SAFETY: 只读 DC 与本地字符串，字体选入后同处还原。
        let width = unsafe { text_px(dc, font, &extension_column(extension)) };
        owner_indent = owner_indent.max(width);
    }
    let owner_indent = if owner_indent > 0 {
        dip_up(owner_indent, dpi)
    } else {
        0
    };
    // SAFETY: 列表控件由本对话框创建，LB_GETITEMHEIGHT 只读。
    let item_px = control(dialog, ASSOC_LIST)
        .map(|list| unsafe { SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None) }.0)
        .unwrap_or(0) as i32;
    (
        line_px,
        item_px,
        Probe {
            notes: Vec::new(),
            captions,
            contents,
            owner_indent,
        },
    )
}

/// 第二段：按给定像素宽度量每条说明实际折成几行。四舍五入到整行——`DT_CALCRECT` 给的是各行
/// 行高之和，与单行字高差一两像素属正常。字高兜底同 `metrics_from_px`。
///
/// # Safety
/// 同 [`measure_frame`]。
unsafe fn measure_note_lines(
    dialog: HWND,
    dc: HDC,
    font: HFONT,
    dpi: i32,
    wrap_px: i32,
) -> Vec<(u16, i32)> {
    // SAFETY: 由调用方保证 dc 有效、font 只借不删。
    let line_px = unsafe { font::line_height_in_dc(dc, font) };
    let unit_px = line_px.max(sc(dpi, FALLBACK_LINE_DIP));
    let width = wrap_px.max(sc(dpi, LABEL_MIN_DIP));
    let mut notes = Vec::with_capacity(NOTE_IDS.len());
    for id in NOTE_IDS {
        let Some(child) = control(dialog, *id) else {
            continue;
        };
        // SAFETY: child 是本对话框的子控件，读的是它自己的标题。
        let text = control_text(child);
        // SAFETY: dc 与 font 的借用只到本次测量结束，缓冲区都是本函数局部量。
        let wrapped = unsafe { wrapped_px(dc, font, &text, width) };
        notes.push((*id, ((wrapped + unit_px / 2) / unit_px).max(1)));
    }
    notes
}

/// 列表/下拉里最宽一行的文案像素宽。逐行 `LB_GETTEXT` / `CB_GETLBTEXT` 取回文本再实测：
/// 这些行文本是运行期填进去的，量控件自己的宽度只会得到我上次塞给它的值。
/// 取不到行数或某一行读失败就跳过那行（宁可少算，也不猜一个宽度把窗口撑宽）。
///
/// # Safety
/// `item` 是列表或下拉控件，`dc` 有效，`font` 只借不删。
unsafe fn widest_item_px(item: HWND, dc: HDC, font: HFONT, list: bool) -> i32 {
    // SAFETY: 以下消息全是对本线程控件的只读查询。
    let (count_message, length_message, text_message) = if list {
        (LB_GETCOUNT, LB_GETTEXTLEN, LB_GETTEXT)
    } else {
        (CB_GETCOUNT, CB_GETLBTEXTLEN, CB_GETLBTEXT)
    };
    let count = unsafe { SendMessageW(item, count_message, None, None) }.0;
    if count < 0 {
        return 0;
    }
    let mut widest = 0;
    for index in 0..count as usize {
        let length = unsafe { SendMessageW(item, length_message, Some(WPARAM(index)), None) }.0;
        if length <= 0 || length > 4096 {
            continue;
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let read = unsafe {
            SendMessageW(
                item,
                text_message,
                Some(WPARAM(index)),
                Some(LPARAM(buffer.as_mut_ptr() as isize)),
            )
        }
        .0;
        if read < 0 {
            continue;
        }
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        // SAFETY: 只读 DC 与本地缓冲，字体选入后同处还原。
        let width = unsafe { measure_text_in_dc(dc, font, &buffer[..end]) };
        widest = widest.max(width);
    }
    widest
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

/// 一串文本的单行像素宽。实测走 `src/window/font.rs` 的同一把尺子（`GetTextExtentPoint32W`），
/// 本文件不再留第二份量字代码；量不到一律回 0，由调用侧走兜底。
///
/// # Safety
/// 调用方负责传入有效 DC，并保证它只在本次测量期间存在；`font` 只选入再还原，绝不释放。
unsafe fn text_px(dc: HDC, font: HFONT, text: &str) -> i32 {
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: 由调用方保证 dc 有效；units 是本函数局部缓冲；`measure_text_in_dc` 自己还原字体。
    unsafe { measure_text_in_dc(dc, font, &units) }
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

/// 一页的落位结果：客户区尺寸 + 每个控件的 DIP 矩形（客户区坐标）+ 页脚位置 + 两条自适应信号。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PageLayout {
    width: i32,
    height: i32,
    slots: Vec<(u16, [i32; 4])>,
    /// 页脚分隔线在客户区里的 y（DIP）。这一页没有页脚动作时是 `None`——那条带整条撤掉，
    /// 「没有用途的面板一律删掉」（稿子 §2.5），也是 Snipaste 的读法。
    divider: Option<i32>,
    /// 这一页的 flex 控件已压到下限、内容仍超出预算：调用侧照预算收窗，列表出滚动条。
    flex_short: bool,
    /// 自然高度超出预算，而这一页没有（或不够）可压的控件。**不裁字**——页高照自然给出，
    /// 信号交给调用侧记日志（稿子 §3.1.5 与 §7.2：这是版式缺陷，不是能静默裁掉的量）。
    overflow: bool,
}

/// 窗口能占的客户区预算（DIP）。稿子 §3.1/§3.2：从监视器**工作区**扣掉非客户区与 `MARGIN_DIP`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Budget {
    width: i32,
    height: i32,
}

/// 「没有监视器约束」这个概念在纯函数里的替身：量折行宽度时窗口还没定尺寸，
/// 用稿子的绝对上限本身——它与 `budget_from_work_area(None, …)` 同值。
const fn unlimited_budget() -> Budget {
    Budget {
        width: SHEET_MAX_W_DIP,
        height: MAX_SHEET_H_DIP,
    }
}

/// 工作区像素 → 客户区 DIP 预算。纯函数，所以「取不到监视器」这条路能在没有窗口的情况下验。
///
/// `work` 来自 `MonitorFromWindow` + `GetMonitorInfoW` 的 `rcWork`（稿子 §3.1：本机实测
/// `SystemParametersInfoForDpi(SPI_GETWORKAREA)` 返回 FALSE、`GetLastError` 是 87，不能用）。
/// 取不到一律传 `None`，此时退回**绝对上限** `MAX_SHEET_H_DIP` / `SHEET_MAX_W_DIP`；
/// 不许退回屏幕全高——那会做出一个下缘够不着的窗口。算出来小得不像话（工作区数值不可信、
/// 被非客户区吃光）也照上限走，不做一个装不下任何东西的缝。
fn budget_from_work_area(work: Option<(i32, i32)>, dpi: i32, non_client: (i32, i32)) -> Budget {
    let Some((work_w, work_h)) = work else {
        return Budget {
            width: SHEET_MAX_W_DIP,
            height: MAX_SHEET_H_DIP,
        };
    };
    // 一个轴一条算式：工作区像素折成 DIP，扣掉该轴的非客户区像素与 `MARGIN_DIP`，再夹上限。
    let axis = |px: i32, frame: i32, cap: i32| -> i32 {
        let room = dip_up(px.max(0), dpi)
            .saturating_sub(dip_up(frame.max(0), dpi))
            .saturating_sub(MARGIN_DIP);
        if room < MIN_ROOM_DIP {
            cap
        } else {
            room.min(cap)
        }
    };
    Budget {
        width: axis(work_w, non_client.0, SHEET_MAX_W_DIP),
        height: axis(work_h, non_client.1, MAX_SHEET_H_DIP),
    }
}

/// 控件在给定行高里垂直居中后的顶部位置。静态文本顶对齐、按钮自带居中，两者都要走这里，
/// 否则同一行里的标签会比控件低半档。
fn center_in(y: i32, row_height: i32, control_height: i32) -> i32 {
    y + (row_height - control_height) / 2
}

/// 这一页的几条竖线，全部由实测推出：标签列宽、值列起点、内容右边界、说明折行宽度。
/// 上一轮那三条写死的常数（`CONTENT_X_DIP` / `CONTROL_X_DIP` / `CONTROL_W_DIP`）换成这里推导的数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    /// 这一页的客户区宽（DIP）。
    width: i32,
    /// 标签列宽（本页实测，见 [`label_column_w`]）。
    label_w: i32,
    /// 标签列左边界：内容区内缩 + 组框内缩（每一行都被组框包着，竖线从框内起算）。
    label_x: i32,
    /// 值列左边界。
    field_x: i32,
    /// 内容右边界（组框内侧）。
    right: i32,
}

impl Geometry {
    fn new(tab: Tab, m: &Metrics, budget: Budget) -> Self {
        let label_w = label_column_w(tab, m);
        let width = sheet_width(tab, m, budget, label_w);
        let label_x = PANE_PAD_DIP + GROUP_INSET_DIP;
        Self {
            width,
            label_w,
            label_x,
            // 没有标签列就不留列间距——否则值列会白往右挪 12 DIP（浏览/默认应用两页全靠这条）。
            field_x: label_x
                + if label_w > 0 {
                    label_w + COL_GAP_DIP
                } else {
                    0
                },
            right: width - PANE_PAD_DIP - GROUP_INSET_DIP,
        }
    }

    /// 从 `x` 到内容右边界还剩多宽（说明行、状态行、文本段都用这一条）。
    fn room_from(&self, x: i32) -> i32 {
        (self.right - x).max(MIN_TEXT_W_DIP)
    }
}

/// 文本段的最小可用宽：值列被极窄窗口挤到没有位置时的地板，保证 `DT_CALCRECT` 永远拿到正数。
const MIN_TEXT_W_DIP: i32 = 60;

/// 这一页的标签列宽（DIP）：本页全部标签控件实测文案宽的最大值，夹进 `[LABEL_MIN, LABEL_MAX]`。
/// 一个标签都没有的页（浏览、默认应用——那两页每行都是自带文案的勾选、单选与列表）取 0：
/// 没有标签就不该空出一条没人站的竖线，那样值列会白往右挪一格。
fn label_column_w(tab: Tab, m: &Metrics) -> i32 {
    let labels = label_ids(tab);
    if labels.is_empty() {
        return 0;
    }
    labels
        .iter()
        .map(|id| m.probe.caption(*id))
        .max()
        .unwrap_or(0)
        .clamp(LABEL_MIN_DIP, LABEL_MAX_DIP)
}

/// 一个控件在值列里要吃掉的宽度（DIP）：下拉 / 列表 / 编辑框按实测**内容**宽，
/// 勾选与单选按「方框 + 实测文案」，按钮按「实测文案 + 左右内边距」，纯文本按实测文案。
/// 没量到就是 0——宁可折行也不虚占一格。
fn control_w(m: &Metrics, id: u16) -> i32 {
    if let Some(fixed) = sized_control_w(m, id) {
        return fixed;
    }
    if CONTENT_IDS.contains(&id) {
        m.probe.content(id).max(m.probe.caption(id))
    } else if OPTION_IDS.contains(&id) {
        m.option_w(id)
    } else if PUSH_IDS.contains(&id) {
        m.button_w(id)
    } else {
        m.probe.caption(id)
    }
}

/// 不按文案量的自绘格：强调色色块是一个固定见方（它没有文案），棋盘预览块的宽度是
/// 「4 格 × `CHECKER_CELL_SCREEN_PX` 物理像素」折回的 DIP（[`metrics_from_px`] 里算的那一格）。
/// 返回 `None` 表示这个控件的宽度该由文案或内容实测决定。
fn sized_control_w(m: &Metrics, id: u16) -> Option<i32> {
    match id {
        ACCENT_SWATCH => Some(SWATCH_W_DIP),
        CHECKER_PREVIEW => Some(m.checker[0]),
        // 关于页那三行文本段的自然宽就是它们自己的实测文案宽（可能比值列长 → 折行，
        // 由 `row_control_w` 取小，折几行由实测给出）。
        ABOUT_NAME => Some(m.probe.caption(ABOUT_NAME)),
        ABOUT_REPO_VALUE => Some(m.probe.caption(ABOUT_REPO_VALUE)),
        ABOUT_LICENSE_VALUE => Some(m.probe.caption(ABOUT_LICENSE_VALUE)),
        _ => None,
    }
}

/// 紧跟在某个控件右边那颗 `ⓘ` 占掉的横向余量；没有配对的 `ⓘ` 回 0。
fn info_allowance(id: u16) -> i32 {
    if INFO_FOR
        .iter()
        .any(|(info, owner)| *owner == id && *info != 0)
    {
        INFO_BOX_DIP + WIDE_GAP_DIP
    } else {
        0
    }
}

/// 这一页值列的自然宽度：本页每个「撑宽度」的控件连同它右边那颗 `ⓘ` 一起算，取最大值，
/// 夹进 `[FIELD_MIN, FIELD_MAX]`。说明行不参与——它是折行的，撑宽窗口不是它的职责。
fn field_column_w(tab: Tab, m: &Metrics) -> i32 {
    field_ids(tab)
        .iter()
        .map(|id| control_w(m, *id) + info_allowance(*id))
        .max()
        .unwrap_or(0)
        .clamp(FIELD_MIN_DIP, FIELD_MAX_DIP)
}

/// 这一页的客户区宽（DIP，稿子 §3.2）：`内缩×2 + 标签列 + 列间距 + 值列`，夹进
/// 「稿子区间 ∩ 预算」。两个地板条件优先：标签条不许截字（§2.2）、组标题不许截字（同一理由），
/// 装不下就整窗加宽——最多加到预算宽（屏幕就那么大，宁可退让也不做出够不着的窗口）。
fn sheet_width(tab: Tab, m: &Metrics, budget: Budget, label_w: i32) -> i32 {
    // 与 `Geometry::new` 同一条算式：没有标签列的那两页也不留列间距。
    let column = if label_w > 0 {
        label_w + COL_GAP_DIP
    } else {
        0
    };
    let body = PANE_PAD_DIP * 2 + GROUP_INSET_DIP * 2 + column + field_column_w(tab, m);
    let lower = SHEET_MIN_W_DIP.min(budget.width.max(MIN_ROOM_DIP));
    let upper = SHEET_MAX_W_DIP.min(budget.width.max(lower));
    let floor = (m.tab_strip_w() + 2 * PANE_PAD_DIP)
        .max(group_title_floor(m))
        .min(budget.width.max(lower));
    body.max(lower).min(upper).max(floor)
}

/// 组标题不许被截：最宽那条组标题 + 组框两侧内缩，是整窗宽度的另一个地板。
fn group_title_floor(m: &Metrics) -> i32 {
    GROUP_IDS
        .iter()
        .map(|id| m.probe.caption(*id))
        .max()
        .unwrap_or(0)
        + 2 * (PANE_PAD_DIP + GROUP_INSET_DIP)
}

/// 说明行的折行宽度（DIP）。窗口侧量折行数与排版侧算说明高度共用这一条，不会两处各算一套。
/// 这里刻意不带预算（`unlimited_budget`）：量折行数时窗口还没定尺寸，按稿子上限那一档量，
/// 于是「折几行」只跟语言与字体绑定，不会因为用户换了台小屏机器就换一套折行结果。
fn note_wrap_w(tab: Tab, m: &Metrics) -> i32 {
    let geometry = Geometry::new(tab, m, unlimited_budget());
    geometry.room_from(geometry.field_x)
}

/// 正文排版游标：从标签条下缘往下走，每落一个控件就按行制前进一次。
///
/// 页高由游标最后停下的位置推出，不是先定一个数再把内容吊进去——「内容底部离页脚分隔线只剩
/// 一档留白」这件事因此是结构保证，不靠事后调常数。
struct Cursor<'m> {
    m: &'m Metrics,
    g: &'m Geometry,
    y: i32,
    slots: Vec<(u16, [i32; 4])>,
    /// 正在写的这一组：`(组框号, 框线上沿 y)`。稿子 §2.5 明确不做嵌套二级组，所以只有一层。
    group: Option<(u16, i32)>,
}

impl<'m> Cursor<'m> {
    fn new(m: &'m Metrics, g: &'m Geometry) -> Self {
        Self {
            m,
            g,
            y: TAB_STRIP_H_DIP + STRIP_BODY_GAP_DIP,
            slots: Vec::new(),
            group: None,
        }
    }

    fn put(&mut self, id: u16, x: i32, y: i32, w: i32, h: i32) {
        self.slots.push((id, [x, y, w.max(1), h.max(1)]));
    }

    /// 开一组：记下框线上沿，游标前进半行（半粗组标题压在这一带上，Snipaste 的读法）。
    /// 返回的标记必须交给 [`Cursor::end_group`] 收口——组框的高度只有等它包的行排完才知道。
    fn begin_group(&mut self, id: u16) {
        self.group = Some((id, self.y));
        self.y += self.m.group_head;
    }

    /// 收一组：框线画到「最后一行下缘 + 一档内缩」，组与组之间再留一档空白。
    /// 框宽 = 整窗宽减两侧内缩，所以框线左右对齐、上下随内容走。
    fn end_group(&mut self) {
        let Some((id, top)) = self.group.take() else {
            return;
        };
        let bottom = self.y + GROUP_BOTTOM_DIP;
        self.put(
            id,
            PANE_PAD_DIP,
            top,
            self.g.width - 2 * PANE_PAD_DIP,
            bottom - top,
        );
        self.y = bottom + BLOCK_DIP;
    }

    /// 标签：贴标签列竖线，在行高里垂直居中（否则同一行的标签会比控件低半档）。
    fn label(&mut self, id: u16) {
        self.put(
            id,
            self.g.label_x,
            center_in(self.y, self.m.row, self.m.line),
            self.g.label_w,
            self.m.line,
        );
    }

    /// 值列里的一行：控件左边界落在值列，宽度按实测给（不给整列宽——点击区要贴着内容），
    /// 它右边如果有 `ⓘ` 就紧跟其后。整行占一档行高。
    ///
    /// `height` 可以大于 `closed`（下拉的展开高度）：实测闭合时系统把窗口收回到选择行那一档，
    /// 展开高度才跟着请求走，所以不会压到下一行。
    fn field(&mut self, control: u16, closed: i32, height: i32) {
        let width = self.row_control_w(control);
        self.put(
            control,
            self.g.field_x,
            center_in(self.y, self.m.row, closed),
            width,
            height,
        );
        self.tail_info(control);
        self.y += self.m.row;
    }

    /// 标签 + 值列控件同一行。
    fn labeled_field(&mut self, label: u16, control: u16, closed: i32, height: i32) {
        self.label(label);
        self.field(control, closed, height);
    }

    /// 勾选行与单选行：方框或圆点落在值列起点，自带文案紧随其后，整行占一档行高。
    fn option(&mut self, id: u16) {
        let width = self.row_control_w(id);
        self.put(id, self.g.field_x, self.y, width, self.m.row);
        self.tail_info(id);
        self.y += self.m.row;
    }

    /// 单独一行的动作按钮：左边界落在值列，宽度按实测文案给，下缘留一档紧贴说明的空白。
    fn action(&mut self, id: u16) {
        let width = self.row_control_w(id);
        self.put(id, self.g.field_x, self.y, width, CONTROL_H_DIP);
        self.tail_info(id);
        self.y += CONTROL_H_DIP + BUTTON_TAIL_DIP;
    }

    /// 两颗按钮并排（添加 / 移除）。装不进值列那一格时各自换一行——宁可高一点也不挤扁或让出值列。
    fn pair(&mut self, first: u16, second: u16) {
        let first_w = control_w(self.m, first);
        let second_w = control_w(self.m, second);
        if first_w + WIDE_GAP_DIP + second_w <= self.g.room_from(self.g.field_x) {
            self.put(first, self.g.field_x, self.y, first_w, CONTROL_H_DIP);
            self.put(
                second,
                self.g.field_x + first_w + WIDE_GAP_DIP,
                self.y,
                second_w,
                CONTROL_H_DIP,
            );
            self.y += CONTROL_H_DIP + BUTTON_TAIL_DIP;
            return;
        }
        self.action(first);
        self.action(second);
    }

    /// 一整块自绘格（棋盘预览、色块）：占值列起点那一格，宽度按实测尺寸给。
    fn block(&mut self, id: u16, size: [i32; 2]) {
        self.put(id, self.g.field_x, self.y, size[0], size[1]);
        self.y += size[1] + BUTTON_TAIL_DIP;
    }

    /// 说明行：缩进到它所解释那一行的值列起点，高度按实测折行数给。下缘留行内留白，
    /// 读起来是那一行的延续，而不是顶到最左的孤立段落。
    fn note(&mut self, id: u16) {
        let height = self.m.note_h(id);
        self.put(
            id,
            self.g.field_x,
            self.y,
            self.g.room_from(self.g.field_x),
            height,
        );
        self.y += height + NOTE_TAIL_DIP;
    }

    /// 一整段文本行（关于页的名称、版本、编译目标）：左边界仍然是值列，宽度到内容右边界，
    /// 高度按实测折行数（它们也在 [`NOTE_IDS`] 里，折几行是量出来的，不是猜一行）。
    fn text_line(&mut self, id: u16, height: i32) {
        self.put(
            id,
            self.g.field_x,
            self.y,
            self.g.room_from(self.g.field_x),
            height,
        );
        self.y += height + NOTE_TAIL_DIP;
    }

    /// 这一行还能给这个控件用多宽（先扣掉它右边那颗 `ⓘ`）。
    fn row_room(&self, control: u16) -> i32 {
        (self.g.right - self.g.field_x - info_allowance(control)).max(MIN_TEXT_W_DIP)
    }

    /// 控件在这一行的实际宽度：自然宽与「这一行剩下的地方」取小。
    fn row_control_w(&self, control: u16) -> i32 {
        control_w(self.m, control)
            .min(self.row_room(control))
            .max(1)
    }

    /// 把配给 `control` 的那颗 `ⓘ` 摆到它右边（稿子 §2.4 的 `INFO_BOX_DIP` 见方）。
    fn tail_info(&mut self, control: u16) {
        let Some((info, _)) = INFO_FOR.iter().find(|(_, owner)| *owner == control) else {
            return;
        };
        let x = self.g.field_x + self.row_control_w(control) + WIDE_GAP_DIP;
        self.put(
            *info,
            x,
            center_in(self.y, self.m.row, INFO_BOX_DIP),
            INFO_BOX_DIP,
            INFO_BOX_DIP,
        );
    }
}

/// 每页唯一可以被压的控件（稿子 §3.1.4）：只有默认应用页有——归属列表。其它页一个都不设，
/// 那几页全是文字与控件，压谁都是裁字。
fn flex_slot(tab: Tab) -> Option<u16> {
    match tab {
        Tab::Defaults => Some(ASSOC_LIST),
        Tab::General | Tab::Interface | Tab::Browsing | Tab::About => None,
    }
}

/// 整页布局：先按实测定下这一页的几条竖线与窗口宽，再按自然高度排完正文，最后按预算收高度。
///
/// 正文游标走两遍：第一遍只为量出自然高度（含页脚带），第二遍带着压缩后的列表行高重排，
/// 于是组框的下沿线跟着一起收，不会留下「列表短了、框还长着一截」的空壳。
/// 两遍之间只有列表那一格变了高度——其它每一格同高同宽，位置只可能整体上移，不可能被压扁
/// （用例 [`budget_clamps_height_and_shrinks_only_the_flex_control`] 钉住这一点）。
fn page_layout(tab: Tab, m: &Metrics, budget: Budget, facts: &AboutFacts) -> PageLayout {
    let geometry = Geometry::new(tab, m, budget);
    let natural = body_rows(tab, m, &geometry, m.list, facts).y;
    let band = footer_band_h(tab);
    let room = if flex_slot(tab).is_some() {
        (m.list - LIST_MIN_H_DIP).max(0)
    } else {
        0
    };
    let shrink = (natural + band - budget.height).max(0).min(room);
    let mut body = body_rows(tab, m, &geometry, m.list - shrink, facts);
    let content = body.y;
    // 压不动的页（没有 flex，或 flex 已到下限）仍然超高：只回报溢出，页高保持自然——
    // 「宁可超高也不裁字」是稿子 §7.2 的判据，不是可以悄悄换掉的取舍。
    let overflow = content + band > budget.height;
    let flex_short = flex_slot(tab).is_some() && overflow;
    let mut height = content + band;
    if flex_short {
        height = budget.height.max(LIST_MIN_H_DIP + band);
    }
    // 页脚带：只有这一页真有动作才存在。分隔线在带上沿，按钮锚在带里垂直居中。
    let divider = has_footer(tab).then(|| height - FOOT_H_DIP);
    if let Some(rule) = divider {
        let button_top = center_in(rule, FOOT_H_DIP, CONTROL_H_DIP);
        body.slots
            .extend(footer_slots(tab, m, &geometry, button_top));
    }
    // 标签条：常驻，钉在最上。五颗按钮从左往右按实测宽排，间距 4（稿子 §2.2）。
    let mut x = PANE_PAD_DIP;
    for (index, button) in TAB_BUTTONS.iter().enumerate() {
        let width = m.tab_w(index);
        body.slots.push((*button, [x, 0, width, TAB_STRIP_H_DIP]));
        x += width + TAB_GAP_DIP;
    }
    PageLayout {
        width: geometry.width,
        height,
        slots: body.slots,
        divider,
        flex_short,
        overflow,
    }
}

/// 这一页页脚带吃掉的高度：有动作才是「留白 + 一整条带」，没有动作只留底边那一档。
fn footer_band_h(tab: Tab) -> i32 {
    if has_footer(tab) {
        FOOT_TOP_PAD_DIP + FOOT_H_DIP
    } else {
        FOOT_TOP_PAD_DIP
    }
}

/// 页脚带上的按钮槽位。左侧是这一页的动作，从左往右排；右侧是收尾动作，从右往左排。
/// 两组共用同一行、同一条基线。一颗都不放得下时（窗口被预算挤窄）按最小宽度收，
/// 剩下的靠右侧那一组重叠可见——那种极端下页宽已经低于 `SHEET_MIN_W_DIP`，属于设备限制。
/// 左右两组共用同一条带，所以先给整带做一次预算分配：两侧按钮总数固定，均分可用宽（扣掉间隙），
/// 每颗再按实测文案取小。**必须均分**——上一版各按自己的实测宽排，在长文案（实测 380 DIP）下
/// 左右两组直接压格（用例 `controls_on_a_page_do_not_overlap` 当场抓到）。
fn footer_slots(tab: Tab, m: &Metrics, g: &Geometry, button_top: i32) -> Vec<(u16, [i32; 4])> {
    let left_ids = footer_left(tab);
    let right_ids = footer_right(tab);
    let count = (left_ids.len() + right_ids.len()).max(1) as i32;
    let gaps = WIDE_GAP_DIP * (count - 1);
    let share = ((g.right - PANE_PAD_DIP - gaps) / count).max(BUTTON_MIN_DIP);
    let mut slots = Vec::new();
    let mut x = PANE_PAD_DIP;
    for id in left_ids {
        let width = m.button_w(*id).min(share).max(BUTTON_MIN_DIP);
        slots.push((*id, [x, button_top, width, CONTROL_H_DIP]));
        x += width + WIDE_GAP_DIP;
    }
    let mut right = g.right;
    for id in right_ids {
        let width = m.button_w(*id).min(share).max(BUTTON_MIN_DIP);
        right -= width;
        slots.push((*id, [right, button_top, width, CONTROL_H_DIP]));
    }
    slots
}

/// 排一遍这一页的正文。`list_h` 是归属列表拿到的行高——它是全文件唯一的 flex 变量，
/// [`page_layout`] 走两遍就是为了让它先按自然高度量一次、再按压缩后的高度重排一次。
/// `facts` 只有「关于」页用：系统版本取不到时那一整格都不排。
fn body_rows<'a>(
    tab: Tab,
    m: &'a Metrics,
    g: &'a Geometry,
    list_h: i32,
    facts: &AboutFacts,
) -> Cursor<'a> {
    match tab {
        Tab::General => general_rows(m, g),
        Tab::Interface => interface_rows(m, g),
        Tab::Browsing => browsing_rows(m, g),
        Tab::Defaults => defaults_rows(m, g, list_h),
        Tab::About => about_rows_with(m, g, facts),
    }
}

/// 常规：语言 → 窗口 → 配置文件存储位置。
///
/// 「界面语言」那句说明（当前生效的是哪一套、改动立即生效）搬进 `ⓘ`：它解释的是**为什么**这里
/// 显示的语言和下拉里那个键不一定同名，属于稿子 §4 该搬的那一类；控件删除，文案键原样复用。
fn general_rows<'a>(m: &'a Metrics, g: &'a Geometry) -> Cursor<'a> {
    let mut c = Cursor::new(m, g);
    c.begin_group(GROUP_LANGUAGE);
    c.labeled_field(
        LANGUAGE_LABEL,
        LANGUAGE_COMBO,
        CONTROL_H_DIP,
        m.combo_drop(LanguageChoice::VALUES.len()),
    );
    c.end_group();
    c.begin_group(GROUP_WINDOW);
    c.option(PREF_REMEMBER);
    c.end_group();
    c.begin_group(GROUP_CONFIG);
    c.labeled_field(
        CONFIG_PATH_LABEL,
        CONFIG_PATH_EDIT,
        CONTROL_H_DIP,
        CONTROL_H_DIP,
    );
    c.action(CONFIG_OPEN_FOLDER);
    c.end_group();
    c
}

/// 界面：外观（主题 + 强调色）→ 放大取样 → 透明背景。
///
/// 「强调色取自 Windows，这里改不了」与「放大时保留硬边缘……照片会显得粗糙」两句都在解释
/// **为什么**（为什么这里没有开关、为什么勾了之后照片会毛），所以搬进 `ⓘ`；
/// 「新打开的图片按原始像素显示」那句说的是勾上以后**做什么**，留在正文当说明（见浏览页）。
fn interface_rows<'a>(m: &'a Metrics, g: &'a Geometry) -> Cursor<'a> {
    let mut c = Cursor::new(m, g);
    c.begin_group(GROUP_LOOK);
    c.labeled_field(
        THEME_LABEL,
        THEME_COMBO,
        CONTROL_H_DIP,
        m.combo_drop(theme_options().len()),
    );
    c.label(ACCENT_LABEL);
    c.field(ACCENT_SWATCH, SWATCH_H_DIP, SWATCH_H_DIP);
    c.end_group();
    c.begin_group(GROUP_SAMPLING);
    c.option(PREF_NEAREST);
    c.end_group();
    c.begin_group(GROUP_TRANSPARENT);
    c.block(CHECKER_PREVIEW, m.checker);
    c.note(TRANSPARENT_NOTE);
    c.end_group();
    c
}

/// 浏览：打开图片时 → 删除文件 → 到目录首尾时。
///
/// 「到目录首尾时」这组必须留在这里：选了「直接循环」或「停在这张」以后边界弹窗不再出现，
/// 没有这一组入口，用户就只能手工编辑 `settings.ini` 才改得回来。
/// 「键盘和鼠标…」在页脚左侧——快捷键编辑器仍是独立对话框（稿子 §2.5，理由见文档）。
fn browsing_rows<'a>(m: &'a Metrics, g: &'a Geometry) -> Cursor<'a> {
    let mut c = Cursor::new(m, g);
    c.begin_group(GROUP_VIEWING);
    c.option(PREF_NATIVE);
    c.note(NATIVE_NOTE);
    c.end_group();
    c.begin_group(GROUP_DELETING);
    c.option(PREF_RECYCLE);
    c.end_group();
    c.begin_group(GROUP_BOUNDARY);
    for (_, id, _) in BOUNDARY_RADIOS {
        c.option(id);
    }
    c.end_group();
    c
}

/// 默认应用。这一页只能看不能改：谁是默认程序由 Windows 决定，所以「这里只读」那句贴在
/// 「在 Windows 中确认…」正下方——说明要挨着它能行动的地方。
/// 归属表与资源管理器右键入口是两件不同的事，各自成组；归属表加列头，两列不必让用户猜。
/// 归属列表是这一页（也是全窗口唯一）的 flex 控件：高度受预算时只有它会变短。
fn defaults_rows<'a>(m: &'a Metrics, g: &'a Geometry, list_h: i32) -> Cursor<'a> {
    let mut c = Cursor::new(m, g);
    c.begin_group(GROUP_ASSOCIATIONS);
    // 列头：「打开方式」落在列表里归属文字实际开始的那条竖线上（实测后缀列宽推出）。
    let owner_x = m.owner_x();
    let list_x = g.field_x + LIST_TEXT_INSET_DIP;
    let list_w = g.room_from(g.field_x);
    c.put(
        COL_FORMAT,
        list_x,
        c.y,
        (owner_x - LIST_TEXT_INSET_DIP - 6).max(m.line),
        m.line,
    );
    c.put(
        COL_APP,
        g.field_x + owner_x,
        c.y,
        (list_w - owner_x).max(m.line),
        m.line,
    );
    c.y += m.line + HEAD_GAP_DIP;
    c.put(ASSOC_LIST, g.field_x, c.y, list_w, list_h);
    c.y += list_h + 2;
    c.note(ASSOC_STATUS);
    c.option(FILTER_OTHER);
    c.note(FILTER_NOTE);
    c.end_group();
    c.begin_group(GROUP_CHANGE);
    c.action(CONFIRM_WINDOWS);
    c.note(READONLY_NOTE);
    c.end_group();
    c.begin_group(GROUP_EXPLORER);
    // 添加 / 移除是同一个入口的两面，并排放；装不进值列那一格时各自换一行。
    c.pair(EXPLORER_ADD, EXPLORER_REMOVE);
    c.note(EXPLORER_STATUS);
    c.end_group();
    c
}

/// 「关于」正文：名称 → 版本行 → 编译目标与系统版本行 →「支持」组里两行（仓库地址、许可证）。
///
/// 三行事实文本都按实测折行数给高度（它们在 [`NOTE_IDS`] 里），因为「编译目标 + 内部版本」那句
/// 在窄窗口里确实会折。系统版本读不到就整行不显示（[`AboutFacts::build`] 为 `None` 时游标连
/// 这一格都不排）——不许拿猜测的版本号凑一行。拆成带 `facts` 的纯函数，是为了在没有窗口的
/// 情况下也能验「取不到 → 那一格不存在、页高跟着少一行」。
fn about_rows_with<'a>(m: &'a Metrics, g: &'a Geometry, facts: &AboutFacts) -> Cursor<'a> {
    let mut c = Cursor::new(m, g);
    c.begin_group(GROUP_SUPPORT);
    c.text_line(ABOUT_NAME, m.line);
    c.text_line(ABOUT_VERSION, m.note_h(ABOUT_VERSION));
    if facts.build.is_some() {
        c.text_line(ABOUT_BUILD, m.note_h(ABOUT_BUILD));
    }
    c.labeled_field(ABOUT_REPO_LABEL, ABOUT_REPO_VALUE, m.line, m.line);
    c.labeled_field(ABOUT_LICENSE_LABEL, ABOUT_LICENSE_VALUE, m.line, m.line);
    c.end_group();
    c
}

/// 尾部省略号（`SS_ENDELLIPSIS`）。windows 0.62 把它与其余 `SS_*` 放在
/// `Win32::System::SystemServices::STATIC_STYLES` 里，而该 feature 没在本项目开启、Cargo.toml
/// 又不许动，所以按 winuser.h 的常量就地定义（与 crate 内 `STATIC_STYLES(16384u32)` 同值）。
/// 用法同 `src/window/choice.rs` 的 `SS_CENTER`。
const SS_ENDELLIPSIS: u32 = 0x4000;

// 控件号分段（稿子 §2.6）。规则不变：**一号一控件，同页内不重叠**，由
// `page_control_sets_are_disjoint_and_complete` 守着。已有控件保留原号——取证脚本按号读状态，
// 换号等于换掉量具（`tools/bnd-pref.ps1` 读 132/133/134 三颗单选，那条用例也钉着这三个号）。
//
//   110..119 常规页与界面页的正文控件（沿用上一轮「外观和语言」那一段：语义就是这两页拆出来的）
//   120..139 浏览页控件
//   140..159 默认应用页控件
//   160..169 标签条按钮（5 颗，留空位）
//   170..189 组框**槽位号**（父窗口自绘，不再建 `BS_GROUPBOX` 窗口，所以这一段号没有对应窗口）
//   190..199 自绘小控件：`ⓘ` 按钮、强调色色块、棋盘预览块
//   210..229 关于页（配置文件路径编辑框按稿子放在 212）
//
// 上一轮的 `NAV_ID`（左导航列表）与 `CLOSE_ID`（页脚「关闭」）随形态一起删除：导航换成标签条，
// 窗口没有「关闭」按钮——改动即时生效，Esc 与标题栏 ✕ 关闭（稿子 §2.1，Snipaste 同）。
// 腾出的 115 给「路径」标签、117 给棋盘那句说明，都是同一段里换用途，不是新增号段。
const CONFIG_PATH_LABEL: u16 = 110;
const THEME_LABEL: u16 = 111;
const THEME_COMBO: u16 = 112;
const LANGUAGE_LABEL: u16 = 113;
const LANGUAGE_COMBO: u16 = 114;
const CONFIG_PATH_EDIT: u16 = 212;
const CONFIG_OPEN_FOLDER: u16 = 213;
const ACCENT_LABEL: u16 = 116;
const TRANSPARENT_NOTE: u16 = 117;

const PREF_REMEMBER: u16 = 121;
const PREF_NATIVE: u16 = 122;
const PREF_NEAREST: u16 = 123;
const PREF_RECYCLE: u16 = 124;
const INPUT_BUTTON: u16 = 125;
const NATIVE_NOTE: u16 = 130;
const BND_ASK: u16 = 132;
const BND_WRAP: u16 = 133;
const BND_STAY: u16 = 134;

const ASSOC_LIST: u16 = 141;
const ASSOC_STATUS: u16 = 142;
const FILTER_OTHER: u16 = 143;
const FILTER_NOTE: u16 = 144;
const CONFIRM_WINDOWS: u16 = 145;
const READONLY_NOTE: u16 = 146;
const REQUERY: u16 = 147;
const EXPLORER_ADD: u16 = 150;
const EXPLORER_REMOVE: u16 = 151;
const EXPLORER_STATUS: u16 = 152;
const COL_FORMAT: u16 = 153;
const COL_APP: u16 = 154;

// 标签条：五颗 `BUTTON` + `BS_OWNERDRAW`。号的顺序就是 `TABS` 的顺序，`tab_button` 一一对应。
const TAB_GENERAL: u16 = 160;
const TAB_INTERFACE: u16 = 161;
const TAB_BROWSING: u16 = 162;
const TAB_DEFAULTS: u16 = 163;
const TAB_ABOUT: u16 = 164;

// 组框。稿子 §2.3 的十五组分在十三个号位上（常规三、界面三、浏览三、默认应用二、关于一）。
const GROUP_LANGUAGE: u16 = 170;
const GROUP_WINDOW: u16 = 171;
const GROUP_CONFIG: u16 = 172;
const GROUP_LOOK: u16 = 173;
const GROUP_SAMPLING: u16 = 174;
const GROUP_TRANSPARENT: u16 = 175;
const GROUP_VIEWING: u16 = 176;
const GROUP_DELETING: u16 = 177;
const GROUP_BOUNDARY: u16 = 178;
const GROUP_ASSOCIATIONS: u16 = 179;
const GROUP_CHANGE: u16 = 180;
const GROUP_EXPLORER: u16 = 181;
const GROUP_SUPPORT: u16 = 182;

// 自绘小控件。`ⓘ` 一颗一义，`INFO_FOR` 记它挂在哪个控件右边、tooltip 说哪一句。
const INFO_LANGUAGE: u16 = 190;
const INFO_CONFIG: u16 = 191;
const INFO_ACCENT: u16 = 192;
const INFO_NEAREST: u16 = 193;
const ACCENT_SWATCH: u16 = 196;
const CHECKER_PREVIEW: u16 = 197;

// 关于页。名称与版本是事实串（`env!` 取，不建文案键，因为「MIT OR Apache-2.0」这类
// 技术标识本就不该有两套写法），行标题与按钮走 `PageKey`。
const ABOUT_NAME: u16 = 214;
const ABOUT_VERSION: u16 = 215;
const ABOUT_BUILD: u16 = 216;
const ABOUT_REPO_LABEL: u16 = 217;
const ABOUT_REPO_VALUE: u16 = 218;
const ABOUT_LICENSE_LABEL: u16 = 219;
const ABOUT_LICENSE_VALUE: u16 = 220;
const ABOUT_OPEN_REPO: u16 = 221;
const ABOUT_OPEN_LICENSE: u16 = 222;

// 页脚右槽那颗「恢复默认」。本轮新开的号段 **230..239**（稿子 §2.6 之后没有分配过这一段，
// 与既有的 110–117 / 121–134 / 141–154 / 160–164 / 170–182 / 190–197 / 212–222 都不撞）。
// 三页**各一颗**而不是共用一颗：号段规则是「控件号按页分段、互不重叠」
// （`page_control_sets_are_disjoint_and_complete` 守着），共用会让 `apply_tab` 藏不掉、
// 三页互相看得见。「默认应用」「关于」两页没有这一颗——那两页没有可恢复的持久键。
const RESTORE_GENERAL: u16 = 230;
const RESTORE_INTERFACE: u16 = 231;
const RESTORE_BROWSING: u16 = 232;

/// 强调色色块尺寸（DIP）。见方太小看不出颜色、与整行等高又太抢眼，取 40×16 一档。
const SWATCH_W_DIP: i32 = 40;
const SWATCH_H_DIP: i32 = 16;

/// 仓库地址与许可证：编译期事实，不是文案，所以不建 `PageKey`。
const REPO_URL: &str = "https://github.com/pachi-qwq/pixstride";
const LICENSE_TEXT: &str = env!("CARGO_PKG_LICENSE");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// 目标三元组，由 Cargo 的编译期配置拼出来（不引 build.rs 的新环境变量，少一处口径）。
const TARGET_TRIPLE: &str = env!("PIXSTRIDE_TARGET_TRIPLE");

// `WM_COMMAND` 的通知码在 windows 0.62 里是 `u32` 常量，而这里匹配的是 `u16`，
// 先落成同类型常量才能用在模式位上（模式位不接受表达式）。
const CLICKED: u16 = BN_CLICKED as u16;
const SELECTION_CHANGED: u16 = CBN_SELCHANGE as u16;

/// 标签条按钮获得键盘焦点的通知码（`BS_NOTIFY` 才送）。收到就弹一次 tooltip，
/// 让不用鼠标也能读到 `ⓘ` 与标签的说明（稿子 §4）。
const FOCUSED: u16 = BN_SETFOCUS as u16;
/// 按 Esc 时对话框管理器送来的伪按钮号。
const CANCEL_COMMAND: u16 = IDCANCEL.0 as u16;

/// 后台查询结果送回对话框的消息。载荷是 `Box<Vec<AssociationProbe>>` 的裸指针，
/// 接收方（或对话框析构时的清队）负责收回所有权——两条路只有一条会拿到它。
const WM_PROBE_DONE: u32 = WM_USER + 0x51;

/// 五页。顺序就是标签条从左到右的顺序，也是 `WM_KEYDOWN` 左右方向键走的方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    General,
    Interface,
    Browsing,
    Defaults,
    About,
}

const TABS: &[Tab; 5] = &[
    Tab::General,
    Tab::Interface,
    Tab::Browsing,
    Tab::Defaults,
    Tab::About,
];

/// 页 → 标签条按钮号。`TAB_BUTTONS` 的下标与 `TABS` 对齐，所以两者永远同序
/// （用例 `tab_strip_has_exactly_one_button_per_tab` 钉住）。
const TAB_BUTTONS: [u16; 5] = [
    TAB_GENERAL,
    TAB_INTERFACE,
    TAB_BROWSING,
    TAB_DEFAULTS,
    TAB_ABOUT,
];

fn tab_button(tab: Tab) -> u16 {
    TAB_BUTTONS[tab_index(tab)]
}

fn tab_index(tab: Tab) -> usize {
    TABS.iter()
        .position(|&candidate| candidate == tab)
        .unwrap_or(0)
}

fn tab_for_button(id: u16) -> Option<Tab> {
    TABS.iter().copied().find(|&tab| tab_button(tab) == id)
}

/// 标签条上的文案。「浏览」「默认应用」复用菜单里那两条既有 `TextKey`（同一个意图两处只留
/// 一份说法，改菜单措辞这里自动跟着走），另外三条是本轮新增的 `PageKey`。
fn tab_label(tab: Tab) -> String {
    let text = match tab {
        Tab::General => p(PageKey::SettingsTabGeneral),
        Tab::Interface => p(PageKey::SettingsTabInterface),
        Tab::Browsing => t(TextKey::SettingsPageBrowsing),
        Tab::Defaults => t(TextKey::SettingsPageDefaults),
        Tab::About => p(PageKey::SettingsTabAbout),
    };
    text.to_owned()
}

/// 左右方向键 / Home / End 在标签条上应当落到哪一页。不可用（已经在边界、按键不是方向键）
/// 给 `None`，调用侧什么都不做——**不绕回**：模态对话框里绕回会让用户以为按错了。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabStep {
    Prev,
    Next,
    First,
    Last,
}

fn tab_step(key: u16) -> Option<TabStep> {
    let key = VIRTUAL_KEY(key);
    if key == VK_LEFT {
        Some(TabStep::Prev)
    } else if key == VK_RIGHT {
        Some(TabStep::Next)
    } else if key == VK_HOME {
        Some(TabStep::First)
    } else if key == VK_END {
        Some(TabStep::Last)
    } else {
        None
    }
}

/// 按方向键之后该选中哪一页；走到边界就留在原地（返回 `None`，调用侧不动）。
fn tab_target(current: Tab, step: TabStep) -> Option<Tab> {
    let index = tab_index(current) as i32;
    let next = match step {
        TabStep::Prev => index - 1,
        TabStep::Next => index + 1,
        TabStep::First => 0,
        TabStep::Last => TABS.len() as i32 - 1,
    };
    if next == index {
        return None;
    }
    TABS.get(usize::try_from(next).unwrap_or(usize::MAX))
        .copied()
}

/// 全部组框**槽位号**，按页排。宽度地板（[`group_title_floor`]）、自绘清单（[`painted_group_frames`]）
/// 与实测清单（[`measure_frame`] 里的组标题那一段）都从这里走。
///
/// 这些号**不再对应窗口**：组框由父窗口在 `WM_PAINT` 里画（[`paint_group_frames`]）。
/// 保留号位的唯一理由是版式——`Cursor::begin_group` / [`Cursor::end_group`] 把每组的矩形
/// 放进 `PageLayout.slots`，用例（`controls_on_a_page_do_not_overlap`、
/// `preferences_groups_match_the_layout`）与绘制都按这个号认格子。
const GROUP_IDS: &[u16] = &[
    GROUP_LANGUAGE,
    GROUP_WINDOW,
    GROUP_CONFIG,
    GROUP_LOOK,
    GROUP_SAMPLING,
    GROUP_TRANSPARENT,
    GROUP_VIEWING,
    GROUP_DELETING,
    GROUP_BOUNDARY,
    GROUP_ASSOCIATIONS,
    GROUP_CHANGE,
    GROUP_EXPLORER,
    GROUP_SUPPORT,
];

/// 组槽位号 → 标题文案。这是组标题文字的**唯一出处**：以前贴在 `BS_GROUPBOX` 窗口上
/// （`template()` 建窗时一次、`refresh_texts` 换语言时一次），现在窗口没了，
/// 量的宽（[`measure_frame`]）、画的字（[`paint_group_frames`]）都只读这一条。
/// 「资源管理器右键“打开”」复用菜单那条 `TextKey`（同一个意图两处只留一份说法），其余走 `PageKey`。
fn group_title(id: u16) -> Option<&'static str> {
    let text = match id {
        GROUP_LANGUAGE => p(PageKey::SettingsGroupLanguage),
        GROUP_WINDOW => p(PageKey::SettingsGroupWindow),
        GROUP_CONFIG => p(PageKey::SettingsGroupConfig),
        GROUP_LOOK => p(PageKey::SettingsGroupLook),
        GROUP_SAMPLING => p(PageKey::SettingsGroupSampling),
        GROUP_TRANSPARENT => p(PageKey::SettingsGroupTransparent),
        GROUP_VIEWING => p(PageKey::SettingsGroupViewing),
        GROUP_DELETING => p(PageKey::SettingsGroupDeleting),
        GROUP_BOUNDARY => p(PageKey::SettingsGroupBoundary),
        GROUP_ASSOCIATIONS => p(PageKey::SettingsGroupOwnership),
        GROUP_CHANGE => p(PageKey::SettingsGroupChangeDefault),
        GROUP_EXPLORER => t(TextKey::SettingsExplorerEntry),
        GROUP_SUPPORT => p(PageKey::SettingsGroupSupport),
        _ => return None,
    };
    Some(text)
}

/// 这个槽位号是不是一个由父窗口自绘的组框（而不是控件）。
fn is_group_frame(id: u16) -> bool {
    GROUP_IDS.contains(&id)
}

/// 标题与框线左缘的距离（DIP）。原生 `BS_GROUPBOX` 的标题也是从框线往里让一档起画。
const GROUP_TITLE_INSET_DIP: i32 = 8;
/// 标题缺口两侧各留的空隙（DIP）：框线不许贴着字，更不能从字中间穿过（实拍缺陷）。
const GROUP_TITLE_GAP_DIP: i32 = 4;

/// 组框自绘的几何（全像素，客户区坐标）：顶边被标题断成两段，加上缺口与文字矩形。
/// 抽成纯函数是为了让「缺口够不够宽」这条判据能在没有窗口的情况下被用例钉住
/// （见 `group_title_gap_is_wider_than_the_measured_text`）。
/// 只 derive `PartialEq`：`windows` 的 `RECT` 没实现 `Eq`。
#[derive(Clone, Copy, Debug, PartialEq)]
struct GroupFrame {
    /// 顶边左段（框线左缘 → 缺口左沿）。
    top_left: RECT,
    /// 顶边右段（缺口右沿 → 框线右缘）。
    top_right: RECT,
    /// 左竖线。
    left: RECT,
    /// 右竖线。
    right: RECT,
    /// 底边。
    bottom: RECT,
    /// 缺口：先铺 `palette.window` 再画左右两段，线就断得干净。
    gap: RECT,
    /// 标题文字的落位矩形。
    text: RECT,
}

/// 标题缺口应当让出的像素宽：**实测文字宽** + 两侧各 `GROUP_TITLE_GAP_DIP` 空隙。
/// 缺口宽由文字宽加出来，所以它随文案长短走——写成常数就是「线从字中间穿过」那个缺陷。
fn title_gap_px(text_px: i32, dpi: i32) -> i32 {
    text_px + 2 * sc(dpi, GROUP_TITLE_GAP_DIP)
}

/// 算一个组框要画的五段线与标题位置。
///
/// `frame` 是组框的客户区**像素**矩形；`title = [宽, 高]` 是标题的实测像素尺寸（半粗档，
/// 与 [`measure_frame`]、[`paint_group_frames`] 同一支字体）；`thickness` 是框线粗细
/// （高对比度用 [`surface::border_width`] 那一档）。
///
/// 返回 `None` = 这一格的宽或高容不下「缺口 + 两侧空隙」。调用侧（[`paint_group_frames`]）
/// 此时宁可不画这一组，也**不许**把框线从字中间画过去——那正是实拍里「配置文件存储位置」
/// 「文件类型归属」「资源管理器右键“打开”」三条长标题被自己的框线穿过的缺陷。
/// `title[0] ≤ 0`（没有标题可画）时不留缺口、整条顶边连成一线，这种情况永不返回 `None`。
fn group_frame_geometry(
    frame: &[i32; 4],
    title: [i32; 2],
    thickness: i32,
    dpi: i32,
) -> Option<GroupFrame> {
    let [x, y, w, h] = frame;
    let (left, top) = (*x, *y);
    let (right, bottom) = (x + w, y + h);
    let line = thickness.max(1);
    let (text_px, text_h) = (title[0].max(0), title[1].max(line));
    let has_title = text_px > 0;
    let gap_start = left + sc(dpi, GROUP_TITLE_INSET_DIP);
    let gap_pad = sc(dpi, GROUP_TITLE_GAP_DIP);
    let gap_end = gap_start
        + if has_title {
            title_gap_px(text_px, dpi)
        } else {
            0
        };
    // 缺口必须严格宽于文字（两侧各留 `GROUP_TITLE_GAP_DIP`），且不许越过框线右缘。
    if has_title && (gap_end - gap_start <= text_px || gap_end >= right || *h < line + text_h) {
        return None;
    }
    let text_top = top - text_h / 2;
    let text_rect = RECT {
        left: gap_start + gap_pad,
        top: text_top,
        right,
        bottom: text_top + text_h,
    };
    Some(GroupFrame {
        top_left: RECT {
            left,
            top,
            right: gap_start.min(right),
            bottom: top + line,
        },
        top_right: RECT {
            left: gap_end.max(left),
            top,
            right,
            bottom: top + line,
        },
        left: RECT {
            left,
            top,
            right: left + line,
            bottom,
        },
        right: RECT {
            left: (right - line).max(left),
            top,
            right,
            bottom,
        },
        bottom: RECT {
            left,
            top: (bottom - line).max(top),
            right,
            bottom,
        },
        gap: RECT {
            left: gap_start,
            top,
            right: gap_end,
            bottom: top + line,
        },
        text: text_rect,
    })
}

/// 当前页要由父窗口自绘的组框清单：`(槽位号, 客户区像素矩形, 标题文案)`。
///
/// [`relayout`] 每次落位都重算一遍存进 Session，`WM_PAINT` 只认这张表——所以换页、换语言、
/// 状态文案变长导致重排，标题都跟着走，不会留下上一页的框。
/// 像素只经过 [`sc`] 换算一次，与控件落位同一口径（`window_pixels_are_dip_scaled_exactly_once`）。
fn painted_group_frames(layout: &PageLayout, dpi: i32) -> Vec<(u16, [i32; 4], String)> {
    layout
        .slots
        .iter()
        .filter(|(id, _)| is_group_frame(*id))
        .filter_map(|(id, rect)| {
            let title = group_title(*id)?.to_owned();
            let px = [
                sc(dpi, rect[0]),
                sc(dpi, rect[1]),
                sc(dpi, rect[2]).max(1),
                sc(dpi, rect[3]).max(1),
            ];
            Some((*id, px, title))
        })
        .collect()
}

/// 画这一页的组框：五段框线取 `palette.control_border`，标题半粗、取 `palette.text`，
/// 缺口底下先铺 `palette.window`。
///
/// 为什么不用 `BS_GROUPBOX` 子窗口（实拍两条缺陷的同一个根因）：那种窗口只画框线和标题、
/// **内部是透明的**，而本对话框开着 `WS_CLIPCHILDREN`，父窗口 `WM_PAINT` 那次整块铺底
/// 被裁剪到组框之外——组框内部因此永远没人画。于是上一页的文字留在原处成了鬼影，
/// 从没被填过的格子成了纯黑矩形。改成父窗口自绘之后，这些像素和窗口其余部分走同一条铺底路径。
fn paint_group_frames(dc: HDC, session: &Session<'_>, dpi: i32) {
    if session.group_frames.is_empty() {
        return;
    }
    let palette = &session.appearance.palette;
    // 框线粗细：常规 1px，高对比度按 `surface::border_width` 加粗到那一档（与另外两条 rule 同一口径）。
    let line = surface::border_width(session.appearance.high_contrast);
    // 半粗档字体：与 [`apply_fonts`] 贴在 ABOUT_NAME 上的是同一支，标题因此与正文同面不同字重。
    // 拿不到（`WM_INITDIALOG` 之前的一帧）就只画框线、不留断口，也就不会把线画进字里。
    let heading = session.fonts.as_ref().map(|fonts| fonts.semibold());
    // SAFETY: dc 由本条 `WM_PAINT` 的 BeginPaint 交出，只在本条消息内使用；
    // 两支画刷在本函数创建、函数末尾各删一次；字体句柄归 `FontSet` 所有，只选入再还原。
    unsafe {
        let border = CreateSolidBrush(COLORREF(palette.control_border.to_colorref()));
        let face = CreateSolidBrush(COLORREF(palette.window.to_colorref()));
        for (_, frame, title) in session.group_frames.iter() {
            // 不带结尾 0：`measure_text_in_dc` 与 `DrawTextW` 都按切片长度算，
            // 多量一个 NUL 字形会让缺口比文字宽出一档（`paint_tab` 同一口径）。
            let units: Vec<u16> = title.encode_utf16().collect();
            let title_px = match heading {
                // SAFETY: 由上面 `session.fonts` 保证句柄有效；`measure_text_in_dc` 自己还原字体。
                Some(font) => [
                    measure_text_in_dc(dc, font, &units),
                    font::line_height_in_dc(dc, font).max(line),
                ],
                None => [0, line],
            };
            let Some(geom) = group_frame_geometry(frame, title_px, line, dpi) else {
                continue;
            };
            // 缺口先铺底：线还没画，铺一次就不会有像素留在上一帧上。
            let _ = FillRect(dc, &geom.gap, face);
            for band in [
                geom.top_left,
                geom.top_right,
                geom.left,
                geom.right,
                geom.bottom,
            ] {
                let _ = FillRect(dc, &band, border);
            }
            if title_px[0] <= 0 {
                continue;
            }
            // 标题：半粗、`palette.text`、背景透明（底下刚铺过底色，不需要第二层擦除）。
            let mut buffer = units;
            let mut text = geom.text;
            let previous = heading.map(|font| SelectObject(dc, HGDIOBJ(font.0)));
            let mode = SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(palette.text.to_colorref()));
            let _ = DrawTextW(
                dc,
                &mut buffer,
                &mut text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let _ = SetBkMode(dc, BACKGROUND_MODE(mode as u32));
            if let Some(previous) = previous {
                let _ = SelectObject(dc, previous);
            }
        }
        let _ = DeleteObject(HGDIOBJ(border.0));
        let _ = DeleteObject(HGDIOBJ(face.0));
    }
}

/// 自带方框 / 圆点的行：宽度 = 记号占位 + 实测文案（[`Metrics::option_w`]）。
const OPTION_IDS: &[u16] = &[
    PREF_REMEMBER,
    PREF_NATIVE,
    PREF_NEAREST,
    PREF_RECYCLE,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    FILTER_OTHER,
];

/// 普通按钮：宽度 = 实测文案 + 左右内边距（[`Metrics::button_w`]）。
const PUSH_IDS: &[u16] = &[
    CONFIG_OPEN_FOLDER,
    RESTORE_GENERAL,
    RESTORE_INTERFACE,
    RESTORE_BROWSING,
    INPUT_BUTTON,
    CONFIRM_WINDOWS,
    REQUERY,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    ABOUT_OPEN_REPO,
    ABOUT_OPEN_LICENSE,
];

/// 每页要实测**标签**文案宽的控件——标签列宽就是这几个的最大值（稿子 §2.4）。
/// 浏览页与默认应用页一个都没有：那两页每行都是自带文案的勾选、单选与列表，
/// 没有标签就不立标签列（[`label_column_w`] 取 0），值列直接贴到组框内侧。
fn label_ids(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => &[LANGUAGE_LABEL, CONFIG_PATH_LABEL],
        Tab::Interface => &[THEME_LABEL, ACCENT_LABEL],
        Tab::Browsing | Tab::Defaults => &[],
        Tab::About => &[ABOUT_REPO_LABEL, ABOUT_LICENSE_LABEL],
    }
}

/// 每页参与**值列宽度**的控件。说明行不在这里——它是折行的，撑宽窗口不是它的职责。
fn field_ids(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => &[
            LANGUAGE_COMBO,
            CONFIG_PATH_EDIT,
            CONFIG_OPEN_FOLDER,
            PREF_REMEMBER,
        ],
        Tab::Interface => &[THEME_COMBO, PREF_NEAREST, ACCENT_SWATCH, CHECKER_PREVIEW],
        Tab::Browsing => &[PREF_NATIVE, PREF_RECYCLE, BND_ASK, BND_WRAP, BND_STAY],
        // 归属列表那一页最宽：行文本来自系统（友好应用名长度不可预知），列越宽越少截字，
        // 所以这一页直接给到 `FIELD_MAX_DIP`，其余控件参与比较也不会超过它。
        Tab::Defaults => &[
            ASSOC_LIST,
            FILTER_OTHER,
            CONFIRM_WINDOWS,
            EXPLORER_ADD,
            EXPLORER_REMOVE,
        ],
        Tab::About => &[ABOUT_REPO_VALUE, ABOUT_LICENSE_VALUE],
    }
}

/// `ⓘ` → 它挂在哪个控件右边。顺序也是 tab 序（`ⓘ` 在创建时排在它解释的那颗之后）。
const INFO_FOR: [(u16, u16); 4] = [
    (INFO_LANGUAGE, LANGUAGE_COMBO),
    (INFO_CONFIG, CONFIG_PATH_EDIT),
    (INFO_ACCENT, ACCENT_SWATCH),
    (INFO_NEAREST, PREF_NEAREST),
];

/// 页脚左侧：这一页的动作。右侧：收尾动作。没有动作的页连页脚带一起撤掉（[`footer_band_h`]）。
/// 「键盘和鼠标…」在浏览页左侧——快捷键编辑器仍是独立对话框，本轮不并进来（稿子 §2.5）。
fn footer_left(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General | Tab::Interface => &[],
        Tab::Browsing => &[INPUT_BUTTON],
        Tab::Defaults => &[CONFIRM_WINDOWS],
        Tab::About => &[ABOUT_OPEN_REPO, ABOUT_OPEN_LICENSE],
    }
}

fn footer_right(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => &[RESTORE_GENERAL],
        Tab::Interface => &[RESTORE_INTERFACE],
        Tab::Browsing => &[RESTORE_BROWSING],
        Tab::Defaults => &[REQUERY],
        Tab::About => &[],
    }
}

/// 页脚那颗「恢复默认」↔ 它负责的恢复范围 ↔ 它站在哪一页。
///
/// 三行就是这件事的**全部**范围：一一对应 `RestoreScope` 的三个变体，缺一个标签就有按钮没范围，
/// 多一个范围就有按钮无处可放——`restore_button_exists_only_on_tabs_with_keys` 双向钉住。
/// 「默认应用」与「关于」不在表里：那两页没有可恢复的持久键（默认应用改的是注册表归属，
/// 关于页全是编译期事实），所以不给它们造一颗恢复按钮。
const RESTORE_BUTTONS: [(u16, RestoreScope, Tab); 3] = [
    (RESTORE_GENERAL, RestoreScope::General, Tab::General),
    (RESTORE_INTERFACE, RestoreScope::Interface, Tab::Interface),
    (RESTORE_BROWSING, RestoreScope::Browsing, Tab::Browsing),
];

/// 标签 → 它那一页的恢复范围。没有范围的页回 `None`（调用侧什么都不做）。
fn restore_scope_of(tab: Tab) -> Option<RestoreScope> {
    RESTORE_BUTTONS
        .iter()
        .find(|(_, _, page)| *page == tab)
        .map(|(_, scope, _)| *scope)
}

/// 控件号 → 它那一页的恢复范围。按钮号来自 `WM_COMMAND`，认不出来就什么都不做。
fn restore_by_button(control: u16) -> Option<(RestoreScope, Tab)> {
    RESTORE_BUTTONS
        .iter()
        .find(|(id, _, _)| *id == control)
        .map(|(_, scope, page)| (*scope, *page))
}

/// 这一页到底有没有页脚带。左右两侧都没有按钮就没有——留一条空带就是稿子说的「没有用途的面板」。
fn has_footer(tab: Tab) -> bool {
    !footer_left(tab).is_empty() || !footer_right(tab).is_empty()
}

/// 关于页要显示的编译期事实。`build` 取不到（注册表读失败）就是 `None`，那一行整行不显示——
/// 不许拿猜测的版本号凑一行（稿子 §2.3）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct AboutFacts {
    build: Option<u32>,
}

impl AboutFacts {
    /// 每次排版现查一次系统版本？不：注册表读一次就够，进程内不会变。
    fn query() -> Self {
        Self {
            build: associations::windows_build(),
        }
    }
}

/// 「关于」那一行编译目标文本。系统版本取不到就只回编译目标，两者都缺才回 `None`。
fn about_build_text(facts: &AboutFacts) -> Option<String> {
    let build = facts.build?;
    Some(formatted(
        PageKey::SettingsAboutBuild,
        &[TARGET_TRIPLE, &build.to_string()],
    ))
}

/// 每页的槽位清单 = **要显示/隐藏的控件** + **父窗口自绘的组框槽位**。切页只改可见性：
/// 控件不销毁重建，切换语言时同一批控件改文本即可，标签条那五颗与 tooltip 是常驻的，
/// 不在任何一页的清单里。
///
/// 这里列的顺序就是版式从上到下的顺序（`every_page_control_is_placed_top_to_bottom` 钉住这一点），
/// 加一颗控件却忘了排版，或者反过来排了版没列进来（翻页时藏不掉），都会当场红。
/// 组框排在它包的那几行**之前**：框线从组标题那一行起，正文从上往下读也是这个次序。
///
/// `GROUP_*` 仍列在里面，但它们**不是窗口**（[`paint_group_frames`] 在 `WM_PAINT` 里画），
/// 所以 [`apply_tab`] 的可见性循环按 [`is_group_frame`] 跳过它们；留着是因为这一页「排了哪些格子」
/// 只有这一份清单，宽度地板、不压格、组序三类判据都读它（`page_control_sets_are_disjoint_and_complete`
/// 反向钉住：清单里的号要么是真窗口，要么是组框槽位，不许出现第三种东西）。
const GENERAL_CONTROLS: &[u16] = &[
    GROUP_LANGUAGE,
    LANGUAGE_LABEL,
    LANGUAGE_COMBO,
    INFO_LANGUAGE,
    GROUP_WINDOW,
    PREF_REMEMBER,
    GROUP_CONFIG,
    CONFIG_PATH_LABEL,
    CONFIG_PATH_EDIT,
    INFO_CONFIG,
    CONFIG_OPEN_FOLDER,
    RESTORE_GENERAL,
];
const INTERFACE_CONTROLS: &[u16] = &[
    GROUP_LOOK,
    THEME_LABEL,
    THEME_COMBO,
    ACCENT_LABEL,
    ACCENT_SWATCH,
    INFO_ACCENT,
    GROUP_SAMPLING,
    PREF_NEAREST,
    INFO_NEAREST,
    GROUP_TRANSPARENT,
    CHECKER_PREVIEW,
    TRANSPARENT_NOTE,
    RESTORE_INTERFACE,
];
const BROWSING_CONTROLS: &[u16] = &[
    GROUP_VIEWING,
    PREF_NATIVE,
    NATIVE_NOTE,
    GROUP_DELETING,
    PREF_RECYCLE,
    GROUP_BOUNDARY,
    BND_ASK,
    BND_WRAP,
    BND_STAY,
    INPUT_BUTTON,
    RESTORE_BROWSING,
];
const DEFAULTS_CONTROLS: &[u16] = &[
    GROUP_ASSOCIATIONS,
    COL_FORMAT,
    COL_APP,
    ASSOC_LIST,
    ASSOC_STATUS,
    FILTER_OTHER,
    FILTER_NOTE,
    GROUP_CHANGE,
    CONFIRM_WINDOWS,
    READONLY_NOTE,
    GROUP_EXPLORER,
    EXPLORER_ADD,
    EXPLORER_REMOVE,
    EXPLORER_STATUS,
    REQUERY,
];
const ABOUT_CONTROLS: &[u16] = &[
    GROUP_SUPPORT,
    ABOUT_NAME,
    ABOUT_VERSION,
    ABOUT_BUILD,
    ABOUT_REPO_LABEL,
    ABOUT_REPO_VALUE,
    ABOUT_LICENSE_LABEL,
    ABOUT_LICENSE_VALUE,
    ABOUT_OPEN_REPO,
    ABOUT_OPEN_LICENSE,
];

fn tab_controls(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => GENERAL_CONTROLS,
        Tab::Interface => INTERFACE_CONTROLS,
        Tab::Browsing => BROWSING_CONTROLS,
        Tab::Defaults => DEFAULTS_CONTROLS,
        Tab::About => ABOUT_CONTROLS,
    }
}

/// 次要说明：只换 `hint` 色，不换字号。高对比度下 `hint` 等于正文色，由 `src/theme.rs` 保证，
/// 所以次要信息永远不会靠「变灰」这一条腿说话。列头与「关于」页的三行事实也走这一档：
/// 它们是标签与规格串，不是这一页要你读进脑子里的内容。
const HINT_IDS: &[u16] = &[
    TRANSPARENT_NOTE,
    NATIVE_NOTE,
    FILTER_NOTE,
    READONLY_NOTE,
    ASSOC_STATUS,
    EXPLORER_STATUS,
    COL_FORMAT,
    COL_APP,
    ABOUT_VERSION,
    ABOUT_BUILD,
    ABOUT_REPO_VALUE,
    ABOUT_LICENSE_VALUE,
];
/// 半粗档要贴到**窗口**上的那几颗：现在只剩「关于」的应用名。与正文同族同字号，只把字重提到 600——
/// 层级靠加粗与间距，不靠第二套字号（同 `src/window/info.rs`）。
///
/// 组框标题以前在这里（`WM_SETFONT` 把半粗贴在 `BS_GROUPBOX` 上，系统画标题时用它）。
/// 组框改成父窗口自绘之后没有窗口可贴了：半粗改在 [`paint_group_frames`] 里现取
/// `session.fonts` 的 semibold 档，取的是同一个 `FontSet`，两处的字因此不可能不同面。
const HEADING_IDS: &[u16] = &[ABOUT_NAME];

/// 需要贴深浅子主题的通用控件（列表、下拉、按钮）；纯文本静态控件不吃主题。
/// 标签条那五颗、`ⓘ`、色块与棋盘预览**不在**这里——它们完全自绘，见 [`SELF_DRAWN_IDS`]。
/// 组框也不在这里，而且**不可能**在这里：它已经不是窗口，框线与标题的颜色由
/// [`paint_group_frames`] 直接从 `Palette` 取（`control_border` / `text`），
/// 没有 `SetWindowTheme` 可贴的对象。
const THEMED_CONTROL_IDS: &[u16] = &[
    THEME_COMBO,
    LANGUAGE_COMBO,
    CONFIG_PATH_EDIT,
    // 四颗复选框以前不在这里，深色档下它们的文字是 uxtheme 按浅色画的深灰，
    // 压在深色对话框底上几乎读不出来（用户实拍）。`SetWindowTheme` 管得住 BUTTON 的
    // 字色；`WM_CTLCOLORBTN` 改不了主题画的字，加那条属于假修。单选同理。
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
    CONFIG_OPEN_FOLDER,
    ABOUT_OPEN_REPO,
    ABOUT_OPEN_LICENSE,
    RESTORE_GENERAL,
    RESTORE_INTERFACE,
    RESTORE_BROWSING,
];

/// 完全自绘的**控件**：`WM_DRAWITEM` 自己填底、自己画字，所以它们**不吃**系统子主题。
/// 给它们贴 `DarkMode_Explorer` 只会让系统在我们之外再画一遍（焦点框、默认底），
/// 深色下就会出现「自绘的条 + 系统画的浅色底」两层皮——这张表就是那条反向判据的出处，
/// `every_self_themed_control_is_in_the_themed_list` 用它挡住漏加与误加两个方向。
///
/// 组框自绘但**不进这张表**：表里每一项都是一个窗口（`WM_DRAWITEM` 按 `CtlID` 分派给它们），
/// 组框连窗口都不是，既收不到 `WM_DRAWITEM`，也就没有「被系统二次着色」这条路可挡。
const SELF_DRAWN_IDS: &[u16] = &[
    TAB_GENERAL,
    TAB_INTERFACE,
    TAB_BROWSING,
    TAB_DEFAULTS,
    TAB_ABOUT,
    INFO_LANGUAGE,
    INFO_CONFIG,
    INFO_ACCENT,
    INFO_NEAREST,
    ACCENT_SWATCH,
    CHECKER_PREVIEW,
];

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

/// 搭控件。**创建顺序就是 Z 序与 Tab 序**，所以这段的顺序就是键盘走位的顺序：
/// 标签条（首颗开 `WS_GROUP`，方向键与 Tab 都从它起步）→ 常规页 → 界面页 → 浏览页 →
/// 默认应用页 → 关于页。隐藏的其他页控件不进环（`apply_tab` 只 `SW_SHOW` 当前页那一组）。
///
/// 窗口里**没有「关闭」按钮**（稿子 §2.1）：改动即时生效，Esc 与标题栏 ✕ 都能走。
/// 也没有「确定」，所以没有 `BS_DEFPUSHBUTTON`——回车没有可提交的东西，硬给一颗按钮
/// 反而会让用户以为不点它就不生效。
///
/// 矩形全部是 [`PLACEHOLDER`]：模板只负责建出控件（类、样式、Tab 序），真实位置与尺寸由
/// [`relayout`] 在 `WM_INITDIALOG` 里按各页 DIP 表用 `SetWindowPos` 落一次。
fn template() -> DialogTemplate {
    let dip = |value: i32| u16::try_from(value).unwrap_or(u16::MAX);
    let mut sheet = DialogTemplate::new(
        t(TextKey::SettingsTitle),
        dip(SHEET_MIN_W_DIP),
        dip(TEMPLATE_HEIGHT_DIP),
    );
    // 标签条：五颗 `BUTTON` + `BS_OWNERDRAW` + `BS_NOTIFY`，画在 `WM_DRAWITEM` 里（稿子 §2.2）。
    // 不新建窗口类、不用 `SysTabControl32`——理由写在本文件开头的「标签条为什么自绘」。
    // 代价照实说明：它不是 `ROLE_SYSTEM_PAGETAB`，读屏只会念成五个按钮；左右方向键切页由
    // [`handle_tab_keys`] 自己接（配合 [`install_tab_subclass`] 装到按钮上的子类）。
    // 首颗开 `WS_GROUP`：Tab 键从窗口本身第一下就落到标签条上。
    for (index, tab) in TABS.iter().enumerate() {
        // 首颗开 `WS_GROUP`：Tab 键从窗口本身第一下就落到标签条上。
        let style = WS_TABSTOP.0
            | BS_OWNERDRAW as u32
            | BS_NOTIFY as u32
            | if index == 0 { WS_GROUP.0 } else { 0 };
        sheet.add(
            BUTTON,
            TAB_BUTTONS[index],
            &tab_label(*tab),
            PLACEHOLDER,
            style,
        );
    }

    // 常规页：语言 → 窗口 → 配置文件存储位置。组框不再是子窗口——`BS_GROUPBOX` 只画框线和标题、
    // 内部透明，配上 `WS_CLIPCHILDREN` 后父窗口铺底被裁剪到框外，框内永远没人画（实拍鬼影与黑块）。
    // 13 组现在由 `WM_PAINT` 自绘（见 [`paint_group_frames`]），`GROUP_*` 只留作版式槽位。
    // 组标题的半粗字体在 [`paint_group_frames`] 里选入，不再靠 `WM_SETFONT` 贴给一个不存在的窗口。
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
        BUTTON,
        INFO_LANGUAGE,
        "",
        PLACEHOLDER,
        BS_OWNERDRAW as u32 | BS_NOTIFY as u32,
    );
    sheet.add(
        BUTTON,
        PREF_REMEMBER,
        t(TextKey::SettingsRememberWindow),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    sheet.add(
        STATIC,
        CONFIG_PATH_LABEL,
        p(PageKey::SettingsConfigPath),
        PLACEHOLDER,
        0,
    );
    // 只读编辑框：路径要能整段选中复制，所以用 EDIT 而不是 STATIC，且不开 `SS_ENDELLIPSIS`。
    sheet.add(
        EDIT,
        CONFIG_PATH_EDIT,
        "",
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_BORDER.0 | (ES_READONLY | ES_AUTOHSCROLL) as u32,
    );
    sheet.add(
        BUTTON,
        INFO_CONFIG,
        "",
        PLACEHOLDER,
        BS_OWNERDRAW as u32 | BS_NOTIFY as u32,
    );
    sheet.add(
        BUTTON,
        CONFIG_OPEN_FOLDER,
        p(PageKey::SettingsConfigOpenFolder),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    // 页脚右槽：这一页的收尾动作 = 恢复这一页的默认值（稿子 §2.1 的页脚带）。
    sheet.add(
        BUTTON,
        RESTORE_GENERAL,
        p(PageKey::SettingsRestoreDefaults),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );

    // 界面页：外观（主题 + 强调色）→ 放大取样 → 透明背景。组框同上，父窗口自绘，这里只建行与格。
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
    // 强调色：标签 + 自绘色块 + `ⓘ`。色块自己填 `palette.accent`，不引任何自造色。
    // 原来正文那句「强调色取自 Windows，这里改不了；棋盘和照片不受影响。」搬进 `ⓘ` 的 tooltip——
    // 它解释的是**为什么**这一页没有改强调色的开关（稿子 §4 该搬的那一类），
    // 文案键 `SettingsAccentFromWindows` 原样复用，一个字没改。
    sheet.add(
        STATIC,
        ACCENT_LABEL,
        t(TextKey::SettingsAccent),
        PLACEHOLDER,
        0,
    );
    sheet.add(BUTTON, ACCENT_SWATCH, "", PLACEHOLDER, BS_OWNERDRAW as u32);
    sheet.add(
        BUTTON,
        INFO_ACCENT,
        "",
        PLACEHOLDER,
        BS_OWNERDRAW as u32 | BS_NOTIFY as u32,
    );
    sheet.add(
        BUTTON,
        PREF_NEAREST,
        t(TextKey::SettingsDefaultNearest),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    // 「放大时保留硬边缘：看像素画更清楚，照片会显得粗糙。」整句搬进 `ⓘ`：它说的是为什么勾了
    // 之后照片会变毛，不是勾选要做的事。键 `SettingsNearestHint` 原样复用。
    sheet.add(
        BUTTON,
        INFO_NEAREST,
        "",
        PLACEHOLDER,
        BS_OWNERDRAW as u32 | BS_NOTIFY as u32,
    );
    // 透明背景：棋盘预览块 + 一句短说明。预览的灰值与格宽一律取 `src/checker.rs` 的现值
    // （用例 `checker_preview_reuses_checker_constants` 钉住），不在这里另写一套灰。
    sheet.add(
        BUTTON,
        CHECKER_PREVIEW,
        "",
        PLACEHOLDER,
        BS_OWNERDRAW as u32,
    );
    sheet.add(
        STATIC,
        TRANSPARENT_NOTE,
        p(PageKey::SettingsCheckerNote),
        PLACEHOLDER,
        0,
    );
    // 页脚右槽：界面页的「恢复默认」（只管主题与放大取样这两项，见 `RestoreScope::Interface`）。
    sheet.add(
        BUTTON,
        RESTORE_INTERFACE,
        p(PageKey::SettingsRestoreDefaults),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );

    // 浏览：打开图片时 → 删除文件 → 到目录首尾时，三组各由父窗口画一个组框。
    // 「新打开的图片按原始像素显示，不按窗口大小缩放」那句说的是勾上以后**做什么**，
    // 按稿子 §4 的判据留在正文当说明，不搬进 tooltip、也不为它加一颗 `ⓘ`（稿子 §2.3 给这一行
    // 画了 `ⓘ`，但那条判据优先——搬走它等于把「这个勾管什么」藏进悬停里）。
    sheet.add(
        BUTTON,
        PREF_NATIVE,
        t(TextKey::SettingsStartupNative),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 | BS_NOTIFY as u32 | WS_GROUP.0,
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
        PREF_RECYCLE,
        t(TextKey::SettingsConfirmRecycle),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    // 「到目录首尾时」自成一组：三颗 `BS_AUTORADIOBUTTON` 对应 `boundary` 的三档。
    // 首颗开 `WS_GROUP` 起组，紧接其后创建的 `INPUT_BUTTON` 也开 `WS_GROUP` 收口
    // （数组顺序 = 创建顺序 = Z 序），于是这一组不会与上下任何一组串成一个组。
    sheet.add(
        BUTTON,
        BND_ASK,
        t(TextKey::BoundaryAskRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32 | WS_GROUP.0 | BS_NOTIFY as u32,
    );
    sheet.add(
        BUTTON,
        BND_WRAP,
        t(TextKey::BoundaryWrapRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32 | BS_NOTIFY as u32,
    );
    sheet.add(
        BUTTON,
        BND_STAY,
        t(TextKey::BoundaryStayRadio),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32 | BS_NOTIFY as u32,
    );
    // 页脚左侧那颗：快捷键编辑器仍是独立对话框（稿子 §2.5），这里只是入口。
    // `WS_GROUP` 在这里的作用是给上面那三颗单选收口，与它自己是不是分组控件无关。
    sheet.add(
        BUTTON,
        INPUT_BUTTON,
        t(TextKey::SettingsInputButton),
        PLACEHOLDER,
        WS_TABSTOP.0 | WS_GROUP.0 | BS_NOTIFY as u32,
    );
    // 页脚右槽，与左侧的「键盘和鼠标…」同一条带（稿子 §2.1 / §2.3 浏览页第 4 条只给了左槽，
    // 右槽按 §2.1 的骨架给这一页的收尾动作）。
    sheet.add(
        BUTTON,
        RESTORE_BROWSING,
        p(PageKey::SettingsRestoreDefaults),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );

    // 默认应用：归属一组（列头 + 列表 + 状态行 + 筛选）+ 改默认一组 + 右键入口一组。
    // 页标题删掉——标签本身就是标题；「这里只读」仍贴在「在 Windows 中确认…」正下方，
    // 说明要挨着它能行动的地方。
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
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    // 「勾上后隐藏 Pixstride 已经接管的那些格式。」说的是勾选**做什么**，按稿子 §4 留在正文。
    sheet.add(
        STATIC,
        FILTER_NOTE,
        p(PageKey::SettingsFilterHint),
        PLACEHOLDER,
        0,
    );
    // 页脚左侧动作。`WS_GROUP` 给上面那一组收口。
    sheet.add(
        BUTTON,
        CONFIRM_WINDOWS,
        p(PageKey::SettingsConfirmInWindows),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    sheet.add(
        STATIC,
        READONLY_NOTE,
        p(PageKey::SettingsReadOnlyHint),
        PLACEHOLDER,
        0,
    );
    // 资源管理器右键入口单独成组：登记右键命令和「谁是默认应用」是两件事。
    // 添加 / 移除是同一个入口的两面，版式上并排（装不下才换行），所以创建顺序也紧挨着。
    sheet.add(
        BUTTON,
        EXPLORER_ADD,
        t(TextKey::SettingsExplorerAdd),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    sheet.add(
        BUTTON,
        EXPLORER_REMOVE,
        t(TextKey::SettingsExplorerRemove),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );
    // 建窗口时就把初值填上：这句说明「这个入口是干什么的」，空着会让整组读不通。
    sheet.add(
        STATIC,
        EXPLORER_STATUS,
        p(PageKey::SettingsExplorerNote),
        PLACEHOLDER,
        SS_ENDELLIPSIS,
    );
    // 页脚右侧的收尾动作。「重新查询」是动作、不是这一页要做的决定，所以排在正文之后创建，
    // Tab 环也落在最后（稿子 §2.3：这一页页脚右 = 重新查询）。
    sheet.add(
        BUTTON,
        REQUERY,
        t(TextKey::SettingsAssociationRefresh),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );

    // 关于：名称 + 版本 + 编译目标与系统版本 +「支持」两行 + 页脚两颗按钮。
    // 版本、许可证、目标三元组是**编译期事实**（`env!`），不建文案键——给它们做中英两支
    // 只会造出两个都写成同一串字符的假词条，`both_languages_are_filled_for_pages` 反倒要为此开洞。
    // 仓库与许可不做成 `SysLink`（稿子 §2.3 明确否掉）：STATIC 文本 + 页脚按钮 `ShellExecuteW`。
    sheet.add(STATIC, ABOUT_NAME, t(TextKey::AppName), PLACEHOLDER, 0);
    sheet.add(STATIC, ABOUT_VERSION, "", PLACEHOLDER, 0);
    // 系统版本读不到时这一行整行不显示（不猜）；初值留空，`refresh_texts` 按事实填或干脆隐藏。
    sheet.add(STATIC, ABOUT_BUILD, "", PLACEHOLDER, 0);
    sheet.add(
        STATIC,
        ABOUT_REPO_LABEL,
        p(PageKey::SettingsAboutRepository),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ABOUT_REPO_VALUE,
        REPO_URL,
        PLACEHOLDER,
        SS_ENDELLIPSIS,
    );
    sheet.add(
        STATIC,
        ABOUT_LICENSE_LABEL,
        p(PageKey::SettingsAboutLicense),
        PLACEHOLDER,
        0,
    );
    sheet.add(
        STATIC,
        ABOUT_LICENSE_VALUE,
        LICENSE_TEXT,
        PLACEHOLDER,
        SS_ENDELLIPSIS,
    );
    sheet.add(
        BUTTON,
        ABOUT_OPEN_REPO,
        p(PageKey::SettingsAboutOpenRepo),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32 | WS_GROUP.0,
    );
    sheet.add(
        BUTTON,
        ABOUT_OPEN_LICENSE,
        p(PageKey::SettingsAboutOpenLicense),
        PLACEHOLDER,
        WS_TABSTOP.0 | BS_NOTIFY as u32,
    );
    // `WS_CLIPCHILDREN` + `WM_PAINT` 里整块铺底色，两条一起才成立：
    // 只开这一位而不铺底，换页后露出来的格子没人填，上一帧的字就印在原处（实拍鬼影）；
    // 只铺底而不开这一位，父窗口会把刚画好的子控件盖掉。标签条空白的真因是另一件事
    // （`WM_DRAWITEM` 按 `itemID` 分派，自绘按钮的号在 `CtlID`），见 `draw_control`。
    sheet.clip_children()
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

/// 标签条与自绘小控件的取色。全部从 `Palette` 角色现取，本文件不出现任何字面色值——
/// 这张表存在的唯一理由是：`WM_DRAWITEM` 里要把同一个角色在三支画笔（底、字、描边）上复用，
/// 每支都要 `to_colorref()` 一次，散在绘制代码里就会写出七遍同样的取色表达式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ink {
    /// 条底色 = 对话框面（`palette.window`）。Snipaste 实测标签条与内容同为 `#F0F0F0`，
    /// 选中态靠「2px 强调条 + 文字色 + 断开的分隔线」表达，不靠第二块底。
    back: COLORREF,
    /// 正文 / 选中与悬停的文字色（`palette.text`）。
    text: COLORREF,
    /// 未选中文字色（`palette.hint`；高对比度下等于 `text`，由 `src/theme.rs` 保证）。
    hint: COLORREF,
    /// 选中那一段顶部的强调色横带、强调色色块的填充（`palette.accent`）。
    accent: COLORREF,
    /// 分隔线（`palette.divider`）。
    divider: COLORREF,
    /// 自绘格的描边（`palette.control_border`）。
    border: COLORREF,
}

impl Ink {
    fn of(palette: &Palette) -> Self {
        Self {
            back: COLORREF(palette.window.to_colorref()),
            text: COLORREF(palette.text.to_colorref()),
            hint: COLORREF(palette.hint.to_colorref()),
            accent: COLORREF(palette.accent.to_colorref()),
            divider: COLORREF(palette.divider.to_colorref()),
            border: COLORREF(palette.control_border.to_colorref()),
        }
    }
}

struct Session<'a> {
    /// 主窗口：首帧落位时按它居中（模板的 `DS_CENTER` 是按整块工作区摆的，尺寸一改就会偏）。
    owner: HWND,
    preferences: &'a mut Preferences,
    tab: Tab,
    appearance: ResolvedAppearance,
    surface: Surface,
    rows: Vec<AssociationRow>,
    /// 后台查询在途标记。为真时不再起第二条线程，「重新查询」也直接吞掉。
    probing: bool,
    only_other_or_unknown: bool,
    explorer: ExplorerFeedback,
    open_input_dialog: bool,
    /// 成套字体（常规 + 半粗），按本窗口 DPI 从 `src/window/font.rs` 取，`Drop` 里成对删除。
    /// 组框标题、标签条文字、`ⓘ` 里那个 `i` 都从这里来，面名与原生控件同一个来源。
    fonts: Option<FontSet>,
    /// 本窗口的一个 tooltip 控件（稿子 §4）。整窗只建一个，`ⓘ` 与自绘按钮都挂在它上面。
    tooltip: HWND,
    /// 当前悬停的标签下标（`None` = 没有）。由标签按钮子类里的 `WM_MOUSEMOVE` / `WM_MOUSELEAVE`
    /// 维护，`WM_DRAWITEM` 据此改文字色。高对比度下不参与判定（见 [`StripTheme::high_contrast`]）。
    hover: Option<usize>,
    /// `settings.ini` 的完整路径。取不到（`LOCALAPPDATA` 缺失）就是 `None`，那一格留空且不
    /// 显示「打开所在文件夹」——不许编一个路径给用户看。
    config_path: Option<String>,
    /// 「关于」页要的编译期事实，开窗时查一次（注册表读一次就够，进程内不会变）。
    facts: AboutFacts,
    /// 是否已经落过一次位。首帧要按主窗口居中，之后翻标签只改尺寸、保留用户拖过去的位置。
    placed: bool,
    /// 页脚分隔线与标签条底线的像素位置/粗细，由 [`relayout`] 记下，`WM_PAINT` 照着画。
    /// 没落位之前是 `None`——那一帧还没有版式可依据，宁可不画也不画在错的地方。
    divider: Option<(i32, i32)>,
    /// 标签条底边在客户区里的像素 y 与条底线粗细（同上，`None` = 还没排版）。
    strip: Option<(i32, i32)>,
    /// **当前页**要由父窗口自绘的组框：`(槽位号, 客户区像素矩形, 标题文案)`。
    /// 由 [`relayout`] 每次落位重算（[`painted_group_frames`]），换页与换语言因此不可能留下上一页的框。
    /// 空 = 还没排过版，那一帧一个框都不画（宁可不画也不画在错的地方，与上面两条同口径）。
    group_frames: Vec<(u16, [i32; 4], String)>,
    /// 最近一次排版的溢出信号。为真说明这一页的自然高度已经超出工作区预算，
    /// 窗口照预算收但内容没被裁（只有 flex 列表变短）；留给 `WM_PAINT` 之外的诊断使用。
    overflowed: bool,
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
            tab: Tab::General,
            appearance,
            surface: Surface::new(),
            rows: unknown_rows(),
            probing: false,
            only_other_or_unknown: false,
            explorer: ExplorerFeedback::Note,
            open_input_dialog: false,
            fonts: None,
            tooltip: HWND::default(),
            hover: None,
            config_path: crate::settings::settings_path(),
            facts: AboutFacts::query(),
            placed: false,
            divider: None,
            strip: None,
            group_frames: Vec::new(),
            overflowed: false,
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
        // 唯一的例外：完全自绘的那几颗控件要吃的是**对话框面**而不是控件面——
        // 浅色档 `palette.control` 是白，用它擦自绘格就会在 `#F0F0F0` 的面子上画出一块白矩形，
        // 深色档则是 `#3B3B3B` 的亮块。所以这几类先按 `WM_CTLCOLORDLG` 的映射答一次。
        // （组框以前也算这一档例外；它改成父窗口自绘之后不再发着色消息，见 [`dialog_faced`）。）
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT
        | WM_CTLCOLORBTN | WM_CTLCOLORMSGBOX => {
            // SAFETY: 见上，槽位由本回调安装。
            let session = unsafe { &mut *state };
            let class = if message == WM_CTLCOLORBTN && dialog_faced(lparam) {
                WM_CTLCOLORDLG
            } else {
                message
            };
            let Some(answer) =
                session
                    .surface
                    .paint_message(class, wparam, &session.appearance.palette)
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
            // 三步，顺序不能换：整块铺底 → 画组框（框线 + 标题）→ 画两条 rule。
            //
            // 铺底这一步不是多余的：`#32770` 类没有 `CS_HREDRAW | CS_VREDRAW`，窗口改尺寸后
            // 系统只把「新暴露的那一条」算进更新区域，而换页时子窗口忽隐忽现，露出来的格子
            // 没人填就留着上一帧的像素——实拍症状是切回常规页时「关于」页的字还印在原地。
            // 配合模板上的 `WS_CLIPCHILDREN`（父窗口不碰子窗口那块），这一刷就把鬼影消掉。
            // 但**组框那一层以前是 `BS_GROUPBOX` 子窗口**：它内部透明、又算「子窗口」，
            // 于是铺底被裁剪到框外、框内永远没人画——鬼影与黑块都出在这里。组框改成父窗口自绘
            // 之后它不再占裁剪区，铺底覆盖得到，紧接着 [`paint_group_frames`] 把框线和标题画上去。
            // SAFETY: 槽位由本回调安装，Session 仍归 show 的栈帧所有；这里只读。
            let session = unsafe { &*state };
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: dialog 属于当前线程；paint 是本函数局部量；BeginPaint 与 EndPaint 成对。
            let dc = unsafe { BeginPaint(dialog, &mut paint) };
            let mut bounds = RECT::default();
            // SAFETY: bounds 是本函数可写局部量，只查询客户区尺寸。
            let sized = unsafe { GetClientRect(dialog, &mut bounds) }.is_ok();
            if sized {
                // 整块底色先铺满（子窗口那部分由 `WS_CLIPCHILDREN` 自动排除在外）。
                unsafe {
                    let brush =
                        CreateSolidBrush(COLORREF(session.appearance.palette.window.to_colorref()));
                    let _ = FillRect(dc, &bounds, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
                paint_group_frames(dc, session, window_dpi(dialog));
                fill_rule(dc, bounds.right, session.strip, &session.appearance.palette);
                fill_rule(
                    dc,
                    bounds.right,
                    session.divider,
                    &session.appearance.palette,
                );
            }
            // SAFETY: 与上面的 BeginPaint 配对，此后不再使用该 DC。
            let _ = unsafe { EndPaint(dialog, &paint) };
            1
        }
        // 标签条、`ⓘ`、色块、棋盘预览：四类自绘，全部走同一张 `dwItemID` 分派表。
        WM_DRAWITEM => {
            // SAFETY: lparam 是系统随本条消息交来的 `DRAWITEMSTRUCT*`，只在本条消息内读取。
            let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            // SAFETY: 槽位由本回调安装，Session 仍归 show 的栈帧所有。
            let session = unsafe { &mut *state };
            draw_control(dialog, session, item);
            1
        }
        WM_KEYDOWN => {
            // 方向键切页：自绘按钮不是 `ROLE_SYSTEM_PAGETAB`，系统不会替我们做这件事（稿子 §2.2
            // 明写的代价）。焦点在窗口本身时走这一条；焦点在某颗标签按钮上时由该按钮的子类
            // （[`tab_subclass`]）转发到同一处，两条路共用 [`handle_tab_keys`]。
            let session = unsafe { &mut *state };
            handle_tab_keys(dialog, session, wparam.0 as u16)
        }
        WM_ACTIVATE => {
            // 从 Windows 设置页（或任何别的程序）切回来时重查一次归属：用户在系统里改过默认程序，
            // 界面必须跟上新事实，而不是继续显示打开窗口时那份快照。
            let activated = (wparam.0 as u16) != 0;
            // SAFETY: 同上。
            let session = unsafe { &mut *state };
            if activated && session.tab == Tab::Defaults {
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
            // 子类要在这里摘掉：comctl32 的子类链挂在窗口上，窗口正在消失，
            // 不摘就会让链上残留一个指向本模块代码的条目（同一 HWND 值被系统复用后就是野回调）。
            for button in TAB_BUTTONS {
                if let Some(handle) = control(dialog, button) {
                    // SAFETY: 这些句柄由本对话框创建，`install_tab_subclass` 刚装过同一支过程，
                    // `uidsubclass` 两边都是控件号。
                    let _ = unsafe {
                        RemoveWindowSubclass(handle, Some(tab_subclass), usize::from(button))
                    };
                }
            }
            session.surface.clear();
            // tooltip 是本对话框的子窗口（`WS_POPUP` 挂在它下面），随父窗口一起消失；
            // 这里只把句柄清掉，避免后面误发消息给一个已经不存在的窗口。
            session.tooltip = HWND::default();
            session.hover = None;
            // `FontSet` 的 `Drop` 负责删除两支字体句柄；置 `None` 让它现在就发生。
            session.fonts = None;
            // SAFETY: 窗口即将消失，槽位清零，后续消息不会再解引用已出栈的 Session。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            1
        }
        _ => 0,
    }
}

/// 画一条横跨客户区的分隔线。`rule` 是 `(top, thickness)`，没排版过时为 `None`（不画）。
/// 颜色取 `palette.divider`——本文件不出现任何字面色值。
fn fill_rule(dc: HDC, width: i32, rule: Option<(i32, i32)>, palette: &Palette) {
    let Some((top, thickness)) = rule else {
        return;
    };
    let band = RECT {
        left: 0,
        top,
        right: width,
        bottom: top + thickness,
    };
    // SAFETY: dc 只在本条绘制消息内使用；画刷由这一行创建、从未选入任何 DC，
    // 填完立刻删除，失败时是 NULL 句柄，`FillRect` 按「不填」处理。
    unsafe {
        let brush = CreateSolidBrush(COLORREF(palette.divider.to_colorref()));
        let _ = FillRect(dc, &band, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// 这颗按钮要不要吃**对话框面**而不是控件面：完全自绘的那几颗要（标签条、`ⓘ`、色块、棋盘预览）。
/// 浅色档 `palette.control` 是纯白，用它擦自绘格会在重绘前闪一块白矩形。
///
/// 组框以前也走这一条（`BS_GROUPBOX` 的底色由系统按控件面擦，压在 `#F0F0F0` 上就是一块白）；
/// 组框改成父窗口自绘之后它已经不是窗口，`WM_CTLCOLORBTN` 再也不会为它发来，这一段判据随之删除。
fn dialog_faced(lparam: LPARAM) -> bool {
    // SAFETY: lparam 是着色消息附带的控件句柄；只读它的对话框 ID，不改任何状态。
    let handle = HWND(lparam.0 as *mut _);
    let id = unsafe { GetDlgCtrlID(handle) };
    SELF_DRAWN_IDS
        .iter()
        .any(|&control| i32::from(control) == id)
}

fn command(dialog: HWND, session: &mut Session<'_>, wparam: WPARAM) -> isize {
    let control = wparam.0 as u16;
    let notification = (wparam.0 >> 16) as u16;
    match (control, notification) {
        // 没有「关闭」按钮：Esc（`IDCANCEL` 伪按钮号）与标题栏 ✕ 就是关闭。改动即时生效，
        // 关掉不回滚，所以也不需要确定。
        (CANCEL_COMMAND, _) => {
            // SAFETY: 对话框在本线程的模态调用中。
            let _ = unsafe { EndDialog(dialog, 0) };
            1
        }
        // 标签条：`BS_OWNERDRAW` 的 BUTTON 点击照样送 `BN_CLICKED`，换页就认这一条。
        // 点已经在显示的那一页不重排——否则每次点击都会闪一次窗口尺寸。
        (TAB_GENERAL, CLICKED)
        | (TAB_INTERFACE, CLICKED)
        | (TAB_BROWSING, CLICKED)
        | (TAB_DEFAULTS, CLICKED)
        | (TAB_ABOUT, CLICKED) => {
            let Some(tab) = tab_for_button(control) else {
                return 0;
            };
            select_tab(dialog, session, tab);
            1
        }
        // `ⓘ` 自己不必被点：它说的是旁边那一行，鼠标停在上面就有 tooltip。
        // 但键盘聚焦要能把 tooltip 弹出来（稿子 §4），所以下面那条 `BN_SETFOCUS` 认它和标签。
        (INFO_LANGUAGE, FOCUSED)
        | (INFO_CONFIG, FOCUSED)
        | (INFO_ACCENT, FOCUSED)
        | (INFO_NEAREST, FOCUSED)
        | (TAB_GENERAL, FOCUSED)
        | (TAB_INTERFACE, FOCUSED)
        | (TAB_BROWSING, FOCUSED)
        | (TAB_DEFAULTS, FOCUSED)
        | (TAB_ABOUT, FOCUSED) => {
            popup_tooltip(dialog, session);
            1
        }
        (CONFIG_OPEN_FOLDER, CLICKED) => {
            open_config_folder(dialog, session);
            1
        }
        // 页脚右槽的「恢复默认」：先确认，再落盘，成功后刷新（见 `restore_tab_defaults`）。
        (RESTORE_GENERAL, CLICKED) | (RESTORE_INTERFACE, CLICKED) | (RESTORE_BROWSING, CLICKED) => {
            restore_tab_defaults(dialog, session, control);
            1
        }
        (ABOUT_OPEN_REPO, CLICKED) => {
            browse(REPO_URL, dialog);
            1
        }
        (ABOUT_OPEN_LICENSE, CLICKED) => {
            // 许可证文件随包发布（`LICENSE-APACHE` / `LICENSE-MIT` 在仓库根，也在安装目录里）。
            // 找不到就不开——`browse` 的失败一律回 false，这里不弹错误框打断用户读设置。
            let _ = license_file().map(|path| browse(&path, dialog));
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
    // 字体一律走 `src/window/font.rs`：面名取该系统 DPI 下的 `lfMessageFont`
    // （Win11 是 Segoe UI Variable Text），`lfHeight` 已是该 DPI 的像素值，不再二次缩放。
    // 自己写 `CreateFontIndirectW` 的那条老路（硬编码面名 + 磅值再乘一遍）随之下线。
    let dpi = window_dpi(dialog);
    session.fonts = Some(FontSet::new(dpi as u32));
    apply_fonts(dialog, session);
    create_tooltip(dialog, session);
    install_tab_subclass(dialog);
    fill_comboboxes(dialog, session);
    sync_preferences(dialog, session);
    refresh_association_view(dialog, session);
    apply_tab(dialog, session);
    // 字体应用之后才落位：行制要从对话框真正在用的字体上量，早一步量到的是模板默认字体。
    relayout(dialog, session);
    refresh_texts(dialog, session);
    refresh_title_bar(dialog, session);
    // 默认焦点是窗口本身：原生对话框就是如此，按 Tab 才落到标签条第一颗。
    // SAFETY: dialog 是本线程正在初始化的模态对话框。
    let _ = unsafe { SetFocus(Some(dialog)) };
}

/// 把半粗档贴到需要它的**窗口**上（现在只剩「关于」的应用名），正文与次要说明沿用模板里的
/// 系统消息字体。层级靠加粗和行距拉开，不引入第二套字号（同 `src/window/info.rs`）；
/// 次要说明的淡化由 `WM_CTLCOLORSTATIC` 的 `hint` 色负责，高对比度下自动等于正文色。
///
/// 组标题不走这里：组框不是窗口，它的半粗由 [`paint_group_frames`] 在绘制时从同一个
/// `FontSet` 取 semibold 档现选，量的宽也是这一支（见 [`measure_frame`]）。
fn apply_fonts(dialog: HWND, session: &Session<'_>) {
    let Some(fonts) = session.fonts.as_ref() else {
        return;
    };
    for id in HEADING_IDS {
        // SAFETY: WM_SETFONT 只接受一个字体句柄；句柄由本 Session 的 `FontSet` 持有并在析构时删除。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(*id),
                WM_SETFONT,
                WPARAM(fonts.semibold().0 as usize),
                LPARAM(1),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 自绘：标签条、`ⓘ`、色块、棋盘预览
// ---------------------------------------------------------------------------

/// `WM_DRAWITEM` 的分派：按控件号找到该画哪一类，画完就返回。
/// 未知号什么都不画（返回即可）——`BS_OWNERDRAW` 只给了我们认得的这几颗。
fn draw_control(dialog: HWND, session: &mut Session<'_>, item: &DRAWITEMSTRUCT) {
    let ink = Ink::of(&session.appearance.palette);
    let dpi = window_dpi(dialog);
    // 自绘**按钮**的控件号在 `CtlID`。`itemID` 是列表/组合框的行号或菜单项 ID，对
    // ODT_BUTTON 不承载控件号——按它分派时 `WM_DRAWITEM` 每条都到（实测整格能涂色），
    // 但五颗标签与四类自绘格一次都匹配不上，标签条于是完全空白。
    // 也不要退回 `GetDlgCtrlID(item.hwndItem)`：`ODT_MENU` 那类条目的 `hwndItem` 是 `HMENU`
    // 而不是窗口句柄，对它调 `GetDlgCtrlID` 会在 user32 里抛 0xC0000005（实测崩过）。
    let id = item.CtlID;
    if let Some(index) = TAB_BUTTONS
        .iter()
        .position(|&button| u32::from(button) == id)
    {
        let selected = TABS.get(index).is_some_and(|&tab| tab == session.tab);
        // 悬停：高对比度那一档不做变色（稿子 §2.2），因为「变淡」在那里不被允许表达任何信息。
        let hovered =
            !session.appearance.high_contrast && session.hover == Some(index) && !selected;
        paint_tab(
            item,
            &ink,
            selected,
            hovered,
            session.fonts.as_ref(),
            &tab_label(TABS[index]),
        );
        return;
    }
    match id as u16 {
        INFO_LANGUAGE | INFO_CONFIG | INFO_ACCENT | INFO_NEAREST => {
            paint_info(item, &ink, session.fonts.as_ref())
        }
        ACCENT_SWATCH => paint_swatch(item, &ink, dpi),
        CHECKER_PREVIEW => paint_checker(item, &ink, dpi),
        _ => {}
    }
}

/// 画一颗标签。规则全在稿子 §2.2：条高 28、左右内缩 12、选中 = 内容底色 + 顶部 2px 强调条 +
/// 正文色文字；未选中 = 条底色 + `hint` 文字；条底那条 1px 线在选中那一段**断开**（与内容连通）。
/// 焦点框自己画（`DRAWITEMSTRUCT.rcItem` 给出范围，`ODS_FOCUS` 给出该不该画）。
/// `label` 由调用侧按已经认出的下标取好传进来。**不要**在本函数里再按 `item.itemID` 反查一次：
/// 自绘按钮的控件号只在 `CtlID`，反查会得到空串，而空 `Vec` 的 `as_ptr()` 是悬垂指针，
/// `DrawTextW` 拿着它在 user32 里越界读（实测 0xC000041D，Faulting module = user32.dll）。
fn paint_tab(
    item: &DRAWITEMSTRUCT,
    ink: &Ink,
    selected: bool,
    hovered: bool,
    fonts: Option<&FontSet>,
    label: &str,
) {
    let dc = item.hDC;
    let bounds = item.rcItem;
    let back = ink.back;
    // SAFETY: dc 与 bounds 都由系统随本条消息交来，只在本条消息内使用；
    // 两支画刷各在同行创建、`SelectObject` 换回原对象后立刻删除。
    unsafe {
        let brush = CreateSolidBrush(back);
        let _ = FillRect(dc, &bounds, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
    let height = bounds.bottom - bounds.top;
    if selected {
        let bar = RECT {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.top + sc_from(height, TAB_STRIP_H_DIP, TAB_ACCENT_H_DIP),
        };
        // SAFETY: 同上——bar 是本函数局部量，画刷用完即删。
        unsafe {
            let brush = CreateSolidBrush(ink.accent);
            let _ = FillRect(dc, &bar, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
    // 条底那条线：选中段留空（这就是「断开」），未选中段自己补上，
    // 于是 `WM_PAINT` 只需画标签之外的空档那一段。
    if !selected {
        let line = sc_from(height, TAB_STRIP_H_DIP, 1);
        let rule = RECT {
            left: bounds.left,
            top: bounds.bottom - line,
            right: bounds.right,
            bottom: bounds.bottom,
        };
        // SAFETY: 同上。
        unsafe {
            let brush = CreateSolidBrush(ink.divider);
            let _ = FillRect(dc, &rule, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
    // 文字：左右各 12 DIP 内缩（标签宽就是这么算出来的，所以永远不会截字）。
    // 换算基准是**条高**，不是按钮宽：写成 `sc_from(width, TAB_PAD_DIP, TAB_PAD_DIP)` 会得到
    // `width` 本身，文字矩形左右边界互换、宽度为零，五个标签全部不著一字（实拍抓到过）。
    let pad = sc_from(height, TAB_STRIP_H_DIP, TAB_PAD_DIP);
    let mut text = RECT {
        left: bounds.left + pad,
        top: bounds.top,
        right: bounds.right - pad,
        bottom: bounds.bottom - sc_from(height, TAB_STRIP_H_DIP, 1),
    };
    let mut buffer: Vec<u16> = label.encode_utf16().collect();
    // SAFETY: dc 属于本条消息；buffer 是本函数局部量且活到调用结束；字体只借不删；
    // SetBkMode 的还原在同一作用域里做。
    unsafe {
        let previous = select_regular(dc, fonts);
        let mode = SetBkMode(dc, TRANSPARENT);
        SetTextColor(
            dc,
            if selected || hovered {
                ink.text
            } else {
                ink.hint
            },
        );
        // `DT_VCENTER` 只在单行时生效（winuser.h 明写），少了 `DT_SINGLELINE` 文字会贴顶。
        let _ = DrawTextW(
            dc,
            &mut buffer,
            &mut text,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        let _ = SetBkMode(dc, BACKGROUND_MODE(mode as u32));
        restore_font(dc, previous);
    }
    if focused(item) {
        // SAFETY: rcItem 由系统交来，DrawFocusRect 只画不填。
        let _ = unsafe { DrawFocusRect(dc, &item.rcItem) };
    }
}

/// 这颗自绘按钮现在有没有键盘焦点。owner-draw 的焦点框要自己画（稿子 §2.2），判据取 `WM_DRAWITEM`
/// 送来的状态位。windows 0.62 的 `ODS_FLAGS` 既没有 `intersects` 也没实现 `BitAnd`，
/// 所以直接按内部的 `u32` 比。
fn focused(item: &DRAWITEMSTRUCT) -> bool {
    item.itemState.0 & ODS_FOCUS.0 != 0
}

/// 画一颗 `ⓘ`：1px 圆环 + 字母 `i`。不用 emoji、不用任何符号字形——圆环走 `Ellipse`，
/// `i` 走当前对话框字体，这样它在深浅两档下都跟着文字一起变色，也不会缺字。
fn paint_info(item: &DRAWITEMSTRUCT, ink: &Ink, fonts: Option<&FontSet>) {
    let dc = item.hDC;
    let bounds = item.rcItem;
    let side = (bounds.right - bounds.left).min(bounds.bottom - bounds.top);
    let right = bounds.left + side;
    let bottom = bounds.top + side;
    // SAFETY: dc 只在本条消息内用；画刷与画笔各在本函数创建、换回原对象后立刻删除。
    unsafe {
        let background = CreateSolidBrush(ink.back);
        let fill = RECT {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        };
        let _ = FillRect(dc, &fill, background);
        let _ = DeleteObject(HGDIOBJ(background.0));
        // 1px 圆环：画笔用正文色（`palette.text`），刷用空刷——环内不填任何东西，
        // 于是那个 `i` 与环都跟着深浅档走，没有第四种颜色。
        let pen = CreatePen(PS_SOLID, 1, ink.text);
        let previous_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let previous_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = Ellipse(dc, bounds.left, bounds.top, right, bottom);
        let _ = SelectObject(dc, previous_brush);
        let _ = SelectObject(dc, previous_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
    // 字母 `i` 放在环内，随正文色；字号就是对话框常规字体，不另设一档。
    let mut buffer: Vec<u16> = "i".encode_utf16().chain([0]).collect();
    let mut area = RECT {
        left: bounds.left,
        top: bounds.top,
        right,
        bottom,
    };
    // SAFETY: 同 `paint_tab`：dc 属于本条消息，buffer 是本函数局部量，字体只借不删。
    unsafe {
        let previous = select_regular(dc, fonts);
        let mode = SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, ink.text);
        let _ = DrawTextW(
            dc,
            &mut buffer,
            &mut area,
            DT_CENTER | DT_VCENTER | DT_NOPREFIX,
        );
        let _ = SetBkMode(dc, BACKGROUND_MODE(mode as u32));
        restore_font(dc, previous);
    }
    if focused(item) {
        // SAFETY: rcItem 由系统交来。
        let _ = unsafe { DrawFocusRect(dc, &item.rcItem) };
    }
}

/// 画强调色色块：填 `palette.accent`，一圈 `palette.control_border` 收边。
/// 没有第二种颜色——这里出现的每个色值都是调色板角色，没有一处自造色（稿子 §2.3）。
fn paint_swatch(item: &DRAWITEMSTRUCT, ink: &Ink, _dpi: i32) {
    let dc = item.hDC;
    let bounds = item.rcItem;
    // SAFETY: dc 只在本条消息内使用；画刷与画笔用完即删，选入的原对象同处换回。
    unsafe {
        let fill = CreateSolidBrush(ink.accent);
        let _ = FillRect(dc, &bounds, fill);
        let _ = DeleteObject(HGDIOBJ(fill.0));
        let pen = CreatePen(PS_SOLID, 1, ink.border);
        let previous_pen = SelectObject(dc, HGDIOBJ(pen.0));
        let previous_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = Rectangle(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        let _ = SelectObject(dc, previous_brush);
        let _ = SelectObject(dc, previous_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// 自绘处选入常规字体。字体还没建好（`None`）就沿用 DC 当前字体并回 `None`——
/// 选空句柄进 DC 是无效调用，宁可退回系统默认也别那样写。
///
/// # Safety
/// `dc` 必须在本次调用期间有效；字体句柄由 `FontSet` 持有，这里只借不删。
unsafe fn select_regular(dc: HDC, fonts: Option<&FontSet>) -> Option<HGDIOBJ> {
    let font = fonts?.regular();
    // SAFETY: 由调用方保证 dc 有效。
    Some(unsafe { SelectObject(dc, HGDIOBJ(font.0)) })
}

/// 还原 [`select_regular`] 换下的对象。
///
/// # Safety
/// 同 [`select_regular`]：`dc` 有效，且 `previous` 确实来自同一支 DC 的上一次 `SelectObject`。
unsafe fn restore_font(dc: HDC, previous: Option<HGDIOBJ>) {
    if let Some(previous) = previous {
        // SAFETY: 由调用方保证 dc 有效。
        let _ = unsafe { SelectObject(dc, previous) };
    }
}

/// 画棋盘预览块。灰值、格宽、以及「哪一格亮」的公式全部取自 `src/checker.rs`：
/// 这块的作用就是让用户在设置里看到「透明处将来长什么样」，另写一套灰或另算一套相位
/// 就是在撒谎。格宽是**物理像素**，与画布同一口径（画布也按屏幕空间铺格子）。
fn paint_checker(item: &DRAWITEMSTRUCT, ink: &Ink, dpi: i32) {
    let dc = item.hDC;
    let bounds = item.rcItem;
    // 格宽按**物理像素**走（与画布同一口径：`PSChecker` 只看 `SV_Position`），
    // 所以这里从 DIP 上限折到当前 DPI 的像素，而不是给预览块另定一档格宽。
    let cell = sc(dpi, CHECKER_CELL_SCREEN_PX as i32).max(1);
    let columns = CHECKER_COLS.max(1);
    let rows = CHECKER_ROWS.max(1);
    // SAFETY: dc 只在本条消息内使用；两支画刷在本函数创建、函数末尾各删除一次（一一对应）。
    unsafe {
        let light = CreateSolidBrush(COLORREF(
            u32::from(checker::CHECKER_LIGHT_BYTE) * 0x00010101,
        ));
        let dark = CreateSolidBrush(COLORREF(u32::from(checker::CHECKER_DARK_BYTE) * 0x00010101));
        for row in 0..rows {
            for column in 0..columns {
                let left = bounds.left + column * cell;
                let top = bounds.top + row * cell;
                if left >= bounds.right || top >= bounds.bottom {
                    continue;
                }
                // 最后一格铺到边界：整数除法剩下的一两像素也得盖上，不然块右下会露出底色。
                let right = if column == columns - 1 {
                    bounds.right
                } else {
                    left + cell
                }
                .min(bounds.right);
                let bottom = if row == rows - 1 {
                    bounds.bottom
                } else {
                    top + cell
                }
                .min(bounds.bottom);
                let area = RECT {
                    left,
                    top,
                    right,
                    bottom,
                };
                // 相位用画布那同一支函数判（`checker::is_light_at`），不在这里重写取模。
                let bright = checker_preview_is_light(
                    (right - left) as f32 / 2.0,
                    (bottom - top) as f32 / 2.0,
                    cell,
                );
                let _ = FillRect(dc, &area, if bright { light } else { dark });
            }
        }
        let _ = DeleteObject(HGDIOBJ(light.0));
        let _ = DeleteObject(HGDIOBJ(dark.0));
        // 描一圈边。两档灰只差 8/255（`0x26` 与 `0x2e`，画布上靠整幅面积才读得出纹理），
        // 在这么一块预览里它就是一个看不出格子的色块：深色档下甚至与对话框面糊在一起
        // （实拍：深色「界面」页那一格完全看不见）。描边之后这块至少读得出「这是一块样本」，
        // 而灰值本身一个字不改——把对比拉大才是撒谎。
        let frame = CreatePen(PS_SOLID, 1, ink.border);
        let previous_brush = SelectObject(dc, HGDIOBJ(GetStockObject(NULL_BRUSH).0));
        let previous_pen = SelectObject(dc, HGDIOBJ(frame.0));
        let _ = Rectangle(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        SelectObject(dc, previous_pen);
        SelectObject(dc, previous_brush);
        let _ = DeleteObject(HGDIOBJ(frame.0));
    }
}

/// 预览块里「这一格是不是亮格」。**只调 `checker::is_light_at`，不在这里重写取模公式**——
/// 重写一次就多一处会与 HLSL 走偏的相位（用例 `checker_preview_reuses_checker_constants` 守着）。
fn checker_preview_is_light(center_x: f32, center_y: f32, cell: i32) -> bool {
    let scale = CHECKER_CELL_SCREEN_PX.max(1) as f32 / cell.max(1) as f32;
    checker::is_light_at(center_x * scale, center_y * scale)
}

/// 把某一档 DIP 按「当前这一格的实际像素尺寸」缩放：标签条与格子都是 DIP 排的，
/// 而 `WM_DRAWITEM` 只拿得到像素矩形，所以这里按 `像素 / DIP` 的比例换算。
/// 这是全文件唯一的缩放出口 [`sc`] 之外的第二种口径，用的地方只有绘制——
/// 那里已经拿到像素矩形，再乘一次 DPI 会把同一个数缩两遍。
fn sc_from(measured_px: i32, measured_dip: i32, want_dip: i32) -> i32 {
    if measured_dip <= 0 {
        return want_dip.max(1);
    }
    (measured_px * want_dip / measured_dip).max(1)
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
    // 预算来自监视器**工作区**：`MonitorFromWindow` + `GetMonitorInfoW`（稿子 §3.1 明确排除了
    // `SystemParametersInfoForDpi(SPI_GETWORKAREA)`——本机实测返回 FALSE 且 `GetLastError` 是 87）。
    let (extra_w, extra_h) = non_client(dialog);
    // 组标题要按**画它的那支字体**量宽（半粗），否则断线位置与字宽对不上，线会从字中间过。
    let heading = session.fonts.as_ref().map(|fonts| fonts.semibold());
    let layout = page_layout(
        session.tab,
        &measure_metrics(dialog, session.tab, heading),
        budget(dialog, dpi, (extra_w, extra_h)),
        &session.facts,
    );
    // 组框不再是窗口：把这一页排到的组框槽位连同像素矩形与标题记进 Session，
    // `WM_PAINT` 只照着这张表画。每次落位都整表重算，所以换页不会留下上一页的框。
    session.group_frames = painted_group_frames(&layout, dpi);
    // 溢出要留下痕迹：稿子 §3.1.5 把它算作版式缺陷，静默吞掉就没人知道某一页在小屏上装不下。
    session.overflowed = layout.overflow;
    let width = sc(dpi, layout.width) + extra_w;
    let height = sc(dpi, layout.height) + extra_h;
    let rule = surface::border_width(session.appearance.high_contrast);
    // 页脚分隔线：页脚带上沿那一条。这一页没有页脚按钮时 `layout.divider` 是 `None`，
    // 那条带（含线）整条不存在。粗细跟其他自绘描边同一档（高对比度加粗到 2px）。
    session.divider = layout.divider.map(|top| (sc(dpi, top), rule));
    // 标签条底线：只画在标签之外的空档上（选中那一段的断开由那颗按钮自己在 `WM_DRAWITEM` 处理）。
    // 注意这条线画在客户区、不在任何子窗口下面，所以不需要改窗口样式。
    session.strip = Some((sc(dpi, TAB_STRIP_H_DIP) - rule, rule));
    set_tooltip_width(dialog, session, dpi);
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

/// 这一页的客户区预算：监视器工作区（`MonitorFromWindow` + `GetMonitorInfoW` 的 `rcWork`）
/// 减去非客户区与 `MARGIN_DIP`，再夹 `MAX_SHEET_H_DIP` / `SHEET_MAX_W_DIP`。
///
/// 取不到监视器（无窗口、GDI 拒绝、`GetMonitorInfoW` 回 FALSE）一律交 `None` 给
/// [`budget_from_work_area`]，由它退回**绝对上限**——不许退回屏幕全高。
fn budget(dialog: HWND, dpi: i32, non_client: (i32, i32)) -> Budget {
    budget_from_work_area(work_area(dialog), dpi, non_client)
}

/// 窗口所在监视器的工作区像素尺寸（不含任务栏）。取不到回 `None`，调用侧走上限。
fn work_area(dialog: HWND) -> Option<(i32, i32)> {
    // SAFETY: 只查询窗口所在监视器的信息；info.cbSize 与结构大小一致；不改任何窗口状态。
    let monitor = unsafe { MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return None;
    }
    let width = info.rcWork.right - info.rcWork.left;
    let height = info.rcWork.bottom - info.rcWork.top;
    (width > 0 && height > 0).then_some((width, height))
}

/// 这一页所有 `ⓘ` 与标签的说明文本。换语言时要整表重建，所以它是一个函数而不是常数。
/// 每一句都复用既有文案键，或（配置文件那一句）是新写的说明——**不重写**已经在别处出现过的句子。
fn tooltip_text(id: u16) -> Option<String> {
    let text = match id {
        // 「当前：简体中文。这里的改动立即生效，不用点确定。」原样搬来（含运行期生效语言名）。
        INFO_LANGUAGE => formatted(
            PageKey::SettingsLanguageCurrent,
            &[effective_language_name()],
        ),
        // 12-12 踩过的真坑：`settings.ini` 的布尔值区分大小写，写成 `True` 会被静默读成默认值。
        INFO_CONFIG => p(PageKey::SettingsConfigHint).to_owned(),
        // 「强调色取自 Windows，这里改不了；棋盘和照片不受影响。」整句原样搬来。
        INFO_ACCENT => p(PageKey::SettingsAccentFromWindows).to_owned(),
        // 「放大时保留硬边缘：看像素画更清楚，照片会显得粗糙。」整句原样搬来。
        INFO_NEAREST => p(PageKey::SettingsNearestHint).to_owned(),
        _ => return None,
    };
    Some(text)
}

/// `ICC_BAR_CLASSES`（0x00000004）。commctrl.h 里这一档注册的是 ToolBar / StatusBar / ReBar /
/// **Tooltip** 四类，windows 0.62 没有把 `ICC_*` 摊成具名常量（只给了 `INITCOMMONCONTROLSEX_ICC`
/// 这个包装类型），所以就地写数值并注明出处。tooltip **不在** `ICC_TAB_CLASSES` 那一档。
const ICC_BAR_CLASSES: u32 = 0x0000_0004;

/// 用 tooltip 控件之前必须初始化 comctl32 的这一段。
///
/// 实测依据：不加这一步时，设置窗口一开就在 `COMCTL32.dll` 里抛 0xC0000005
/// （WER：Faulting module = COMCTL32.dll 6.10.26100.10248，偏移 0x2b67f）。
/// 本仓库此前只建过 ListBox/ComboBox/Button/Static 这些 user32 内置类，从没碰过需要
/// 显式初始化的公共控件类，所以全仓没有 `InitCommonControlsEx` 的调用点——这是第一个。
/// 调用是幂等的，重复调只是让 comctl32 再确认一次类已注册。
fn ensure_tooltip_controls() {
    let flags = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: INITCOMMONCONTROLSEX_ICC(ICC_BAR_CLASSES),
    };
    // SAFETY: flags 是本函数的栈上只读入参，dwSize 与结构大小一致。
    let _ = unsafe { InitCommonControlsEx(&raw const flags) };
}

/// 建整窗唯一的 tooltip 控件（稿子 §4）。`WS_POPUP` + `TTS_NOPREFIX | TTS_ALWAYSTIP`，
/// 提到 `HWND_TOPMOST`（tooltip 的惯例，不抢焦点）；`TTS_NOPREFIX` 是为了让文案里的 `&`
/// 不被当成助记符前缀吃掉——我们的句子有成对引号与「1:1」这类串，前缀解析只会添乱。
fn create_tooltip(dialog: HWND, session: &mut Session<'_>) {
    ensure_tooltip_controls();
    if !session.tooltip.is_invalid() && unsafe { IsWindow(Some(session.tooltip)) }.as_bool() {
        return;
    }
    // SAFETY: 查询本进程模块句柄；窗口由本线程创建，父窗口是正在初始化的对话框。
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASS,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(dialog),
            None,
            None,
            None,
        )
    };
    let Ok(tooltip) = created else {
        // 建不出来就退到「没有 tooltip」：说明文字本来也不该是读到界面的唯一一条路。
        session.tooltip = HWND::default();
        return;
    };
    session.tooltip = tooltip;
    // SAFETY: tooltip 是刚建好的本线程窗口，SetWindowPos 只改 Z 序、不激活。
    let _ = unsafe {
        SetWindowPos(
            tooltip,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    // 系统 tooltip 的底色与字色（`COLOR_INFOTIP`）**不覆盖**：自造浮层色正是稿子要避免的东西。
    refresh_tools(dialog, session);
}

/// 宽度上限：`min(360 DIP, 工作区宽 - 40)`（稿子 §4）。工作区取不到就用稿子上限本身。
fn set_tooltip_width(dialog: HWND, session: &Session<'_>, dpi: i32) {
    if session.tooltip.is_invalid() {
        return;
    }
    let cap = work_area(dialog)
        .map(|(width, _)| dip_up(width, dpi) - 40)
        .unwrap_or(TOOLTIP_MAX_W_DIP);
    let width = TOOLTIP_MAX_W_DIP.min(cap.max(120));
    // SAFETY: 只给本对话框的 tooltip 子窗口发一条整数消息。
    unsafe {
        SendMessageW(
            session.tooltip,
            TTM_SETMAXTIPWIDTH,
            None,
            Some(LPARAM(sc(dpi, width) as isize)),
        );
    }
}

/// 重建挂载表：每个 `ⓘ` 挂它自己那句（`TTF_IDISHWND | TTF_SUBCLASS`，`hwndTool` 用子控件本身）。
/// 换语言时先逐个 `TTM_DELTOOL` 再重挂，否则 tooltip 会留着上一套语言的句子。
fn refresh_tools(dialog: HWND, session: &mut Session<'_>) {
    if session.tooltip.is_invalid() {
        return;
    }
    for (info, _) in INFO_FOR {
        let Some(handle) = control(dialog, info) else {
            continue;
        };
        // `TTM_DELTOOL` 的 lParam 是 **`TOOLINFO*`**，不是工具句柄本身。
        // 直接塞 `handle.0 as isize` 会让 comctl32 把一个 HWND 数值当结构体指针解引用，
        // 结果是设置窗口一开就在 COMCTL32.dll 里抛 0xC0000005
        // （WER：Faulting module = COMCTL32.dll 6.10.26100.10248，偏移 0x2b67f）。
        // 删除用的结构体只需要 cbSize / hwnd / uId / uFlags 四项，其余留零。
        let del = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND,
            hwnd: dialog,
            uId: handle.0 as usize,
            ..Default::default()
        };
        // SAFETY: del 是本函数栈上局部量，消息同步读完即返回；uId 指向的是本对话框的子控件。
        unsafe {
            SendMessageW(
                session.tooltip,
                TTM_DELTOOL,
                None,
                Some(LPARAM(&raw const del as isize)),
            );
        }
        let Some(text) = tooltip_text(info) else {
            continue;
        };
        let mut buffer: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: dialog,
            uId: handle.0 as usize,
            hinst: HINSTANCE::default(),
            lpszText: PWSTR(buffer.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: tool 与 buffer 都是本函数局部量，`TTM_ADDTOOL` 同步把文案复制进控件；
        // `hwnd` 指向对话框、`uId` 是子控件句柄，与 `TTF_IDISHWND` 的约定一致。
        // SAFETY: tool 与它的文本缓冲都是本函数局部量，消息同步把文案复制进控件。
        unsafe {
            SendMessageW(
                session.tooltip,
                TTM_ADDTOOL,
                None,
                Some(LPARAM(&raw const tool as isize)),
            );
        }
    }
}

/// 键盘聚焦到 `ⓘ` / 标签时弹一次 tooltip（稿子 §4：不用鼠标也能读到说明）。
fn popup_tooltip(dialog: HWND, session: &Session<'_>) {
    if session.tooltip.is_invalid() {
        return;
    }
    // SAFETY: 只给本对话框的 tooltip 子窗口发一条无参消息。
    unsafe { SendMessageW(session.tooltip, TTM_POPUP, None, None) };
    let _ = dialog;
}

/// 给标签条那五颗按钮装 comctl32 子类，用来收 `WM_MOUSEMOVE` / `WM_MOUSELEAVE`（悬停变色）
/// 与 `WM_KEYDOWN`（方向键切页）。代价写清楚：子类挂在别人的窗口类上，`WM_DESTROY` 里必须
/// `RemoveWindowSubclass` 摘掉（见那里），否则 HWND 值被系统复用后回调会打到已出栈的 Session。
fn install_tab_subclass(dialog: HWND) {
    for button in TAB_BUTTONS {
        let Some(handle) = control(dialog, button) else {
            continue;
        };
        // SAFETY: 父窗口是正在初始化的对话框（`dialog` 参数由子类过程现取，不跨消息持有指针）；
        // 过程指针是静态函数地址，`uidsubclass` 用控件号，与摘除处一致。
        let _ = unsafe { SetWindowSubclass(handle, Some(tab_subclass), usize::from(button), 0) };
    }
}

/// 标签按钮的子类过程。三种消息自己吃掉，其余原样交给 `DefSubclassProc`——
/// 按钮的点击、空格/回车、焦点框都还是系统在管（这是自绘按钮保留的可访问性与键盘性）。
unsafe extern "system" fn tab_subclass(
    button: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    // SAFETY: 父窗口是本模块创建的对话框，其槽位由 `WM_INITDIALOG` 装好，指向栈上的 Session；
    // 本过程只在对话框存活期间被调用（`WM_DESTROY` 里摘子类）。
    let parent = unsafe { GetParent(button) }.unwrap_or_default();
    let state = unsafe { GetWindowLongPtrW(parent, GWLP_USERDATA) } as *mut Session<'_>;
    let index = TAB_BUTTONS
        .iter()
        .position(|&id| id as usize == uidsubclass);
    if message == WM_KEYDOWN {
        if state.is_null() {
            return LRESULT(0);
        }
        // SAFETY: 见上，Session 归模态调用的栈帧所有。
        let session = unsafe { &mut *state };
        // 方向键：把按键翻译成「该选哪一页」，然后对那颗按钮发 `BM_CLICK`，
        // 复用点击那一条路（焦点、重绘、状态迁移都不必再写一遍）。
        if let Some(step) = tab_step(wparam.0 as u16)
            .and_then(|step| tab_target(session.tab, step).map(|target| (step, target)))
        {
            let (_, target) = step;
            if let Some(handle) = control(parent, tab_button(target)) {
                // SAFETY: handle 是本对话框的子按钮，BM_CLICK 走系统按钮的点击流程。
                let _ = unsafe { SendMessageW(handle, BM_CLICK, None, None) };
                // SAFETY: 焦点跟着过去，键盘用户才知道自己在哪一页。
                let _ = unsafe { SetFocus(Some(handle)) };
            }
            return LRESULT(0);
        }
    }
    if message == WM_MOUSEMOVE || message == WM_MOUSELEAVE {
        if state.is_null() {
            // SAFETY: 未处理的消息原样交回默认子类过程，按钮行为不变。
            return unsafe { DefSubclassProc(button, message, wparam, lparam) };
        }
        // SAFETY: 见上。
        let session = unsafe { &mut *state };
        let hovering = message == WM_MOUSEMOVE;
        if session.hover != index && !session.appearance.high_contrast {
            session.hover = hovering.then_some(index.unwrap_or(0));
            // SAFETY: 只重画这一颗按钮。
            let _ = unsafe { InvalidateRect(Some(button), None, false) };
        }
        if hovering {
            // 悬停离开要有 `WM_MOUSELEAVE` 才收得回来：`TME_LEAVE` 注册一次，
            // 鼠标移出即送一条消息（同一作用域里不重复注册）。
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: button,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&raw mut track) };
        }
        // SAFETY: 同上。
        return unsafe { DefSubclassProc(button, message, wparam, lparam) };
    }
    // SAFETY: 未处理的消息一律交回默认子类过程，按钮行为不变。
    unsafe { DefSubclassProc(button, message, wparam, lparam) }
}

/// 焦点在对话框本身时，方向键也要能切页（初始化后焦点就在窗口上，用户可能一下都没点过）。
fn handle_tab_keys(dialog: HWND, session: &mut Session<'_>, key: u16) -> isize {
    let Some(step) = tab_step(key) else {
        return 0;
    };
    let Some(target) = tab_target(session.tab, step) else {
        return 0;
    };
    select_tab(dialog, session, target);
    // 焦点送到那一页的标签按钮上，键盘用户看得见自己走到了哪一格。
    if let Some(button) = control(dialog, tab_button(target)) {
        // SAFETY: button 是本对话框的子控件。
        let _ = unsafe { SetFocus(Some(button)) };
    }
    1
}

/// 换页：改状态、改可见性、只改尺寸不改位置（左上角钉住，避免来回跳，稿子 §2.1），
/// 默认应用页首次进入时起一次归属查询。
fn select_tab(dialog: HWND, session: &mut Session<'_>, tab: Tab) {
    if session.tab == tab {
        return;
    }
    session.tab = tab;
    apply_tab(dialog, session);
    relayout(dialog, session);
    if tab == Tab::Defaults {
        start_probe(dialog, session);
    }
}

/// 打开 `settings.ini` 所在目录。路径取不到时什么都不做——不许编一个目录给用户看。
fn open_config_folder(dialog: HWND, session: &Session<'_>) {
    let Some(path) = session.config_path.as_deref() else {
        return;
    };
    let Some(directory) = std::path::Path::new(path).parent() else {
        return;
    };
    let text = WideString::new(&directory.display().to_string());
    let _ = browse_wide(text.pcwstr(), dialog);
}

/// 仓库/许可/目录都走这一条：与 `src/window/associations.rs` 的 `launch` 同一调用点风格
/// （`ShellExecuteW`，`SW_SHOWNORMAL`），返回值 ≤ 32 视为失败，由调用侧决定怎么报告。
fn browse(target: &str, owner: HWND) -> bool {
    let wide = WideString::new(target);
    browse_wide(wide.pcwstr(), owner)
}

fn browse_wide(target: windows::core::PCWSTR, owner: HWND) -> bool {
    // SAFETY: owner 是本对话框（当前线程的活动窗口）；URI 缓冲由调用侧持有到本次调用结束。
    let status = unsafe {
        ShellExecuteW(
            Some(owner),
            windows::core::w!("open"),
            target,
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (status.0 as usize) > 32
}

/// 许可证文件：优先安装目录（随包发布），退回仓库根的两个文件名。都找不到回 `None`。
fn license_file() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let root = exe.parent()?;
    for name in ["LICENSE-APACHE", "LICENSE-MIT", "THIRD-PARTY-NOTICES.txt"] {
        let candidate = root.join(name);
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

/// 当前页要落进「关于」那两行的事实文本。
fn refresh_about_texts(dialog: HWND, session: &Session<'_>) {
    set_text(
        dialog,
        ABOUT_VERSION,
        &formatted(PageKey::SettingsAboutVersion, &[APP_VERSION]),
    );
    // 这里**只填文本，不碰可见性**。可见性的唯一出口是 [`apply_tab`]（它同时看「属于当前页」
    // 和「这一格有没有内容」两个条件）。以前这两处顺手调 `ShowWindow`，而 `refresh_texts`
    // 排在 `apply_tab` 之后：结果「关于」页的编译目标行被无条件显示，在常规页上也漏出来
    // 一格停在模板占位坐标上的文字（实拍抓到过）。
    set_text(
        dialog,
        ABOUT_BUILD,
        &about_build_text(&session.facts).unwrap_or_default(),
    );
    set_text(
        dialog,
        CONFIG_PATH_EDIT,
        session.config_path.as_deref().unwrap_or(""),
    );
}

/// 这一格在当前页到底该不该出现。除「属于当前页」之外还要过内容关：
/// 「关于」页取不到系统版本就整行不显示（不猜），「常规」页拿不到 `settings.ini`
/// 路径就藏掉路径框、按钮与 `ⓘ`。判据集中在这里，别处不许再调 `ShowWindow`。
fn optional_visible(id: u16, session: &Session<'_>) -> bool {
    match id {
        ABOUT_BUILD => about_build_text(&session.facts).is_some(),
        CONFIG_PATH_EDIT | CONFIG_OPEN_FOLDER | INFO_CONFIG => session.config_path.is_some(),
        _ => true,
    }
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

/// 换页只改**窗口控件**的可见性。隐藏控件不进 Tab 环，所以五页各自的环序天然正确
/// （创建顺序 = Z 序 = Tab 序）。标签条那五颗常驻不隐藏——它们是导航本身，藏掉就没法翻页了；
/// 选中态由 `WM_DRAWITEM` 画。
///
/// 组框槽位在这里被显式跳过：它不是窗口，没有可见性可改。它的「出现/消失」由
/// `relayout` 重算 `session.group_frames` 负责（每页只排自己那几组），`WM_PAINT` 照着画。
fn apply_tab(dialog: HWND, session: &Session<'_>) {
    for tab in TABS.iter().copied() {
        for id in tab_controls(tab) {
            if is_group_frame(*id) {
                continue;
            }
            let Some(control) = control(dialog, *id) else {
                continue;
            };
            // 两个条件都要过：属于当前页，且这一格真有内容（见 [`optional_visible`]）。
            let show = tab == session.tab && optional_visible(*id, session);
            // SAFETY: 控件由本对话框的模板创建。
            let _ = unsafe { ShowWindow(control, if show { SW_SHOW } else { SW_HIDE }) };
        }
    }
    // 五颗标签都要重画：选中态换了，未选中的那几颗文字色要退回 `hint`。
    for button in TAB_BUTTONS {
        if let Some(handle) = control(dialog, button) {
            // SAFETY: 本对话框的子按钮；只重画自己那一格，不整窗闪。
            let _ = unsafe { InvalidateRect(Some(handle), None, false) };
        }
    }
    // SAFETY: dialog 属于当前线程；整窗重画以套用新的底色与两条分隔线。
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

/// 语言切换后的刷新：逐控件 `SetWindowTextW`，不销毁重建窗口。
fn refresh_texts(dialog: HWND, session: &mut Session<'_>) {
    let title = WideString::new(t(TextKey::SettingsTitle));
    // SAFETY: dialog 是本线程的活动对话框，title 缓冲活到调用结束。
    let _ = unsafe { SetWindowTextW(dialog, title.pcwstr()) };
    // 组标题不在这两张表里：组框不是窗口，没有 `SetWindowTextW` 可贴。
    // 文案的唯一出处是 [`group_title`]，而本函数末尾的 `relayout` 会按当前 locale 重算
    // `session.group_frames`，标题与它的宽度一起跟着语言走。
    let keyed = [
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
        // 组框标题（半粗由 `apply_fonts` 贴的字重决定，这里只换文本）。
        (GROUP_LANGUAGE, PageKey::SettingsGroupLanguage),
        (GROUP_WINDOW, PageKey::SettingsGroupWindow),
        (GROUP_CONFIG, PageKey::SettingsGroupConfig),
        (GROUP_LOOK, PageKey::SettingsGroupLook),
        (GROUP_SAMPLING, PageKey::SettingsGroupSampling),
        (GROUP_TRANSPARENT, PageKey::SettingsGroupTransparent),
        (GROUP_VIEWING, PageKey::SettingsGroupViewing),
        (GROUP_DELETING, PageKey::SettingsGroupDeleting),
        (GROUP_BOUNDARY, PageKey::SettingsGroupBoundary),
        (GROUP_ASSOCIATIONS, PageKey::SettingsGroupOwnership),
        (GROUP_CHANGE, PageKey::SettingsGroupChangeDefault),
        (GROUP_SUPPORT, PageKey::SettingsGroupSupport),
        // 行标签与说明。搬进 tooltip 的那三句不在这里（`refresh_tools` 负责），
        // 留在正文的三条（棋盘、原始像素、筛选、只读）逐条贴。
        (CONFIG_PATH_LABEL, PageKey::SettingsConfigPath),
        (CONFIG_OPEN_FOLDER, PageKey::SettingsConfigOpenFolder),
        (TRANSPARENT_NOTE, PageKey::SettingsCheckerNote),
        (NATIVE_NOTE, PageKey::SettingsNativeHint),
        (FILTER_NOTE, PageKey::SettingsFilterHint),
        (READONLY_NOTE, PageKey::SettingsReadOnlyHint),
        (COL_FORMAT, PageKey::SettingsColumnFormat),
        (COL_APP, PageKey::SettingsColumnApp),
        (THEME_LABEL, PageKey::SettingsAppTheme),
        (LANGUAGE_LABEL, PageKey::SettingsDisplayLanguage),
        (FILTER_OTHER, PageKey::SettingsFilterOther),
        (CONFIRM_WINDOWS, PageKey::SettingsConfirmInWindows),
        (ABOUT_REPO_LABEL, PageKey::SettingsAboutRepository),
        (ABOUT_LICENSE_LABEL, PageKey::SettingsAboutLicense),
        (ABOUT_OPEN_REPO, PageKey::SettingsAboutOpenRepo),
        (ABOUT_OPEN_LICENSE, PageKey::SettingsAboutOpenLicense),
    ];
    for (id, key) in pages {
        set_text(dialog, id, p(key));
    }
    for &(_, key, id) in PREFERENCES.iter() {
        set_text(dialog, id, t(key));
    }
    for &(_, id, key) in BOUNDARY_RADIOS.iter() {
        set_text(dialog, id, t(key));
    }
    set_text(dialog, EXPLORER_STATUS, &session.explorer.text());
    // 五颗标签的文案：换语言要重贴，重贴之后实测宽度会变，标签条与窗口宽都得跟着重算。
    for (index, tab) in TABS.iter().enumerate() {
        set_text(dialog, TAB_BUTTONS[index], &tab_label(*tab));
    }
    refresh_about_texts(dialog, session);
    fill_comboboxes(dialog, session);
    refresh_association_list(dialog, session);
    // tooltip 的文案跟着语言走：先删旧工具再挂新句子，否则留着上一套语言的浮层。
    refresh_tools(dialog, session);
    // 文案换语言就换宽度：说明折几行、按钮多宽、标签条多长都跟着变，不重排就会截字或压格。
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

// ---------------------------------------------------------------------------
// 页脚「恢复默认」：先确认 → 一次落盘 → 按既有通路刷新
// ---------------------------------------------------------------------------

/// 用户在确认框上的回答。`Declined` 含「点否」「按 Esc」「关掉确认框」三种出口——
/// 只有明确答「是」才算同意，其它一律当作没发生。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestoreAnswer {
    Confirmed,
    Declined,
}

/// 一次点击的结局。三条都要有名字：「用户答否」与「失败了」在界面上是两件事——
/// 前者什么都不提示（用户就是来看一眼），后者必须让用户看见原因（否则他以为已经恢复了）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum RestoreEffect {
    /// 已落盘、内存已改：界面按新值刷新。
    Applied,
    /// 用户答否：盘与内存都没动。
    Skipped,
    /// 没能执行（确认框取不到，或写盘失败）：同样什么都没动，原因交给调用侧显示。
    Blocked(String),
}

/// 确认结果 → 要不要真的恢复。**纯函数**：确认结果做成入参、落盘那一步做成注入的 `save`，
/// 所以「答否」与「取不到 TaskDialog」两条路能在没有窗口、没有真文件的情况下被
/// [`confirm_declined_changes_nothing`] 钉住——两条都不碰 `save`（那里才写盘），
/// 也就不可能改内存。生产路径传的 `save` 就是 `Preferences::restore`（读—改—写一次落盘）。
fn apply_restore(
    confirm: anyhow::Result<RestoreAnswer>,
    preferences: &mut Preferences,
    scope: RestoreScope,
    save: impl FnOnce(&mut Preferences, RestoreScope) -> anyhow::Result<()>,
) -> RestoreEffect {
    match confirm {
        // 确认这一步做不到就等于没确认：不许替用户按下「是」，也不许悄悄跳过。
        Err(error) => RestoreEffect::Blocked(formatted(
            PageKey::SettingsRestoreNoDialog,
            &[&error.to_string()],
        )),
        Ok(RestoreAnswer::Declined) => RestoreEffect::Skipped,
        Ok(RestoreAnswer::Confirmed) => match save(preferences, scope) {
            Ok(()) => RestoreEffect::Applied,
            // 写盘失败时 `Preferences::restore` 没动内存，这里也不需要回滚什么。
            Err(error) => RestoreEffect::Blocked(formatted(
                PageKey::SettingsRestoreSaveFailed,
                &[&format!("{error:#}")],
            )),
        },
    }
}

/// 点下「恢复默认」之后做的全部事：确认 → 恢复 → 按结局刷新或报错。
fn restore_tab_defaults(dialog: HWND, session: &mut Session<'_>, control: u16) {
    let Some((scope, tab)) = restore_by_button(control) else {
        return;
    };
    // 确认框只用 dialog，落盘才借 session 里那份偏好：先把确认结果落成局部值，
    // 「弹框」与「改内存」就不会在借用检查里缠成一团。
    let confirm = confirm_restore(dialog, tab);
    let effect = apply_restore(confirm, session.preferences, scope, |preferences, scope| {
        preferences.restore(scope)
    });
    match effect {
        RestoreEffect::Applied => refresh_after_restore(dialog, session),
        RestoreEffect::Skipped => {}
        RestoreEffect::Blocked(reason) => report_restore_failure(dialog, &reason),
    }
}

/// 弹一次是否确认（comctl32 v6 的 `TaskDialogIndirect`，`app.manifest` 已声明依赖）。
/// 取不到 TaskDialog 一律回 `Err`——**不许**在这里退回「默认同意」，也不许退回静默。
/// 文案写清「只恢复这一页的这几项」并逐项列出，不写「所有设置」：这颗按钮抹的是多项偏好，
/// 而它不会碰默认应用与关于那两页的东西，说小了对用户才是诚实的。
fn confirm_restore(dialog: HWND, tab: Tab) -> anyhow::Result<RestoreAnswer> {
    let Some(scope) = restore_scope_of(tab) else {
        anyhow::bail!("{tab:?} 没有恢复范围，确认框无从给出要恢复哪几项");
    };
    let title = WideString::new(p(PageKey::SettingsRestoreDefaults));
    let heading = formatted(PageKey::SettingsRestoreConfirmHeading, &[&tab_label(tab)]);
    let heading = WideString::new(&heading);
    let body = format!(
        "{}\n{}",
        p(PageKey::SettingsRestoreConfirmNote),
        restore_item_list(scope)
    );
    let body = WideString::new(&body);
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: dialog,
        // 跟着设置窗口定位（不是整块屏幕），并允许 Esc / ✕ = 答否。
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_YES_BUTTON | TDCBF_NO_BUTTON,
        // 默认落点是「否」：这是一次会抹掉多项偏好的动作，回车不该替用户按下它
        // （与 `src/window.rs::confirm_recycle` 同一取舍）。
        nDefaultButton: IDNO.0,
        pszWindowTitle: title.pcwstr(),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_WARNING_ICON,
        },
        pszMainInstruction: heading.pcwstr(),
        pszContent: body.pcwstr(),
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: `config` 连同它引用的三段 UTF-16 缓冲在整个同步调用期间存活；`pressed` 是
    // 本函数的可写局部量；`dialog` 属于当前 UI 线程（正在其窗口过程里调用）。packed 结构
    // 只取裸指针，不取字段引用。
    let shown =
        unsafe { TaskDialogIndirect(&raw const config, Some(&raw mut pressed), None, None) };
    shown.map_err(|error| anyhow::anyhow!("系统没能弹出确认框（{error}）"))?;
    Ok(if pressed == IDYES.0 {
        RestoreAnswer::Confirmed
    } else {
        RestoreAnswer::Declined
    })
}

/// 确认框里逐项列出的那几行。名字全部取这一页**正在显示**的那句话（既有文案键复用），
/// 不另写一套说法——否则「框里写的」与「页面上叫的」会两处各说各话。
fn restore_item_list(scope: RestoreScope) -> String {
    scope
        .fields()
        .iter()
        .filter_map(|field| restore_item_label(*field))
        .map(|label| format!("· {label}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn restore_item_label(field: PrefField) -> Option<String> {
    let label = match field {
        PrefField::Language => p(PageKey::SettingsDisplayLanguage),
        PrefField::RememberWindow => t(TextKey::SettingsRememberWindow),
        PrefField::Theme => p(PageKey::SettingsAppTheme),
        PrefField::Nearest => t(TextKey::SettingsDefaultNearest),
        PrefField::StartupView => t(TextKey::SettingsStartupNative),
        PrefField::ConfirmRecycle => t(TextKey::SettingsConfirmRecycle),
        PrefField::Boundary => p(PageKey::SettingsGroupBoundary),
        // 排序状态不在设置窗口的任何一页上，也就没有「该显示哪一句」。它不属于任何恢复范围
        // （`src/settings.rs` 的 `NOT_RESTORED` 记着这条例外与理由）。
        PrefField::Sort => return None,
    };
    Some(label.to_owned())
}

/// 恢复成功之后刷新界面。**全部走既有的四条通路**，不另发明一套通知：
/// `refresh_texts`（重贴文案 + 重填下拉选中项 + 重挂 tooltip + 重排）、
/// `sync_preferences`（勾选与单选按内存值回读）、`refresh_appearance`
/// （重解析调色板 + 重贴标题栏与控件子主题 + 整窗重绘）。
/// 语言档位回「跟随系统」时先切 locale，否则整窗还留着上一套语言的文案。
///
/// 「跨窗口影响」不在这里广播：`show` 收尾时比较开窗前后的快照，语言 / 外观 / 原始像素 /
/// 取样四项已由既有的 [`SettingsOutcome`] 覆盖，主控照常重建菜单、标题与渲染快照。
fn refresh_after_restore(dialog: HWND, session: &mut Session<'_>) {
    apply_locale(session.preferences.language);
    refresh_texts(dialog, session);
    sync_preferences(dialog, session);
    refresh_appearance(dialog, session);
}

/// 把「没能恢复」的原因读给用户听。设置窗口没有自己的提示层（提示卡归主窗口的
/// `src/window/notice.rs`，本轮不动），所以走与 `src/app.rs::show_error` 同一条
/// `MessageBoxW`：确认框本身都没能弹出来的时候，不能再拿同一个依赖去报错。
fn report_restore_failure(dialog: HWND, reason: &str) {
    eprintln!("Pixstride 恢复默认失败：{reason}");
    let text = WideString::new(reason);
    let title = WideString::new(t(TextKey::ErrorTitle));
    // SAFETY: 两段 UTF-16 缓冲在同步调用期间存活；dialog 属于当前线程。
    let _ = unsafe {
        MessageBoxW(
            Some(dialog),
            text.pcwstr(),
            title.pcwstr(),
            MB_OK | MB_ICONERROR,
        )
    };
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

    /// 组框槽位与它包的那几行**允许包含**，与其它组**不许重叠**——这条例外只给组框，
    /// 判据写在 `controls_on_a_page_do_not_overlap` 里。
    ///
    /// 例外保留的理由（组框改成父窗口自绘之后仍然成立）：槽位几何没动，
    /// `Cursor::end_group` 照旧把这一组的矩形放进 `PageLayout.slots`，
    /// 而 [`paint_group_frames`] 就照着同一块矩形画框线。框线压到不该压的格子上，
    /// 在屏幕上与「窗口压格子」是同一个缺陷，所以包含关系照常判。
    /// 走生产代码里的 [`is_group_frame`]，不留第二份号表。
    fn is_group_box(id: u16) -> bool {
        is_group_frame(id)
    }

    /// 隐藏实例的 RAII 守卫：用例只管问 `GetDlgItem`，退出时把窗口删掉，
    /// 免得测试线程攒一堆没人销的句柄。
    struct SheetGuard(HWND);
    impl Drop for SheetGuard {
        fn drop(&mut self) {
            // SAFETY: 该窗口由本测试线程在同一测试里创建，此刻没有消息在飞。
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
        }
    }

    /// 建一次模板窗口（隐藏、不跑 `WM_INITDIALOG`），用 `GetDlgItem` 问「这个号到底是不是窗口」。
    /// 组框自绘这件事最终要落在真实窗口上验，光看 DIP 表看不出来。
    fn template_dialog() -> (HWND, SheetGuard) {
        let sheet = template();
        // SAFETY: 模板创建为隐藏窗口，无回调与 init 状态；本线程负责销毁（guard 负责）。
        let dialog = unsafe { sheet.create_hidden(None, windows::Win32::Foundation::LPARAM(0)) }
            .expect("设置窗口模板应能建出隐藏实例");
        (dialog, SheetGuard(dialog))
    }

    /// 用例侧的「关于」页事实：默认按「系统版本读得到」排；专门验取不到那条的用例自己换一份。
    fn facts() -> AboutFacts {
        AboutFacts { build: Some(26100) }
    }

    /// 排版用的预算：宽给到稿子上限（不让宽度这一轴干扰高度判据），高给到绝对上限。
    /// 要验小预算的用例自己另给一份，不许改这一条。
    fn roomy() -> Budget {
        unlimited_budget()
    }

    /// 排一页（用例侧的统一入口，免得每条用例都手写四个参数还漏掉预算）。
    fn laid_out(tab: Tab, m: &Metrics) -> PageLayout {
        page_layout(tab, m, roomy(), &facts())
    }

    /// 这一页的竖线，直接调生产代码里同一个 `Geometry::new`：断言全部以它为基准。
    /// 值列位置现在是每页实测出来的，不再是全窗共用的一条常数，用例也不该再抄常数。
    fn geometry_of(tab: Tab, m: &Metrics) -> Geometry {
        Geometry::new(tab, m, roomy())
    }

    /// 实测替身：折行数、文案宽与内容宽都取**英文**那一档（同一句话英文更长，是坏的一侧），
    /// 数值来自本机 96 DPI 系统消息字体的一次实测（量具 `tools/measure-strings-96.ps1`；
    /// 后缀列 44 DIP 是 `.webp` 补齐到 9 个字符的宽度）。现场真正用的数由 `measure_metrics`
    /// 在窗口上量，这里喂同量级的数，是为了让「折两行的说明会不会压到下一行」「按实测宽给的
    /// 按钮会不会越出值列」「标签条会不会截字」这些几何关系在单测里就真的走到，
    /// 而不是拿 1 行 0 宽绕过去。
    fn real_probe() -> Probe {
        Probe {
            notes: vec![
                (TRANSPARENT_NOTE, 2),
                (NATIVE_NOTE, 2),
                (FILTER_NOTE, 1),
                (READONLY_NOTE, 1),
                (ASSOC_STATUS, 1),
                (EXPLORER_STATUS, 2),
                (ABOUT_VERSION, 1),
                (ABOUT_BUILD, 2),
            ],
            captions: vec![
                // 标签条（稿子 §2.2：标签宽 = 实测文字 + 24，这里给文字宽）。
                (TAB_GENERAL, 38),
                (TAB_INTERFACE, 30),
                (TAB_BROWSING, 52),
                (TAB_DEFAULTS, 72),
                (TAB_ABOUT, 36),
                // 组框标题
                (GROUP_LANGUAGE, 36),
                (GROUP_WINDOW, 28),
                (GROUP_CONFIG, 126),
                (GROUP_LOOK, 38),
                (GROUP_SAMPLING, 56),
                (GROUP_TRANSPARENT, 74),
                (GROUP_VIEWING, 96),
                (GROUP_DELETING, 84),
                (GROUP_BOUNDARY, 88),
                (GROUP_ASSOCIATIONS, 86),
                (GROUP_CHANGE, 92),
                (GROUP_EXPLORER, 172),
                (GROUP_SUPPORT, 36),
                // 标签列
                (LANGUAGE_LABEL, 90),
                (CONFIG_PATH_LABEL, 26),
                (THEME_LABEL, 60),
                (ACCENT_LABEL, 66),
                (ABOUT_REPO_LABEL, 52),
                (ABOUT_LICENSE_LABEL, 38),
                // 自带文案的行与按钮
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
                (CONFIG_OPEN_FOLDER, 138),
                (COL_FORMAT, 38),
                (ABOUT_NAME, 56),
                (ABOUT_REPO_VALUE, 236),
                (ABOUT_LICENSE_VALUE, 128),
            ],
            contents: vec![
                (LANGUAGE_COMBO, 132),
                (THEME_COMBO, 108),
                (ASSOC_LIST, 300),
                (CONFIG_PATH_EDIT, 356),
            ],
            owner_indent: 44,
        }
    }

    /// 最坏一侧的替身：每条说明都折三行、每颗控件都撑到能撑的最大宽度（标签撑到 `LABEL_MAX`、
    /// 值列撑到 `FIELD_MAX`、标签条撑到比窗口还宽的一档）。有它钉着，
    /// 「页脚跟着内容走、内容不互相压格、标签不截字」就不能只在好看的那组数上成立。
    fn roomy_probe() -> Probe {
        Probe {
            notes: NOTE_IDS.iter().map(|id| (*id, 3)).collect(),
            // 组标题现在由 [`measure_frame`] 从**文案**量（半粗），不在 `CAPTION_IDS` 那张
            // 「读窗口文本」的清单里了；坏的一侧要一并喂上，否则宽度地板（`group_title_floor`）
            // 只在好看的那组数上成立，长标题撑窗这条路就没人验。
            captions: CAPTION_IDS
                .iter()
                .chain(GROUP_IDS.iter())
                .map(|id| {
                    let width = if label_ids(Tab::General).contains(id) {
                        LABEL_MAX_DIP + 40
                    } else {
                        FIELD_MAX_DIP + 20
                    };
                    (*id, width)
                })
                .collect(),
            contents: CONTENT_IDS
                .iter()
                .map(|id| (*id, FIELD_MAX_DIP + 20))
                .collect(),
            owner_indent: FIELD_MAX_DIP / 2,
        }
    }

    /// 五页 × 两组实测替身 × 四档 DPI，用例都跑一遍。
    const PROBES: [fn() -> Probe; 2] = [real_probe, roomy_probe];

    /// 尺寸换算：窗口客户区 = `DIP × dpi / 96`，**宽和高都只换算这一次**。
    /// 判据不止一条式子对得上——几何表本身必须还是 DIP 口径：任何一条矩形越出这一页的
    /// 页宽或页高，就说明表里混进了已经乘过缩放系数的像素（即二次缩放）。
    #[test]
    fn window_pixels_are_dip_scaled_exactly_once() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                // 宽度是每页实测出来的，但它必须还在 DIP 口径内：换算式要成立，且不越过稿子区间。
                assert_eq!(
                    sc(dpi, layout.width),
                    layout.width * dpi / 96,
                    "{tab:?} 的宽换算不是「一次乘 dpi 除 96」（dpi={dpi}）"
                );
                assert_eq!(sc(dpi, layout.height), layout.height * dpi / 96);
                assert!(
                    (SHEET_MIN_W_DIP..=SHEET_MAX_W_DIP).contains(&layout.width),
                    "{tab:?} 页宽 {} 不在稿子的 {SHEET_MIN_W_DIP}..{SHEET_MAX_W_DIP} 里——\
                     表里混进了缩放后的像素，或宽度不再由实测推出",
                    layout.width
                );
                for &(id, rect) in &layout.slots {
                    let [x, y, w, h] = rect;
                    assert!(
                        x >= 0 && y >= 0 && w > 0 && h > 0,
                        "{tab:?} 控件 {id} 的 DIP 矩形不合法：{rect:?}"
                    );
                    assert!(
                        x + w <= layout.width,
                        "{tab:?} 控件 {id} 横向越出本页宽度 {}（{x}+{w}）——表里混进了缩放后的像素",
                        layout.width
                    );
                    assert!(
                        y + h <= layout.height,
                        "{tab:?} 控件 {id} 纵向越出页高 {}（{y}+{h}）——多半是缩了两遍",
                        layout.height
                    );
                }
            }
        }
    }

    /// 每一页的高度都按自己那一页的内容排（Snipaste 的伸缩）：五页自然高度**互不相同**，
    /// 且都 ≤ 预算。锚点是从这一版实测推导出来的记录值（跑一遍看printed值再填，见下），
    /// 日常改动把某一页推离锚点一成以上，这条就拦下来让人核对是不是多排或漏排了一段。
    #[test]
    fn page_heights_follow_the_page_and_stay_near_the_sheet() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            let heights: Vec<(Tab, i32)> = TABS
                .iter()
                .copied()
                .map(|tab| (tab, laid_out(tab, &m).height))
                .collect();
            for (index, (tab, height)) in heights.iter().enumerate() {
                for (other_tab, other) in &heights[index + 1..] {
                    assert_ne!(
                        height, other,
                        "{tab:?} 与 {other_tab:?} 排到同一个高度 {height}——\
                         页面高度没有跟着内容走，或者某一页漏排/多排了一段"
                    );
                }
                assert!(
                    *height <= MAX_SHEET_H_DIP,
                    "{tab:?} 的自然高度 {height} 超过绝对上限 {MAX_SHEET_H_DIP}"
                );
            }
            if dpi != 96 {
                // 锚点只在 96 DPI 一档记录（字高按 DPI 线性变，其他档跟着走即可）。
                continue;
            }
            // 一次报全五页，免得填锚点时要跑五遍才拿到五个数。
            let anchors = [
                DESIGN_GENERAL_DIP,
                DESIGN_INTERFACE_DIP,
                DESIGN_BROWSING_DIP,
                DESIGN_DEFAULTS_DIP,
                DESIGN_ABOUT_DIP,
            ];
            let mut off_track = Vec::new();
            for ((tab, got), target) in heights.iter().zip(anchors) {
                let slack = target * DESIGN_TOLERANCE / 100;
                if (got - target).abs() > slack {
                    off_track.push(format!("{tab:?}={got}(锚 {target})"));
                }
            }
            assert!(
                off_track.is_empty(),
                "96 DPI 下这些页的自然高度超出本版排版锚点 ±{DESIGN_TOLERANCE}%：{}",
                off_track.join(", ")
            );
        }
    }

    /// 内容底部到页脚分隔线（没有页脚的页则到窗口底边）只剩一档留白：这就是验收那条
    /// 「≤ 24 DIP」的判据，按标签逐页断言，不靠事后肉眼复查。页高由游标最后停下的位置推出，
    /// 跑偏只有两种来路——漏排一段，或者留白常数被改大。两组实测替身都要过，坏的一侧不算数。
    #[test]
    fn content_ends_close_above_the_footer_rule() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                let foot: Vec<u16> = footer_left(tab)
                    .iter()
                    .chain(footer_right(tab))
                    .copied()
                    .collect();
                let bottom = layout
                    .slots
                    .iter()
                    .filter(|(id, _)| {
                        !TAB_BUTTONS.contains(id) && !DROPDOWNS.contains(id) && !foot.contains(id)
                    })
                    .map(|(_, rect)| rect[1] + rect[3])
                    .max()
                    .expect("这一页一个控件都没排");
                let edge = layout.divider.unwrap_or(layout.height);
                assert!(
                    edge > bottom,
                    "{tab:?}：正文底部 {bottom} 压到分隔线/底边 {edge} 上或以下了"
                );
                assert!(
                    edge - bottom <= MAX_BOTTOM_GAP_DIP,
                    "{tab:?}：内容底部离{}/{} DIP，超过 {MAX_BOTTOM_GAP_DIP} DIP——\
                     要么多留了一段空白，要么得写清这一页为什么留白",
                    if layout.divider.is_some() {
                        "分隔线"
                    } else {
                        "底边"
                    },
                    edge - bottom
                );
            }
        }
    }

    /// 两条竖线撑起整页：标签贴标签列、控件与说明一律贴**这一页实测出来的**值列，
    /// 同页所有行的值列 x 相同（稿子 §2.1「值列同一条竖线」）。组框自己贴内容区内缩那条线。
    /// 有意的例外只有：列头的第二列与「移除入口」（接在同一行后头）、`ⓘ`（贴它解释的那颗右边）、
    /// 页脚按钮（锚左右边界）。这些都不许自开第三条正文对齐线。
    ///
    /// 组框那条分支判的还是同一件事，但意义变了：它现在钉的是**自绘框线落在哪**。
    /// 框线左右必须对称贴内容区内缩线，否则父窗口画出来的框会比 Snipaste 的读法偏出一截，
    /// 而标题缺口（[`group_frame_geometry`]）是从框线左缘起算的——框偏了，标题也跟着偏。
    #[test]
    fn decisions_and_notes_share_one_value_column() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                let g = geometry_of(tab, &m);
                let foot: Vec<u16> = footer_left(tab)
                    .iter()
                    .chain(footer_right(tab))
                    .copied()
                    .collect();
                let infos: Vec<u16> = INFO_FOR.iter().map(|(id, _)| *id).collect();
                for id in tab_controls(tab) {
                    let (slot, [x, rect_y, rect_w, _]) = slot_of(&layout, *id);
                    if is_group_box(*id) {
                        assert_eq!(x, PANE_PAD_DIP, "{tab:?}：组框 {slot} 没贴内容区内缩线");
                        assert_eq!(
                            x + rect_w,
                            layout.width - PANE_PAD_DIP,
                            "{tab:?}：组框 {slot} 左右不对称（右边没贴到内缩线）"
                        );
                    } else if foot.contains(id) {
                        assert!(
                            x >= PANE_PAD_DIP && x + rect_w <= g.right + PANE_PAD_DIP,
                            "{tab:?}：页脚按钮 {slot} 越出内容区（{x}..{}）",
                            x + rect_w
                        );
                    } else if infos.contains(id) {
                        // `ⓘ` 贴它解释的那颗右边，不占第三条竖线。
                        let (_, owner) = INFO_FOR
                            .iter()
                            .find(|(info, _)| *info == *id)
                            .expect("ⓘ 没登记");
                        let (_, [owner_x, _, owner_w, _]) = slot_of(&layout, *owner);
                        assert!(
                            x >= owner_x && x <= owner_x + owner_w + WIDE_GAP_DIP + 1,
                            "{tab:?}：ⓘ {slot} 没贴在 {owner} 右边（{x} vs {owner_x}+{owner_w}）"
                        );
                    } else if label_ids(tab).contains(id) {
                        assert_eq!(x, g.label_x, "{tab:?}：标签 {slot} 没贴标签列竖线");
                    } else if *id == COL_FORMAT {
                        assert_eq!(
                            x,
                            g.field_x + LIST_TEXT_INSET_DIP,
                            "{tab:?}：列头「格式」没跟列表里的行文字同一条竖线"
                        );
                    } else if matches!(*id, COL_APP | EXPLORER_REMOVE | BND_WRAP | BND_STAY) {
                        // 「接在同一行的后头」的那几颗：同行要让出前一颗的宽度，
                        // 换行则必须回到值列，不许自开第三条对齐线。
                        let leader = match *id {
                            COL_APP => COL_FORMAT,
                            EXPLORER_REMOVE => EXPLORER_ADD,
                            BND_WRAP => BND_ASK,
                            _ => BND_WRAP,
                        };
                        let (_, [leader_x, leader_y, leader_w, _]) = slot_of(&layout, leader);
                        if rect_y == leader_y {
                            assert!(
                                x >= leader_x + leader_w || x == leader_x,
                                "{tab:?}：{slot} 与 {leader} 同行却没让出它占的宽度"
                            );
                        } else {
                            assert!(rect_y > leader_y, "{tab:?}：{slot} 排到了 {leader} 上面");
                            assert_eq!(x, g.field_x, "{tab:?}：{slot} 换行之后没回到值列（x={x}）");
                        }
                    } else {
                        assert_eq!(
                            x, g.field_x,
                            "{tab:?}：控件 {slot} 的值列左边界不齐（x={x}，应为 {}）",
                            g.field_x
                        );
                    }
                }
            }
        }
    }

    /// 页面控件表里列了就必须真的排上，而且表序 = 版面从上到下的顺序。漏排一颗，它会留在模板
    /// 的占位格里跟别的控件叠在一起；版式挪了顺序而表里没跟着挪，「哪几颗是一组」就两处各说各话。
    ///
    /// 按新事实加了一段：组框的槽位**也在这一张表里**（`Cursor::end_group` 照旧把它排进
    /// `PageLayout.slots`），但它不再是窗口，所以除了「顺序对」之外还要判一条以前由系统负责的账——
    /// **标题带里不许站任何本页控件**。标题压在框线上沿、上下各占 `group_head`（[`paint_group_frames`]
    /// 就照着这一带画字与断线）；哪颗窗口站进这一带，自绘的标题就会被它盖掉，或者被框线切到。
    /// 以前这条看不见（`BS_GROUPBOX` 的标题由系统画，控件盖上去也只压住系统那一份墨），
    /// 现在它是父窗口与子窗口的接缝，必须显式判。
    #[test]
    fn every_page_control_is_placed_top_to_bottom() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                let mut previous = 0;
                for id in tab_controls(tab) {
                    let (slot, rect) = slot_of(&layout, *id);
                    // 同一行里的标签与控件各自垂直居中，起点最多差半档（(24-17)/2 = 3 DIP）；
                    // 组框的上沿线也比它第一行高半格（标题压在框线上），这一档容差把两者分得开，
                    // 真排错一行会差出整个行距（25 DIP 起）。
                    let jitter = (CONTROL_H_DIP - m.line) / 2 + m.group_head + 1;
                    assert!(
                        rect[1] + jitter >= previous,
                        "{tab:?}：控件 {slot} 的 y={} 比上一颗（y={previous}）早了一整段，\
                         页面控件表的顺序与版式不一致",
                        rect[1]
                    );
                    previous = rect[1].max(previous);
                }
                // 标题带：每条框线上方与下方各 `group_head` 那一横条，一个窗口都不许站。
                // 下拉两颗除外——它们的槽位记的是**展开高度**（[`DROPDOWNS`]），闭合时系统把窗口
                // 收回选择行那一档，量出来的矩形本来就不代表屏幕上占住的那块。
                let band = m.group_head.max(1);
                for (group_id, frame) in layout.slots.iter().filter(|(id, _)| is_group_box(*id)) {
                    let clear: Vec<(u16, [i32; 4])> = tab_controls(tab)
                        .iter()
                        .filter(|id| !is_group_box(**id) && !DROPDOWNS.contains(id))
                        .map(|id| slot_of(&layout, *id))
                        .collect();
                    for (id, rect) in clear {
                        let overlaps =
                            rect[1] < frame[1] + band && rect[1] + rect[3] > frame[1] - band;
                        assert!(
                            !overlaps,
                            "{tab:?}：控件 {id} {rect:?} 站进了组框 {group_id} 的标题带 [{}..{}]——\
                             父窗口自绘的半粗标题会被它盖住，或者被框线切到",
                            frame[1] - band,
                            frame[1] + band,
                        );
                    }
                }
            }
        }
    }

    /// 各页的分组归属：组框必须排在它管的那几颗之前，且对照表（`PREFERENCES` /
    /// `BOUNDARY_RADIOS`）的行序与版面的行序一致——换了组、忘了挪控件，用户就会看到
    /// 「标题在下面、内容在上面」。
    ///
    /// 这条现在管的是**版式槽位**而不是窗口：组框由 [`paint_group_frames`] 自绘，
    /// 「组框排在它管的行之前」不再能被 `GetDlgItem` 之类的窗口事实兜住，只剩 `PageLayout.slots`
    /// 里那一格——所以判据本身不用改，但它的分量变了：这是唯一一处能说清「这一行归哪个框管」的地方。
    #[test]
    fn preferences_groups_match_the_layout() {
        let m = metrics_at(168);
        let browsing = laid_out(Tab::Browsing, &m);
        let general = laid_out(Tab::General, &m);
        let interface = laid_out(Tab::Interface, &m);
        let top_in = |layout: &PageLayout, id: u16| slot_of(layout, id).1[1];
        // 四条偏好按语义拆到三页：窗口记忆在常规、放大取样在界面、原始像素与回收站在浏览。
        for (preference, _, id) in PREFERENCES.iter().copied() {
            let layout = match preference {
                Preference::RememberWindow => &general,
                Preference::Nearest => &interface,
                _ => &browsing,
            };
            let group = match preference {
                Preference::NativePixels => GROUP_VIEWING,
                Preference::Nearest => GROUP_SAMPLING,
                Preference::RememberWindow => GROUP_WINDOW,
                Preference::ConfirmRecycle => GROUP_DELETING,
            };
            assert!(
                top_in(layout, group) < top_in(layout, id),
                "{preference:?} 那颗（{id}）排在它的组框 {group} 之前或同高，组框没管住它"
            );
        }
        for pair in [
            (PREF_NATIVE, NATIVE_NOTE),
            (PREF_RECYCLE, GROUP_BOUNDARY),
            (BND_ASK, BND_STAY),
        ] {
            assert!(
                top_in(&browsing, pair.0) <= top_in(&browsing, pair.1),
                "浏览页里 {} 排在 {} 之后，与控件表的顺序不一致",
                pair.0,
                pair.1
            );
        }
        // 「到目录首尾时」三颗单选同组、顺序照落盘档序。
        let radios: Vec<i32> = BOUNDARY_RADIOS
            .iter()
            .map(|(_, id, _)| top_in(&browsing, *id))
            .collect();
        assert!(
            radios.windows(2).all(|pair| pair[0] < pair[1]),
            "三颗单选的版面次序不是 ask→wrap→stay：{radios:?}"
        );
    }

    /// 归属列表那一格必须整段装下 11 行（预算充足时不靠滚动），标签条吃到窗口右缘之内，
    /// 而**没有任何一列还挂在上一轮的左导航上**。
    #[test]
    fn association_list_slot_holds_every_extension() {
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            let layout = laid_out(Tab::Defaults, &m);
            let rows = crate::image::ASSOCIATION_EXTENSIONS.len() as i32;
            let (_, list) = slot_of(&layout, ASSOC_LIST);
            assert!(
                list[3] >= rows * m.item,
                "dpi={dpi}：归属列表 {} DIP 装不下 {rows} 行（每行 {} DIP）",
                list[3],
                m.item,
            );
            // 列表要吃饱这一页的值列：右侧不该再空出一整条留给不存在的导航列。
            let g = geometry_of(Tab::Defaults, &m);
            assert_eq!(list[0], g.field_x, "归属列表没贴在值列上");
            assert!(
                list[0] + list[2] >= g.right - SCROLLBAR_DIP,
                "归属列表右边空出 {} DIP，值列没被用满",
                g.right - (list[0] + list[2])
            );
        }
    }

    /// 同一页的控件不许互相压格。**保留的一条例外**：组框槽位与它自己包的那些行是「包含」关系，
    /// 本来就该叠在一起；除此之外——包括组框与组框之间、组框与页脚/标签条之间——
    /// 任何两个矩形都不许相交。下拉的两颗也排除，见 [`DROPDOWNS`] 的说明。
    /// 两组实测替身都要过：说明全折三行、控件全撑到最宽时也不许压格。
    ///
    /// 组框改成父窗口自绘之后这条例外**照旧保留**（槽位还在，几何一个字没改），但它的理由换了一个：
    /// 以前框线是一个子窗口画的，压到别人的格子最多是两层皮；现在框线画在**父窗口的底色**上，
    /// 一条压进行里的框线就是屏幕上的一道错线，没有任何系统行为会替我们遮掉它。
    /// 也就是说：这条判据比改之前更硬，不是更松。「组框必须包住它管的行」同样留着——
    /// 框线漏掉某一行的话，那一行会骑在框线上。
    #[test]
    fn controls_on_a_page_do_not_overlap() {
        for build in PROBES {
            let m = metrics_with(168, build());
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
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
                        if apart {
                            continue;
                        }
                        // 相交的两格里只要有一格是组框，唯一合法的关系是「组框 ⊇ 它管的行」。
                        if is_group_box(*left_id) || is_group_box(*right_id) {
                            let (box_id, box_rect, inner, inner_rect) = if is_group_box(*left_id) {
                                (left_id, left, right_id, right)
                            } else {
                                (right_id, right, left_id, left)
                            };
                            if !is_group_box(*inner) {
                                let inside = inner_rect[1] >= box_rect[1]
                                    && inner_rect[1] + inner_rect[3] <= box_rect[1] + box_rect[3];
                                assert!(
                                    inside,
                                    "{tab:?}：{inner} 与组框 {box_id} 相交但没被它包住\
                                     （组框只许包住自己管的行）：{box_rect:?} vs {inner_rect:?}"
                                );
                            }
                            continue;
                        }
                        let apart = left[0] + left[2] <= right[0]
                            || right[0] + right[2] <= left[0]
                            || left[1] + left[3] <= right[1]
                            || right[1] + right[3] <= left[1];
                        assert!(
                            apart,
                            "{tab:?}：控件 {left_id} {left:?} 与 {right_id} {right:?} 压格"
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
    /// 三颗单选与页脚那颗按钮同样会自画字，一张表管住。清单完整性写成断言，
    /// 是为了以后**新增控件时漏加**会当场红，而不是等下一轮截图。
    ///
    /// 组框按新事实**退出**这两张表（以前 13 个号都挂在 `THEMED_CONTROL_IDS` 上）：
    /// `SetWindowTheme` 的入参是一个窗口句柄，而组框已经不是窗口了——贴无可贴。
    /// 它的框线与标题颜色改由 [`paint_group_frames`] 直接从 `Palette` 取
    /// （`control_border` / `text`），深浅两档都跟着调色板走，比原先更不容易出「浅灰线压深底」。
    /// 反向判据一并钉住：组框号既不许进受主题清单，也不许进自绘控件清单
    /// （后者要求一项是个能收 `WM_DRAWITEM` 的窗口）。
    #[test]
    fn every_self_themed_control_is_in_the_themed_list() {
        // 会自画字或自画底的控件。纯文本 STATIC 不吃主题（字色走 HINT_IDS / WM_CTLCOLORSTATIC），
        // 所以不在这里，别把它混进来凑数。
        let needs_theme: &[u16] = &[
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
            CONFIG_PATH_EDIT,
            CONFIG_OPEN_FOLDER,
            ABOUT_OPEN_REPO,
            ABOUT_OPEN_LICENSE,
            RESTORE_GENERAL,
            RESTORE_INTERFACE,
            RESTORE_BROWSING,
        ];
        // 组框槽位：两张表都不许出现。它不是窗口，`WM_DRAWITEM` 与 `SetWindowTheme` 都到不了它。
        for id in GROUP_IDS {
            assert!(
                !THEMED_CONTROL_IDS.contains(id),
                "组框 {id} 又回到受主题清单里了——它已经没有窗口可贴，这一条只会让刷新循环白跑一趟"
            );
            assert!(
                !SELF_DRAWN_IDS.contains(id),
                "组框 {id} 被登记成自绘**控件**：自绘清单里的每一项都是窗口，组框由父窗口画"
            );
        }
        // 新增判据（稿子 §7）：标签条、`ⓘ`、色块、棋盘预览是**自绘**的，它们必须在
        // 「不吃系统主题」那张表里、且**不在** `THEMED_CONTROL_IDS` 里——否则深色档下
        // 系统会在我们自己填的底之上再画一遍（焦点底/擦除刷），出现两层皮。
        for id in SELF_DRAWN_IDS {
            assert!(
                !THEMED_CONTROL_IDS.contains(id),
                "自绘控件 {id} 被贴了系统子主题，深色下会被二次着色"
            );
        }
        for id in needs_theme {
            assert!(
                !SELF_DRAWN_IDS.contains(id),
                "控件 {id} 既在受主题清单里又自称自绘，两张表自相矛盾"
            );
        }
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

    /// 按钮号 ↔ 页面的双向映射与方向键迁移。「点第 4 颗标签 → 当前页必须是默认应用」
    /// 这条判定就在这里，不必开真窗口。
    #[test]
    fn tab_buttons_map_one_to_one_to_the_tabs() {
        for (index, &tab) in TABS.iter().enumerate() {
            assert_eq!(tab_index(tab), index, "{tab:?} 的下标与 TABS 顺序不一致");
            assert_eq!(tab_for_button(tab_button(tab)), Some(tab));
            assert_eq!(TAB_BUTTONS[index], tab_button(tab));
        }
        // 不存在的按钮号不许回落到某一页：一次误投不该变成一次换页。
        assert_eq!(tab_for_button(0), None);
        assert_eq!(tab_for_button(999), None);
        assert_eq!(
            tab_target(Tab::General, TabStep::Next),
            Some(Tab::Interface),
            "从常规页按右方向键必须到界面页"
        );
        assert_eq!(
            tab_target(Tab::Defaults, TabStep::Prev),
            Some(Tab::Browsing)
        );
        assert_eq!(tab_target(Tab::General, TabStep::Last), Some(Tab::About));
        assert_eq!(tab_target(Tab::About, TabStep::First), Some(Tab::General));
    }

    /// 选中读不到或越界时，必须把列表收回当前页。修复前为什么红：`command()` 只有
    /// `if let Some(&page) = PAGES.get(index) { … }` 一条分支，`None` 时既不换页也不对齐选中，
    /// 界面停在 A 页而列表停在 B 行——这个「收回」的动作当时根本不存在，下面的 `Resync` 断言必然红。
    /// 越界的按钮与不认识的键都必须「什么都不做」。上一版 `command()` 只有
    /// `if let Some(&page) = PAGES.get(index)` 一条分支，读不到下标时既不换页也不对齐选中；
    /// 这一版换成方向键切页，同样的疏忽会变成「在第一页按左键绕到最后一页」或
    /// 「回车被标签条吃掉」，所以下面每一条 `None` 断言都是牙。
    #[test]
    fn unusable_nav_selection_reconciles_instead_of_being_ignored() {
        // 边界不绕回。
        assert_eq!(tab_target(Tab::General, TabStep::First), None);
        assert_eq!(tab_target(Tab::General, TabStep::Prev), None);
        assert_eq!(tab_target(Tab::About, TabStep::Last), None);
        assert_eq!(tab_target(Tab::About, TabStep::Next), None);
        // 只认四个键：上、下、Tab、回车、空格都不许被抢走。
        assert_eq!(tab_step(VK_LEFT.0), Some(TabStep::Prev));
        assert_eq!(tab_step(VK_RIGHT.0), Some(TabStep::Next));
        assert_eq!(tab_step(VK_HOME.0), Some(TabStep::First));
        assert_eq!(tab_step(VK_END.0), Some(TabStep::Last));
        for key in [0x26u16, 0x28, 0x09, 0x0D, 0x20] {
            assert_eq!(tab_step(key), None, "按键 {key} 不该被标签条抢走");
        }
    }

    /// 标签条正好五颗、与 `Tab` 枚举一一对应、号段落在稿子 §2.6 的 160..169 里，
    /// 且五个文案两两不同（上一轮这条数的是左导航列表的行数）。
    #[test]
    fn navigation_has_exactly_one_row_per_page() {
        assert_eq!(TABS.len(), 5);
        assert_eq!(
            TAB_BUTTONS.len(),
            TABS.len(),
            "多一颗按钮就是多一个没有页面的标签"
        );
        for (index, button) in TAB_BUTTONS.iter().enumerate() {
            assert_eq!(
                TAB_BUTTONS.iter().filter(|other| *other == button).count(),
                1,
                "标签按钮 {button} 出现多次"
            );
            assert!(
                (160..170).contains(button),
                "标签按钮 {button} 不在稿子 §2.6 的 160..169 号段里"
            );
            assert!(
                !tab_label(TABS[index]).is_empty(),
                "{:?} 没有标签文案",
                TABS[index]
            );
        }
        let labels: Vec<String> = TABS.iter().map(|&tab| tab_label(tab)).collect();
        for (index, left) in labels.iter().enumerate() {
            for right in &labels[index + 1..] {
                assert_ne!(left, right, "两个标签文案相同：{left} / {right}");
            }
        }
    }

    /// 三页控件互不相交、不含常驻控件，而且**版式排到的每一颗都列进了它那一页**——
    /// 撞号会让 `GetDlgItem` 只回第一个匹配窗口（「翻页后界面不变」的一类真实成因）；
    /// 排了版却没列进来，`apply_page` 就藏不掉它，它会穿过三页一直露着。
    ///
    /// 组框改成父窗口自绘之后多了一条新判据：清单里的号只有两种合法身份——
    /// **真窗口**（模板建得出来）或**组框槽位**（`is_group_frame`）。出现第三种号，
    /// 说明有人删了窗口却忘了从这一页的清单里删掉它：`apply_tab` 会一路 `continue` 过去，
    /// 谁都不报错，但那一格再也没人画（这正是本轮鬼影的诊断路径）。
    #[test]
    fn page_control_sets_are_disjoint_and_complete() {
        let sets: [&[u16]; 5] = [
            GENERAL_CONTROLS,
            INTERFACE_CONTROLS,
            BROWSING_CONTROLS,
            DEFAULTS_CONTROLS,
            ABOUT_CONTROLS,
        ];
        for (index, set) in sets.iter().enumerate() {
            assert!(!set.is_empty(), "第 {index} 页一个控件都没有");
            for other in &sets[index + 1..] {
                for id in *set {
                    assert!(!other.contains(id), "控件号 {id} 同时属于两页");
                }
            }
        }
        for tab in TABS.iter().copied() {
            assert_eq!(tab_controls(tab).len(), sets[tab_index(tab)].len());
            let layout = laid_out(tab, &metrics_at(168));
            let foot: Vec<u16> = footer_left(tab)
                .iter()
                .chain(footer_right(tab))
                .copied()
                .collect();
            for (id, _) in &layout.slots {
                assert!(
                    TAB_BUTTONS.contains(id) || tab_controls(tab).contains(id) || foot.contains(id),
                    "{tab:?} 排了控件 {id}，但它不在这一页的清单里，翻页时不会被藏掉"
                );
            }
            // 标签条常驻：出现在任何一页的清单里都会被 `apply_tab` 藏掉，再也点不回来。
            for id in tab_controls(tab) {
                assert!(
                    !TAB_BUTTONS.contains(id),
                    "控件 {id} 既在 {tab:?} 的清单里又是标签条按钮"
                );
            }
        }
        // 清单里的每一个号都得有身份：真窗口，或父窗口自绘的组框槽位。两者都不是就是幽灵号。
        // 判据读的是模板真正建出来的那个窗口（`template_dialog`），不是我自己抄的一份号表。
        let (dialog, _guard) = template_dialog();
        for set in sets {
            for id in set {
                let window = control(dialog, *id).is_some();
                if is_group_box(*id) {
                    assert!(
                        !window,
                        "组框 {id} 在清单里被登记成槽位，模板却又建了一个同名窗口——\
                         父窗口与它会各画一遍这块底，正是鬼影与黑块的那条来路"
                    );
                } else {
                    assert!(
                        window,
                        "清单里的 {id} 既不是模板建出来的窗口、也不是组框槽位：\
                         它排了版却没人画，`apply_tab` 找不到窗口只会一路 continue"
                    );
                }
            }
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

    // -------------------------------------------------------------------------
    // 稿子 §7 新增的九条判据（每条都要能被变异抓住，注释里写了「改错什么它就会红」）
    // -------------------------------------------------------------------------

    /// 极小预算下：高度 = 预算，**只有**归属列表变短到下限，其它控件一格都不许被压。
    /// 变异点：把压缩目标从列表改成「整页等比缩」或「压说明行」→ 那些 slot 的高/宽会跟着变，红。
    #[test]
    fn budget_clamps_height_and_shrinks_only_the_flex_control() {
        let m = metrics_at(96);
        let natural = laid_out(Tab::Defaults, &m);
        let budget = Budget {
            width: SHEET_MAX_W_DIP,
            height: 200,
        };
        let tight = page_layout(Tab::Defaults, &m, budget, &facts());
        assert_eq!(
            tight.height, budget.height,
            "超出预算却没有按预算收窗：{}",
            tight.height
        );
        let (_, full_list) = slot_of(&natural, ASSOC_LIST);
        let (_, list) = slot_of(&tight, ASSOC_LIST);
        assert_eq!(
            list[3], LIST_MIN_H_DIP,
            "归属列表没被压到下限 {LIST_MIN_H_DIP}，而是 {}",
            list[3]
        );
        assert!(
            list[3] < full_list[3],
            "列表根本没变短：{} → {}",
            full_list[3],
            list[3]
        );
        assert!(tight.flex_short, "压到下限仍装不下，必须回报 flex_short");
        // 除列表（以及**包住它的那只组框**——框线必须跟着内容收，否则留一截空壳）以外，
        // 任何一格都不许变矮、变窄；那只组框缩的量必须恰好等于列表缩的量，不多不少。
        let delta = full_list[3] - list[3];
        for (id, rect) in &tight.slots {
            if *id == ASSOC_LIST {
                continue;
            }
            let (_, before) = slot_of(&natural, *id);
            if *id == GROUP_ASSOCIATIONS {
                assert_eq!(
                    before[3] - rect[3],
                    delta,
                    "归属组框收的量与列表不同（{before:?} → {rect:?}），要么留了空壳要么连压了别的行"
                );
                continue;
            }
            assert_eq!(
                rect[2], before[2],
                "{id} 的宽度被压了：{before:?} → {rect:?}"
            );
            assert_eq!(
                rect[3], before[3],
                "{id} 的高度被压了：{before:?} → {rect:?}"
            );
        }
        // 列表之上的格 y 不变；之下的整体上移，移量正好等于列表缩掉的那一截。
        let (_, list_top) = slot_of(&natural, ASSOC_LIST);
        // 标签条常驻不动；页脚按钮锚在窗口底边（这是 Snipaste 的读法），
        // 收窗时它跟着底边上移，位移量由页高决定，不参与「随列表上移」这条判据。
        let foot: Vec<u16> = footer_left(Tab::Defaults)
            .iter()
            .chain(footer_right(Tab::Defaults))
            .copied()
            .collect();
        for (id, rect) in &tight.slots {
            if *id == ASSOC_LIST || TAB_BUTTONS.contains(id) || foot.contains(id) {
                continue;
            }
            let (_, before) = slot_of(&natural, *id);
            if before[1] >= list_top[1] + list_top[3] {
                assert_eq!(
                    rect[1],
                    before[1] - delta,
                    "{id} 没有随列表上移：{before:?} → {rect:?}"
                );
            } else if !is_group_box(*id) {
                assert_eq!(
                    rect[1], before[1],
                    "{id} 在列表之上却动了 y：{before:?} → {rect:?}"
                );
            }
        }
    }

    /// 没有 flex 控件的页给小预算：不许裁、不许压——页高保持自然，只回报溢出。
    /// 变异点：把「宁可超高也不裁」改成「按预算硬收」→ 高度不再等于自然值、或 overflow 丢失，红。
    #[test]
    fn no_flex_page_overflow_is_a_failure_not_a_clip() {
        let m = metrics_at(96);
        for tab in [Tab::General, Tab::Interface, Tab::Browsing, Tab::About] {
            assert_eq!(
                flex_slot(tab),
                None,
                "{tab:?} 不该有 flex 控件——稿子 §3.1.4 只给默认应用页设了一个"
            );
            let natural = laid_out(tab, &m);
            let tight = page_layout(
                tab,
                &m,
                Budget {
                    width: SHEET_MAX_W_DIP,
                    height: 180,
                },
                &facts(),
            );
            assert_eq!(
                tight.height,
                natural.height,
                "{tab:?} 为了凑预算把页高压到 {}（自然 {natural}）——那就是在裁字",
                tight.height,
                natural = natural.height
            );
            assert!(
                tight.overflow,
                "{tab:?} 装不下预算却没回报溢出，调用侧无从记日志"
            );
            assert!(
                !tight.flex_short,
                "{tab:?} 没有 flex 控件，不该报 flex_short"
            );
            assert_eq!(tight.slots, natural.slots, "{tab:?} 溢出时不该挪动任何一格");
        }
    }

    /// 标签条不许截字：给一条超长标签文案，窗口必须加宽到装得下整条，
    /// 且每颗按钮的实测宽 ≥ 文字宽 + 24。
    /// 变异点：把标签宽公式里的 `2 * TAB_PAD_DIP` 改小、或让页宽无视标签条 → 断言当场红。
    #[test]
    fn tab_strip_widths_fit_their_labels() {
        let mut probe = real_probe();
        // 坏的一侧：把「默认应用」那条标签撑到 300 DIP（远超正常文案）。
        for (id, width) in probe.captions.iter_mut() {
            if *id == TAB_DEFAULTS {
                *width = 300;
            }
        }
        let m = metrics_with(96, probe);
        for tab in TABS.iter().copied() {
            let layout = laid_out(tab, &m);
            let strip: i32 = (0..TABS.len()).map(|index| m.tab_w(index)).sum::<i32>()
                + TAB_GAP_DIP * (TABS.len() as i32 - 1);
            assert!(
                strip + 2 * PANE_PAD_DIP <= layout.width,
                "标签条要 {strip} DIP，窗口只有 {} DIP——标签会被截字，窗口该加宽",
                layout.width
            );
            for (index, button) in TAB_BUTTONS.iter().enumerate() {
                let (_, rect) = slot_of(&layout, *button);
                let text = m.probe.caption(*button);
                assert!(
                    rect[2] >= text + 2 * TAB_PAD_DIP,
                    "第 {index} 颗标签 {rect:?} 窄于「文字 {text} + 2×{TAB_PAD_DIP}」，会截字"
                );
                assert_eq!(rect[1], 0, "标签条没有钉在最上：y={}", rect[1]);
                assert_eq!(rect[3], TAB_STRIP_H_DIP, "标签条高度不是 {TAB_STRIP_H_DIP}");
            }
        }
    }

    /// 标签列按页实测：两页的标签文案长度差 > 60 DIP 时，两页的值列 x 必须不同。
    /// 变异点：把 `label_column_w` 换成写死的常数（上一轮的做法）→ 两页 x 相同，红。
    #[test]
    fn label_column_is_measured_per_tab() {
        let mut narrow = real_probe();
        for (id, width) in narrow.captions.iter_mut() {
            if *id == LANGUAGE_LABEL || *id == CONFIG_PATH_LABEL {
                *width = 40;
            }
        }
        let mut wide = real_probe();
        for (id, width) in wide.captions.iter_mut() {
            if *id == LANGUAGE_LABEL || *id == CONFIG_PATH_LABEL {
                *width = 200;
            }
        }
        let narrow = metrics_with(96, narrow);
        let wide = metrics_with(96, wide);
        let narrow_x = geometry_of(Tab::General, &narrow).field_x;
        let wide_x = geometry_of(Tab::General, &wide).field_x;
        assert!(
            wide_x - narrow_x >= 60,
            "常规页标签从 40 撑到 200 DIP，值列却只挪了 {} DIP：标签列没有按页实测",
            wide_x - narrow_x
        );
        // 没有标签的页不该空出一条竖线：浏览/默认应用两页的值列贴组框内侧。
        let m = metrics_at(96);
        for tab in [Tab::Browsing, Tab::Defaults] {
            assert_eq!(label_column_w(tab, &m), 0, "{tab:?} 没有标签，标签列该是 0");
            assert_eq!(
                geometry_of(tab, &m).field_x,
                PANE_PAD_DIP + GROUP_INSET_DIP,
                "{tab:?} 的值列没有贴到组框内侧"
            );
        }
        // 有标签的页受上下限约束。
        let clamped = {
            let mut probe = real_probe();
            for (id, width) in probe.captions.iter_mut() {
                if *id == LANGUAGE_LABEL {
                    *width = 900;
                }
            }
            metrics_with(96, probe)
        };
        assert_eq!(
            label_column_w(Tab::General, &clamped),
            LABEL_MAX_DIP,
            "标签列宽没夹到上限 {LABEL_MAX_DIP}"
        );
        assert_eq!(
            label_column_w(Tab::Interface, &metrics_at(96)),
            LABEL_MIN_DIP.max(metrics_at(96).probe.caption(THEME_LABEL)),
            "界面页标签列应按本页最宽标签实测（夹下限）"
        );
    }

    /// 取不到监视器时预算退回**绝对上限**，绝不退回屏幕全高。
    /// 变异点：把 `None` 那一支改成读 `SM_CYSCREEN`（或任何一个更大的数）→ 不再等于上限，红。
    #[test]
    fn work_area_fallback_never_uses_full_screen_height() {
        let fallback = budget_from_work_area(None, 96, (8, 39));
        assert_eq!(fallback.height, MAX_SHEET_H_DIP);
        assert_eq!(fallback.width, SHEET_MAX_W_DIP);
        // 上限本身要明显小于常见屏幕全高，否则「退回上限」与「退回全高」这两条路分不开。
        const {
            assert!(MAX_SHEET_H_DIP <= 720);
        }

        // 有工作区时也只会更小，且被上限夹住：给一个假想的 4K 屏，客户区预算仍是上限。
        let huge = budget_from_work_area(Some((3840, 2160)), 96, (8, 39));
        assert!(huge.height <= MAX_SHEET_H_DIP);
        assert!(huge.width <= SHEET_MAX_W_DIP);
        // 小屏（768 高）必须真的缩下去——这一条挡住「上限写死不看工作区」的写法。
        let small = budget_from_work_area(Some((1366, 768)), 96, (8, 39));
        assert!(
            small.height < MAX_SHEET_H_DIP,
            "768px 高的工作区还给到上限 {}，等于没看监视器",
            small.height
        );
        assert!(small.height > MIN_ROOM_DIP);
        // 工作区数值不可信（0 / 负）时退回上限，而不是一个装不下东西的缝。
        let broken = budget_from_work_area(Some((0, 0)), 96, (8, 39));
        assert_eq!(broken.height, MAX_SHEET_H_DIP);
        assert_eq!(broken.width, SHEET_MAX_W_DIP);
    }

    /// 棋盘预览必须复用 `src/checker.rs` 的常数，不许另写一套灰或另定一个格宽。
    /// 变异点：在绘制处把 `0x2e` 抄成别的值 → 这条与 `checker.rs` 的常量比对当场红。
    #[test]
    fn checker_preview_reuses_checker_constants() {
        // 绘制处用的两个灰值：由 `checker::byte_at` 在同一格坐标上给出（与预览块同一个出处）。
        let light = checker::byte_at(0.5, 0.5);
        let dark = checker::byte_at(32.5, 0.5);
        assert!(checker::is_light_at(0.5, 0.5) != checker::is_light_at(32.5, 0.5));
        let (light, dark) = if light == checker::CHECKER_LIGHT_BYTE {
            (light, dark)
        } else {
            (dark, light)
        };
        assert_eq!(light, checker::CHECKER_LIGHT_BYTE);
        assert_eq!(dark, checker::CHECKER_DARK_BYTE);
        // 预览块的尺寸由格宽推出来：4×2 格、每格 `CHECKER_CELL_SCREEN_PX` 物理像素。
        let m = metrics_at(96);
        assert_eq!(m.checker[0], CHECKER_COLS * CHECKER_CELL_SCREEN_PX as i32);
        assert_eq!(m.checker[1], CHECKER_ROWS * CHECKER_CELL_SCREEN_PX as i32);
        let layout = laid_out(Tab::Interface, &m);
        let (_, block) = slot_of(&layout, CHECKER_PREVIEW);
        assert_eq!(
            &block[2..],
            &m.checker[..],
            "预览块不是按格数 × 格宽排的：{block:?}"
        );
        // 相位判定必须走 `checker::is_light_at`（同一公式），不是在界面侧重写取模。
        // 原点那一格（首格中心）必须是**暗**格——画布也是这个相位，反过来就是预览在撒谎。
        assert!(!checker_preview_is_light(
            16.0,
            16.0,
            CHECKER_CELL_SCREEN_PX as i32
        ));
        assert!(checker_preview_is_light(
            48.0,
            16.0,
            CHECKER_CELL_SCREEN_PX as i32
        ));
    }

    /// 设置窗口自绘的文字（标签条、`ⓘ`、组框标题）与原生控件必须**同一个字体面**。
    /// 判据取这个窗口自己的 `WM_GETFONT`：那是 User32 按模板磅值与本窗口 DPI 放好的结果。
    /// 变异点：把自绘字体退回硬编码 `"Segoe UI"` → 面名不一致，红。
    #[test]
    fn message_font_face_matches_system_dialog_font() {
        let sheet = template();
        // SAFETY: 模板创建为隐藏窗口，无回调与 init 状态；本线程负责销毁。
        let dialog = unsafe { sheet.create_hidden(None, windows::Win32::Foundation::LPARAM(0)) }
            .expect("设置窗口模板应能建出隐藏实例");
        struct Guard(HWND);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: 当前测试线程创建并持有此窗口。
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
            }
        }
        let _guard = Guard(dialog);
        // SAFETY: 只读字体句柄与窗口 DPI。
        let (dialog_font, dpi) = unsafe {
            let font = HFONT(SendMessageW(dialog, WM_GETFONT, None, None).0 as *mut c_void);
            (font, GetDpiForWindow(dialog).max(96) as u32)
        };
        let set = FontSet::new(dpi);
        let dialog_face =
            font::face_name(&font::font_descriptor(dialog_font).expect("读对话框字体"));
        let strip_face =
            font::face_name(&font::font_descriptor(set.regular()).expect("读自绘字体"));
        let head_face =
            font::face_name(&font::font_descriptor(set.semibold()).expect("读半粗字体"));
        assert_eq!(
            strip_face, dialog_face,
            "标签条文字与对话框控件不同面：对话框 {dialog_face:?}，自绘 {strip_face:?}"
        );
        assert_eq!(
            head_face, dialog_face,
            "组框标题与正文不同面：{head_face:?} vs {dialog_face:?}"
        );
    }

    /// 排版一律用**实测**字宽，不用「表意字一格、其余半格」那种粗估。
    /// 判据分两半：(1) 同一串文案，粗估与实测差 > 8 DIP 时，槽位宽跟实测走；
    /// (2) 换成另一组实测数字，槽位宽必须跟着变（挡住「把常数当量出来的」写法）。
    #[test]
    fn measured_text_width_beats_estimate() {
        let text = "默认用原始像素 1:1";
        let set = FontSet::new(96);
        let measured = dip_up(font::text_width(set.regular(), text), 96);
        // 粗估那一档（`notice.rs::text_dip` 的口径：表意字一格、其余半格，每格按字号）。
        let estimated = {
            let units = text.chars().count() as i32;
            units * 12 / 2
        };
        assert!(measured > 0, "实测字宽量到 0，字体句柄可能无效");
        let gap = (measured - estimated).abs();
        assert!(
            gap > 8,
            "这条文案的实测({measured})与粗估({estimated})只差 {gap} DIP，测不出差别，换一句"
        );
        // (1)(2) 槽位宽跟着探针走：把探针改宽，勾选行的宽度必须同步变宽。
        let m = metrics_at(96);
        let before = slot_of(&laid_out(Tab::Browsing, &m), PREF_NATIVE).1[2];
        let mut wider = real_probe();
        for (id, width) in wider.captions.iter_mut() {
            if *id == PREF_NATIVE {
                *width = m.probe.caption(PREF_NATIVE) + 40;
            }
        }
        let after = slot_of(&laid_out(Tab::Browsing, &wider_probe(&wider)), PREF_NATIVE).1[2];
        assert!(
            after > before,
            "文案实测宽 +40 DIP，勾选行却还是 {before} → {after}：宽度没走实测"
        );
    }

    /// 探针替身的转发（`measured_text_width_beats_estimate` 用），避免把 `metrics_with` 写两遍。
    fn wider_probe(probe: &Probe) -> Metrics {
        metrics_with(96, probe.clone())
    }

    /// 「关于」页：系统版本取不到时那一行整行不显示，且页高跟着少一格（不许留空行）。
    #[test]
    fn about_page_hides_the_unreadable_system_line() {
        let m = metrics_at(96);
        let shown = laid_out(Tab::About, &m);
        let hidden = page_layout(Tab::About, &m, roomy(), &AboutFacts { build: None });
        assert!(slot_of(&shown, ABOUT_BUILD).1[3] > 0);
        for (id, _) in &hidden.slots {
            assert_ne!(*id, ABOUT_BUILD, "系统版本取不到，那一格仍然被排上了");
        }
        assert!(
            hidden.height < shown.height,
            "少一行却没让页高收缩：{} vs {}",
            hidden.height,
            shown.height
        );
    }

    // -------------------------------------------------------------------------
    // 组框改由父窗口自绘（实拍鬼影与黑块的修复判据；先写判据，再动代码）
    // -------------------------------------------------------------------------

    /// 当前页排到的**每一个**组框槽位都要进自绘清单，且组框号在真实窗口上取不到子窗口。
    ///
    /// 两条合起来才是这次修复的判据：
    /// - 只证「清单里有」——有人可能把 `BS_GROUPBOX` 窗口留着、又额外画一遍框（双线）；
    /// - 只证「窗口没了」——`relayout` 少写那一行赋值，窗口确实没组框了，但一个框也没画。
    ///
    /// 清单读的是 [`painted_group_frames`]——`relayout` 往 `session.group_frames` 里塞的就是
    /// 这一支函数的返回值，`WM_PAINT` 只认那份表。矩形必须与 DIP 槽位按 `sc` 一次换算对得上
    /// （同 `window_pixels_are_dip_scaled_exactly_once`，不许二次缩放）。
    /// 变异点：删掉 `relayout` 里那次赋值、把 `template()` 里任何一颗组框窗口加回来、
    /// 或让 `painted_group_frames` 漏掉某一组 → 当场红。
    #[test]
    fn group_frames_are_painted_by_the_parent() {
        // (1) 每一页、每一档 DPI：组框槽位与自绘清单一一对应。
        for dpi in [96, 144, 168, 192] {
            let m = metrics_at(dpi);
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                let slots: Vec<(u16, [i32; 4])> = layout
                    .slots
                    .iter()
                    .copied()
                    .filter(|(id, _)| is_group_box(*id))
                    .collect();
                assert!(
                    !slots.is_empty(),
                    "{tab:?} 一个组框槽位都没排——版式表被改空了"
                );
                let frames = painted_group_frames(&layout, dpi);
                assert_eq!(
                    frames.len(),
                    slots.len(),
                    "{tab:?}（dpi={dpi}）排了 {} 个组框槽位，自绘清单只有 {} 条",
                    slots.len(),
                    frames.len()
                );
                for (id, dip) in &slots {
                    let (_, px, title) = frames
                        .iter()
                        .find(|(frame_id, _, _)| frame_id == id)
                        .unwrap_or_else(|| {
                            panic!("{tab:?} 的组框 {id} 没进自绘清单，父窗口不会画它")
                        });
                    assert_eq!(
                        px,
                        &[
                            sc(dpi, dip[0]),
                            sc(dpi, dip[1]),
                            sc(dpi, dip[2]).max(1),
                            sc(dpi, dip[3]).max(1),
                        ],
                        "{tab:?} 的组框 {id} 像素矩形与 DIP 槽位 {dip:?} 对不上（dpi={dpi}）：\
                         换算不是「一次乘 dpi 除 96」"
                    );
                    // 只判「有字要画」。不拿 `group_title` 再比一遍文案：清单里的串本来就是它给的，
                    // 比第二次只是把两条读取之间的全局 locale 竞态（别的用例在切语言）引进来当假红。
                    assert!(
                        !title.trim().is_empty(),
                        "组框 {id} 的标题是空的：断线留了缺口却没字要画"
                    );
                }
                for (id, _, _) in &frames {
                    assert!(
                        is_group_box(*id),
                        "自绘清单里混进了非组框号 {id}——那张表只该装版式槽位"
                    );
                }
            }
        }
        // (2) 真实窗口：组框号一个都取不到子窗口。这是鬼影与黑块的根因所在——
        // `BS_GROUPBOX` 内部透明，配上 `WS_CLIPCHILDREN` 就把父窗口的铺底裁出一个没人画的洞。
        let (dialog, _guard) = template_dialog();
        for id in GROUP_IDS {
            assert!(
                control(dialog, *id).is_none(),
                "组框 {id} 又变回子窗口了：它内部不铺底，父窗口的铺底会被裁到框外，\
                 框内于是永远没人画（实拍：切页鬼影 + 组内纯黑矩形）"
            );
        }
        // 反向兜底：这个窗口确实建起了控件，否则上面那 13 条断言是空过的。
        for id in [
            LANGUAGE_COMBO,
            PREF_REMEMBER,
            ASSOC_LIST,
            TAB_GENERAL,
            ABOUT_NAME,
        ] {
            assert!(
                control(dialog, id).is_some(),
                "控件 {id} 在这个窗口里取不到——模板根本没建起来，上面的「取不到」判据就成了空判据"
            );
        }
        // (3) 落到真实一次落位：`relayout` 必须把当前页的组框**记进 Session**，换页要重算。
        // 上面 (1) 只证了那张表怎么算出来；少写 `session.group_frames = ..` 这一行，
        // `WM_PAINT` 就是一个框都不画——这一条专门拦它。
        let mut preferences = Preferences::default();
        let mut session = Session::new(dialog, &mut preferences);
        // 这条测试路径不跑 `initialize`，先按生产代码把 tooltip 建出来：
        // `relayout` 里的 `set_tooltip_width` 要给那个窗口发消息，句柄必须是真窗口。
        create_tooltip(dialog, &mut session);
        // 字体也要建：`relayout` 用半粗档量组标题，没有它就退回对话框字体（兜底档）。
        session.fonts = Some(FontSet::new(window_dpi(dialog) as u32));
        for tab in [Tab::General, Tab::About, Tab::General] {
            session.tab = tab;
            relayout(dialog, &mut session);
            let layout = laid_out(tab, &metrics_at(window_dpi(dialog)));
            let expected: Vec<u16> = layout
                .slots
                .iter()
                .filter(|(id, _)| is_group_box(*id))
                .map(|(id, _)| *id)
                .collect();
            let got: Vec<u16> = session.group_frames.iter().map(|(id, _, _)| *id).collect();
            assert_eq!(
                got, expected,
                "{tab:?} 落位之后 Session 的自绘清单是 {got:?}，版式排的是 {expected:?}"
            );
        }
        // 换页必须换清单：「关于」只有一个组，常规页有三个。
        session.tab = Tab::About;
        relayout(dialog, &mut session);
        let about: Vec<u16> = session.group_frames.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(
            about,
            vec![GROUP_SUPPORT],
            "切到「关于」页之后自绘清单还是 {about:?}——上一页的框会留在这一页上"
        );
    }

    /// 组框矩形覆盖的那片区域里，不许有任何「占着格子却不画底」的子窗口；同页可见子控件的
    /// 矩形也两两互不重叠。这一条是鬼影的**结构性**防线：
    /// 鬼影不是「画错了」，是「那块像素从头到尾没人画」——`WS_CLIPCHILDREN` 把父窗口的铺底
    /// 裁到子窗口之外，而透明内部的子窗口（上一轮的 `BS_GROUPBOX`）正好占着那片格子。
    ///
    /// 三段判据：
    /// 1. 真实窗口上没有任何一个组框号还是子窗口（占着铺底裁剪区的那一位已经不在），
    ///    而清单里每个**非组框**号都真的有窗口——两头都钉住，才不是一句「什么都查不到」；
    /// 2. 当前页真正会显示的子控件矩形两两不重叠（两颗窗口叠在一起时，谁都不替对方画底，
    ///    换页就会留下对方的像素——同一类缺陷的另一条来路）。落位把 DIP 表按 `sc` 一次换算成像素
    ///    （`relayout` 里逐格 `SetWindowPos`），单调缩放不改相交关系，所以这一条在 DIP 口径上判；
    /// 3. 版式排出的每个号都必须在册（本页控件表 / 标签条 / 页脚），不许出现「排了格子却没登记」。
    ///
    /// 下拉两颗排除：它们的槽位记的是**展开高度**（闭合时系统把窗口收回选择行那一档），口径同 [`DROPDOWNS`]。
    ///
    /// 变异点：把任何一颗组框改回 `BS_GROUPBOX` 子窗口 → 第 1 条红；让两颗控件排进同一格 → 第 2 条红。
    #[test]
    fn no_visible_child_overlaps_the_painted_background() {
        // 1) 结构：组框覆盖的那片区域里没有任何仍存活的（组框）子窗口；其余号都是真窗口。
        let (dialog, _guard) = template_dialog();
        for tab in TABS.iter().copied() {
            for id in tab_controls(tab) {
                let window = control(dialog, *id).is_some();
                if is_group_box(*id) {
                    assert!(
                        !window,
                        "{tab:?} 的组框 {id} 还占着一个子窗口：它内部透明，父窗口那次整块铺底\
                         被 `WS_CLIPCHILDREN` 裁到它外面，组内永远没人画（鬼影与黑块的根因）"
                    );
                } else {
                    assert!(
                        window,
                        "{tab:?} 的控件 {id} 在模板里没有对应窗口：它没被画出来，也没人藏它"
                    );
                }
            }
        }
        for build in PROBES {
            let m = metrics_with(168, build());
            for tab in TABS.iter().copied() {
                let layout = laid_out(tab, &m);
                // 3) 在册：版式排出的每一格都要有人认领。
                for (id, _) in layout.slots.iter() {
                    assert!(
                        tab_controls(tab).contains(id)
                            || TAB_BUTTONS.contains(id)
                            || footer_left(tab).contains(id)
                            || footer_right(tab).contains(id),
                        "{tab:?} 的版式排出了清单外的号 {id}"
                    );
                }
                // 2) 几何：当前页会显示的子控件互不重叠。
                let boxes: Vec<(u16, [i32; 4])> = layout
                    .slots
                    .iter()
                    .copied()
                    .filter(|(id, _)| !DROPDOWNS.contains(id) && !is_group_box(*id))
                    .collect();
                for (index, (left_id, left)) in boxes.iter().enumerate() {
                    for (right_id, right) in &boxes[index + 1..] {
                        let apart = left[0] + left[2] <= right[0]
                            || right[0] + right[2] <= left[0]
                            || left[1] + left[3] <= right[1]
                            || right[1] + right[3] <= left[1];
                        assert!(
                            apart,
                            "{tab:?}：子控件 {left_id} {left:?} 与 {right_id} {right:?} 压格——\
                             两颗窗口叠在同一块像素上，`WS_CLIPCHILDREN` 之下谁都不替对方画底"
                        );
                    }
                }
            }
        }
    }

    /// 组标题的缺口必须**严格宽于实测文字**（两侧各留 `GROUP_TITLE_GAP_DIP`），
    /// 并且随文案长短走。三条都是牙：
    /// - `gap > text_px`：把两侧空隙改成 0 时缺口正好等于字宽，框线压在字的收尾像素上——红；
    /// - 缺口宽随文字宽单调变宽：把缺口写成常数时长标题会被线穿过（实拍那条）——红；
    /// - 喂一格**比实测文字宽更窄**的区域：`group_frame_geometry` 必须直接拒绝（`None`），
    ///   由绘制侧跳过这一组，而不是把线画到字中间去。
    #[test]
    fn group_title_gap_is_wider_than_the_measured_text() {
        let frame = [18, 40, 600, 120];
        for dpi in [96, 144, 168, 192] {
            let mut previous_gap = 0;
            for text_px in [40, 120, 260] {
                let geom = group_frame_geometry(&frame, [text_px, 17], 1, dpi)
                    .unwrap_or_else(|| panic!("dpi={dpi}：文字宽 {text_px} 的标题应当画得下"));
                let gap = geom.gap.right - geom.gap.left;
                assert_eq!(
                    gap,
                    title_gap_px(text_px, dpi),
                    "dpi={dpi}：缺口宽不是「实测字宽 + 两侧空隙」算出来的"
                );
                assert!(
                    gap > text_px,
                    "dpi={dpi}：缺口 {gap} 不比实测文字宽 {text_px} 宽——框线会从字中间穿过"
                );
                assert!(
                    gap > previous_gap,
                    "文字从 {previous_gap} 撑到 {text_px}，缺口却没跟着变宽（{gap}）：\
                     缺口宽度被写成了常数"
                );
                previous_gap = gap;
                // 顶边两段都得停在文字矩形之外——它们就是「断线」本身。
                assert!(
                    geom.top_left.right <= geom.text.left,
                    "顶边左段画到了文字里：{:?} vs {:?}",
                    geom.top_left,
                    geom.text
                );
                assert!(
                    geom.top_right.left >= geom.gap.right,
                    "顶边右段从缺口里就开始了，会压住标题右半边"
                );
            }
            // 坏的一侧：这一格比「实测字宽 + 两侧空隙」还窄 → 必须拒画（None），不许硬把线拉过去。
            let tight = [18, 40, 60, 120];
            assert_eq!(
                group_frame_geometry(&tight, [120, 17], 1, dpi),
                None,
                "dpi={dpi}：60px 宽的一格容不下 120px 的标题，却仍然给出了框线几何"
            );
            // 没有标题（字体还没建好）时不留缺口，也不许因此拒绝画框。
            assert!(group_frame_geometry(&tight, [0, 0], 1, dpi).is_some());
        }
    }

    /// 三页（常规 / 界面 / 浏览习惯）的页脚右槽各有「恢复默认」，「默认应用」与「关于」两页没有。
    /// 判据分四层：范围↔按钮↔标签一一对应、按钮确实从 `footer_right` 那张表走、号落在本轮
    /// 新开的 230..239 段、以及**真实窗口**上这三颗确实建得出来且带当前语言的文案
    /// （幽灵号会让 `apply_tab` 一路 continue 而不报错）。
    /// 变异点：给「关于」页也加一颗（或把某一页的按钮从 footer_right 摘掉）→ 红。
    #[test]
    fn restore_button_exists_only_on_tabs_with_keys() {
        assert_eq!(
            RESTORE_BUTTONS.len(),
            RestoreScope::ALL.len(),
            "恢复范围与恢复按钮数量不等：多一个是假按钮，少一个是漏了一页"
        );
        let mut ids = Vec::new();
        for tab in TABS.iter().copied() {
            let buttons: Vec<u16> = RESTORE_BUTTONS
                .iter()
                .filter(|(_, _, page)| *page == tab)
                .map(|(id, _, _)| *id)
                .collect();
            let in_footer: Vec<u16> = footer_right(tab)
                .iter()
                .copied()
                .filter(|id| RESTORE_BUTTONS.iter().any(|entry| entry.0 == *id))
                .collect();
            ids.extend(buttons.iter().copied());
            match restore_scope_of(tab) {
                Some(scope) => {
                    assert_eq!(
                        buttons.len(),
                        1,
                        "{tab:?} 该恰好有一颗恢复按钮，实到 {} 颗",
                        buttons.len()
                    );
                    assert_eq!(
                        in_footer, buttons,
                        "{tab:?} 的恢复按钮没走 footer_right 那张表"
                    );
                    assert!(
                        tab_controls(tab).contains(&buttons[0]),
                        "{tab:?} 的恢复按钮不在这一页的控件表里，翻页时不会被藏掉"
                    );
                    assert!(
                        !scope.fields().is_empty(),
                        "{tab:?} 的恢复范围是空的——那颗按钮点了什么也不会恢复"
                    );
                    for id in &buttons {
                        assert!(
                            (230..240).contains(id),
                            "恢复按钮 {id} 不在本轮新开的 230..239 号段里"
                        );
                    }
                }
                None => {
                    assert!(
                        buttons.is_empty() && in_footer.is_empty(),
                        "{tab:?} 没有可恢复的持久键，却配了恢复按钮 {buttons:?}"
                    );
                }
            }
        }
        // 「默认应用」与「关于」两页：号都不许出现在它们的表里（宁缺不假）。
        for tab in [Tab::Defaults, Tab::About] {
            assert_eq!(restore_scope_of(tab), None, "{tab:?} 不该有恢复范围");
            for (id, _, _) in RESTORE_BUTTONS {
                assert!(
                    !footer_right(tab).contains(&id) && !tab_controls(tab).contains(&id),
                    "{tab:?} 混进了恢复按钮 {id}"
                );
            }
        }
        // 三颗号互不相同：撞号会让 `GetDlgItem` 只回第一个窗口，另两页的按钮成了幽灵。
        for (index, left) in ids.iter().enumerate() {
            for right in &ids[index + 1..] {
                assert_ne!(left, right, "两颗恢复按钮撞号 {left}");
            }
        }
        // 真实窗口：三颗都建得出来，文案是「恢复默认」（不是空标题的占位）。
        let (dialog, _guard) = template_dialog();
        for (id, _, tab) in RESTORE_BUTTONS {
            let Some(child) = control(dialog, id) else {
                panic!("{tab:?} 的恢复按钮 {id} 在模板里没有对应窗口");
            };
            assert_eq!(
                control_text(child),
                p(PageKey::SettingsRestoreDefaults),
                "{tab:?} 的恢复按钮文案与 PageKey::SettingsRestoreDefaults 不一致"
            );
            assert!(
                !restore_item_list(restore_scope_of(tab).expect("这三页都有恢复范围")).is_empty(),
                "{tab:?} 的确认框里一个字段都没列出来"
            );
        }
    }

    /// 「先确认再执行」里的那条否路：**答否既不落盘也不改内存**；取不到 TaskDialog 同样，
    /// 但必须带回一句可读原因。只有明确答「是」才走一次落盘。
    /// 确认结果做成入参（而不是在函数里弹框）正是为了让这三条出口能在没有窗口的情况下被钉住。
    /// 变异点：把 `Declined` 折进 `Confirmed` 那一支 → 落盘次数变 2、内存被改，当场红。
    #[test]
    fn confirm_declined_changes_nothing() {
        use crate::image::navigation::{SortKey, SortOrder};
        use std::cell::Cell;
        // 「改脏」的替身：每一项都故意不是默认值（`src/settings.rs` 的
        // `restore_scope_round_trips_through_the_file` 里同一组值）。
        let dirty = Preferences {
            remember_window: false,
            startup_view: crate::view_transform::ViewMode::NativePixels,
            nearest: true,
            confirm_recycle: true,
            sort: SortOrder {
                key: SortKey::Modified,
                reverse: true,
            },
            theme: ThemeMode::Dark,
            language: LanguageChoice::ZhCn,
            boundary: BoundaryMode::Wrap,
        };
        let writes = Cell::new(0usize);
        for answer in [RestoreAnswer::Confirmed, RestoreAnswer::Declined] {
            let mut preferences = dirty;
            let on_disk_before = dirty.encode();
            let effect = apply_restore(
                Ok(answer),
                &mut preferences,
                RestoreScope::General,
                |preferences, scope| {
                    writes.set(writes.get() + 1);
                    preferences.restore(scope)
                },
            );
            match answer {
                RestoreAnswer::Confirmed => {
                    assert_eq!(effect, RestoreEffect::Applied, "答是却被拦下：{effect:?}");
                    assert_eq!(preferences.language, LanguageChoice::System);
                    assert!(preferences.remember_window);
                    // 别的范围的键一个没动。
                    assert_eq!(preferences.theme, dirty.theme);
                    assert_eq!(preferences.sort, dirty.sort);
                }
                RestoreAnswer::Declined => {
                    assert_eq!(effect, RestoreEffect::Skipped);
                    assert_eq!(preferences, dirty, "用户答否，内存里的偏好却被改了");
                    assert_eq!(
                        preferences.encode(),
                        on_disk_before,
                        "用户答否，要写进 settings.ini 的那份字节却变了"
                    );
                }
            }
        }
        // 两次点击只该有一次落盘——而且是整页一次，不是逐字段各写一遍。
        assert_eq!(writes.get(), 1, "落盘次数不对，实到 {}", writes.get());

        // 确认框取不到：一次都不写、一个字段都不改，并且带回可读原因。
        let mut preferences = dirty;
        let effect = apply_restore(
            Err(anyhow::anyhow!("系统没能弹出确认框（0x80070008）")),
            &mut preferences,
            RestoreScope::Interface,
            |preferences, scope| {
                writes.set(writes.get() + 1);
                preferences.restore(scope)
            },
        );
        let RestoreEffect::Blocked(reason) = &effect else {
            panic!("取不到 TaskDialog 必须算失败，实到 {effect:?}");
        };
        assert!(
            !reason.trim().is_empty(),
            "错误信息是空的，用户无从知道为什么没恢复"
        );
        assert!(reason.contains('0'), "错误里没有系统给的原因：{reason}");
        assert_eq!(preferences, dirty, "取不到确认框却还是动了内存");
        assert_eq!(writes.get(), 1, "取不到确认框时一次盘都不该写");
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
