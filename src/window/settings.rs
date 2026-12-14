//! 纯原生 Windows 设置对话框：三个标签页（常规 / 默认应用 / 关于）。
//!
//! # 架构与取舍
//! - 全部使用 Windows 通用控件（comctl32 v6，由 `app.manifest` 启用）：顶栏为原生
//!   `SysTabControl32`，内部页面承载在启用 `EnableThemeDialogTexture(ETDT_ENABLETAB)` 的
//!   无边框子对话框 `page_host` 上，默认应用列表为两列 `SysListView32`（报表视图）。
//! - 不做深色模式或 `BS_OWNERDRAW` 贴皮：所有按钮、复选框、下拉框、分隔线与滚动条
//!   均由系统主题绘制，高对比度方案下由 Windows 自行接管。
//! - 改动即时写盘生效，无「确定 / 应用」按钮；Esc 或标题栏 ✕ 关闭，不回滚已保存的修改。
//!   写盘失败时按内存真值回写控件状态，并给出明确提示。
//! - 窗口高度按当前页内容自然伸缩，并受所在显示器工作区（`MonitorFromWindow` + `GetMonitorInfoW`）
//!   与绝对上限双重约束；紧工作区下先压缩默认应用列表，仍超出预算时为页面容器启用垂直滚动，
//!   保持顶栏与页脚按钮始终在工作区内。首次出现相对主窗口居中；切页时若新高度仍留在工作区内，
//!   则保持左上角不动（`SWP_NOMOVE`），否则自动平移回工作区内。
//!
//! # 线程归属与生命周期
//! 对话框及其全部子控件句柄归调用方 UI 线程独占，状态通过 `RefCell<Session>` 存放于栈帧上，
//! 任何模态子弹窗、外部进程调用或 `EndDialog` 都在释放 `RefCell` 借用之后执行，避免消息重入造成
//! 可变借用冲突。`FontSet` 随 `Session` 存活至 `DialogBoxIndirectParamW` 返回后释放，确保销毁
//! 期间无子控件持有悬挂字体句柄。默认应用归属查询在后台线程只读执行，经由带代次保护的
//! `ProbeMailbox` 投递 `WM_APP_PROBES_READY`，并辅以仅在查询期间开启的兜底轮询定时器防止
//! `PostMessageW` 失败后界面滞留。

use std::{
    cell::RefCell,
    ffi::c_void,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{
            COLOR_BTNFACE, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, DrawTextW,
            GetDC, GetMonitorInfoW, GetStockObject, GetSysColorBrush, HDC, HFONT, HGDIOBJ,
            HOLLOW_BRUSH, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                DrawThemeParentBackground, EM_SCROLLCARET, EM_SETSEL, ETDT_ENABLE,
                ETDT_USETABTEXTURE, EnableThemeDialogTexture, ICC_LISTVIEW_CLASSES,
                ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, IsAppThemed,
                LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS,
                LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNW, LVM_SETCOLUMNWIDTH,
                LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMTEXTW, LVS_EX_DOUBLEBUFFER,
                LVS_EX_FULLROWSELECT, LVS_NOSORTHEADER, LVS_REPORT, LVS_SHOWSELALWAYS,
                LVS_SINGLESEL, NMHDR, SetScrollInfo, TASKDIALOGCONFIG, TCIF_TEXT, TCITEMW,
                TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCM_SETITEMW,
                TCN_SELCHANGE, TDCBF_NO_BUTTON, TDCBF_YES_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
                TaskDialogIndirect, WC_LISTVIEWW, WC_TABCONTROLW,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::SetFocus,
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING,
                CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
                CreateDialogIndirectParamW, CreateWindowExW, DS_CONTROL, ES_AUTOHSCROLL,
                ES_READONLY, EndDialog, GWL_STYLE, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
                GetDlgItem, GetParent, GetWindowLongPtrW, GetWindowRect, HMENU, IDCANCEL, IDNO,
                IDYES, KillTimer, MB_ICONWARNING, MB_OK, MessageBoxW, PostMessageW, SB_BOTTOM,
                SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
                SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SW_HIDE, SW_SHOW, SW_SHOWNORMAL,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
                ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP,
                WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED,
                WM_GETTEXTLENGTH, WM_INITDIALOG, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NOTIFY,
                WM_SETFONT, WM_TIMER, WM_VSCROLL, WS_BORDER, WS_CHILD, WS_CLIPSIBLINGS,
                WS_EX_CONTROLPARENT, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use crate::{
    i18n::{self, LanguageChoice, Locale, TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    settings::{
        BoundaryMode, InfoFileDefault, PrefField, Preference, Preferences, RestoreScope,
        settings_path,
    },
    window::{
        associations::{self, AssociationProbe, ExplorerVerbConflict},
        dialog_template::DialogTemplate,
        font::{self, FontSet},
    },
};

const REPO_URL: &str = "https://github.com/pachi-qwq/pixstride";
const LICENSE_TEXT: &str = "MIT OR Apache-2.0";
const BUILD_TARGET: &str = env!("PIXSTRIDE_TARGET_TRIPLE");

/// 后台只读关联查询完成后投递给设置对话框的私有消息。
const WM_APP_PROBES_READY: u32 = WM_APP + 1;
/// 子页容器 `page_host` 把垂直滚动与滚轮事件转发回主设置对话框处理。
const WM_APP_PAGE_SCROLL: u32 = WM_APP + 2;
/// 后台查询期间的兜底轮询定时器（仅 `probing == true` 时运行，完成或销毁立即停止）。
const PROBE_POLL_TIMER: usize = 1;
const PROBE_POLL_INTERVAL_MS: u32 = 500;

const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// Winuser.h 静态控件样式常量（`Win32_System_SystemServices` 未在 Cargo.toml 开启，按原值定义）。
const SS_RIGHT: u32 = 0x0002;
const SS_ETCHEDHORZ: u32 = 0x0010;

/// 设置窗口关闭后需要同步到主窗口的影响。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SettingsOutcome {
    pub(crate) language_changed: bool,
    pub(crate) startup_view_changed: bool,
    pub(crate) nearest_changed: bool,
    pub(crate) info_file_default_changed: bool,
    /// 界面字体换了。主窗口要拿它重建画布反馈层与信息窗的字体（两者都是自绘文字）。
    pub(crate) ui_font_changed: bool,
    /// 用户点了「键盘和鼠标…」：先关闭设置窗，由主控接着打开键鼠窗避免两层模态。
    pub(crate) open_input_dialog: bool,
}

/// 打开同步模态设置对话框。
pub(crate) fn show(owner: HWND, preferences: &mut Preferences) -> Result<SettingsOutcome> {
    ensure_common_controls();
    let before = preferences.clone();
    let session = RefCell::new(Session::new(owner, preferences));
    let sheet = DialogTemplate::new(t(TextKey::SettingsTitle), 260, 200);
    // SAFETY: owner 属于当前 UI 线程；`session` 存活在当前栈帧直到模态调用完全结束，
    // 且仅由当前 UI 线程通过 `RefCell::try_borrow_mut` 访问。
    let result = unsafe {
        sheet.run(
            owner,
            Some(dialog_proc),
            LPARAM(std::ptr::from_ref(&session) as isize),
        )
    };
    let (
        open_input_dialog,
        language_changed,
        startup_view_changed,
        nearest_changed,
        info_file_default_changed,
        ui_font_changed,
    ) = {
        let state = session.borrow();
        (
            state.open_input_dialog,
            state.preferences.language != before.language,
            state.preferences.startup_view != before.startup_view,
            state.preferences.nearest != before.nearest,
            state.preferences.info_file_default != before.info_file_default,
            state.preferences.ui_font != before.ui_font,
        )
    };
    // 在此释放 Session 与其中的 FontSet：所有子控件早已在模态返回前销毁完毕。
    drop(session);
    // SAFETY: owner 仍归当前 UI 线程所有，关闭模态框后把键盘焦点还给主窗口。
    let _ = unsafe { SetFocus(Some(owner)) };
    result?;
    Ok(SettingsOutcome {
        language_changed,
        startup_view_changed,
        nearest_changed,
        info_file_default_changed,
        ui_font_changed,
        open_input_dialog,
    })
}

fn ensure_common_controls() {
    static INIT: OnceLock<()> = OnceLock::new();
    let _ = INIT.get_or_init(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES | ICC_LISTVIEW_CLASSES,
        };
        // SAFETY: icc 为栈上有效结构体，只注册本进程通用的 Tab 与 ListView 窗口类。
        let _ = unsafe { InitCommonControlsEx(&raw const icc) };
    });
}

// ---------------------------------------------------------------------------
// 标签页与控件 ID（分页严格隔离，互不重叠）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    General = 0,
    Defaults = 1,
    About = 2,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::General, Tab::Defaults, Tab::About];

    fn from_index(index: isize) -> Option<Self> {
        match index {
            0 => Some(Self::General),
            1 => Some(Self::Defaults),
            2 => Some(Self::About),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => p(PageKey::SettingsTabGeneral),
            Self::Defaults => t(TextKey::SettingsPageDefaults),
            Self::About => p(PageKey::SettingsTabAbout),
        }
    }
}

// 主对话框直接持有的外壳与页脚控件（100..=119）
const TAB_CONTROL: u16 = 100;
const BTN_INPUT_BINDINGS: u16 = 101;
const BTN_RESTORE_DEFAULTS: u16 = 102;
const BTN_OPEN_WINDOWS_DEFAULTS: u16 = 103;
const BTN_REFRESH_DEFAULTS: u16 = 104;
const BTN_OPEN_REPO: u16 = 105;
const BTN_OPEN_LICENSE: u16 = 106;

// 常规页控件（200..=229）
const LBL_LANGUAGE: u16 = 200;
const CMB_LANGUAGE: u16 = 201;
const LBL_BOUNDARY: u16 = 202;
const CMB_BOUNDARY: u16 = 203;
const LBL_INFO_FILE_DEFAULT: u16 = 214;
const CMB_INFO_FILE_DEFAULT: u16 = 215;
const LBL_UI_FONT: u16 = 216;
const CMB_UI_FONT: u16 = 217;
const SEP_GENERAL_1: u16 = 204;
const CHK_REMEMBER_WINDOW: u16 = 205;
const CHK_STARTUP_NATIVE: u16 = 206;
const CHK_DEFAULT_NEAREST: u16 = 207;
const CHK_CONFIRM_RECYCLE: u16 = 208;
const SEP_CONFIG: u16 = 210;
const LBL_CONFIG: u16 = 211;
const EDT_CONFIG_PATH: u16 = 212;
const BTN_CONFIG_OPEN_FOLDER: u16 = 213;

// 默认应用页控件（300..=319）
const LV_ASSOCIATIONS: u16 = 300;
const CHK_FILTER_OTHER: u16 = 301;
const LBL_ASSOC_STATUS: u16 = 302;
const LBL_DEFAULTS_GUIDE: u16 = 303;
const SEP_EXPLORER: u16 = 310;
const LBL_EXPLORER: u16 = 311;
const BTN_EXPLORER_ADD: u16 = 312;
const BTN_EXPLORER_REMOVE: u16 = 313;
const LBL_EXPLORER_STATUS: u16 = 314;

// 关于页控件（400..=419）
const LBL_ABOUT_NAME: u16 = 400;
const LBL_ABOUT_VERSION: u16 = 401;
const SEP_ABOUT: u16 = 402;
const LBL_ABOUT_LICENSE_KEY: u16 = 403;
const LBL_ABOUT_LICENSE_VAL: u16 = 404;
const LBL_ABOUT_ENV_KEY: u16 = 405;
const LBL_ABOUT_ENV_VAL: u16 = 406;

const GENERAL_CONTROLS: &[u16] = &[
    LBL_LANGUAGE,
    CMB_LANGUAGE,
    LBL_BOUNDARY,
    CMB_BOUNDARY,
    LBL_INFO_FILE_DEFAULT,
    CMB_INFO_FILE_DEFAULT,
    LBL_UI_FONT,
    CMB_UI_FONT,
    SEP_GENERAL_1,
    CHK_REMEMBER_WINDOW,
    CHK_STARTUP_NATIVE,
    CHK_DEFAULT_NEAREST,
    CHK_CONFIRM_RECYCLE,
    SEP_CONFIG,
    LBL_CONFIG,
    EDT_CONFIG_PATH,
    BTN_CONFIG_OPEN_FOLDER,
];

const DEFAULTS_CONTROLS: &[u16] = &[
    LBL_DEFAULTS_GUIDE,
    LV_ASSOCIATIONS,
    CHK_FILTER_OTHER,
    LBL_ASSOC_STATUS,
    SEP_EXPLORER,
    LBL_EXPLORER,
    BTN_EXPLORER_ADD,
    BTN_EXPLORER_REMOVE,
    LBL_EXPLORER_STATUS,
];

const ABOUT_CONTROLS: &[u16] = &[
    LBL_ABOUT_NAME,
    LBL_ABOUT_VERSION,
    SEP_ABOUT,
    LBL_ABOUT_LICENSE_KEY,
    LBL_ABOUT_LICENSE_VAL,
    LBL_ABOUT_ENV_KEY,
    LBL_ABOUT_ENV_VAL,
];

const FOOTER_GENERAL: &[u16] = &[BTN_INPUT_BINDINGS, BTN_RESTORE_DEFAULTS];
const FOOTER_DEFAULTS: &[u16] = &[BTN_OPEN_WINDOWS_DEFAULTS, BTN_REFRESH_DEFAULTS];
const FOOTER_ABOUT: &[u16] = &[BTN_OPEN_REPO, BTN_OPEN_LICENSE];

fn page_controls(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => GENERAL_CONTROLS,
        Tab::Defaults => DEFAULTS_CONTROLS,
        Tab::About => ABOUT_CONTROLS,
    }
}

fn footer_controls(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => FOOTER_GENERAL,
        Tab::Defaults => FOOTER_DEFAULTS,
        Tab::About => FOOTER_ABOUT,
    }
}

// ---------------------------------------------------------------------------
// 关联归属三态判定与友好名称清洗（纯函数，保留严格只读语义）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum OwnerState {
    Pixstride,
    Other {
        friendly: Option<String>,
        prog_id: Option<String>,
    },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AssociationRow {
    extension: &'static str,
    state: OwnerState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExplorerStatus {
    Added,
    Removed,
    BlockedByOther(&'static str),
    Failed(String),
}

fn explorer_status_text(status: &ExplorerStatus) -> String {
    match status {
        ExplorerStatus::Added => p(PageKey::SettingsExplorerAdded).to_owned(),
        ExplorerStatus::Removed => p(PageKey::SettingsExplorerRemoved).to_owned(),
        ExplorerStatus::BlockedByOther(ext) => {
            formatted(PageKey::SettingsExplorerBlockedExt, &[ext])
        }
        ExplorerStatus::Failed(detail) => formatted(PageKey::SettingsExplorerFailed, &[detail]),
    }
}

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

fn visible_rows(rows: &[AssociationRow], only_other_or_unknown: bool) -> Vec<&AssociationRow> {
    rows.iter()
        .filter(|row| !only_other_or_unknown || !matches!(row.state, OwnerState::Pixstride))
        .collect()
}

/// 清洗系统返回的原始 ProgID：屏蔽 `jpegfile`/`pngfile`/`AppX...` 等内部注册表标识，
/// 对 `VisualStudio.cur.14b6f2ee` 这类带哈希后缀的标识只取可读产品前缀。
fn friendly_prog_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('{')
        || trimmed.contains('\\')
        || trimmed.eq_ignore_ascii_case("unknown")
        || trimmed.eq_ignore_ascii_case("undecided")
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("appx") {
        return None;
    }
    if !trimmed.contains('.')
        && !trimmed.contains(' ')
        && lower.ends_with("file")
        && lower.len() > 4
        && lower.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    if let Some((prefix, _)) = trimmed.split_once('.') {
        let prefix = prefix.trim();
        let prefix_lower = prefix.to_ascii_lowercase();
        if prefix.is_empty()
            || prefix_lower.starts_with("appx")
            || matches!(
                prefix_lower.as_str(),
                "windows" | "microsoft" | "applications" | "systemfileassociations"
            )
        {
            return None;
        }
        return Some(prefix.to_owned());
    }
    Some(trimmed.to_owned())
}

fn owner_display_text(state: &OwnerState) -> String {
    match state {
        OwnerState::Pixstride => t(TextKey::SettingsAssociationUs).to_owned(),
        OwnerState::Unknown => t(TextKey::SettingsAssociationUnknown).to_owned(),
        OwnerState::Other { friendly, prog_id } => friendly
            .clone()
            .or_else(|| prog_id.as_deref().and_then(friendly_prog_id))
            .unwrap_or_else(|| t(TextKey::SettingsAssociationOther).to_owned()),
    }
}

fn environment_label(target_triple: &str, windows_build: Option<u32>) -> String {
    let arch = if target_triple.starts_with("x86_64-") {
        "x64"
    } else if target_triple.starts_with("aarch64-") {
        "ARM64"
    } else if target_triple.starts_with("i686-") {
        "x86"
    } else {
        target_triple
    };
    match windows_build {
        Some(number) => formatted(PageKey::SettingsAboutBuild, &[arch, &number.to_string()]),
        None => arch.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// 纯函数布局（DIP 单位，最后统一按 DPI 换算一次）
// ---------------------------------------------------------------------------

const OUTER_PAD: i32 = 10;
const TAB_HEADER_H: i32 = 26;
const PAGE_PAD: i32 = 14;
const SHEET_W: i32 = 452;
const MAX_SHEET_H: i32 = 640;
const MIN_CLIENT_H: i32 = 180;
const MIN_VIEWPORT_PAGE_H: i32 = 88;
const WORK_MARGIN: i32 = 20;
const ROW_H: i32 = 22;
const COMBO_H: i32 = 24;
const EDIT_H: i32 = 23;
const BTN_H: i32 = 24;
const BTN_PAD: i32 = 14;
const BTN_MIN_W: i32 = 80;
const BTN_GAP: i32 = 8;
const FOOTER_GAP: i32 = 8;
const LIST_IDEAL_H: i32 = 242;
const LIST_MIN_H: i32 = 110;
const COL_EXT_W: i32 = 84;
const COL_APP_MIN_W: i32 = 120;
const SCROLLBAR_RESERVE: i32 = 18;
const SEP_H: i32 = 2;
const BASE_INNER_W: i32 = SHEET_W - 2 * OUTER_PAD - 8 - 2 * PAGE_PAD;
const NARROW_INNER_W: i32 = BASE_INNER_W - SCROLLBAR_RESERVE;

type DipRect = (i32, i32, i32, i32);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layout {
    client_w: i32,
    client_h: i32,
    tab_rect: DipRect,
    page_rect: DipRect,
    /// 当前页内容的自然高度（DIP）；超过 `page_rect.3` 时开启垂直滚动。
    content_page_h: i32,
    /// 当前页是否需要垂直滚动条。
    page_scrollable: bool,
    /// `page_host` 内部各控件相对 `page_host` 左上角的 DIP 矩形（未滚动坐标）。
    page_slots: Vec<(u16, DipRect)>,
    /// 主对话框页脚按钮相对主对话框客户区左上角的 DIP 矩形。
    footer_slots: Vec<(u16, DipRect)>,
    list_clamped: bool,
}

#[derive(Clone, Copy, Debug)]
struct LayoutInputs {
    has_config_path: bool,
    has_explorer_status: bool,
    lang_label_w: i32,
    boundary_label_w: i32,
    info_file_label_w: i32,
    ui_font_label_w: i32,
    open_folder_w: i32,
    add_btn_w: i32,
    remove_btn_w: i32,
    about_key_w: i32,
    defaults_guide_h: i32,
    defaults_guide_narrow_h: i32,
    footer_left_w: i32,
    footer_left2_w: i32,
    footer_right_w: i32,
    line_h: i32,
}

fn sc(dpi: u32, dip: i32) -> i32 {
    let scale = dpi.max(96) as i32;
    (dip * scale + 48) / 96
}

fn unpip(px: i32, dpi: u32) -> i32 {
    px * 96 / dpi.max(96) as i32
}

fn unpip_up(px: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as i32;
    (px * 96 + scale - 1) / scale
}

/// 将显示器工作区高度折算成客户区最大 DIP 高度预算。
///
/// 仅在监视器查询失败或返回非正高度时回落绝对上限 `MAX_SHEET_H`；真实小工作区始终严格夹进
/// `[MIN_CLIENT_H, MAX_SHEET_H]`，绝不把紧工作区放大回 640 DIP 导致窗口越界。
fn client_height_budget(work_h_px: Option<i32>, nonclient_h_px: i32, dpi: u32) -> i32 {
    let Some(work_h_px) = work_h_px.filter(|&height| height > 0) else {
        return MAX_SHEET_H;
    };
    let available = unpip((work_h_px - nonclient_h_px).max(0), dpi) - WORK_MARGIN;
    available.clamp(MIN_CLIENT_H, MAX_SHEET_H)
}

/// 切页或内容高度变化时，尽量保留当前左上角；若新尺寸会超出工作区，则平移回工作区内。
fn clamp_window_position(
    current: RECT,
    win_w: i32,
    win_h: i32,
    work: Option<RECT>,
) -> (i32, i32, bool) {
    let mut x = current.left;
    let mut y = current.top;
    if let Some(rc) = work {
        let max_x = (rc.right - win_w).max(rc.left);
        let max_y = (rc.bottom - win_h).max(rc.top);
        x = x.clamp(rc.left, max_x);
        y = y.clamp(rc.top, max_y);
    }
    let moved = x != current.left || y != current.top;
    (x, y, moved)
}

fn layout_page_slots(
    tab: Tab,
    inputs: LayoutInputs,
    inner_w: i32,
    budget_h: i32,
    chrome_h: i32,
) -> (Vec<(u16, DipRect)>, i32, bool) {
    let line_h = inputs.line_h.max(16);
    let mut page_slots: Vec<(u16, DipRect)> = Vec::new();
    let mut list_clamped = false;

    let content_h = match tab {
        Tab::General => {
            let mut y = PAGE_PAD;
            let label_w = inputs
                .lang_label_w
                .max(inputs.boundary_label_w)
                .max(inputs.info_file_label_w)
                .max(inputs.ui_font_label_w)
                .clamp(72, 152);
            let combo_x = PAGE_PAD + label_w + 10;
            let combo_w = (inner_w - label_w - 10).max(160);

            page_slots.push((
                LBL_LANGUAGE,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_LANGUAGE, (combo_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 8;

            page_slots.push((
                LBL_BOUNDARY,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_BOUNDARY, (combo_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 8;

            page_slots.push((
                LBL_INFO_FILE_DEFAULT,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_INFO_FILE_DEFAULT, (combo_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 8;

            page_slots.push((
                LBL_UI_FONT,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_UI_FONT, (combo_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 12;

            page_slots.push((SEP_GENERAL_1, (PAGE_PAD, y, inner_w, SEP_H)));
            y += SEP_H + 10;

            for id in [
                CHK_REMEMBER_WINDOW,
                CHK_STARTUP_NATIVE,
                CHK_DEFAULT_NEAREST,
                CHK_CONFIRM_RECYCLE,
            ] {
                page_slots.push((id, (PAGE_PAD, y, inner_w, ROW_H)));
                y += ROW_H + 4;
            }

            if inputs.has_config_path {
                y += 8;
                page_slots.push((SEP_CONFIG, (PAGE_PAD, y, inner_w, SEP_H)));
                y += SEP_H + 10;

                page_slots.push((LBL_CONFIG, (PAGE_PAD, y, inner_w, line_h)));
                y += line_h + 6;

                let btn_w = inputs.open_folder_w.clamp(BTN_MIN_W, 160);
                let edit_w = (inner_w - btn_w - BTN_GAP).max(140);
                let edit_y = y + (BTN_H - EDIT_H) / 2;
                page_slots.push((EDT_CONFIG_PATH, (PAGE_PAD, edit_y, edit_w, EDIT_H)));
                page_slots.push((
                    BTN_CONFIG_OPEN_FOLDER,
                    (PAGE_PAD + edit_w + BTN_GAP, y, btn_w, BTN_H),
                ));
                y += BTN_H;
            }
            y + PAGE_PAD
        }
        Tab::Defaults => {
            let guide_h = if inner_w < BASE_INNER_W {
                inputs.defaults_guide_narrow_h
            } else {
                inputs.defaults_guide_h
            }
            .max(line_h);
            let status_h = if inputs.has_explorer_status {
                line_h * 2 + 6
            } else {
                0
            };
            let explorer_block_h = SEP_H + 10 + line_h + 6 + BTN_H + status_h;
            let fixed_inside_page =
                PAGE_PAD + guide_h + 8 + 8 + ROW_H + 10 + explorer_block_h + PAGE_PAD;
            let max_list_h = (budget_h - chrome_h - fixed_inside_page).max(LIST_MIN_H);
            let list_h = if LIST_IDEAL_H > max_list_h {
                list_clamped = true;
                max_list_h
            } else {
                LIST_IDEAL_H
            };

            let mut y = PAGE_PAD;
            page_slots.push((LBL_DEFAULTS_GUIDE, (PAGE_PAD, y, inner_w, guide_h)));
            y += guide_h + 8;

            page_slots.push((LV_ASSOCIATIONS, (PAGE_PAD, y, inner_w, list_h)));
            y += list_h + 8;

            let filter_w = (inner_w / 2).clamp(150, 210);
            let status_x = PAGE_PAD + filter_w + 8;
            let status_w = (inner_w - filter_w - 8).max(90);
            page_slots.push((CHK_FILTER_OTHER, (PAGE_PAD, y, filter_w, ROW_H)));
            page_slots.push((
                LBL_ASSOC_STATUS,
                (status_x, y + (ROW_H - line_h) / 2, status_w, line_h),
            ));
            y += ROW_H + 10;

            page_slots.push((SEP_EXPLORER, (PAGE_PAD, y, inner_w, SEP_H)));
            y += SEP_H + 10;

            page_slots.push((LBL_EXPLORER, (PAGE_PAD, y, inner_w, line_h)));
            y += line_h + 6;

            let add_w = inputs.add_btn_w.max(BTN_MIN_W);
            let rem_w = inputs.remove_btn_w.max(BTN_MIN_W);
            page_slots.push((BTN_EXPLORER_ADD, (PAGE_PAD, y, add_w, BTN_H)));
            page_slots.push((
                BTN_EXPLORER_REMOVE,
                (PAGE_PAD + add_w + BTN_GAP, y, rem_w, BTN_H),
            ));
            y += BTN_H;
            if inputs.has_explorer_status {
                y += 6;
                page_slots.push((LBL_EXPLORER_STATUS, (PAGE_PAD, y, inner_w, line_h * 2)));
                y += line_h * 2;
            }
            y + PAGE_PAD
        }
        Tab::About => {
            let mut y = PAGE_PAD + 2;
            page_slots.push((LBL_ABOUT_NAME, (PAGE_PAD, y, inner_w, line_h + 2)));
            y += line_h + 6;
            page_slots.push((LBL_ABOUT_VERSION, (PAGE_PAD, y, inner_w, line_h)));
            y += line_h + 12;

            page_slots.push((SEP_ABOUT, (PAGE_PAD, y, inner_w, SEP_H)));
            y += SEP_H + 12;

            let key_w = inputs.about_key_w.clamp(60, 124);
            let val_x = PAGE_PAD + key_w + 12;
            let val_w = (inner_w - key_w - 12).max(160);
            page_slots.push((LBL_ABOUT_LICENSE_KEY, (PAGE_PAD, y, key_w, line_h)));
            page_slots.push((LBL_ABOUT_LICENSE_VAL, (val_x, y, val_w, line_h)));
            y += line_h + 8;
            page_slots.push((LBL_ABOUT_ENV_KEY, (PAGE_PAD, y, key_w, line_h)));
            page_slots.push((LBL_ABOUT_ENV_VAL, (val_x, y, val_w, line_h)));
            y += line_h;
            y + PAGE_PAD + 2
        }
    };

    (page_slots, content_h, list_clamped)
}

fn layout_tab(tab: Tab, inputs: LayoutInputs, budget_h: i32) -> Layout {
    let client_w = SHEET_W;
    let tab_w = client_w - 2 * OUTER_PAD;
    let page_x = OUTER_PAD + 4;
    let page_y = OUTER_PAD + TAB_HEADER_H + 2;
    let page_w = tab_w - 8;
    let base_inner_w = page_w - 2 * PAGE_PAD;
    let chrome_h = page_y + 4 + FOOTER_GAP + BTN_H + OUTER_PAD;
    let max_viewport_page_h = (budget_h - chrome_h).max(MIN_VIEWPORT_PAGE_H);

    let (mut page_slots, mut content_page_h, mut list_clamped) =
        layout_page_slots(tab, inputs, base_inner_w, budget_h, chrome_h);
    let page_scrollable = content_page_h > max_viewport_page_h;
    if page_scrollable {
        // 留出垂直滚动条宽度重新排版，避免右侧控件被滚动条遮挡。
        let narrow_inner_w = (base_inner_w - SCROLLBAR_RESERVE).max(200);
        let reflowed = layout_page_slots(tab, inputs, narrow_inner_w, budget_h, chrome_h);
        page_slots = reflowed.0;
        content_page_h = reflowed.1;
        list_clamped = reflowed.2;
    }

    let viewport_page_h = if page_scrollable {
        max_viewport_page_h
    } else {
        content_page_h
    };
    let tab_h = TAB_HEADER_H + 2 + viewport_page_h + 4;
    let footer_y = OUTER_PAD + tab_h + FOOTER_GAP;
    let client_h = footer_y + BTN_H + OUTER_PAD;

    let mut footer_slots: Vec<(u16, DipRect)> = Vec::new();
    match tab {
        Tab::General => {
            let left_w = inputs.footer_left_w.max(BTN_MIN_W);
            let right_w = inputs.footer_right_w.max(BTN_MIN_W);
            footer_slots.push((BTN_INPUT_BINDINGS, (OUTER_PAD, footer_y, left_w, BTN_H)));
            footer_slots.push((
                BTN_RESTORE_DEFAULTS,
                (client_w - OUTER_PAD - right_w, footer_y, right_w, BTN_H),
            ));
        }
        Tab::Defaults => {
            let left_w = inputs.footer_left_w.max(BTN_MIN_W);
            let right_w = inputs.footer_right_w.max(BTN_MIN_W);
            footer_slots.push((
                BTN_OPEN_WINDOWS_DEFAULTS,
                (OUTER_PAD, footer_y, left_w, BTN_H),
            ));
            footer_slots.push((
                BTN_REFRESH_DEFAULTS,
                (client_w - OUTER_PAD - right_w, footer_y, right_w, BTN_H),
            ));
        }
        Tab::About => {
            let w1 = inputs.footer_left_w.max(BTN_MIN_W);
            let w2 = inputs.footer_left2_w.max(BTN_MIN_W);
            footer_slots.push((BTN_OPEN_REPO, (OUTER_PAD, footer_y, w1, BTN_H)));
            footer_slots.push((
                BTN_OPEN_LICENSE,
                (OUTER_PAD + w1 + BTN_GAP, footer_y, w2, BTN_H),
            ));
        }
    }

    Layout {
        client_w,
        client_h,
        tab_rect: (OUTER_PAD, OUTER_PAD, tab_w, tab_h),
        page_rect: (page_x, page_y, page_w, viewport_page_h),
        content_page_h,
        page_scrollable,
        page_slots,
        footer_slots,
        list_clamped,
    }
}

// ---------------------------------------------------------------------------
// 后台关联查询信箱（代次有序 + 销毁与投递互斥，杜绝 TOCTOU 与乱序覆盖）
// ---------------------------------------------------------------------------

struct ProbeMailboxState {
    /// 目标对话框句柄原始值；`None` 表示对话框已进入销毁，禁止再存储结果或投递消息。
    target: Option<isize>,
    /// 尚未被 UI 线程消费的最新结果；低代次迟到结果绝不覆盖高代次结果。
    latest: Option<(u64, Vec<AssociationProbe>)>,
    /// 最近一次投递 `PostMessageW` 失败标记。
    post_failed: bool,
}

struct ProbeMailbox {
    state: Mutex<ProbeMailboxState>,
}

impl ProbeMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(ProbeMailboxState {
                target: None,
                latest: None,
                post_failed: false,
            }),
        }
    }

    fn attach(&self, dialog: HWND) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.target = (!dialog.is_invalid()).then_some(dialog.0 as isize);
    }

    fn detach(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.target = None;
        guard.latest = None;
    }

    /// 后台线程在持锁区间内完成代次比较、结果写入与非阻塞消息投递，消除 `WM_DESTROY` 竞态窗口。
    fn deliver(
        &self,
        generation: u64,
        probes: Vec<AssociationProbe>,
        post: impl FnOnce(HWND) -> bool,
    ) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(raw_target) = guard.target else {
            return false;
        };
        let keep = match &guard.latest {
            Some((existing, _)) => generation >= *existing,
            None => true,
        };
        if !keep {
            return false;
        }
        guard.latest = Some((generation, probes));
        let posted = post(HWND(raw_target as *mut c_void));
        guard.post_failed = !posted;
        posted
    }

    fn take_latest(&self) -> Option<(u64, Vec<AssociationProbe>)> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.post_failed = false;
        guard.latest.take()
    }
}

// ---------------------------------------------------------------------------
// 会话状态与 Win32 实现
// ---------------------------------------------------------------------------

struct Session<'a> {
    owner: HWND,
    preferences: &'a mut Preferences,
    tab: Tab,
    page_host: HWND,
    tab_hwnd: HWND,
    fonts: Option<FontSet>,
    dpi: u32,
    locale: Locale,
    /// `fonts` 是按哪个面名建出来的。`rebuild_fonts` 的重建判据必须把它算进来——
    /// 只比 dpi 与 locale 的话，换字体而语言没变会被判成「不用重建」，界面继续用旧面。
    face: Option<String>,
    /// 本机字体族枚举结果，开框时取一次。「界面字体」下拉每回同步控件都要用，
    /// 而枚举得遍历整张系统字体表，不能放进那条高频路径。
    font_families: Vec<String>,
    positioned: bool,
    open_input_dialog: bool,
    config_path: Option<String>,
    windows_build: Option<u32>,
    rows: Vec<AssociationRow>,
    probing: bool,
    probe_failed: bool,
    only_other_or_unknown: bool,
    explorer_status: Option<ExplorerStatus>,
    probe_generation: u64,
    mailbox: Arc<ProbeMailbox>,
    /// `page_host` 垂直滚动偏移（物理像素）与可滚动上限（0 表示当前页无需滚动）。
    page_scroll_y: i32,
    page_scroll_max: i32,
    page_viewport_h: i32,
    /// 当前页各子控件未滚动时的物理坐标矩形 `(id, x, y, w, actual_h)`。
    page_slot_rects_px: Vec<(u16, i32, i32, i32, i32)>,
}

impl<'a> Session<'a> {
    fn new(owner: HWND, preferences: &'a mut Preferences) -> Self {
        Self {
            owner,
            preferences,
            tab: Tab::General,
            page_host: HWND::default(),
            tab_hwnd: HWND::default(),
            fonts: None,
            dpi: 96,
            locale: i18n::current_locale(),
            face: font::ui_face(),
            font_families: font::installed_ui_faces(),
            positioned: false,
            open_input_dialog: false,
            config_path: settings_path(),
            windows_build: associations::windows_build(),
            rows: unknown_rows(),
            probing: false,
            probe_failed: false,
            only_other_or_unknown: false,
            explorer_status: None,
            probe_generation: 0,
            mailbox: Arc::new(ProbeMailbox::new()),
            page_scroll_y: 0,
            page_scroll_max: 0,
            page_viewport_h: 0,
            page_slot_rects_px: Vec::new(),
        }
    }
}

/// 需要在释放 `RefCell<Session>` 借用后再执行的动作（嵌套模态弹窗、外部打开、退出对话框）。
enum DeferredAction {
    None,
    EndDialog(isize),
    OpenShell(String),
    OpenWindowsDefaults,
    ShowWarning(String),
    ConfirmRestore,
    ExplorerAdd,
    ExplorerRemove,
}

fn with_session<R>(dialog: HWND, action: impl FnOnce(&mut Session<'_>) -> R) -> Option<R> {
    // SAFETY: GWLP_USERDATA 仅由本对话框 WM_INITDIALOG 写入并在 WM_NCDESTROY 清零；
    // 槽位指向 `show` 栈帧上的 `RefCell<Session>`，单线程访问。
    let raw = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *const RefCell<Session<'_>>;
    if raw.is_null() {
        return None;
    }
    // SAFETY: 模态期间 `show` 栈帧保持存活；`try_borrow_mut` 阻断消息重入造成的重复可变借用。
    let cell = unsafe { &*raw };
    let Ok(mut guard) = cell.try_borrow_mut() else {
        return None;
    };
    Some(action(&mut guard))
}

unsafe extern "system" fn page_host_proc(
    page: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // 启用 Tab 主题纹理，使子控件在 SysTabControl32 页面上与系统主题完全一致。
            // SAFETY: page 是刚创建的子对话框句柄，属于当前 UI 线程。
            let _ = unsafe { EnableThemeDialogTexture(page, ETDT_ENABLE | ETDT_USETABTEXTURE) };
            1
        }
        WM_CTLCOLORSTATIC => {
            let child = HWND(lparam.0 as *mut c_void);
            // SAFETY: `WM_CTLCOLORSTATIC` 的 lparam 为当前绘制的子控件句柄，只在本消息处理期间有效。
            let is_guide =
                lparam.0 != 0 && unsafe { GetDlgCtrlID(child) } == i32::from(LBL_DEFAULTS_GUIDE);
            if !is_guide {
                return 0;
            }
            let dc = HDC(wparam.0 as *mut c_void);
            // SAFETY: IsAppThemed 仅查询本进程是否启用视觉样式，无副作用。
            let themed = unsafe { IsAppThemed() }.as_bool();
            // SAFETY: dc 与 child 均来自本条 WM_CTLCOLORSTATIC 参数，仅在本次回调内有效。
            // 启用 Tab 纹理时先用 DrawThemeParentBackground 铺平标签纸面底纹并返回空心画刷，
            // 避免 COLOR_BTNFACE 在白底标签页上盖出灰块，也避免文本重绘或切语言时残留旧字影；
            // 未启用视觉样式或绘制失败时退回系统 COLOR_BTNFACE 画刷。
            unsafe {
                if themed && DrawThemeParentBackground(child, dc, None).is_ok() {
                    let _ = SetTextColor(dc, font::secondary_text_color(true));
                    let _ = SetBkMode(dc, TRANSPARENT);
                    return GetStockObject(HOLLOW_BRUSH).0 as isize;
                }
                let _ = SetTextColor(dc, font::secondary_text_color(false));
                let _ = SetBkMode(dc, TRANSPARENT);
                GetSysColorBrush(COLOR_BTNFACE).0 as isize
            }
        }
        WM_COMMAND => {
            // SAFETY: GetParent 只读本子对话框父句柄，SendMessageW 在同一线程内分发。
            if let Ok(parent) = unsafe { GetParent(page) } {
                if !parent.is_invalid() {
                    let _ = unsafe { SendMessageW(parent, WM_COMMAND, Some(wparam), Some(lparam)) };
                    return 1;
                }
            }
            0
        }
        WM_VSCROLL => {
            // SAFETY: 同步转发垂直滚动请求给主设置对话框处理。
            if let Ok(parent) = unsafe { GetParent(page) } {
                if !parent.is_invalid() {
                    let _ = unsafe {
                        SendMessageW(parent, WM_APP_PAGE_SCROLL, Some(wparam), Some(LPARAM(0)))
                    };
                    return 1;
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            // SAFETY: 同步转发滚轮滚动请求给主设置对话框处理。
            if let Ok(parent) = unsafe { GetParent(page) } {
                if !parent.is_invalid() {
                    let handled = unsafe {
                        SendMessageW(parent, WM_APP_PAGE_SCROLL, Some(wparam), Some(LPARAM(1)))
                    }
                    .0;
                    if handled != 0 {
                        return 1;
                    }
                }
            }
            0
        }
        _ => 0,
    }
}

fn create_page_host(owner: HWND) -> Result<HWND> {
    // SAFETY: 读取当前进程模块句柄。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    let style = WS_CHILD.0 | WS_VISIBLE.0 | DS_CONTROL as u32;
    let ex_style = WS_EX_CONTROLPARENT.0;
    // DIALOGEX 空无边框子对话框模板（13 个 u16 字 + 3 个 NUL 结束串：菜单、类、标题）。
    let words: [u16; 16] = [
        1,
        0xffff,
        0,
        0,
        ex_style as u16,
        (ex_style >> 16) as u16,
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        0,
        10,
        10,
        0,
        0,
        0,
    ];
    let aligned: Vec<u32> = words
        .chunks(2)
        .map(|chunk| u32::from(chunk[0]) | (u32::from(chunk[1]) << 16))
        .collect();
    // SAFETY: aligned 按 DWORD 对齐且在同步 CreateDialogIndirectParamW 调用期间有效；owner 归当前 UI 线程。
    let host = unsafe {
        CreateDialogIndirectParamW(
            Some(windows::Win32::Foundation::HINSTANCE(module.0)),
            aligned.as_ptr().cast(),
            Some(owner),
            Some(page_host_proc),
            LPARAM(0),
        )
    }
    .context("创建设置子页容器失败")?;
    Ok(host)
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // SAFETY: lparam 为 `show` 栈上 `RefCell<Session>` 的指针。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            let init_failed = with_session(dialog, |session| {
                session.mailbox.attach(dialog);
                if let Err(error) = init_dialog(dialog, session) {
                    eprintln!("初始化设置窗口失败：{error:#}");
                    true
                } else {
                    false
                }
            })
            .unwrap_or(true);
            if init_failed {
                // SAFETY: 此时已释放 RefCell 借用；初始化失败直接结束模态对话框。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_NOTIFY => {
            if lparam.0 == 0 {
                return 0;
            }
            // SAFETY: 非空 lparam 在 WM_NOTIFY 期间指向系统提供的 NMHDR。
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == usize::from(TAB_CONTROL) && header.code == TCN_SELCHANGE {
                with_session(dialog, |session| {
                    // SAFETY: tab_hwnd 为本对话框创建的 SysTabControl32。
                    let selected =
                        unsafe { SendMessageW(session.tab_hwnd, TCM_GETCURSEL, None, None) }.0;
                    if let Some(next) = Tab::from_index(selected) {
                        if next != session.tab {
                            session.tab = next;
                            session.page_scroll_y = 0;
                            apply_tab(dialog, session);
                            if next == Tab::Defaults && !session.probing {
                                start_probe(dialog, session);
                            }
                        }
                    }
                });
                return 1;
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == IDCANCEL.0 as u16 && code == BN_CLICKED {
                // SAFETY: 无借用持有；结束本线程创建的模态对话框。
                let _ = unsafe { EndDialog(dialog, 0) };
                return 1;
            }
            let (handled, deferred) =
                with_session(dialog, |session| handle_command(dialog, session, id, code))
                    .unwrap_or((false, DeferredAction::None));
            execute_deferred(dialog, deferred);
            isize::from(handled)
        }
        WM_CLOSE => {
            // SAFETY: 无借用持有；标题栏关闭按钮直接结束模态对话框。
            let _ = unsafe { EndDialog(dialog, 0) };
            1
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            if active {
                with_session(dialog, |session| {
                    if session.tab == Tab::Defaults && !session.probing {
                        start_probe(dialog, session);
                    }
                });
            }
            0
        }
        WM_DPICHANGED => {
            with_session(dialog, |session| {
                rebuild_fonts(dialog, session, false);
                relayout(dialog, session);
            });
            1
        }
        WM_APP_PROBES_READY => {
            with_session(dialog, |session| {
                consume_probes(dialog, session);
            });
            1
        }
        WM_TIMER if wparam.0 == PROBE_POLL_TIMER => {
            with_session(dialog, |session| {
                if session.probing {
                    consume_probes(dialog, session);
                } else {
                    stop_probe_timer(dialog);
                }
            });
            1
        }
        WM_APP_PAGE_SCROLL => with_session(dialog, |session| {
            handle_page_scroll(session, wparam, lparam)
        })
        .unwrap_or(0),
        WM_DESTROY => {
            stop_probe_timer(dialog);
            with_session(dialog, |session| {
                session.mailbox.detach();
                // 先让全部子控件摘回系统默认字体，保留 Session::fonts 到 show() 结束再删除，
                // 杜绝父窗销毁早于子控件销毁时的悬挂字体句柄。
                detach_all_fonts(dialog, session);
            });
            0
        }
        WM_NCDESTROY => {
            // SAFETY: 所有子控件已完成销毁，此时清零槽位避免极晚期消息再解引用。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            0
        }
        _ => 0,
    }
}

fn execute_deferred(dialog: HWND, action: DeferredAction) {
    match action {
        DeferredAction::None => {}
        DeferredAction::EndDialog(code) => {
            // SAFETY: RefCell 借用已释放；结束本线程的模态对话框。
            let _ = unsafe { EndDialog(dialog, code) };
        }
        DeferredAction::OpenShell(target) => {
            if !shell_open(dialog, &target) {
                let message = formatted(PageKey::SettingsOpenFailed, &[&target]);
                show_warning(dialog, &message);
            }
        }
        DeferredAction::OpenWindowsDefaults => {
            if let Err(error) = associations::open_settings(dialog) {
                let message = formatted(PageKey::SettingsOpenFailed, &[&format!("{error:#}")]);
                show_warning(dialog, &message);
            }
        }
        DeferredAction::ShowWarning(message) => {
            show_warning(dialog, &message);
        }
        DeferredAction::ConfirmRestore => {
            handle_restore_defaults(dialog);
        }
        DeferredAction::ExplorerAdd => {
            let status = match associations::add_explorer_verb() {
                Ok(()) => ExplorerStatus::Added,
                Err(error) => classify_explorer_error(&error),
            };
            with_session(dialog, |session| {
                session.explorer_status = Some(status.clone());
                set_text(
                    session.page_host,
                    LBL_EXPLORER_STATUS,
                    &explorer_status_text(&status),
                );
                apply_tab(dialog, session);
            });
        }
        DeferredAction::ExplorerRemove => {
            let status = match associations::remove_explorer_verb() {
                Ok(()) => ExplorerStatus::Removed,
                Err(error) => classify_explorer_error(&error),
            };
            with_session(dialog, |session| {
                session.explorer_status = Some(status.clone());
                set_text(
                    session.page_host,
                    LBL_EXPLORER_STATUS,
                    &explorer_status_text(&status),
                );
                apply_tab(dialog, session);
            });
        }
    }
}

fn classify_explorer_error(error: &anyhow::Error) -> ExplorerStatus {
    if let Some(conflict) = error.downcast_ref::<ExplorerVerbConflict>() {
        ExplorerStatus::BlockedByOther(conflict.extension)
    } else {
        ExplorerStatus::Failed(format!("{error:#}"))
    }
}

fn init_dialog(dialog: HWND, session: &mut Session<'_>) -> Result<()> {
    // 同步一次磁盘上的 boundary，防止其它入口刚改过偏好。
    let on_disk = Preferences::load().boundary;
    if session.preferences.boundary != on_disk {
        session.preferences.boundary = on_disk;
    }

    // SAFETY: 读取当前进程模块句柄。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    let instance = windows::Win32::Foundation::HINSTANCE(module.0);

    // 1. 原生 SysTabControl32
    // SAFETY: dialog 属于当前 UI 线程，WC_TABCONTROLW 为已注册的通用控件类。
    let tab_hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            WC_TABCONTROLW,
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_CLIPSIBLINGS.0),
            0,
            0,
            100,
            100,
            Some(dialog),
            Some(HMENU(usize::from(TAB_CONTROL) as *mut c_void)),
            Some(instance),
            None,
        )
    }
    .context("创建设置标签页控件失败")?;
    session.tab_hwnd = tab_hwnd;
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let mut label = wide(tab.label());
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: PWSTR(label.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: label 活到同步 SendMessageW 返回，tab_hwnd 归当前 UI 线程所有。
        let _ = unsafe {
            SendMessageW(
                tab_hwnd,
                TCM_INSERTITEMW,
                Some(WPARAM(index)),
                Some(LPARAM((&raw const item) as isize)),
            )
        };
    }

    // 2. 启用 Tab 纹理的页面子容器
    let page_host = create_page_host(dialog)?;
    session.page_host = page_host;

    // 3. 页脚按钮（直接建在主对话框原生底面上）
    for (id, text) in [
        (BTN_INPUT_BINDINGS, t(TextKey::SettingsInputButton)),
        (BTN_RESTORE_DEFAULTS, p(PageKey::SettingsRestoreDefaults)),
        (
            BTN_OPEN_WINDOWS_DEFAULTS,
            p(PageKey::SettingsConfirmInWindows),
        ),
        (BTN_REFRESH_DEFAULTS, t(TextKey::SettingsAssociationRefresh)),
        (BTN_OPEN_REPO, p(PageKey::SettingsAboutOpenRepo)),
        (BTN_OPEN_LICENSE, p(PageKey::SettingsAboutOpenLicense)),
    ] {
        create_control(
            dialog,
            instance,
            w!("BUTTON"),
            id,
            text,
            WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            WINDOW_EX_STYLE::default(),
        )?;
    }

    // 4. 常规页控件（两列表单 + 细分隔线，无嵌套组框）
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_LANGUAGE,
        p(PageKey::SettingsDisplayLanguage),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_LANGUAGE,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_BOUNDARY,
        p(PageKey::SettingsGroupBoundary),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_BOUNDARY,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_INFO_FILE_DEFAULT,
        p(PageKey::SettingsInfoFileDefault),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_INFO_FILE_DEFAULT,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_UI_FONT,
        p(PageKey::SettingsUiFont),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    // 界面字体下拉的条目是运行期枚举本机字体填的（populate_ui_font_combo），这里只建空控件。
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_UI_FONT,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        SEP_GENERAL_1,
        "",
        WS_CHILD.0 | SS_ETCHEDHORZ,
        WINDOW_EX_STYLE::default(),
    )?;
    for (id, text) in [
        (CHK_REMEMBER_WINDOW, t(TextKey::SettingsRememberWindow)),
        (CHK_STARTUP_NATIVE, t(TextKey::SettingsStartupNative)),
        (CHK_DEFAULT_NEAREST, t(TextKey::SettingsDefaultNearest)),
        (CHK_CONFIRM_RECYCLE, t(TextKey::SettingsConfirmRecycle)),
    ] {
        create_control(
            page_host,
            instance,
            w!("BUTTON"),
            id,
            text,
            WS_CHILD.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            WINDOW_EX_STYLE::default(),
        )?;
    }
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        SEP_CONFIG,
        "",
        WS_CHILD.0 | SS_ETCHEDHORZ,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CONFIG,
        p(PageKey::SettingsConfigShortLabel),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("EDIT"),
        EDT_CONFIG_PATH,
        session.config_path.as_deref().unwrap_or(""),
        WS_CHILD.0 | WS_TABSTOP.0 | WS_BORDER.0 | (ES_READONLY | ES_AUTOHSCROLL) as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        BTN_CONFIG_OPEN_FOLDER,
        p(PageKey::SettingsOpenFolderShort),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        WINDOW_EX_STYLE::default(),
    )?;

    // 5. 默认应用页控件（顶部操作指引 + 两列原生 ListView + 单行计数 + 紧凑右键入口区）
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_DEFAULTS_GUIDE,
        p(PageKey::DefaultsGuide),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    let lv = create_control(
        page_host,
        instance,
        WC_LISTVIEWW,
        LV_ASSOCIATIONS,
        "",
        WS_CHILD.0
            | WS_TABSTOP.0
            | WS_BORDER.0
            | WS_VSCROLL.0
            | LVS_REPORT
            | LVS_SINGLESEL
            | LVS_NOSORTHEADER
            | LVS_SHOWSELALWAYS,
        WINDOW_EX_STYLE::default(),
    )?;
    // SAFETY: lv 为刚创建的 SysListView32 控件句柄。
    let _ = unsafe {
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as usize,
            )),
            Some(LPARAM(
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
            )),
        )
    };
    insert_lv_column(lv, 0, p(PageKey::SettingsColumnFormat), COL_EXT_W);
    insert_lv_column(lv, 1, p(PageKey::SettingsColumnApp), 280);

    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        CHK_FILTER_OTHER,
        p(PageKey::SettingsFilterOther),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_ASSOC_STATUS,
        "",
        WS_CHILD.0 | SS_RIGHT,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        SEP_EXPLORER,
        "",
        WS_CHILD.0 | SS_ETCHEDHORZ,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_EXPLORER,
        t(TextKey::SettingsExplorerEntry),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        BTN_EXPLORER_ADD,
        t(TextKey::SettingsExplorerAdd),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        BTN_EXPLORER_REMOVE,
        t(TextKey::SettingsExplorerRemove),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_EXPLORER_STATUS,
        "",
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;

    // 6. 关于页控件（精简两栏信息，去除与页脚重复的纯文本 URL 行）
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_ABOUT_NAME,
        "Pixstride",
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_ABOUT_VERSION,
        "",
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        SEP_ABOUT,
        "",
        WS_CHILD.0 | SS_ETCHEDHORZ,
        WINDOW_EX_STYLE::default(),
    )?;
    for id in [
        LBL_ABOUT_LICENSE_KEY,
        LBL_ABOUT_LICENSE_VAL,
        LBL_ABOUT_ENV_KEY,
        LBL_ABOUT_ENV_VAL,
    ] {
        create_control(
            page_host,
            instance,
            w!("STATIC"),
            id,
            "",
            WS_CHILD.0,
            WINDOW_EX_STYLE::default(),
        )?;
    }

    rebuild_fonts(dialog, session, true);
    sync_preference_controls(session);
    refresh_about_texts(session);
    populate_associations_list(session);
    apply_tab(dialog, session);
    start_probe(dialog, session);
    Ok(())
}

fn create_control(
    parent: HWND,
    instance: windows::Win32::Foundation::HINSTANCE,
    class: PCWSTR,
    id: u16,
    text: &str,
    style: u32,
    ex_style: WINDOW_EX_STYLE,
) -> Result<HWND> {
    let label = WideString::new(text);
    // SAFETY: class 为静态宽串，label 活到同步 CreateWindowExW 返回，parent 属于当前 UI 线程。
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            label.pcwstr(),
            WINDOW_STYLE(style),
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(usize::from(id) as *mut c_void)),
            Some(instance),
            None,
        )
    }
    .with_context(|| format!("创建设置控件 {id} 失败"))
}

fn rebuild_fonts(dialog: HWND, session: &mut Session<'_>, force: bool) {
    // SAFETY: dialog 属于当前 UI 线程，仅查询窗口 DPI。
    let dpi = unsafe { GetDpiForWindow(dialog) }.max(96);
    let locale = i18n::current_locale();
    let face = font::ui_face();
    if !force
        && session.fonts.is_some()
        && session.dpi == dpi
        && session.locale == locale
        && session.face == face
    {
        return;
    }
    session.dpi = dpi;
    session.locale = locale;
    session.face = face;
    // 先创建新字体并逐一挂到全部控件上，最后再替换旧 FontSet，避免控件短暂持有已删字体句柄。
    let set = FontSet::new(dpi);
    let regular = set.regular();
    let semibold = set.semibold();
    set_font(session.tab_hwnd, regular);
    for id in FOOTER_GENERAL
        .iter()
        .chain(FOOTER_DEFAULTS)
        .chain(FOOTER_ABOUT)
    {
        if let Some(hwnd) = dlg_item(dialog, *id) {
            set_font(hwnd, regular);
        }
    }
    for id in GENERAL_CONTROLS
        .iter()
        .chain(DEFAULTS_CONTROLS)
        .chain(ABOUT_CONTROLS)
    {
        if let Some(hwnd) = dlg_item(session.page_host, *id) {
            let font = if *id == LBL_ABOUT_NAME {
                semibold
            } else {
                regular
            };
            set_font(hwnd, font);
        }
    }
    // WM_SETFONT 会重置 EDIT 控件的左右边距，挂完新字体后立即按当前 DPI 重新套用 6 DIP 内边距。
    if let Some(edit) = dlg_item(session.page_host, EDT_CONFIG_PATH) {
        font::apply_edit_padding(edit, session.dpi as i32, false);
    }
    session.fonts = Some(set);
}

fn detach_all_fonts(dialog: HWND, session: &Session<'_>) {
    let reset = |hwnd: HWND| {
        if !hwnd.is_invalid() {
            // SAFETY: 传 0 将控件切回系统默认字体，保证后续删除 FontSet 不悬挂。
            let _ = unsafe { SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(0)), Some(LPARAM(0))) };
        }
    };
    reset(session.tab_hwnd);
    for id in FOOTER_GENERAL
        .iter()
        .chain(FOOTER_DEFAULTS)
        .chain(FOOTER_ABOUT)
    {
        if let Some(hwnd) = dlg_item(dialog, *id) {
            reset(hwnd);
        }
    }
    for id in GENERAL_CONTROLS
        .iter()
        .chain(DEFAULTS_CONTROLS)
        .chain(ABOUT_CONTROLS)
    {
        if let Some(hwnd) = dlg_item(session.page_host, *id) {
            reset(hwnd);
        }
    }
}

fn set_font(hwnd: HWND, font: HFONT) {
    if hwnd.is_invalid() || font.is_invalid() {
        return;
    }
    // SAFETY: font 由 Session::fonts 持有，直到整个模态对话框关闭后才释放。
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

fn measure_dip(session: &Session<'_>, text: &str) -> i32 {
    let Some(fonts) = session.fonts.as_ref() else {
        return (text.chars().count() as i32) * 8;
    };
    let px = font::text_width(fonts.regular(), text);
    if px <= 0 {
        (text.chars().count() as i32) * 8
    } else {
        unpip_up(px, session.dpi)
    }
}

fn button_dip(session: &Session<'_>, text: &str) -> i32 {
    (measure_dip(session, text) + 2 * BTN_PAD).max(BTN_MIN_W)
}

/// 按真实字体和指定 DIP 宽度测量折行文本占用的 DIP 高度，保证中英文指引都不被裁切。
fn wrapped_text_dip(font: HFONT, dpi: u32, text: &str, width_dip: i32, line_h: i32) -> i32 {
    let fallback = line_h * 2 + 6;
    if font.is_invalid() {
        return fallback;
    }
    if text.is_empty() {
        return line_h;
    }
    let width_px = sc(dpi, width_dip).max(1);
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width_px,
        bottom: 0,
    };
    // SAFETY: GetDC(None) 仅用于只读排版测量，同作用域内 ReleaseDC 归还；
    // font 由调用方持有且选入后立即还原；units 与 rect 均为局部缓冲区。
    let height_px = unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return fallback;
        }
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let _ = DrawTextW(
            dc,
            &mut units,
            &mut rect,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(dc, previous);
        ReleaseDC(None, dc);
        rect.bottom.max(0)
    };
    if height_px <= 0 {
        fallback
    } else {
        // 留出 2 DIP 底部余量，防止末行字符下伸部在整数 DPI 取整后贴底。
        (unpip_up(height_px, dpi) + 2).max(line_h)
    }
}

fn measure_wrapped_dip(session: &Session<'_>, text: &str, width_dip: i32, line_h: i32) -> i32 {
    match session.fonts.as_ref() {
        Some(fonts) => wrapped_text_dip(fonts.regular(), session.dpi, text, width_dip, line_h),
        None => line_h * 2 + 6,
    }
}

fn layout_inputs(session: &Session<'_>) -> LayoutInputs {
    let line_h = session
        .fonts
        .as_ref()
        .map(|fonts| unpip_up(font::line_height(fonts.regular()), session.dpi))
        .filter(|value| *value > 0)
        .unwrap_or(16);
    let (footer_left_w, footer_left2_w, footer_right_w) = match session.tab {
        Tab::General => (
            button_dip(session, t(TextKey::SettingsInputButton)),
            0,
            button_dip(session, p(PageKey::SettingsRestoreDefaults)),
        ),
        Tab::Defaults => (
            button_dip(session, p(PageKey::SettingsConfirmInWindows)),
            0,
            button_dip(session, t(TextKey::SettingsAssociationRefresh)),
        ),
        Tab::About => (
            button_dip(session, p(PageKey::SettingsAboutOpenRepo)),
            button_dip(session, p(PageKey::SettingsAboutOpenLicense)),
            0,
        ),
    };
    let about_key_w = measure_dip(session, p(PageKey::SettingsAboutLicense))
        .max(measure_dip(session, p(PageKey::SettingsAboutEnvironment)));
    let guide_text = p(PageKey::DefaultsGuide);
    let defaults_guide_h = measure_wrapped_dip(session, guide_text, BASE_INNER_W, line_h);
    let defaults_guide_narrow_h = measure_wrapped_dip(session, guide_text, NARROW_INNER_W, line_h);
    LayoutInputs {
        has_config_path: session.config_path.is_some(),
        has_explorer_status: session.explorer_status.is_some(),
        lang_label_w: measure_dip(session, p(PageKey::SettingsDisplayLanguage)),
        boundary_label_w: measure_dip(session, p(PageKey::SettingsGroupBoundary)),
        info_file_label_w: measure_dip(session, p(PageKey::SettingsInfoFileDefault)),
        ui_font_label_w: measure_dip(session, p(PageKey::SettingsUiFont)),
        open_folder_w: button_dip(session, p(PageKey::SettingsOpenFolderShort)),
        add_btn_w: button_dip(session, t(TextKey::SettingsExplorerAdd)),
        remove_btn_w: button_dip(session, t(TextKey::SettingsExplorerRemove)),
        about_key_w,
        defaults_guide_h,
        defaults_guide_narrow_h,
        footer_left_w,
        footer_left2_w,
        footer_right_w,
        line_h,
    }
}

fn work_area_for(dialog: HWND, owner: HWND) -> Option<RECT> {
    let target = if !dialog.is_invalid() { dialog } else { owner };
    // SAFETY: MonitorFromWindow 与 GetMonitorInfoW 仅查询监视器工作区几何。
    let monitor = unsafe { MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `cbSize` 已按 `MONITORINFO` 大小填好，`monitor` 来自上一行，系统仅在调用期间写 `info`。
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        Some(info.rcWork)
    } else {
        None
    }
}

fn nonclient_delta(dialog: HWND) -> (i32, i32) {
    let mut outer = RECT::default();
    let mut inner = RECT::default();
    // SAFETY: dialog 属于当前 UI 线程，两个 RECT 在栈上可写。
    if unsafe { GetWindowRect(dialog, &mut outer) }.is_ok()
        && unsafe { GetClientRect(dialog, &mut inner) }.is_ok()
    {
        let dw = (outer.right - outer.left) - (inner.right - inner.left);
        let dh = (outer.bottom - outer.top) - (inner.bottom - inner.top);
        (dw.max(0), dh.max(0))
    } else {
        (16, 40)
    }
}

fn apply_tab(dialog: HWND, session: &mut Session<'_>) {
    // SAFETY: tab_hwnd 为本对话框持有的 SysTabControl32。
    let _ = unsafe {
        SendMessageW(
            session.tab_hwnd,
            TCM_SETCURSEL,
            Some(WPARAM(session.tab as usize)),
            None,
        )
    };
    let active_page = page_controls(session.tab);
    for id in GENERAL_CONTROLS
        .iter()
        .chain(DEFAULTS_CONTROLS)
        .chain(ABOUT_CONTROLS)
    {
        let visible = active_page.contains(id)
            && match *id {
                SEP_CONFIG | LBL_CONFIG | EDT_CONFIG_PATH | BTN_CONFIG_OPEN_FOLDER => {
                    session.config_path.is_some()
                }
                LBL_EXPLORER_STATUS => session.explorer_status.is_some(),
                _ => true,
            };
        show_control(session.page_host, *id, visible);
    }
    let active_footer = footer_controls(session.tab);
    for id in FOOTER_GENERAL
        .iter()
        .chain(FOOTER_DEFAULTS)
        .chain(FOOTER_ABOUT)
    {
        show_control(dialog, *id, active_footer.contains(id));
    }
    relayout(dialog, session);
}

fn relayout(dialog: HWND, session: &mut Session<'_>) {
    let dpi = session.dpi.max(96);
    let (nc_w, nc_h) = nonclient_delta(dialog);
    let work = work_area_for(dialog, session.owner);
    let budget_h = client_height_budget(work.map(|rc| rc.bottom - rc.top), nc_h, dpi);
    let layout = layout_tab(session.tab, layout_inputs(session), budget_h);

    let win_w = sc(dpi, layout.client_w) + nc_w;
    let win_h = sc(dpi, layout.client_h) + nc_h;
    if !session.positioned {
        let (x, y) = centered_position(session.owner, work, win_w, win_h);
        // SAFETY: 首次展示按主窗口居中并夹进工作区，不改变 Z 序。
        let _ = unsafe { SetWindowPos(dialog, None, x, y, win_w, win_h, SWP_NOZORDER) };
        session.positioned = true;
    } else {
        let mut current = RECT::default();
        // SAFETY: dialog 归当前 UI 线程所有，current 在栈上可写。
        let has_rect = unsafe { GetWindowRect(dialog, &mut current) }.is_ok();
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if has_rect {
            let (x, y, moved) = clamp_window_position(current, win_w, win_h, work);
            if moved {
                // SAFETY: 新高度超出当前工作区，平移窗口回到工作区内。
                let _ = unsafe { SetWindowPos(dialog, None, x, y, win_w, win_h, flags) };
            } else {
                // SAFETY: 仍在工作区内，保持左上角不动避免窗口跳动。
                let _ =
                    unsafe { SetWindowPos(dialog, None, 0, 0, win_w, win_h, flags | SWP_NOMOVE) };
            }
        } else {
            // SAFETY: 取不到原位置时只更新尺寸。
            let _ = unsafe { SetWindowPos(dialog, None, 0, 0, win_w, win_h, flags | SWP_NOMOVE) };
        }
    }

    let (tx, ty, tw, th) = layout.tab_rect;
    move_hwnd(
        session.tab_hwnd,
        sc(dpi, tx),
        sc(dpi, ty),
        sc(dpi, tw),
        sc(dpi, th),
    );

    // 用 TCM_ADJUSTRECT 让系统给出 SysTabControl32 精确内部纸面矩形，严丝合缝贴合页面容器。
    let mut tab_inner = RECT {
        left: sc(dpi, tx),
        top: sc(dpi, ty),
        right: sc(dpi, tx + tw),
        bottom: sc(dpi, ty + th),
    };
    // SAFETY: TCM_ADJUSTRECT(FALSE) 将外框 RECT 原地收窄成内部显示区 RECT。
    let _ = unsafe {
        SendMessageW(
            session.tab_hwnd,
            TCM_ADJUSTRECT,
            Some(WPARAM(0)),
            Some(LPARAM((&raw mut tab_inner) as isize)),
        )
    };
    let page_x = tab_inner.left;
    let page_y = tab_inner.top;
    let page_w = (tab_inner.right - tab_inner.left).max(10);
    let page_h = (tab_inner.bottom - tab_inner.top).max(10);
    move_hwnd(session.page_host, page_x, page_y, page_w, page_h);

    let content_h_px = sc(dpi, layout.content_page_h);
    let max_scroll = (content_h_px - page_h).max(0);
    session.page_viewport_h = page_h;
    session.page_scroll_max = max_scroll;
    session.page_scroll_y = session.page_scroll_y.clamp(0, max_scroll);
    sync_page_scrollbar(
        session.page_host,
        content_h_px,
        page_h,
        session.page_scroll_y,
    );

    session.page_slot_rects_px.clear();
    for (id, (x, y, w, h)) in &layout.page_slots {
        // 下拉框高度在 Win32 中包含展开列表区域，给足 180 DIP 防止下拉列表被裁。
        // 界面字体那一条例外：本机字体族是几百条量级（本机实测 387 族），180 DIP 只能
        // 露七八行，挑字体变成滚动酷刑；给 320 DIP，超出工作区时由系统自行夹取。
        let actual_h = if *id == CMB_UI_FONT {
            sc(dpi, 320)
        } else if *id == CMB_LANGUAGE || *id == CMB_BOUNDARY || *id == CMB_INFO_FILE_DEFAULT {
            sc(dpi, 180)
        } else {
            sc(dpi, *h)
        };
        session
            .page_slot_rects_px
            .push((*id, sc(dpi, *x), sc(dpi, *y), sc(dpi, *w), actual_h));
    }
    apply_page_scroll_positions(session);

    for (id, (x, y, w, h)) in &layout.footer_slots {
        if let Some(hwnd) = dlg_item(dialog, *id) {
            move_hwnd(hwnd, sc(dpi, *x), sc(dpi, *y), sc(dpi, *w), sc(dpi, *h));
        }
    }

    if session.tab == Tab::General && session.config_path.is_some() {
        // 首次建框时控件仅 10px 宽，EM_SETMARGINS 会被 Win32 夹回 0；摆完最终宽度后再补一次内边距，
        // 随后再滚动到路径末尾，保证左右各有 6 DIP 留白且 `...\Pixstride\settings.ini` 可见。
        if let Some(edit) = dlg_item(session.page_host, EDT_CONFIG_PATH) {
            font::apply_edit_padding(edit, dpi as i32, false);
        }
        scroll_config_path_to_tail(session.page_host);
    }
    if session.tab == Tab::Defaults {
        resize_lv_columns(session.page_host, dpi);
    }

    // SAFETY: 重绘对话框与子页，避免切页或滚动后残留旧边线。
    let _ = unsafe { InvalidateRect(Some(session.page_host), None, true) };
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

fn sync_page_scrollbar(page_host: HWND, content_h_px: i32, viewport_h_px: i32, pos: i32) {
    let need_scroll = content_h_px > viewport_h_px;
    // SAFETY: page_host 为当前线程持有的子对话框，读写其 WS_VSCROLL 样式位。
    let style = unsafe { GetWindowLongPtrW(page_host, GWL_STYLE) } as u32;
    let has_scroll = (style & WS_VSCROLL.0) != 0;
    if need_scroll != has_scroll {
        let next = if need_scroll {
            style | WS_VSCROLL.0
        } else {
            style & !WS_VSCROLL.0
        };
        // SAFETY: 同上；SWP_FRAMECHANGED 通知非客户区刷新滚动条显示状态。
        unsafe {
            SetWindowLongPtrW(page_host, GWL_STYLE, next as isize);
            let _ = SetWindowPos(
                page_host,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    if need_scroll {
        let info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            nMin: 0,
            nMax: (content_h_px - 1).max(0),
            nPage: viewport_h_px.max(1) as u32,
            nPos: pos,
            nTrackPos: pos,
        };
        // SAFETY: page_host 归当前 UI 线程所有，info 为栈上有效结构。
        unsafe {
            SetScrollInfo(page_host, SB_VERT, &raw const info, true);
        }
    }
}

fn apply_page_scroll_positions(session: &Session<'_>) {
    let offset = session.page_scroll_y;
    for &(id, x, y, w, h) in &session.page_slot_rects_px {
        if let Some(hwnd) = dlg_item(session.page_host, id) {
            move_hwnd(hwnd, x, y - offset, w, h);
        }
    }
}

fn handle_page_scroll(session: &mut Session<'_>, wparam: WPARAM, lparam: LPARAM) -> isize {
    if session.page_scroll_max <= 0 {
        return 0;
    }
    let line_step = sc(session.dpi, 24).max(12);
    let page_step = (session.page_viewport_h - line_step).max(line_step);
    let next = if lparam.0 == 1 {
        let delta = ((wparam.0 >> 16) as u16) as i16;
        if delta == 0 {
            return 0;
        }
        let notches = -(i32::from(delta) / 120);
        let step = if notches == 0 {
            if delta > 0 { -line_step } else { line_step }
        } else {
            notches * line_step * 2
        };
        session.page_scroll_y + step
    } else {
        let code = (wparam.0 & 0xFFFF) as u32;
        let track = ((wparam.0 >> 16) & 0xFFFF) as i32;
        match code {
            c if c == SB_LINEUP.0 as u32 => session.page_scroll_y - line_step,
            c if c == SB_LINEDOWN.0 as u32 => session.page_scroll_y + line_step,
            c if c == SB_PAGEUP.0 as u32 => session.page_scroll_y - page_step,
            c if c == SB_PAGEDOWN.0 as u32 => session.page_scroll_y + page_step,
            c if c == SB_THUMBTRACK.0 as u32 || c == SB_THUMBPOSITION.0 as u32 => track,
            c if c == SB_TOP.0 as u32 => 0,
            c if c == SB_BOTTOM.0 as u32 => session.page_scroll_max,
            _ => return 0,
        }
    }
    .clamp(0, session.page_scroll_max);

    if next != session.page_scroll_y {
        session.page_scroll_y = next;
        let content_h = session.page_viewport_h + session.page_scroll_max;
        sync_page_scrollbar(
            session.page_host,
            content_h,
            session.page_viewport_h,
            session.page_scroll_y,
        );
        apply_page_scroll_positions(session);
        // SAFETY: page_host 归当前 UI 线程所有，重绘消除滚动残影。
        let _ = unsafe { InvalidateRect(Some(session.page_host), None, true) };
    }
    1
}

fn dlg_item(parent: HWND, id: u16) -> Option<HWND> {
    if parent.is_invalid() {
        return None;
    }
    // SAFETY: `parent` 为当前 UI 线程创建的设置主对话框或其子页容器，只查询其直接子控件句柄。
    unsafe { GetDlgItem(Some(parent), i32::from(id)) }.ok()
}

/// 将只读配置文件路径框滚动到末尾，保证 `...\Pixstride\settings.ini` 直接可见，
/// 同时保留完整路径供用户选中和复制。
fn scroll_config_path_to_tail(page: HWND) {
    let Some(edit) = dlg_item(page, EDT_CONFIG_PATH) else {
        return;
    };
    // SAFETY: edit 为当前对话框只读编辑框；必须传真实 UTF-16 长度（不能传 usize::MAX/isize::MAX，
    // 否则截断为 32 位 -1 会被 EM_SETSEL 当作取消选区并把光标重置回 0）。
    unsafe {
        let length = SendMessageW(edit, WM_GETTEXTLENGTH, None, None)
            .0
            .clamp(0, i32::MAX as isize) as usize;
        let _ = SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(length)),
            Some(LPARAM(length as isize)),
        );
        let _ = SendMessageW(edit, EM_SCROLLCARET, None, None);
    }
}

fn centered_position(owner: HWND, work: Option<RECT>, width: i32, height: i32) -> (i32, i32) {
    let mut owner_rect = RECT::default();
    // SAFETY: 读取主窗口外框用于居中；失败时退回工作区居中。
    let has_owner = !owner.is_invalid() && unsafe { GetWindowRect(owner, &mut owner_rect) }.is_ok();
    let (mut x, mut y) = if has_owner {
        (
            owner_rect.left + ((owner_rect.right - owner_rect.left) - width) / 2,
            owner_rect.top + ((owner_rect.bottom - owner_rect.top) - height) / 2,
        )
    } else if let Some(rc) = work {
        (
            rc.left + ((rc.right - rc.left) - width) / 2,
            rc.top + ((rc.bottom - rc.top) - height) / 2,
        )
    } else {
        (100, 100)
    };
    if let Some(rc) = work {
        let max_x = (rc.right - width).max(rc.left);
        let max_y = (rc.bottom - height).max(rc.top);
        x = x.clamp(rc.left, max_x);
        y = y.clamp(rc.top, max_y);
    }
    (x, y)
}

fn move_hwnd(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    if hwnd.is_invalid() {
        return;
    }
    // SAFETY: hwnd 为当前对话框的子控件，SWP_NOACTIVATE 保持焦点不跳转。
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
}

fn show_control(parent: HWND, id: u16, visible: bool) {
    if let Some(hwnd) = dlg_item(parent, id) {
        // SAFETY: hwnd 为本对话框子控件，只切换显隐。
        let _ = unsafe { ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE }) };
    }
}

fn set_text(parent: HWND, id: u16, text: &str) {
    if let Some(hwnd) = dlg_item(parent, id) {
        let wide = WideString::new(text);
        // SAFETY: wide 活到同步调用返回。
        let _ = unsafe { SetWindowTextW(hwnd, wide.pcwstr()) };
    }
}

fn set_check(parent: HWND, id: u16, checked: bool) {
    if let Some(hwnd) = dlg_item(parent, id) {
        let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
        // SAFETY: hwnd 为本对话框复选按钮。
        let _ = unsafe { SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state)), None) };
    }
}

fn is_checked(parent: HWND, id: u16) -> bool {
    let Some(hwnd) = dlg_item(parent, id) else {
        return false;
    };
    // SAFETY: 查询复选框勾选状态。
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None) }.0 == BST_CHECKED as isize
}

fn populate_language_combo(page: HWND, current: LanguageChoice) {
    let Some(combo) = dlg_item(page, CMB_LANGUAGE) else {
        return;
    };
    // SAFETY: 清空并重填下拉列表项。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let labels = [
        (LanguageChoice::System, t(TextKey::SettingsLanguageSystem)),
        (LanguageChoice::ZhCn, t(TextKey::SettingsLanguageZh)),
        (LanguageChoice::En, t(TextKey::SettingsLanguageEn)),
    ];
    let mut selected = 0usize;
    for (index, (choice, label)) in labels.iter().enumerate() {
        let wide = WideString::new(label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        if *choice == current {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

fn populate_boundary_combo(page: HWND, current: BoundaryMode) {
    let Some(combo) = dlg_item(page, CMB_BOUNDARY) else {
        return;
    };
    // SAFETY: 清空并重填目录首尾行为下拉项，顺序与 `BoundaryMode::VALUES` 一致。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let labels = [
        (BoundaryMode::Ask, t(TextKey::BoundaryAskRadio)),
        (BoundaryMode::Wrap, t(TextKey::BoundaryWrapRadio)),
        (BoundaryMode::Stay, t(TextKey::BoundaryStayRadio)),
    ];
    let mut selected = 0usize;
    for (index, (mode, label)) in labels.iter().enumerate() {
        let wide = WideString::new(label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        if *mode == current {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

fn populate_info_file_default_combo(page: HWND, current: InfoFileDefault) {
    let Some(combo) = dlg_item(page, CMB_INFO_FILE_DEFAULT) else {
        return;
    };
    // SAFETY: 清空并重填信息窗文件段默认展开策略下拉项，顺序与 `InfoFileDefault::VALUES` 一致。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let labels = [
        (InfoFileDefault::Auto, p(PageKey::SettingsInfoFileAuto)),
        (
            InfoFileDefault::Collapsed,
            p(PageKey::SettingsInfoFileCollapsed),
        ),
        (
            InfoFileDefault::Expanded,
            p(PageKey::SettingsInfoFileExpanded),
        ),
    ];
    let mut selected = 0usize;
    for (index, (mode, label)) in labels.iter().enumerate() {
        let wide = WideString::new(label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        if *mode == current {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

/// 填「界面字体」下拉。第一项是跟随系统，其后按枚举顺序列本机字体族（面名本身就是英文族名，
/// 不翻译）。条目取自 `Session::font_families` 而不是当场枚举——本函数会随每次勾选控件重跑，
/// 而枚举要遍历整张系统字体表。
///
/// 盘上记的面名不在表里时（字体被卸载）选中第一项：屏幕上画的确实是系统字体，
/// 下拉就该说系统字体。原来那个值仍留在 `settings.ini` 里不动，字体装回来即恢复。
fn populate_ui_font_combo(page: HWND, current: &str, families: &[String]) {
    let Some(combo) = dlg_item(page, CMB_UI_FONT) else {
        return;
    };
    // SAFETY: 清空并重填界面字体下拉项。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let follow_system = t(TextKey::SettingsFontSystem);
    let mut selected = 0usize;
    let wanted = current.to_lowercase();
    for (index, label) in std::iter::once(follow_system)
        .chain(families.iter().map(String::as_str))
        .enumerate()
    {
        let wide = WideString::new(label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        if index > 0 && families[index - 1].to_lowercase() == wanted {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

fn sync_preference_controls(session: &Session<'_>) {
    let prefs = session.preferences.clone();
    set_check(
        session.page_host,
        CHK_REMEMBER_WINDOW,
        prefs.remember_window,
    );
    set_check(
        session.page_host,
        CHK_STARTUP_NATIVE,
        prefs.enabled(Preference::NativePixels),
    );
    set_check(session.page_host, CHK_DEFAULT_NEAREST, prefs.nearest);
    set_check(
        session.page_host,
        CHK_CONFIRM_RECYCLE,
        prefs.confirm_recycle,
    );
    populate_language_combo(session.page_host, prefs.language);
    populate_boundary_combo(session.page_host, prefs.boundary);
    populate_info_file_default_combo(session.page_host, prefs.info_file_default);
    populate_ui_font_combo(session.page_host, &prefs.ui_font, &session.font_families);
}

fn refresh_about_texts(session: &Session<'_>) {
    let version = formatted(PageKey::SettingsAboutVersion, &[env!("CARGO_PKG_VERSION")]);
    let env_text = environment_label(BUILD_TARGET, session.windows_build);
    set_text(session.page_host, LBL_ABOUT_VERSION, &version);
    set_text(
        session.page_host,
        LBL_ABOUT_LICENSE_KEY,
        p(PageKey::SettingsAboutLicense),
    );
    set_text(session.page_host, LBL_ABOUT_LICENSE_VAL, LICENSE_TEXT);
    set_text(
        session.page_host,
        LBL_ABOUT_ENV_KEY,
        p(PageKey::SettingsAboutEnvironment),
    );
    set_text(session.page_host, LBL_ABOUT_ENV_VAL, &env_text);
}

fn refresh_all_texts(dialog: HWND, session: &mut Session<'_>) {
    // 语言热切换后重建字体（简体中文与英文在英文 Windows 上选用不同字体面）。
    rebuild_fonts(dialog, session, false);

    let title = WideString::new(t(TextKey::SettingsTitle));
    // SAFETY: title 活到 SetWindowTextW 返回。
    let _ = unsafe { SetWindowTextW(dialog, title.pcwstr()) };
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let mut label = wide(tab.label());
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: PWSTR(label.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: label 活到同步 TCM_SETITEMW 返回。
        let _ = unsafe {
            SendMessageW(
                session.tab_hwnd,
                TCM_SETITEMW,
                Some(WPARAM(index)),
                Some(LPARAM((&raw const item) as isize)),
            )
        };
    }

    set_text(dialog, BTN_INPUT_BINDINGS, t(TextKey::SettingsInputButton));
    set_text(
        dialog,
        BTN_RESTORE_DEFAULTS,
        p(PageKey::SettingsRestoreDefaults),
    );
    set_text(
        dialog,
        BTN_OPEN_WINDOWS_DEFAULTS,
        p(PageKey::SettingsConfirmInWindows),
    );
    set_text(
        dialog,
        BTN_REFRESH_DEFAULTS,
        t(TextKey::SettingsAssociationRefresh),
    );
    set_text(dialog, BTN_OPEN_REPO, p(PageKey::SettingsAboutOpenRepo));
    set_text(
        dialog,
        BTN_OPEN_LICENSE,
        p(PageKey::SettingsAboutOpenLicense),
    );

    set_text(
        session.page_host,
        LBL_LANGUAGE,
        p(PageKey::SettingsDisplayLanguage),
    );
    set_text(
        session.page_host,
        LBL_BOUNDARY,
        p(PageKey::SettingsGroupBoundary),
    );
    set_text(
        session.page_host,
        LBL_INFO_FILE_DEFAULT,
        p(PageKey::SettingsInfoFileDefault),
    );
    set_text(session.page_host, LBL_UI_FONT, p(PageKey::SettingsUiFont));
    set_text(
        session.page_host,
        CHK_REMEMBER_WINDOW,
        t(TextKey::SettingsRememberWindow),
    );
    set_text(
        session.page_host,
        CHK_STARTUP_NATIVE,
        t(TextKey::SettingsStartupNative),
    );
    set_text(
        session.page_host,
        CHK_DEFAULT_NEAREST,
        t(TextKey::SettingsDefaultNearest),
    );
    set_text(
        session.page_host,
        CHK_CONFIRM_RECYCLE,
        t(TextKey::SettingsConfirmRecycle),
    );
    set_text(
        session.page_host,
        LBL_CONFIG,
        p(PageKey::SettingsConfigShortLabel),
    );
    set_text(
        session.page_host,
        BTN_CONFIG_OPEN_FOLDER,
        p(PageKey::SettingsOpenFolderShort),
    );

    set_text(
        session.page_host,
        LBL_DEFAULTS_GUIDE,
        p(PageKey::DefaultsGuide),
    );
    if let Some(lv) = dlg_item(session.page_host, LV_ASSOCIATIONS) {
        update_lv_column_text(lv, 0, p(PageKey::SettingsColumnFormat));
        update_lv_column_text(lv, 1, p(PageKey::SettingsColumnApp));
    }
    set_text(
        session.page_host,
        CHK_FILTER_OTHER,
        p(PageKey::SettingsFilterOther),
    );
    set_text(
        session.page_host,
        LBL_EXPLORER,
        t(TextKey::SettingsExplorerEntry),
    );
    set_text(
        session.page_host,
        BTN_EXPLORER_ADD,
        t(TextKey::SettingsExplorerAdd),
    );
    set_text(
        session.page_host,
        BTN_EXPLORER_REMOVE,
        t(TextKey::SettingsExplorerRemove),
    );
    if let Some(status) = session.explorer_status.as_ref() {
        set_text(
            session.page_host,
            LBL_EXPLORER_STATUS,
            &explorer_status_text(status),
        );
    }

    sync_preference_controls(session);
    refresh_about_texts(session);
    populate_associations_list(session);
    relayout(dialog, session);
}

fn handle_command(
    dialog: HWND,
    session: &mut Session<'_>,
    id: u16,
    code: u32,
) -> (bool, DeferredAction) {
    match (id, code) {
        (CMB_LANGUAGE, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_LANGUAGE) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                if let Some(&(choice, _)) = LanguageChoice::VALUES.get(index as usize) {
                    match session.preferences.set_language(choice) {
                        Ok(()) => {
                            apply_locale(choice);
                            refresh_all_texts(dialog, session);
                        }
                        Err(error) => {
                            populate_language_combo(
                                session.page_host,
                                session.preferences.language,
                            );
                            return (
                                true,
                                DeferredAction::ShowWarning(formatted(
                                    PageKey::ErrorPreferenceSaveFailed,
                                    &[&format!("{error:#}")],
                                )),
                            );
                        }
                    }
                }
            }
            (true, DeferredAction::None)
        }
        (CMB_BOUNDARY, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_BOUNDARY) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                if let Some(&(mode, _)) = BoundaryMode::VALUES.get(index as usize) {
                    return (true, set_boundary(session, mode));
                }
            }
            (true, DeferredAction::None)
        }
        (CMB_INFO_FILE_DEFAULT, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_INFO_FILE_DEFAULT) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                if let Some(&(mode, _)) = InfoFileDefault::VALUES.get(index as usize) {
                    return (true, set_info_file_default(session, mode));
                }
            }
            (true, DeferredAction::None)
        }
        (CMB_UI_FONT, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_UI_FONT) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                // 第 0 项是「跟随系统」，其余按下标取枚举出来的面名。下标越界（枚举结果与
                // 条目数不一致的异常情形）不动任何值，宁可不改也不写一个不存在的面。
                let face = match index {
                    0 => Some(crate::settings::SYSTEM_FACE.to_string()),
                    index if index > 0 => session.font_families.get((index - 1) as usize).cloned(),
                    _ => None,
                };
                if let Some(face) = face {
                    return (true, set_ui_font(dialog, session, &face));
                }
            }
            (true, DeferredAction::None)
        }
        (CHK_REMEMBER_WINDOW, BN_CLICKED) => {
            (true, toggle_pref(session, Preference::RememberWindow))
        }
        (CHK_STARTUP_NATIVE, BN_CLICKED) => (true, toggle_pref(session, Preference::NativePixels)),
        (CHK_DEFAULT_NEAREST, BN_CLICKED) => (true, toggle_pref(session, Preference::Nearest)),
        (CHK_CONFIRM_RECYCLE, BN_CLICKED) => {
            (true, toggle_pref(session, Preference::ConfirmRecycle))
        }
        (BTN_CONFIG_OPEN_FOLDER, BN_CLICKED) => {
            if let Some(path) = session.config_path.as_deref() {
                if let Some(dir) = Path::new(path).parent() {
                    return (true, DeferredAction::OpenShell(dir.display().to_string()));
                }
            }
            (true, DeferredAction::None)
        }
        (BTN_INPUT_BINDINGS, BN_CLICKED) => {
            session.open_input_dialog = true;
            (true, DeferredAction::EndDialog(1))
        }
        (BTN_RESTORE_DEFAULTS, BN_CLICKED) => (true, DeferredAction::ConfirmRestore),
        (CHK_FILTER_OTHER, BN_CLICKED) => {
            session.only_other_or_unknown = is_checked(session.page_host, CHK_FILTER_OTHER);
            populate_associations_list(session);
            if session.tab == Tab::Defaults {
                resize_lv_columns(session.page_host, session.dpi);
            }
            (true, DeferredAction::None)
        }
        (BTN_OPEN_WINDOWS_DEFAULTS, BN_CLICKED) => (true, DeferredAction::OpenWindowsDefaults),
        (BTN_REFRESH_DEFAULTS, BN_CLICKED) => {
            start_probe(dialog, session);
            (true, DeferredAction::None)
        }
        (BTN_EXPLORER_ADD, BN_CLICKED) => (true, DeferredAction::ExplorerAdd),
        (BTN_EXPLORER_REMOVE, BN_CLICKED) => (true, DeferredAction::ExplorerRemove),
        (BTN_OPEN_REPO, BN_CLICKED) => (true, DeferredAction::OpenShell(REPO_URL.to_owned())),
        (BTN_OPEN_LICENSE, BN_CLICKED) => {
            if let Some(path) = license_file() {
                (true, DeferredAction::OpenShell(path))
            } else {
                (
                    true,
                    DeferredAction::ShowWarning(p(PageKey::SettingsLicenseMissing).to_owned()),
                )
            }
        }
        _ => (false, DeferredAction::None),
    }
}

fn toggle_pref(session: &mut Session<'_>, preference: Preference) -> DeferredAction {
    let result = session.preferences.toggle(preference);
    // 无论成功或写盘失败，一律按内存真值回写控件状态，避免界面与磁盘分叉。
    sync_preference_controls(session);
    match result {
        Ok(()) => DeferredAction::None,
        Err(error) => DeferredAction::ShowWarning(formatted(
            PageKey::ErrorPreferenceSaveFailed,
            &[&format!("{error:#}")],
        )),
    }
}

fn set_boundary(session: &mut Session<'_>, mode: BoundaryMode) -> DeferredAction {
    let result = session.preferences.set_boundary_mode(mode);
    sync_preference_controls(session);
    match result {
        Ok(()) => DeferredAction::None,
        Err(error) => DeferredAction::ShowWarning(formatted(
            PageKey::ErrorPreferenceSaveFailed,
            &[&format!("{error:#}")],
        )),
    }
}

/// 换界面字体。**顺序有讲究**：先写盘，写成功才让进程级面名生效——
/// 写盘失败时盘上还是旧面名，若此刻已经换了字体，界面就和下次启动看到的不是同一套。
/// 失败后把下拉选回改动前那一档，并按内存真值重建字体（此时面名未换，重建是空转）。
fn set_ui_font(dialog: HWND, session: &mut Session<'_>, face: &str) -> DeferredAction {
    let before = session.preferences.ui_font.clone();
    let result = session.preferences.set_ui_font(face);
    if let Err(error) = result {
        populate_ui_font_combo(session.page_host, &before, &session.font_families);
        return DeferredAction::ShowWarning(formatted(
            PageKey::ErrorPreferenceSaveFailed,
            &[&format!("{error:#}")],
        ));
    }
    // 落盘成功后才换进程级面名。可用性在这里对着开框时枚举到的那一份表判第二次：
    // 用户在设置窗开着的时候把字体卸载了，这条选中项就不该真被应用上去。
    let usable = font::face_in_catalog(&session.font_families, &session.preferences.ui_font);
    font::set_ui_face(usable.as_deref());
    rebuild_fonts(dialog, session, true);
    // 面名换了，同一句话的像素宽也跟着换：标签列宽、值列起点与整页高度都得重算。
    relayout(dialog, session);
    DeferredAction::None
}

fn set_info_file_default(session: &mut Session<'_>, mode: InfoFileDefault) -> DeferredAction {
    let result = session.preferences.set_info_file_default(mode);
    sync_preference_controls(session);
    match result {
        Ok(()) => DeferredAction::None,
        Err(error) => DeferredAction::ShowWarning(formatted(
            PageKey::ErrorPreferenceSaveFailed,
            &[&format!("{error:#}")],
        )),
    }
}

fn apply_locale(choice: LanguageChoice) {
    i18n::set_locale(match choice {
        LanguageChoice::System => i18n::system_locale(),
        LanguageChoice::ZhCn => Locale::ZhCn,
        LanguageChoice::En => Locale::En,
    });
}

// ---------------------------------------------------------------------------
// 恢复默认（TaskDialogIndirect 确认，默认落点「否」，确认框期间不持有 Session 借用）
// ---------------------------------------------------------------------------

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
enum RestoreOutcome {
    Restored,
    Declined,
    ConfirmFailed,
    SaveFailed,
}

fn field_label(field: PrefField) -> &'static str {
    match field {
        PrefField::Language => t(TextKey::SettingsLanguage),
        PrefField::RememberWindow => t(TextKey::SettingsRememberWindow),
        PrefField::StartupView => t(TextKey::SettingsStartupNative),
        PrefField::Nearest => t(TextKey::SettingsDefaultNearest),
        PrefField::ConfirmRecycle => t(TextKey::SettingsConfirmRecycle),
        PrefField::Boundary => p(PageKey::SettingsGroupBoundary),
        PrefField::InfoFileDefault => p(PageKey::SettingsInfoFileDefault),
        PrefField::UiFont => p(PageKey::SettingsUiFont),
        PrefField::Sort => "",
    }
}

fn restore_confirm_body(scope: RestoreScope) -> String {
    let mut lines = vec![p(PageKey::SettingsRestoreConfirmNote).to_owned()];
    for field in scope.fields() {
        let label = field_label(*field);
        if !label.is_empty() {
            lines.push(format!("• {label}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
fn run_restore_flow(
    preferences: &mut Preferences,
    scope: RestoreScope,
    confirm: impl FnOnce() -> Result<bool>,
) -> Result<RestoreOutcome, (RestoreOutcome, anyhow::Error)> {
    match confirm() {
        Ok(false) => Ok(RestoreOutcome::Declined),
        Err(error) => Err((RestoreOutcome::ConfirmFailed, error)),
        Ok(true) => match preferences.restore(scope) {
            Ok(()) => Ok(RestoreOutcome::Restored),
            Err(error) => Err((RestoreOutcome::SaveFailed, error)),
        },
    }
}

fn confirm_restore_dialog(owner: HWND, scope: RestoreScope) -> Result<bool> {
    let title = WideString::new(t(TextKey::SettingsTitle));
    let heading = WideString::new(&formatted(
        PageKey::SettingsRestoreConfirmHeading,
        &[Tab::General.label()],
    ));
    let content = WideString::new(&restore_confirm_body(scope));
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_YES_BUTTON | TDCBF_NO_BUTTON,
        pszWindowTitle: title.pcwstr(),
        pszMainInstruction: heading.pcwstr(),
        pszContent: content.pcwstr(),
        nDefaultButton: IDNO.0,
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: config 及其所有字符串指针在同步 TaskDialogIndirect 期间保持有效。
    let hr = unsafe { TaskDialogIndirect(&raw const config, Some(&raw mut pressed), None, None) };
    hr.context("TaskDialogIndirect 调用失败")?;
    Ok(pressed == IDYES.0)
}

fn handle_restore_defaults(dialog: HWND) {
    let scope = RestoreScope::General;
    // 先在未持有 RefCell 借用时运行嵌套模态确认框，彻底杜绝消息重入冲突。
    let confirmed = match confirm_restore_dialog(dialog, scope) {
        Ok(yes) => yes,
        Err(error) => {
            let msg = formatted(PageKey::SettingsRestoreNoDialog, &[&format!("{error:#}")]);
            show_warning(dialog, &msg);
            return;
        }
    };
    if !confirmed {
        return;
    }
    let save_error = with_session(dialog, |session| match session.preferences.restore(scope) {
        Ok(()) => {
            apply_locale(session.preferences.language);
            refresh_all_texts(dialog, session);
            None
        }
        Err(error) => {
            sync_preference_controls(session);
            Some(formatted(
                PageKey::SettingsRestoreSaveFailed,
                &[&format!("{error:#}")],
            ))
        }
    })
    .flatten();
    if let Some(msg) = save_error {
        show_warning(dialog, &msg);
    }
}

fn show_warning(owner: HWND, message: &str) {
    let text = WideString::new(message);
    let title = WideString::new(t(TextKey::SettingsTitle));
    // SAFETY: text/title 活到同步 MessageBoxW 返回，owner 归当前 UI 线程所有。
    unsafe {
        let _ = MessageBoxW(
            Some(owner),
            text.pcwstr(),
            title.pcwstr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

// ---------------------------------------------------------------------------
// ListView 列表操作与异步归属查询
// ---------------------------------------------------------------------------

fn insert_lv_column(lv: HWND, index: i32, text: &str, width: i32) {
    let mut label = wide(text);
    let col = LVCOLUMNW {
        mask: LVCF_TEXT | LVCF_WIDTH,
        cx: width,
        pszText: PWSTR(label.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: label 活到同步 LVM_INSERTCOLUMNW 返回。
    let _ = unsafe {
        SendMessageW(
            lv,
            LVM_INSERTCOLUMNW,
            Some(WPARAM(index as usize)),
            Some(LPARAM((&raw const col) as isize)),
        )
    };
}

fn update_lv_column_text(lv: HWND, index: i32, text: &str) {
    let mut label = wide(text);
    let col = LVCOLUMNW {
        mask: LVCF_TEXT,
        pszText: PWSTR(label.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: label 活到同步 LVM_SETCOLUMNW 返回。
    let _ = unsafe {
        SendMessageW(
            lv,
            LVM_SETCOLUMNW,
            Some(WPARAM(index as usize)),
            Some(LPARAM((&raw const col) as isize)),
        )
    };
}

fn resize_lv_columns(page: HWND, dpi: u32) {
    let Some(lv) = dlg_item(page, LV_ASSOCIATIONS) else {
        return;
    };
    let mut rect = RECT::default();
    // SAFETY: lv 为当前页子控件，rect 在栈上可写；GetClientRect 返回的内部宽度已自动排除垂直滚动条。
    if unsafe { GetClientRect(lv, &mut rect) }.is_err() {
        return;
    }
    let client_w = rect.right - rect.left;
    if client_w <= 0 {
        return;
    }
    let col0_w = sc(dpi, COL_EXT_W);
    let col1_w = (client_w - col0_w).max(sc(dpi, COL_APP_MIN_W));
    for (index, width) in [(0usize, col0_w), (1usize, col1_w)] {
        // SAFETY: lv 为当前页 SysListView32 控件；LVM_SETCOLUMNWIDTH 只接收列索引与像素宽度值。
        let _ = unsafe {
            SendMessageW(
                lv,
                LVM_SETCOLUMNWIDTH,
                Some(WPARAM(index)),
                Some(LPARAM(width as isize)),
            )
        };
    }
}

fn populate_associations_list(session: &Session<'_>) {
    let Some(lv) = dlg_item(session.page_host, LV_ASSOCIATIONS) else {
        return;
    };
    // SAFETY: 清空当前列表所有项。
    let _ = unsafe { SendMessageW(lv, LVM_DELETEALLITEMS, None, None) };
    let rows = visible_rows(&session.rows, session.only_other_or_unknown);
    for (index, row) in rows.iter().enumerate() {
        let mut ext = wide(&format!(".{}", row.extension));
        let item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: index as i32,
            iSubItem: 0,
            pszText: PWSTR(ext.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: ext 活到同步 LVM_INSERTITEMW 返回。
        let inserted = unsafe {
            SendMessageW(
                lv,
                LVM_INSERTITEMW,
                None,
                Some(LPARAM((&raw const item) as isize)),
            )
        }
        .0;
        if inserted >= 0 {
            let mut owner = wide(&owner_display_text(&row.state));
            let sub = LVITEMW {
                mask: LVIF_TEXT,
                iItem: inserted as i32,
                iSubItem: 1,
                pszText: PWSTR(owner.as_mut_ptr()),
                ..Default::default()
            };
            // SAFETY: owner 活到同步 LVM_SETITEMTEXTW 返回。
            let _ = unsafe {
                SendMessageW(
                    lv,
                    LVM_SETITEMTEXTW,
                    Some(WPARAM(inserted as usize)),
                    Some(LPARAM((&raw const sub) as isize)),
                )
            };
        }
    }
    let status = if session.probing {
        p(PageKey::SettingsAssociationLoading).to_owned()
    } else if session.probe_failed {
        p(PageKey::SettingsAssociationCheckFailed).to_owned()
    } else {
        let ours = session
            .rows
            .iter()
            .filter(|row| matches!(row.state, OwnerState::Pixstride))
            .count();
        let total = session.rows.len();
        formatted(
            PageKey::SettingsAssociationCount,
            &[&total.to_string(), &ours.to_string()],
        )
    };
    set_text(session.page_host, LBL_ASSOC_STATUS, &status);
}

fn start_probe_timer(dialog: HWND) {
    if dialog.is_invalid() {
        return;
    }
    // SAFETY: 仅在后台查询期间开启兜底轮询定时器，与 dialog 同属当前 UI 线程。
    let _ = unsafe { SetTimer(Some(dialog), PROBE_POLL_TIMER, PROBE_POLL_INTERVAL_MS, None) };
}

fn stop_probe_timer(dialog: HWND) {
    if dialog.is_invalid() {
        return;
    }
    // SAFETY: 停掉本对话框创建的 PROBE_POLL_TIMER。
    let _ = unsafe { KillTimer(Some(dialog), PROBE_POLL_TIMER) };
}

fn start_probe(dialog: HWND, session: &mut Session<'_>) {
    session.probe_generation = session.probe_generation.wrapping_add(1).max(1);
    let generation = session.probe_generation;
    session.probing = true;
    session.probe_failed = false;
    populate_associations_list(session);
    let mailbox = Arc::clone(&session.mailbox);
    let spawned = std::thread::Builder::new()
        .name("pixstride-assoc-probe".into())
        .spawn(move || {
            let probes = associations::probe_all();
            mailbox.deliver(generation, probes, |target| {
                // SAFETY: `deliver` 在持有信箱锁时确认对话框尚未进入 `WM_DESTROY`；
                // `PostMessageW` 是非阻塞线程安全投递，失败由信箱记录并交由定时器兜底消费。
                unsafe {
                    PostMessageW(Some(target), WM_APP_PROBES_READY, WPARAM(0), LPARAM(0)).is_ok()
                }
            });
        });
    if spawned.is_err() {
        session.probing = false;
        session.probe_failed = true;
        stop_probe_timer(dialog);
        populate_associations_list(session);
        return;
    }
    start_probe_timer(dialog);
}

fn apply_probe_batch(
    expected_generation: u64,
    mailbox: &ProbeMailbox,
) -> Option<Vec<AssociationRow>> {
    let (generation, probes) = mailbox.take_latest()?;
    if generation != expected_generation {
        return None;
    }
    Some(rows_from_probes(&probes))
}

fn consume_probes(dialog: HWND, session: &mut Session<'_>) {
    let Some(rows) = apply_probe_batch(session.probe_generation, &session.mailbox) else {
        return;
    };
    session.rows = rows;
    session.probing = false;
    session.probe_failed = false;
    stop_probe_timer(dialog);
    populate_associations_list(session);
    if session.tab == Tab::Defaults {
        resize_lv_columns(session.page_host, session.dpi);
    }
}

fn shell_open(owner: HWND, target: &str) -> bool {
    let target = WideString::new(target);
    // SAFETY: target 活到同步 ShellExecuteW 返回，owner 归当前 UI 线程所有。
    let result = unsafe {
        ShellExecuteW(
            Some(owner),
            w!("open"),
            target.pcwstr(),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (result.0 as isize) > 32
}

fn license_file() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate in ["LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt"] {
        let direct = dir.join(candidate);
        if direct.is_file() {
            return Some(direct.display().to_string());
        }
        if let Some(root) = dir.parent().and_then(Path::parent) {
            let repo = root.join(candidate);
            if repo.is_file() {
                return Some(repo.display().to_string());
            }
        }
    }
    None
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

// ---------------------------------------------------------------------------
// 单测：分页隔离、自适应高度、工作区夹紧与滚动、归属清洗、异步乱序与恢复默认防线
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::navigation::{SortKey, SortOrder};
    use crate::view_transform::ViewMode;

    fn sample_inputs() -> LayoutInputs {
        LayoutInputs {
            has_config_path: true,
            has_explorer_status: false,
            lang_label_w: 84,
            boundary_label_w: 96,
            info_file_label_w: 96,
            ui_font_label_w: 64,
            open_folder_w: 96,
            add_btn_w: 92,
            remove_btn_w: 92,
            about_key_w: 76,
            defaults_guide_h: 38,
            defaults_guide_narrow_h: 38,
            footer_left_w: 118,
            footer_left2_w: 96,
            footer_right_w: 96,
            line_h: 16,
        }
    }

    #[test]
    fn page_control_sets_are_disjoint_and_complete() {
        let mut seen = Vec::new();
        for group in [
            &[TAB_CONTROL][..],
            FOOTER_GENERAL,
            FOOTER_DEFAULTS,
            FOOTER_ABOUT,
            GENERAL_CONTROLS,
            DEFAULTS_CONTROLS,
            ABOUT_CONTROLS,
        ] {
            for id in group {
                assert!(!seen.contains(id), "控件号 {id} 重复分配");
                seen.push(*id);
            }
        }
        assert!(DEFAULTS_CONTROLS.contains(&LBL_DEFAULTS_GUIDE));
        assert_eq!(Tab::ALL.len(), 3);
        assert_eq!(Tab::from_index(0), Some(Tab::General));
        assert_eq!(Tab::from_index(1), Some(Tab::Defaults));
        assert_eq!(Tab::from_index(2), Some(Tab::About));
        assert_eq!(Tab::from_index(3), None);
    }

    #[test]
    fn layout_adapts_height_across_tabs_and_shrinks_only_listview_under_tight_budget() {
        let inputs = sample_inputs();
        let general = layout_tab(Tab::General, inputs, MAX_SHEET_H);
        let defaults = layout_tab(Tab::Defaults, inputs, MAX_SHEET_H);
        let about = layout_tab(Tab::About, inputs, MAX_SHEET_H);

        assert!(about.client_h < general.client_h);
        assert!(general.client_h <= MAX_SHEET_H);
        assert!(defaults.client_h <= MAX_SHEET_H);
        assert!(!defaults.list_clamped);
        assert!(!general.page_scrollable);
        assert!(!defaults.page_scrollable);

        let tight_budget = 340;
        let tight = layout_tab(Tab::Defaults, inputs, tight_budget);
        assert!(tight.list_clamped, "紧预算下必须压缩 ListView");
        assert!(tight.client_h <= tight_budget);
        let list_h = tight
            .page_slots
            .iter()
            .find(|(id, _)| *id == LV_ASSOCIATIONS)
            .map(|(_, rect)| rect.3)
            .unwrap();
        assert!((LIST_MIN_H..LIST_IDEAL_H).contains(&list_h));
    }

    #[test]
    fn defaults_guide_sits_above_listview_and_fits_normal_and_tight_budgets() {
        let inputs = sample_inputs();
        for budget in [MAX_SHEET_H, 380, 340, 240] {
            let layout = layout_tab(Tab::Defaults, inputs, budget);
            assert!(
                layout.client_h <= budget,
                "预算 {budget} 下客户区高度 {} 越界",
                layout.client_h
            );
            let guide = layout
                .page_slots
                .iter()
                .find(|(id, _)| *id == LBL_DEFAULTS_GUIDE)
                .map(|(_, rect)| *rect)
                .expect("默认应用页必须包含顶部指引标签");
            let list = layout
                .page_slots
                .iter()
                .find(|(id, _)| *id == LV_ASSOCIATIONS)
                .map(|(_, rect)| *rect)
                .expect("默认应用页必须包含格式归属列表");
            assert!(guide.3 > 0, "顶部指引高度必须为正");
            assert!(
                guide.1 + guide.3 + 8 == list.1,
                "顶部指引必须在 ListView 上方且留 8 DIP 间距：guide={guide:?} list={list:?}"
            );
        }

        // 真实字体在 96 / 144 DPI、中英文下测量到的折行高度都应合理且不为 0。
        for dpi in [96u32, 144] {
            let fonts = FontSet::new(dpi);
            let line_h = unpip_up(font::line_height(fonts.regular()), dpi).max(16);
            for locale in [Locale::ZhCn, Locale::En] {
                i18n::with_locale(locale, || {
                    let h = wrapped_text_dip(
                        fonts.regular(),
                        dpi,
                        p(PageKey::DefaultsGuide),
                        BASE_INNER_W,
                        line_h,
                    );
                    assert!(
                        h >= line_h * 2 && h <= line_h * 4 + 8,
                        "{locale:?} @ {dpi} DPI 指引高度异常：{h} DIP（line_h={line_h}）"
                    );
                });
            }
        }
    }

    #[test]
    fn tight_work_area_enables_vertical_scrolling_and_keeps_footer_in_budget() {
        let inputs = sample_inputs();
        let very_short = 240;
        for tab in [Tab::General, Tab::Defaults] {
            let layout = layout_tab(tab, inputs, very_short);
            assert!(
                layout.page_scrollable,
                "{tab:?} 在极短工作区预算 {very_short} 下必须启用垂直滚动"
            );
            assert!(
                layout.client_h <= very_short,
                "{tab:?} 客户区高度 {} 超出预算 {very_short}",
                layout.client_h
            );
            for (_, (_, fy, _, fh)) in &layout.footer_slots {
                assert!(
                    fy + fh <= layout.client_h,
                    "{tab:?} 页脚按钮顶出客户区下边界"
                );
            }
        }
    }

    #[test]
    fn tab_switch_clamps_window_back_into_work_area_when_taller() {
        let work = Some(RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        });
        // 仍在工作区内：保持原左上角不动。
        let fitting = RECT {
            left: 200,
            top: 120,
            right: 660,
            bottom: 420,
        };
        assert_eq!(
            clamp_window_position(fitting, 460, 480, work),
            (200, 120, false)
        );

        // 短页贴近底边后切到高页：必须向上平移，使底边不掉出 720。
        let near_bottom = RECT {
            left: 200,
            top: 460,
            right: 660,
            bottom: 700,
        };
        let (x, y, moved) = clamp_window_position(near_bottom, 460, 480, work);
        assert!(moved);
        assert_eq!(x, 200);
        assert_eq!(y, 240);
        assert!(y + 480 <= 720);
    }

    #[test]
    fn work_area_fallback_uses_absolute_cap_and_dpi_scales_once() {
        assert_eq!(client_height_budget(None, 40, 96), MAX_SHEET_H);
        assert_eq!(client_height_budget(Some(0), 40, 96), MAX_SHEET_H);
        // 真实小工作区不得退回 640 DIP，而是如实夹到安全下限。
        assert_eq!(client_height_budget(Some(200), 40, 96), MIN_CLIENT_H);
        assert_eq!(client_height_budget(Some(600), 40, 96), 540);
        assert_eq!(client_height_budget(Some(1440), 40, 96), MAX_SHEET_H);

        assert_eq!(sc(96, 100), 100);
        assert_eq!(sc(144, 100), 150);
        assert_eq!(sc(192, 100), 200);
    }

    #[test]
    fn probe_mailbox_rejects_stale_generation_and_handles_post_failure_and_detach() {
        let mailbox = ProbeMailbox::new();
        mailbox.attach(HWND(std::ptr::dangling_mut::<c_void>()));

        let gen2 = vec![AssociationProbe {
            extension: "png",
            prog_id: Some(associations::PROG_ID.to_owned()),
            friendly_app: Some("Pixstride".to_owned()),
            read_failed: false,
        }];
        let gen1 = vec![AssociationProbe {
            extension: "png",
            prog_id: Some("pngfile".to_owned()),
            friendly_app: None,
            read_failed: false,
        }];

        // 代次 2 先到达，代次 1 后到达：代次 1 不得覆盖代次 2。
        assert!(mailbox.deliver(2, gen2, |_| true));
        assert!(!mailbox.deliver(1, gen1, |_| true));
        let rows = apply_probe_batch(2, &mailbox).expect("代次 2 结果应保留");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, OwnerState::Pixstride);

        // PostMessageW 失败时结果仍留在信箱，可由兜底定时器拉取。
        let gen3 = vec![AssociationProbe {
            extension: "jpg",
            prog_id: Some("PhotoViewer".to_owned()),
            friendly_app: Some("Photo Viewer".to_owned()),
            read_failed: false,
        }];
        assert!(!mailbox.deliver(3, gen3, |_| false));
        let recovered = apply_probe_batch(3, &mailbox).expect("投递失败后结果仍应可拉取");
        assert_eq!(recovered[0].extension, "jpg");

        // 销毁摘除后不再接收结果也不再投递消息。
        mailbox.detach();
        let mut posted = false;
        assert!(!mailbox.deliver(4, Vec::new(), |_| {
            posted = true;
            true
        }));
        assert!(!posted);
        assert!(mailbox.take_latest().is_none());
    }

    #[test]
    fn friendly_prog_id_hides_internal_registry_tokens() {
        assert_eq!(friendly_prog_id("jpegfile"), None);
        assert_eq!(friendly_prog_id("pngfile"), None);
        assert_eq!(friendly_prog_id("giffile"), None);
        assert_eq!(friendly_prog_id("AppX1234567890abcdef"), None);
        assert_eq!(
            friendly_prog_id("VisualStudio.cur.14b6f2ee").as_deref(),
            Some("VisualStudio")
        );
        assert_eq!(friendly_prog_id("MassiGra").as_deref(), Some("MassiGra"));

        let raw_jpeg = OwnerState::Other {
            friendly: None,
            prog_id: Some("jpegfile".to_owned()),
        };
        assert_eq!(
            owner_display_text(&raw_jpeg),
            t(TextKey::SettingsAssociationOther)
        );
    }

    #[test]
    fn explorer_status_retranslates_and_distinguishes_conflict_from_registry_failure() {
        let conflict = anyhow::Error::new(ExplorerVerbConflict { extension: "png" });
        let status = classify_explorer_error(&conflict);
        assert_eq!(status, ExplorerStatus::BlockedByOther("png"));
        let zh = explorer_status_text(&status);
        assert!(zh.contains(".png"));
        i18n::with_locale(Locale::En, || {
            let en = explorer_status_text(&status);
            assert!(en.contains(".png") && en.is_ascii());
        });

        let io_err = anyhow::anyhow!("access denied");
        let failed = classify_explorer_error(&io_err);
        assert!(matches!(failed, ExplorerStatus::Failed(_)));
        i18n::with_locale(Locale::En, || {
            let en = explorer_status_text(&failed);
            assert!(en.contains("access denied") && en.is_ascii());
        });
    }

    #[test]
    fn classify_covers_pixstride_other_and_unknown() {
        assert_eq!(
            classify(Some(associations::PROG_ID), Some("Pixstride"), false),
            OwnerState::Pixstride
        );
        assert_eq!(
            classify(Some("pixstride.image"), None, false),
            OwnerState::Pixstride
        );
        assert_eq!(
            classify(Some(associations::PROG_ID), Some("Pixstride"), true),
            OwnerState::Unknown
        );
        assert_eq!(
            classify(Some("AppX123"), Some("Photos"), false),
            OwnerState::Other {
                friendly: Some("Photos".to_owned()),
                prog_id: Some("AppX123".to_owned()),
            }
        );
        assert_eq!(classify(None, None, false), OwnerState::Unknown);
        assert_eq!(classify(Some("   "), Some(""), false), OwnerState::Unknown);
    }

    #[test]
    fn visible_rows_filters_pixstride_when_enabled() {
        let rows = vec![
            AssociationRow {
                extension: "png",
                state: OwnerState::Pixstride,
            },
            AssociationRow {
                extension: "jpg",
                state: OwnerState::Other {
                    friendly: Some("MassiGra".to_owned()),
                    prog_id: None,
                },
            },
            AssociationRow {
                extension: "webp",
                state: OwnerState::Unknown,
            },
        ];
        assert_eq!(visible_rows(&rows, false).len(), 3);
        let filtered = visible_rows(&rows, true);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|row| row.extension != "png"));
    }

    #[test]
    fn restore_declined_or_dialog_error_leaves_preferences_untouched() {
        let mut dirty = Preferences {
            remember_window: false,
            startup_view: ViewMode::NativePixels,
            nearest: true,
            confirm_recycle: true,
            sort: SortOrder {
                key: SortKey::Size,
                reverse: true,
            },
            language: LanguageChoice::En,
            boundary: BoundaryMode::Wrap,
            info_file_default: InfoFileDefault::Expanded,
            ui_font: "Test Face Dirty".to_string(),
        };
        let snapshot = dirty.encode();

        assert_eq!(
            run_restore_flow(&mut dirty, RestoreScope::General, || Ok(false)).unwrap(),
            RestoreOutcome::Declined
        );
        assert_eq!(dirty.encode(), snapshot);

        let err = run_restore_flow(&mut dirty, RestoreScope::General, || {
            anyhow::bail!("no task dialog")
        })
        .unwrap_err();
        assert_eq!(err.0, RestoreOutcome::ConfirmFailed);
        assert_eq!(dirty.encode(), snapshot);

        assert_eq!(
            run_restore_flow(&mut dirty, RestoreScope::General, || Ok(true)).unwrap(),
            RestoreOutcome::Restored
        );
        assert_eq!(dirty.language, LanguageChoice::System);
        assert!(dirty.remember_window);
        assert_eq!(dirty.startup_view, ViewMode::Fit);
        assert!(!dirty.nearest);
        assert!(!dirty.confirm_recycle);
        assert_eq!(dirty.boundary, BoundaryMode::Ask);
        assert_eq!(dirty.info_file_default, InfoFileDefault::Auto);
        // sort 不归设置页管，必须保持原样。
        assert_eq!(dirty.sort.key, SortKey::Size);
        assert!(dirty.sort.reverse);
    }

    #[test]
    fn config_path_edit_scrolls_to_tail_on_x64() {
        use windows::Win32::UI::{
            Controls::{EM_GETMARGINS, EM_GETSEL, EM_POSFROMCHAR},
            WindowsAndMessaging::{DestroyWindow, WS_POPUP},
        };

        // SAFETY: 仅在当前测试线程创建并销毁不可见容器与子编辑框。
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let host = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                260,
                60,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let path = r"AppData\Local\VeryLongIntermediateFolder\AnotherNestedFolder\Pixstride\settings.ini";
            let edit = create_control(
                host,
                instance.into(),
                w!("EDIT"),
                EDT_CONFIG_PATH,
                path,
                WS_CHILD.0 | WS_BORDER.0 | ES_READONLY as u32 | ES_AUTOHSCROLL as u32,
                WINDOW_EX_STYLE::default(),
            )
            .unwrap();
            move_hwnd(edit, 0, 0, 220, 24);
            let dpi = 144i32;
            font::apply_edit_padding(edit, dpi, false);
            scroll_config_path_to_tail(host);

            let margins = SendMessageW(edit, EM_GETMARGINS, None, None).0 as u32;
            let expected_pad = (6 * dpi + 48) / 96;
            assert_eq!((margins & 0xFFFF) as i32, expected_pad, "左边距应为 6 DIP");
            assert_eq!(
                ((margins >> 16) & 0xFFFF) as i32,
                expected_pad,
                "右边距应为 6 DIP"
            );

            let mut start: u32 = 0;
            let mut end: u32 = 0;
            let _ = SendMessageW(
                edit,
                EM_GETSEL,
                Some(WPARAM((&raw mut start) as usize)),
                Some(LPARAM((&raw mut end) as isize)),
            );
            let expected = path.encode_utf16().count() as u32;
            assert_eq!(start, expected, "光标起点必须落到路径末尾而非 0");
            assert_eq!(end, expected, "光标终点必须落到路径末尾");

            let pos = SendMessageW(
                edit,
                EM_POSFROMCHAR,
                Some(WPARAM((expected - 1) as usize)),
                None,
            )
            .0;
            let tail_x = (pos & 0xFFFF) as i16 as i32;
            assert!(
                (0..=220).contains(&tail_x),
                "路径尾字符必须滚入可见视口，实测 x={tail_x}"
            );
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn lv_associations_columns_fill_client_width_without_gap() {
        use windows::Win32::UI::{
            Controls::LVM_GETCOLUMNWIDTH,
            WindowsAndMessaging::{DestroyWindow, WS_POPUP},
        };

        ensure_common_controls();
        // SAFETY: 仅在当前测试线程创建并销毁不可见容器与子 ListView。
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let host = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                420,
                220,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let lv = create_control(
                host,
                instance.into(),
                WC_LISTVIEWW,
                LV_ASSOCIATIONS,
                "",
                WS_CHILD.0
                    | WS_BORDER.0
                    | WS_VSCROLL.0
                    | LVS_REPORT
                    | LVS_SINGLESEL
                    | LVS_NOSORTHEADER,
                WINDOW_EX_STYLE::default(),
            )
            .unwrap();
            insert_lv_column(lv, 0, "Format", COL_EXT_W);
            insert_lv_column(lv, 1, "Opens with", 120);
            move_hwnd(lv, 0, 0, 396, 160);

            for (case_label, item_count) in [("空表", 0usize), ("带垂直滚动条", 20usize)] {
                let _ = SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
                for index in 0..item_count {
                    let mut text = wide(&format!(".ext{index}"));
                    let item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: index as i32,
                        iSubItem: 0,
                        pszText: PWSTR(text.as_mut_ptr()),
                        ..Default::default()
                    };
                    let _ = SendMessageW(
                        lv,
                        LVM_INSERTITEMW,
                        None,
                        Some(LPARAM((&raw const item) as isize)),
                    );
                }
                for dpi in [96u32, 144] {
                    resize_lv_columns(host, dpi);
                    let mut rect = RECT::default();
                    GetClientRect(lv, &mut rect).unwrap();
                    let client_w = rect.right - rect.left;
                    let col0 = SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(0)), None).0 as i32;
                    let col1 = SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(1)), None).0 as i32;
                    assert_eq!(
                        col0,
                        sc(dpi, COL_EXT_W),
                        "{case_label} @ {dpi} DPI 首列宽应为 84 DIP"
                    );
                    assert_eq!(
                        col0 + col1,
                        client_w,
                        "{case_label} @ {dpi} DPI 两列宽度之和必须贴齐客户区右缘（无右侧空隙）"
                    );
                }
            }
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn page_host_styles_only_defaults_guide_with_secondary_text_color() {
        use windows::Win32::{
            Graphics::Gdi::{CreateCompatibleDC, DeleteDC, GetBkMode, GetTextColor},
            UI::WindowsAndMessaging::{DestroyWindow, WS_POPUP},
        };

        // SAFETY: 仅在当前测试线程创建并销毁不可见对话框、子控件与内存 DC。
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let owner = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                400,
                200,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let page = create_page_host(owner).unwrap();
            let guide = create_control(
                page,
                instance.into(),
                w!("STATIC"),
                LBL_DEFAULTS_GUIDE,
                p(PageKey::DefaultsGuide),
                WS_CHILD.0,
                WINDOW_EX_STYLE::default(),
            )
            .unwrap();
            let other = create_control(
                page,
                instance.into(),
                w!("STATIC"),
                LBL_EXPLORER,
                "Explorer",
                WS_CHILD.0,
                WINDOW_EX_STYLE::default(),
            )
            .unwrap();

            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid());
            let brush = page_host_proc(
                page,
                WM_CTLCOLORSTATIC,
                WPARAM(dc.0 as usize),
                LPARAM(guide.0 as isize),
            );
            assert_ne!(brush, 0, "顶部指引必须返回有效背景画刷");
            assert_eq!(GetBkMode(dc), TRANSPARENT.0 as i32);
            let actual_color = GetTextColor(dc).0;
            let expected_themed = font::secondary_text_color(true).0;
            let expected_classic = font::secondary_text_color(false).0;
            assert!(
                actual_color == expected_themed || actual_color == expected_classic,
                "顶部指引文字色应为可读次级文字色，实得 {actual_color:#010X}"
            );

            let ignored = page_host_proc(
                page,
                WM_CTLCOLORSTATIC,
                WPARAM(dc.0 as usize),
                LPARAM(other.0 as isize),
            );
            assert_eq!(ignored, 0, "其他静态控件必须交给系统默认 Tab 主题处理");

            let _ = DeleteDC(dc);
            let _ = DestroyWindow(owner);
        }
    }
}
