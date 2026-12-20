//! 纯原生 Windows 设置对话框：四个标签页（常规 / 大图缓存 / 默认应用 / 关于）。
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
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{COLORREF, ERROR_CANCELLED, HWND, LPARAM, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            COLOR_BTNFACE, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, DrawTextW,
            GetDC, GetMonitorInfoW, GetStockObject, GetSysColorBrush, HDC, HFONT, HGDIOBJ,
            HOLLOW_BRUSH, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                DRAWITEMSTRUCT, DrawThemeParentBackground, EM_SCROLLCARET, EM_SETSEL, ETDT_ENABLE,
                ETDT_USETABTEXTURE, EnableThemeDialogTexture, ICC_LINK_CLASS, ICC_LISTVIEW_CLASSES,
                ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, IsAppThemed,
                LM_GETIDEALSIZE, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW,
                LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNW,
                LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMTEXTW,
                LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_NOSORTHEADER, LVS_REPORT,
                LVS_SHOWSELALWAYS, LVS_SINGLESEL, LWS_TRANSPARENT, NM_CLICK, NM_RETURN, NMHDR,
                ODT_STATIC, SetScrollInfo, TASKDIALOGCONFIG, TCIF_TEXT, TCITEMW, TCM_ADJUSTRECT,
                TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCM_SETITEMW, TCN_SELCHANGE,
                TDCBF_NO_BUTTON, TDCBF_YES_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
                TaskDialogIndirect, WC_LINK, WC_LISTVIEWW, WC_TABCONTROLW,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::{
                BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CB_ADDSTRING,
                CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST,
                CreateDialogIndirectParamW, CreateWindowExW, DS_CONTROL, ES_AUTOHSCROLL,
                ES_READONLY, EndDialog, GWL_STYLE, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
                GetDlgItem, GetParent, GetWindowLongPtrW, GetWindowRect, HMENU, IDCANCEL, IDNO,
                IDYES, KillTimer, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MESSAGEBOX_STYLE,
                MessageBoxW, PostMessageW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN,
                SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL,
                SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos,
                SetWindowTextW, ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE,
                WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DESTROY,
                WM_DPICHANGED, WM_DRAWITEM, WM_GETTEXTLENGTH, WM_INITDIALOG, WM_MOUSEWHEEL,
                WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_TIMER, WM_VSCROLL, WS_BORDER, WS_CHILD,
                WS_CLIPSIBLINGS, WS_EX_CONTROLPARENT, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use crate::{
    i18n::{self, LanguageChoice, Locale, TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    settings::{
        BoundaryMode, CacheExpiry, InfoFileDefault, PrefField, Preference, Preferences,
        RestoreScope, settings_path,
    },
    window::{
        associations::{self, AssociationProbe, ExplorerVerbConflict},
        dialog_template::DialogTemplate,
        font::{self, FontSet},
    },
};

const REPO_URL: &str = "https://github.com/pachi-qwq/pixstride";
const AUTHOR_URL: &str = "https://github.com/pachi-qwq";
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
const SS_OWNERDRAW: u32 = 0x000D;
const SS_ETCHEDHORZ: u32 = 0x0010;

/// 设置窗口关闭后需要同步到主窗口的影响。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SettingsOutcome {
    pub(crate) language_changed: bool,
    pub(crate) startup_view_changed: bool,
    pub(crate) nearest_changed: bool,
    pub(crate) info_file_default_changed: bool,
    /// 用户点了「键盘和鼠标…」：先关闭设置窗，由主控接着打开键鼠窗避免两层模态。
    pub(crate) open_input_dialog: bool,
}

/// 打开同步模态设置对话框，停在 `initial` 那一页。
///
/// 页参数是给「首开超限大图 → 打开设置」那条路用的：从对话框跳过来的人已经知道要改什么，
/// 把他丢在「常规」页等于让他再找一遍。菜单与快捷键那两条入口传 `Tab::General`，行为不变。
pub(crate) fn show(
    owner: HWND,
    preferences: &mut Preferences,
    initial: Tab,
) -> Result<SettingsOutcome> {
    ensure_common_controls();
    // 只留四个标量的初值用于事后比对。`Preferences` 里有 `Option<PathBuf>`，
    // 不再是 `Copy`；为了读四个 bool/枚举把整份偏好连路径一起克隆不值当。
    let before = (
        preferences.language,
        preferences.startup_view,
        preferences.nearest,
        preferences.info_file_default,
    );
    let session = RefCell::new(Session::new(owner, preferences, initial));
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
    ) = {
        let state = session.borrow();
        (
            state.open_input_dialog,
            state.preferences.language != before.0,
            state.preferences.startup_view != before.1,
            state.preferences.nearest != before.2,
            state.preferences.info_file_default != before.3,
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
        open_input_dialog,
    })
}

fn ensure_common_controls() {
    static INIT: OnceLock<()> = OnceLock::new();
    let _ = INIT.get_or_init(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES | ICC_LISTVIEW_CLASSES | ICC_LINK_CLASS,
        };
        // SAFETY: icc 为栈上有效结构体，只注册本进程通用的 Tab、ListView 和 SysLink 窗口类。
        let _ = unsafe { InitCommonControlsEx(&raw const icc) };
    });
}

// ---------------------------------------------------------------------------
// 标签页与控件 ID（分页严格隔离，互不重叠）
// ---------------------------------------------------------------------------

/// 设置窗口的四页。顺序即 `SysTabControl32` 的下标，也是 `from_index` 的映射：
/// 「大图缓存」插在「常规」之后、「默认应用」之前——前两页是本产品自己的偏好，
/// 后两页一个讲 Windows 集成、一个是关于，把它们排在后面。「关于」永远最后。
///
/// 这个顺序没有落盘（每次打开都从调用方给的页开始，默认「常规」），所以调整它不会读坏任何用户配置。
/// 首开超限大图的对话框里那颗「打开设置」会把这里定位到「大图缓存」页，因此它对 `crate::app` 可见。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    General = 0,
    LargeCache = 1,
    Defaults = 2,
    About = 3,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::General, Tab::LargeCache, Tab::Defaults, Tab::About];

    fn from_index(index: isize) -> Option<Self> {
        match index {
            0 => Some(Self::General),
            1 => Some(Self::LargeCache),
            2 => Some(Self::Defaults),
            3 => Some(Self::About),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => p(PageKey::SettingsTabGeneral),
            Self::LargeCache => p(PageKey::SettingsTabLargeCache),
            Self::Defaults => t(TextKey::SettingsPageDefaults),
            Self::About => p(PageKey::SettingsTabAbout),
        }
    }

    /// 这一页的「恢复默认」管哪个范围。`None` 表示该页没有可恢复的持久偏好键，
    /// 页脚也就不放这颗按钮——放一颗点了没反应的按钮比不放更糟。
    fn restore_scope(self) -> Option<RestoreScope> {
        match self {
            Self::General => Some(RestoreScope::General),
            Self::LargeCache => Some(RestoreScope::LargeCache),
            Self::Defaults | Self::About => None,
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

// 大图缓存页控件（500..=519）。号段与其余三页严格不重叠，
// `page_control_sets_are_disjoint_and_complete` 会穷举比对。
const LBL_CACHE_GUIDE: u16 = 500;
const SEP_CACHE_1: u16 = 501;
const LBL_CACHE_DIR: u16 = 502;
const EDT_CACHE_DIR: u16 = 503;
const BTN_CACHE_BROWSE: u16 = 504;
const LBL_CACHE_LIMIT: u16 = 505;
const CMB_CACHE_LIMIT: u16 = 506;
const LBL_CACHE_EXPIRY: u16 = 507;
const CMB_CACHE_EXPIRY: u16 = 508;
const SEP_CACHE_2: u16 = 509;
const LBL_CACHE_USAGE: u16 = 510;
const LBL_CACHE_USAGE_VAL: u16 = 511;
const BTN_CACHE_CLEAR: u16 = 512;
// 「首次打开超限大图时先询问」的开关行。它必须在这一页：对话框里那颗
// 「以后不再询问」只能关掉询问，没有这一行用户就再也打不开它。
const CHK_CACHE_ASK: u16 = 513;

// 关于页控件（400..=419）
const LBL_ABOUT_NAME: u16 = 400;
const LBL_ABOUT_VERSION: u16 = 401;
const SEP_ABOUT: u16 = 402;
const LBL_ABOUT_LICENSE_KEY: u16 = 403;
const LBL_ABOUT_LICENSE_VAL: u16 = 404;
const LBL_ABOUT_ENV_KEY: u16 = 405;
const LBL_ABOUT_ENV_VAL: u16 = 406;
const LINK_CREDIT: u16 = 407;
const LBL_HEART: u16 = 408;

const GENERAL_CONTROLS: &[u16] = &[
    LBL_LANGUAGE,
    CMB_LANGUAGE,
    LBL_BOUNDARY,
    CMB_BOUNDARY,
    LBL_INFO_FILE_DEFAULT,
    CMB_INFO_FILE_DEFAULT,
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

const LARGE_CACHE_CONTROLS: &[u16] = &[
    LBL_CACHE_GUIDE,
    SEP_CACHE_1,
    LBL_CACHE_DIR,
    EDT_CACHE_DIR,
    BTN_CACHE_BROWSE,
    LBL_CACHE_LIMIT,
    CMB_CACHE_LIMIT,
    LBL_CACHE_EXPIRY,
    CMB_CACHE_EXPIRY,
    CHK_CACHE_ASK,
    SEP_CACHE_2,
    LBL_CACHE_USAGE,
    LBL_CACHE_USAGE_VAL,
    BTN_CACHE_CLEAR,
];

const ABOUT_CONTROLS: &[u16] = &[
    LBL_ABOUT_NAME,
    LBL_ABOUT_VERSION,
    LINK_CREDIT,
    LBL_HEART,
    SEP_ABOUT,
    LBL_ABOUT_LICENSE_KEY,
    LBL_ABOUT_LICENSE_VAL,
    LBL_ABOUT_ENV_KEY,
    LBL_ABOUT_ENV_VAL,
];

const FOOTER_GENERAL: &[u16] = &[BTN_INPUT_BINDINGS, BTN_RESTORE_DEFAULTS];
/// 「大图缓存」页的页脚只有一颗「恢复默认」：这一页没有别的全局动作，
/// 硬凑第二颗按钮只会让用户猜它干什么。按钮本身复用外壳号段的 `BTN_RESTORE_DEFAULTS`，
/// 与「常规」页是同一颗控件，只是两页从不同时显示它。
const FOOTER_LARGE_CACHE: &[u16] = &[BTN_RESTORE_DEFAULTS];
const FOOTER_DEFAULTS: &[u16] = &[BTN_OPEN_WINDOWS_DEFAULTS, BTN_REFRESH_DEFAULTS];
const FOOTER_ABOUT: &[u16] = &[BTN_OPEN_REPO, BTN_OPEN_LICENSE];

fn page_controls(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => GENERAL_CONTROLS,
        Tab::LargeCache => LARGE_CACHE_CONTROLS,
        Tab::Defaults => DEFAULTS_CONTROLS,
        Tab::About => ABOUT_CONTROLS,
    }
}

fn footer_controls(tab: Tab) -> &'static [u16] {
    match tab {
        Tab::General => FOOTER_GENERAL,
        Tab::LargeCache => FOOTER_LARGE_CACHE,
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

/// 「当前占用」那一格的读数。三种状态分得很开：还没缓存、有缓存、读不出来。
///
/// 把「读不出来」显示成 `0 B` 是最坏的选择——用户会以为缓存是空的，
/// 于是既不明白磁盘为什么被占着，也不敢点「清空」。宁可如实说读不出来。
#[derive(Clone, Debug, PartialEq, Eq)]
enum CacheUsageReading {
    /// 连缓存根目录都定不下来（`%LOCALAPPDATA%` 缺失等），无从统计。
    NoRoot,
    Empty,
    Value {
        bytes: u64,
        entries: usize,
    },
    Failed(String),
}

impl CacheUsageReading {
    /// 同步读一次占用。缓存根目录不存在时按空缓存算（`cache::usage` 已经把
    /// 「目录还没建出来」和「真的没缓存」归成一类），其余 I/O 失败如实记下来。
    fn read(root: Option<&Path>) -> Self {
        let Some(root) = root else {
            return Self::NoRoot;
        };
        match crate::large::cache::usage(root) {
            Ok(usage) if usage.entries == 0 && usage.bytes == 0 => Self::Empty,
            Ok(usage) => Self::Value {
                bytes: usage.bytes,
                entries: usage.entries,
            },
            Err(error) => Self::Failed(format!("{error:#}")),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::NoRoot | Self::Empty => p(PageKey::SettingsCacheUsageEmpty).to_owned(),
            Self::Value { bytes, entries } => formatted(
                PageKey::SettingsCacheUsageValue,
                &[
                    &crate::window::info::file_size_label(*bytes),
                    &entries.to_string(),
                ],
            ),
            Self::Failed(reason) => formatted(PageKey::SettingsCacheUsageFailed, &[reason]),
        }
    }

    /// 是否**确定**没有东西可清。`handle_clear_cache` 据此决定要不要弹确认框：
    /// 确定是空的就直接回一句「还没有缓存」，别让用户在「这将删除 0 B」上点是或否。
    ///
    /// `Failed` 刻意不算空——读不出来的时候我们并不知道有没有缓存，
    /// 那种情况仍然要走确认框，由用户自己决定。按钮本身不灰掉：
    /// 灰掉会让人觉得功能坏了，而且读数是切页时取的，可能已经过时。
    fn is_empty(&self) -> bool {
        matches!(self, Self::NoRoot | Self::Empty)
    }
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
    // 旧别名与按格式的专属 ProgID 都归属 Pixstride，判定名单由 associations 单源提供。
    if prog_id.is_some_and(associations::owns_prog_id) {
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
// 单行 EDIT 从上边框排字，额外高度只会留在字下方。与右侧按钮按中心排布。
const EDIT_H: i32 = 21;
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
    /// 「大图缓存」页左列四个行标签里最宽的那个。四行共用一个左列宽度，
    /// 否则下拉框与路径框的左边缘对不齐，看起来像排版坏了。
    cache_label_w: i32,
    cache_browse_w: i32,
    cache_clear_w: i32,
    cache_guide_h: i32,
    cache_guide_narrow_h: i32,
    open_folder_w: i32,
    add_btn_w: i32,
    remove_btn_w: i32,
    about_key_w: i32,
    credit_size: (i32, i32),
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
                let edit_y = y + (BTN_H - EDIT_H + 1) / 2;
                page_slots.push((EDT_CONFIG_PATH, (PAGE_PAD, edit_y, edit_w, EDIT_H)));
                page_slots.push((
                    BTN_CONFIG_OPEN_FOLDER,
                    (PAGE_PAD + edit_w + BTN_GAP, y, btn_w, BTN_H),
                ));
                y += BTN_H;
            }
            y + PAGE_PAD
        }
        Tab::LargeCache => {
            // 顶部说明与「默认应用」页同一套写法：按当前内容宽度算折行高度，
            // 滚动条出现导致内容宽度变窄时会用 narrow 那一档重算，不会被裁掉最后一行。
            let guide_h = if inner_w < BASE_INNER_W {
                inputs.cache_guide_narrow_h
            } else {
                inputs.cache_guide_h
            }
            .max(line_h);

            let mut y = PAGE_PAD;
            page_slots.push((LBL_CACHE_GUIDE, (PAGE_PAD, y, inner_w, guide_h)));
            y += guide_h + 10;

            page_slots.push((SEP_CACHE_1, (PAGE_PAD, y, inner_w, SEP_H)));
            y += SEP_H + 10;

            // 左列四行共用一个标签宽度，右边缘因此对齐；夹在 [72, 152] 与常规页同一口径。
            let label_w = inputs.cache_label_w.clamp(72, 152);
            let field_x = PAGE_PAD + label_w + 10;

            // 第 1 行：缓存位置。只读路径框 + 浏览按钮，排布与垂直居中写法
            // 直接照常规页「配置文件」那一行（EDT_CONFIG_PATH / BTN_CONFIG_OPEN_FOLDER）：
            // 单行 EDIT 从上边框排字，多给的高度只会留在字下方，所以按中心对齐按钮。
            let browse_w = inputs.cache_browse_w.clamp(BTN_MIN_W, 160);
            let dir_w = (inner_w - label_w - 10 - browse_w - BTN_GAP).max(120);
            let dir_y = y + (BTN_H - EDIT_H + 1) / 2;
            page_slots.push((
                LBL_CACHE_DIR,
                (PAGE_PAD, y + (BTN_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((EDT_CACHE_DIR, (field_x, dir_y, dir_w, EDIT_H)));
            page_slots.push((
                BTN_CACHE_BROWSE,
                (field_x + dir_w + BTN_GAP, y, browse_w, BTN_H),
            ));
            y += BTN_H + 8;

            // 第 2、3 行：两个下拉。与常规页的下拉行同宽同高，切页时右边缘不跳。
            let combo_w = (inner_w - label_w - 10).max(160);
            page_slots.push((
                LBL_CACHE_LIMIT,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_CACHE_LIMIT, (field_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 8;

            page_slots.push((
                LBL_CACHE_EXPIRY,
                (PAGE_PAD, y + (COMBO_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((CMB_CACHE_EXPIRY, (field_x, y, combo_w, COMBO_H)));
            y += COMBO_H + 8;

            // 第 4 行：超限先询问。复选框占整行宽度，与常规页那四条勾选行同一排法，
            // 所以它不需要挤进左列标签的宽度账里。
            page_slots.push((CHK_CACHE_ASK, (PAGE_PAD, y, inner_w, ROW_H)));
            y += ROW_H + 12;

            page_slots.push((SEP_CACHE_2, (PAGE_PAD, y, inner_w, SEP_H)));
            y += SEP_H + 10;

            // 第 4 行：当前占用读数 + 清空按钮。读数在左、按钮在右，
            // 按钮宽度按文案量出来，读数占掉剩下的全部宽度。
            let clear_w = inputs.cache_clear_w.max(BTN_MIN_W);
            let value_w = (inner_w - label_w - 10 - clear_w - BTN_GAP).max(80);
            page_slots.push((
                LBL_CACHE_USAGE,
                (PAGE_PAD, y + (BTN_H - line_h) / 2, label_w, line_h),
            ));
            page_slots.push((
                LBL_CACHE_USAGE_VAL,
                (field_x, y + (BTN_H - line_h) / 2, value_w, line_h),
            ));
            page_slots.push((
                BTN_CACHE_CLEAR,
                (PAGE_PAD + inner_w - clear_w, y, clear_w, BTN_H),
            ));
            y += BTN_H;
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
            y += line_h + 4;
            let (width, height) = inputs.credit_size;
            let width = width.min(inner_w - line_h - 3).max(1);
            let height = height.max(line_h);
            page_slots.push((LINK_CREDIT, (PAGE_PAD, y, width, height)));
            page_slots.push((
                LBL_HEART,
                (PAGE_PAD + width + 3, y + height - line_h, line_h, line_h),
            ));
            y += height + 12;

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
        Tab::LargeCache => {
            // 只有右侧一颗「恢复默认」，与常规页同一颗控件、同一个位置，切页时不跳。
            let right_w = inputs.footer_right_w.max(BTN_MIN_W);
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
    positioned: bool,
    open_input_dialog: bool,
    config_path: Option<String>,
    /// 当前**生效**的缓存根目录（env > 设置 > 默认），`None` = 三处都定不下来。
    /// 显示的是生效值而不是「用户选的那个」：探针注入 `PIXSTRIDE_TILE_CACHE` 时
    /// 两者不一致，给用户看一个程序其实没在用的路径等于撒谎。
    cache_root: Option<PathBuf>,
    /// 「当前占用」那一格的读数。
    cache_usage: CacheUsageReading,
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
    fn new(owner: HWND, preferences: &'a mut Preferences, initial: Tab) -> Self {
        // 先在还只持有不可变借用的时候把缓存根目录与占用读出来：
        // 下面 `Self { preferences, .. }` 会把这个 `&mut` 移进结构体，
        // 之后再想读 `preferences` 就是「同时可变与不可变借用」，编译不过。
        let cache_root = crate::large::worker::effective_cache_root(preferences);
        let cache_usage = CacheUsageReading::read(cache_root.as_deref());
        Self {
            owner,
            preferences,
            tab: initial,
            page_host: HWND::default(),
            tab_hwnd: HWND::default(),
            fonts: None,
            dpi: 96,
            locale: i18n::current_locale(),
            positioned: false,
            open_input_dialog: false,
            config_path: settings_path(),
            cache_root,
            cache_usage,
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
    /// 打开文件夹选择器挑缓存目录。必须在释放 `RefCell<Session>` 借用之后跑：
    /// 它是一个嵌套模态循环，期间本对话框还会收消息，持着可变借用会撞重入。
    PickCacheFolder,
    /// 弹「清空缓存」确认框，答是之后才真删。同样必须延迟到借用释放之后。
    ConfirmClearCache,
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

/// 用控件的行高缩放心形，避免缺字或单色表情。画刷和 DC 均由系统持有。
fn draw_credit_heart(item: &DRAWITEMSTRUCT) {
    use windows::Win32::Graphics::Gdi::{
        BeginPath, DC_BRUSH, EndPath, FillPath, FillRect, PolyBezier, SetDCBrushColor,
    };
    let dc = item.hDC;
    let r = item.rcItem;
    let side = (r.right - r.left).min(r.bottom - r.top);
    let point = |x, y| POINT {
        x: r.left + (x * side + 50) / 100,
        y: r.top + (y * side + 50) / 100,
    };
    let outline = [
        point(50, 87),
        point(42, 79),
        point(7, 54),
        point(7, 35),
        point(7, 11),
        point(35, 6),
        point(50, 26),
        point(65, 6),
        point(93, 11),
        point(93, 35),
        point(93, 54),
        point(58, 79),
        point(50, 87),
    ];
    // SAFETY: WM_DRAWITEM 期间控件与 DC 有效，轮廓点在同步绘制时存活，返回前恢复原画刷和颜色。
    unsafe {
        if DrawThemeParentBackground(item.hwndItem, dc, None).is_err() {
            FillRect(dc, &r, GetSysColorBrush(COLOR_BTNFACE));
        }
        let old = SelectObject(dc, GetStockObject(DC_BRUSH));
        const HEART_PINK: COLORREF = COLORREF(0x009267F5);
        let color = SetDCBrushColor(dc, HEART_PINK);
        if BeginPath(dc).as_bool() {
            let _ = PolyBezier(dc, &outline);
            let _ = EndPath(dc);
            let _ = FillPath(dc);
        }
        SetDCBrushColor(dc, color);
        SelectObject(dc, old);
    }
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
        WM_DRAWITEM if wparam.0 == usize::from(LBL_HEART) && lparam.0 != 0 => {
            // SAFETY: 系统在本次 WM_DRAWITEM 回调期间提供有效的 DRAWITEMSTRUCT。
            let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if item.CtlType == ODT_STATIC && item.CtlID == u32::from(LBL_HEART) {
                draw_credit_heart(item);
                return 1;
            }
            0
        }
        WM_NOTIFY if wparam.0 == usize::from(LINK_CREDIT) && lparam.0 != 0 => {
            // SAFETY: 通知头只在本线程处理 WM_NOTIFY 期间读取，page 是当前子对话框。
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if matches!(header.code, NM_CLICK | NM_RETURN)
                && Some(header.hwndFrom) == dlg_item(page, LINK_CREDIT)
                // SAFETY: page 在同步通知期间仍属于本线程。
                && let Ok(dialog) = unsafe { GetParent(page) }
                && with_session(dialog, |s| s.tab == Tab::About) == Some(true)
            {
                execute_deferred(dialog, DeferredAction::OpenShell(AUTHOR_URL.to_owned()));
                return 1;
            }
            0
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
            if let Ok(parent) = unsafe { GetParent(page) }
                && !parent.is_invalid()
            {
                let _ = unsafe { SendMessageW(parent, WM_COMMAND, Some(wparam), Some(lparam)) };
                return 1;
            }
            0
        }
        WM_VSCROLL => {
            // SAFETY: 同步转发垂直滚动请求给主设置对话框处理。
            if let Ok(parent) = unsafe { GetParent(page) }
                && !parent.is_invalid()
            {
                let _ = unsafe {
                    SendMessageW(parent, WM_APP_PAGE_SCROLL, Some(wparam), Some(LPARAM(0)))
                };
                return 1;
            }
            0
        }
        WM_MOUSEWHEEL => {
            // SAFETY: 同步转发滚轮滚动请求给主设置对话框处理。
            if let Ok(parent) = unsafe { GetParent(page) }
                && !parent.is_invalid()
            {
                let handled = unsafe {
                    SendMessageW(parent, WM_APP_PAGE_SCROLL, Some(wparam), Some(LPARAM(1)))
                }
                .0;
                if handled != 0 {
                    return 1;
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
    super::app_icon::on_message(dialog, message, wparam);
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
                    if let Some(next) = Tab::from_index(selected)
                        && next != session.tab
                    {
                        session.tab = next;
                        session.page_scroll_y = 0;
                        apply_tab(dialog, session);
                        if next == Tab::Defaults && !session.probing {
                            start_probe(dialog, session);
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
        DeferredAction::PickCacheFolder => {
            // 嵌套模态在这里跑，此刻没有持 Session 借用。
            let picked = pick_cache_folder(dialog);
            let failure = match picked {
                Ok(None) => None,
                Ok(Some(dir)) => with_session(dialog, |session| {
                    match session.preferences.set_large_cache_dir(Some(dir)) {
                        Ok(()) => {
                            // 生效根目录可能因 env 注入而不等于刚选的目录，
                            // 所以整页重读一次，路径框显示的始终是真正在用的那个。
                            refresh_cache_page(session);
                            apply_tab(dialog, session);
                            None
                        }
                        Err(error) => {
                            refresh_cache_page(session);
                            Some(formatted(
                                PageKey::SettingsCacheDirFailed,
                                &[&format!("{error:#}")],
                            ))
                        }
                    }
                })
                .flatten(),
                Err(error) => Some(formatted(
                    PageKey::SettingsCacheDirFailed,
                    &[&format!("{error:#}")],
                )),
            };
            if let Some(message) = failure {
                show_warning(dialog, &message);
            }
        }
        DeferredAction::ConfirmClearCache => handle_clear_cache(dialog),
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

    // 4b. 大图缓存页控件（顶部说明 + 路径行 + 两个下拉 + 占用读数与清空按钮）
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_GUIDE,
        p(PageKey::SettingsCacheGuide),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    for id in [SEP_CACHE_1, SEP_CACHE_2] {
        create_control(
            page_host,
            instance,
            w!("STATIC"),
            id,
            "",
            WS_CHILD.0 | SS_ETCHEDHORZ,
            WINDOW_EX_STYLE::default(),
        )?;
    }
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_DIR,
        p(PageKey::SettingsCacheDirShort),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    // 路径框只读：缓存位置靠「浏览…」选，不靠手打。手打的路径写错了，
    // 下一次开大图才失败，用户根本联想不到是这里输错了一个字母。
    create_control(
        page_host,
        instance,
        w!("EDIT"),
        EDT_CACHE_DIR,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_BORDER.0 | (ES_READONLY | ES_AUTOHSCROLL) as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        BTN_CACHE_BROWSE,
        p(PageKey::SettingsCacheBrowse),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_LIMIT,
        p(PageKey::SettingsCacheLimitShort),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_CACHE_LIMIT,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_EXPIRY,
        p(PageKey::SettingsCacheExpiry),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("COMBOBOX"),
        CMB_CACHE_EXPIRY,
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        CHK_CACHE_ASK,
        p(PageKey::SettingsAskBeforeLargeCache),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_USAGE,
        p(PageKey::SettingsCacheUsageShort),
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_CACHE_USAGE_VAL,
        "",
        WS_CHILD.0,
        WINDOW_EX_STYLE::default(),
    )?;
    create_control(
        page_host,
        instance,
        w!("BUTTON"),
        BTN_CACHE_CLEAR,
        p(PageKey::SettingsCacheClear),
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
        WC_LINK,
        LINK_CREDIT,
        &format!(r#"Made by <a href="{AUTHOR_URL}">Pachi</a> with Codex and"#),
        WS_CHILD.0 | WS_TABSTOP.0 | LWS_TRANSPARENT,
        WINDOW_EX_STYLE::default(),
    )?;
    // 静态控件保留可读的字符。GDI 不保证系统消息字体能画出彩色表情。
    create_control(
        page_host,
        instance,
        w!("STATIC"),
        LBL_HEART,
        "🩷",
        WS_CHILD.0 | SS_OWNERDRAW,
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
    if !force && session.fonts.is_some() && session.dpi == dpi && session.locale == locale {
        return;
    }
    session.dpi = dpi;
    session.locale = locale;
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
    for id in Tab::ALL.into_iter().flat_map(page_controls) {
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
    for id in [EDT_CONFIG_PATH, EDT_CACHE_DIR] {
        if let Some(edit) = dlg_item(session.page_host, id) {
            font::apply_edit_padding(edit, dpi as i32, false);
        }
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
    for id in Tab::ALL.into_iter().flat_map(page_controls) {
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

fn credit_size(session: &Session<'_>, line_h: i32) -> (i32, i32) {
    if session.tab != Tab::About {
        return (0, 0);
    }
    // 为滚动条和粉心留出宽度，字体变更后让 SysLink 自己测量带链接的文本。
    let max_width = (NARROW_INNER_W - line_h - 3).max(1);
    if let Some(link) = dlg_item(session.page_host, LINK_CREDIT) {
        let mut size = SIZE::default();
        // SAFETY: link 是本线程已挂上消息字体的 SysLink，size 在同步查询期间可写。
        unsafe {
            SendMessageW(
                link,
                LM_GETIDEALSIZE,
                Some(WPARAM(sc(session.dpi, max_width) as usize)),
                Some(LPARAM((&raw mut size) as isize)),
            );
        }
        if size.cx > 0 && size.cy > 0 {
            return (
                unpip_up(size.cx, session.dpi),
                unpip_up(size.cy, session.dpi),
            );
        }
    }
    (
        measure_dip(session, "Made by Pachi with Codex and") + 2,
        line_h,
    )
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
        // 这一页页脚只有右侧一颗「恢复默认」，左侧留空（宽度 0 会被 max(BTN_MIN_W) 兜住，
        // 但该页的 footer_slots 根本不排左按钮，所以这里给 0 就够）。
        Tab::LargeCache => (
            0,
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
    let cache_guide = p(PageKey::SettingsCacheGuide);
    LayoutInputs {
        has_config_path: session.config_path.is_some(),
        has_explorer_status: session.explorer_status.is_some(),
        lang_label_w: measure_dip(session, p(PageKey::SettingsDisplayLanguage)),
        boundary_label_w: measure_dip(session, p(PageKey::SettingsGroupBoundary)),
        info_file_label_w: measure_dip(session, p(PageKey::SettingsInfoFileDefault)),
        cache_label_w: measure_dip(session, p(PageKey::SettingsCacheDirShort))
            .max(measure_dip(session, p(PageKey::SettingsCacheLimitShort)))
            .max(measure_dip(session, p(PageKey::SettingsCacheExpiry)))
            .max(measure_dip(session, p(PageKey::SettingsCacheUsageShort))),
        cache_browse_w: button_dip(session, p(PageKey::SettingsCacheBrowse)),
        cache_clear_w: button_dip(session, p(PageKey::SettingsCacheClear)),
        cache_guide_h: measure_wrapped_dip(session, cache_guide, BASE_INNER_W, line_h),
        cache_guide_narrow_h: measure_wrapped_dip(session, cache_guide, NARROW_INNER_W, line_h),
        open_folder_w: button_dip(session, p(PageKey::SettingsOpenFolderShort)),
        add_btn_w: button_dip(session, t(TextKey::SettingsExplorerAdd)),
        remove_btn_w: button_dip(session, t(TextKey::SettingsExplorerRemove)),
        about_key_w,
        credit_size: credit_size(session, line_h.max(16)),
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
        .chain(LARGE_CACHE_CONTROLS)
        .chain(DEFAULTS_CONTROLS)
        .chain(ABOUT_CONTROLS)
    {
        let visible = active_page.contains(id)
            && match *id {
                SEP_CONFIG | LBL_CONFIG | EDT_CONFIG_PATH | BTN_CONFIG_OPEN_FOLDER => {
                    session.config_path.is_some()
                }
                LBL_EXPLORER_STATUS => session.explorer_status.is_some(),
                // 缓存根目录定不下来时，路径行与占用行都藏起来，只留两个下拉：
                // 显示一个空路径框和一个「还没有缓存」会把「压根不知道缓存在哪」
                // 伪装成「缓存是空的」，那是两件完全不同的事。
                LBL_CACHE_DIR | EDT_CACHE_DIR | BTN_CACHE_BROWSE => session.cache_root.is_some(),
                SEP_CACHE_2 | LBL_CACHE_USAGE | LBL_CACHE_USAGE_VAL | BTN_CACHE_CLEAR => {
                    session.cache_root.is_some()
                }
                _ => true,
            };
        show_control(session.page_host, *id, visible);
    }
    let active_footer = footer_controls(session.tab);
    for id in FOOTER_GENERAL
        .iter()
        .chain(FOOTER_LARGE_CACHE)
        .chain(FOOTER_DEFAULTS)
        .chain(FOOTER_ABOUT)
    {
        show_control(dialog, *id, active_footer.contains(id));
    }
    // 切到这一页时重读一次占用：用户可能刚在别处清过缓存，
    // 或者另一个 Pixstride 实例正在建。读数很便宜（一次目录列举 + 若干次属性查询），
    // 不值得为省它显示一个可能已经过时的数字。
    if session.tab == Tab::LargeCache {
        refresh_cache_page(session);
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
        let actual_h = if *id == CMB_LANGUAGE || *id == CMB_BOUNDARY || *id == CMB_INFO_FILE_DEFAULT
        {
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

    let path_edit = match session.tab {
        Tab::General if session.config_path.is_some() => Some(EDT_CONFIG_PATH),
        Tab::LargeCache if session.cache_root.is_some() => Some(EDT_CACHE_DIR),
        _ => None,
    };
    // 初建的编辑框只有 10px 宽。等布局定好宽度后再补内边距、滚到末尾，
    // 避免首次切到缓存页时，按旧宽度滚动后只剩最后一个字符。
    if let Some(id) = path_edit
        && let Some(edit) = dlg_item(session.page_host, id)
    {
        font::apply_edit_padding(edit, dpi as i32, false);
        scroll_edit_to_tail(session.page_host, id);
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

/// 把只读单行路径框滚到末尾。两个路径框（配置文件、缓存位置）共用这一条：
/// 路径通常比框宽，不滚到末尾用户看到的就是盘符，而盘符恰恰是最没信息量的一段。
fn scroll_edit_to_tail(page: HWND, id: u16) {
    let Some(edit) = dlg_item(page, id) else {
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

/// 缓存上限下拉提供的档位。合法范围是 1..=10（与 `PIXSTRIDE_TILE_CACHE_GIB` 同一口径），
/// 但界面上只摆这四档：给用户 10 个选项去猜「多大才够」没有意义，
/// 2 GiB 是既有默认，4/8/10 覆盖「我确实要开更大的图」这三档真实需求。
const CACHE_LIMIT_CHOICES: [u64; 4] = [2, 4, 8, 10];

/// 纯函数：当前上限对应的那份档位表。当前值不在提供的四档里时（手改配置文件写成
/// 3、5 之类，解析层认，因为它在 1..=10 内），把它按序插进去——下拉必须显示
/// **真实生效**的值，只显示最近的合法档位会让用户以为自己是 4 GiB 而实际是 3 GiB。
///
/// 单独拆出来是因为 `CBN_SELCHANGE` 的处理也要用它反查下标：那里绝不能再调
/// 「填下拉」那一份，在处理下拉自己的通知时重填它会把选区抹掉、甚至再触发一次通知。
fn cache_limit_choices(current: u64) -> Vec<u64> {
    let mut choices: Vec<u64> = CACHE_LIMIT_CHOICES.into();
    if !choices.contains(&current) {
        choices.push(current);
        choices.sort_unstable();
    }
    choices
}

/// 填缓存上限下拉，档位取自 [`cache_limit_choices`]。
fn populate_cache_limit_combo(page: HWND, current: u64) {
    let choices = cache_limit_choices(current);
    let Some(combo) = dlg_item(page, CMB_CACHE_LIMIT) else {
        return;
    };
    // SAFETY: 清空并重填缓存上限下拉项，顺序与 `choices` 一致。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let mut selected = 0usize;
    for (index, gib) in choices.iter().enumerate() {
        // 单位符号 GiB 是 IEC 二进制前缀，两种语言写法相同，因此不走文案键——
        // 与 `info::file_size_label` 里 B/KiB/MiB/GiB 的既有处理一致。
        let label = format!("{gib} GiB");
        let wide = WideString::new(&label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        if *gib == current {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

/// 填自动清理下拉，顺序与 `CacheExpiry::VALUES` 一致；返回该顺序，
/// 供命令处理按下标反查档位（不靠硬编码下标，表里加档位时两边一起动）。
fn populate_cache_expiry_combo(page: HWND, current: CacheExpiry) {
    let Some(combo) = dlg_item(page, CMB_CACHE_EXPIRY) else {
        return;
    };
    // SAFETY: 清空并重填自动清理下拉项。
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, None, None);
    }
    let mut selected = 0usize;
    for (index, (expiry, _key)) in CacheExpiry::VALUES.iter().enumerate() {
        let label = match expiry {
            CacheExpiry::Never => p(PageKey::SettingsCacheExpiryNever).to_owned(),
            CacheExpiry::Days(days) => {
                formatted(PageKey::SettingsCacheExpiryDays, &[&days.to_string()])
            }
        };
        let wide = WideString::new(&label);
        // SAFETY: wide 活到同步 CB_ADDSTRING 返回。
        let _ = unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                None,
                Some(LPARAM(wide.pcwstr().0 as isize)),
            )
        };
        // 当前档位不在表里时（理论上 decode 已经挡掉，这里兜一层）选中默认的 90 天，
        // 而不是停在第 0 项「从不清理」——那会让用户以为自己选了永不清理。
        if *expiry == current || (current.key() == "90d" && *expiry == CacheExpiry::Days(90)) {
            selected = index;
        }
    }
    // SAFETY: 设置下拉当前选中下标。
    let _ = unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}

/// 刷新「大图缓存」页上会变的三格：路径框、两个下拉、占用读数。
///
/// 每次切到这一页、改完任何一项、以及清空缓存之后都走这里，保证界面与
/// `Preferences`／磁盘上的真实占用不分叉。
fn refresh_cache_page(session: &mut Session<'_>) {
    session.cache_root = crate::large::worker::effective_cache_root(session.preferences);
    session.cache_usage = CacheUsageReading::read(session.cache_root.as_deref());
    let page = session.page_host;
    let (gib, expiry) = (
        session.preferences.large_cache_gib,
        session.preferences.cache_expiry,
    );
    // 路径框显示生效目录；定不下来时该整行已被 apply_tab 藏起来，这里退回一句说明。
    let text = session.cache_root.as_ref().map_or_else(
        || p(PageKey::SettingsCacheDefaultDir).to_owned(),
        |root| root.display().to_string(),
    );
    let usage = session.cache_usage.text();
    set_text(page, EDT_CACHE_DIR, &text);
    // 已布局的缓存页可直接更新滚动位置，首次切页交给 relayout 按最终宽度处理。
    if session.tab == Tab::LargeCache
        && session
            .page_slot_rects_px
            .iter()
            .any(|slot| slot.0 == EDT_CACHE_DIR)
    {
        scroll_edit_to_tail(page, EDT_CACHE_DIR);
    }
    populate_cache_limit_combo(page, gib);
    populate_cache_expiry_combo(page, expiry);
    set_text(page, LBL_CACHE_USAGE_VAL, &usage);
}

fn sync_preference_controls(session: &Session<'_>) {
    // 借用而不是拷贝：`Preferences` 里有 `Option<PathBuf>`，不再是 `Copy`，
    // 而这里只读四个标志位，没必要为刷一次控件状态克隆一条路径。
    let prefs = &*session.preferences;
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
    set_check(
        session.page_host,
        CHK_CACHE_ASK,
        prefs.ask_before_large_cache,
    );
    populate_language_combo(session.page_host, prefs.language);
    populate_boundary_combo(session.page_host, prefs.boundary);
    populate_info_file_default_combo(session.page_host, prefs.info_file_default);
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
        LBL_CACHE_GUIDE,
        p(PageKey::SettingsCacheGuide),
    );
    set_text(
        session.page_host,
        LBL_CACHE_DIR,
        p(PageKey::SettingsCacheDirShort),
    );
    set_text(
        session.page_host,
        BTN_CACHE_BROWSE,
        p(PageKey::SettingsCacheBrowse),
    );
    set_text(
        session.page_host,
        LBL_CACHE_LIMIT,
        p(PageKey::SettingsCacheLimitShort),
    );
    set_text(
        session.page_host,
        LBL_CACHE_EXPIRY,
        p(PageKey::SettingsCacheExpiry),
    );
    set_text(
        session.page_host,
        CHK_CACHE_ASK,
        p(PageKey::SettingsAskBeforeLargeCache),
    );
    set_text(
        session.page_host,
        LBL_CACHE_USAGE,
        p(PageKey::SettingsCacheUsageShort),
    );
    set_text(
        session.page_host,
        BTN_CACHE_CLEAR,
        p(PageKey::SettingsCacheClear),
    );
    // 路径、两个下拉与占用读数都跟着语言走（下拉项与占用文案都是本地化字符串），
    // 所以热切换语言时要整页重填一次，不能只改静态标签。
    refresh_cache_page(session);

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
        (CHK_REMEMBER_WINDOW, BN_CLICKED) => {
            (true, toggle_pref(session, Preference::RememberWindow))
        }
        (CHK_STARTUP_NATIVE, BN_CLICKED) => (true, toggle_pref(session, Preference::NativePixels)),
        (CHK_DEFAULT_NEAREST, BN_CLICKED) => (true, toggle_pref(session, Preference::Nearest)),
        (CHK_CONFIRM_RECYCLE, BN_CLICKED) => {
            (true, toggle_pref(session, Preference::ConfirmRecycle))
        }
        (CHK_CACHE_ASK, BN_CLICKED) => (true, toggle_ask_before_large_cache(session)),
        (BTN_CONFIG_OPEN_FOLDER, BN_CLICKED) => {
            if let Some(path) = session.config_path.as_deref()
                && let Some(dir) = Path::new(path).parent()
            {
                return (true, DeferredAction::OpenShell(dir.display().to_string()));
            }
            (true, DeferredAction::None)
        }
        (CMB_CACHE_LIMIT, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_CACHE_LIMIT) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                // 下标要对着**填下拉时那份**档位表反查，不能硬编码 0..=3：
                // 当前值不在四档里时 `cache_limit_choices` 会把它插进去，表就变长了。
                // 这里只算表、不碰下拉本身——正在处理它自己的通知，重填会抹掉选区。
                let choices = cache_limit_choices(session.preferences.large_cache_gib);
                if index >= 0
                    && let Some(&gib) = choices.get(index as usize)
                {
                    return (true, set_large_cache_gib(session, gib));
                }
            }
            (true, DeferredAction::None)
        }
        (CMB_CACHE_EXPIRY, CBN_SELCHANGE) => {
            if let Some(combo) = dlg_item(session.page_host, CMB_CACHE_EXPIRY) {
                // SAFETY: 读取下拉框当前选中下标。
                let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
                // 顺序与 `CacheExpiry::VALUES` 一致，由 `populate_cache_expiry_combo` 保证。
                if index >= 0
                    && let Some(&(expiry, _)) = CacheExpiry::VALUES.get(index as usize)
                {
                    return (true, set_cache_expiry(session, expiry));
                }
            }
            (true, DeferredAction::None)
        }
        (BTN_CACHE_BROWSE, BN_CLICKED) => (true, DeferredAction::PickCacheFolder),
        (BTN_CACHE_CLEAR, BN_CLICKED) => (true, DeferredAction::ConfirmClearCache),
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

/// 勾选「首次打开超限大图时先询问」。
///
/// 这条不走 `toggle_pref`：那个函数吃的是 `Preference` 枚举（对应 `enabled()` 那一组开关），
/// 而超限询问有自己的一对读写方法（`ask_before_large_cache` 与
/// `set_ask_before_large_cache`），落盘键也不同。行为与 `toggle_pref` 一致：
/// 先改内存再落盘，无论写盘成没成都按内存真值回刷控件，避免界面与磁盘分叉。
fn toggle_ask_before_large_cache(session: &mut Session<'_>) -> DeferredAction {
    let next = !session.preferences.ask_before_large_cache;
    let result = session.preferences.set_ask_before_large_cache(next);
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

/// 改缓存上限。无论写盘成功与否都按内存真值回刷整页：
/// 失败时下拉要弹回原值，用户看到的必须始终是「实际生效的那个」。
fn set_large_cache_gib(session: &mut Session<'_>, gib: u64) -> DeferredAction {
    let result = session.preferences.set_large_cache_gib(gib);
    refresh_cache_page(session);
    match result {
        Ok(()) => DeferredAction::None,
        Err(error) => DeferredAction::ShowWarning(formatted(
            PageKey::ErrorPreferenceSaveFailed,
            &[&format!("{error:#}")],
        )),
    }
}

/// 改自动清理档位。同上，失败也要回刷。
fn set_cache_expiry(session: &mut Session<'_>, expiry: CacheExpiry) -> DeferredAction {
    let result = session.preferences.set_cache_expiry(expiry);
    refresh_cache_page(session);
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
        PrefField::JumpWindow => p(PageKey::SettingsJumpWindowSize),
        PrefField::LargeCacheDir => p(PageKey::SettingsLargeCacheDir),
        PrefField::LargeCacheGib => p(PageKey::SettingsLargeCacheLimit),
        PrefField::CacheExpiry => p(PageKey::SettingsCacheExpiry),
        PrefField::AskBeforeLargeCache => p(PageKey::SettingsAskBeforeLargeCache),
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

/// 确认框标题要点名**当前页**：从「大图缓存」页按下去却说「恢复常规页的默认值」，
/// 用户会以为自己要丢的是语言、取样那些设置，从而点错。
fn confirm_restore_dialog(owner: HWND, scope: RestoreScope, page_label: &str) -> Result<bool> {
    let title = WideString::new(t(TextKey::SettingsTitle));
    let heading = WideString::new(&formatted(
        PageKey::SettingsRestoreConfirmHeading,
        &[page_label],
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
    // 恢复的是**当前页**那一套：「常规」页的按钮恢复常规项，「大图缓存」页的按钮
    // 恢复缓存那四项。读不到当前页（会话已销毁）时什么都不做，
    // 绝不退回 `General` 兜底——那会在用户看着缓存页时把常规页的配置改掉。
    let Some((scope, page_label)) = with_session(dialog, |session| {
        session
            .tab
            .restore_scope()
            .map(|scope| (scope, session.tab.label()))
    })
    .flatten() else {
        return;
    };
    // 先在未持有 RefCell 借用时运行嵌套模态确认框，彻底杜绝消息重入冲突。
    let confirmed = match confirm_restore_dialog(dialog, scope, page_label) {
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

/// 弹出系统的文件夹选择器挑缓存目录。`Ok(None)` = 用户取消，不是错误。
///
/// 用 `IFileOpenDialog` + `FOS_PICKFOLDERS` 而不是老的 `SHBrowseForFolder`：
/// 后者只能给一个树状视图，没有地址栏、不能粘路径，也不会跟着 Per-Monitor DPI 走。
fn pick_cache_folder(owner: HWND) -> Result<Option<PathBuf>> {
    use windows::Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
        UI::Shell::{
            FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS,
            FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
        },
    };

    // 套间必须先初始化，否则 CoCreateInstance 直接失败。守卫在函数返回时收敛。
    let _apartment = associations::Apartment::initialize()
        .context("初始化 COM 套间失败，无法打开文件夹选择器")?;

    // SAFETY: FileOpenDialog 是已注册的 CLSID；本线程刚初始化好套间；
    // punkOuter 传 None 表示不做聚合；返回的接口对象由 `dialog` 持有，离开作用域自动 Release。
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .context("创建文件夹选择器失败")?;

    // FORCEFILESYSTEM：缓存必须是真实文件系统路径，`\\.\` 设备或 shell 虚拟文件夹
    //   （「此电脑」「库」）写不进去，选了就等于给自己埋一个下次开图必失败的坑。
    // PICKFOLDERS：选目录而不是文件。
    // NOCHANGEDIR：别让对话框改掉进程的当前目录——缓存的相对路径判定与
    //   原图路径都可能是相对的，进程 CWD 被悄悄换掉会造成极难复现的错位。
    // DONTADDTORECENT：缓存目录不是用户"打开过的文档"，不该进最近使用列表。
    // SAFETY: 只设置本对话框自己的选项位。
    unsafe {
        dialog.SetOptions(
            FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_DONTADDTORECENT,
        )
    }
    .context("设置文件夹选择器选项失败")?;

    let title = WideString::new(p(PageKey::SettingsCachePickerTitle));
    // SAFETY: title 活到同步 SetTitle 返回，该方法内部会复制字符串。
    unsafe { dialog.SetTitle(title.pcwstr()) }.context("设置文件夹选择器标题失败")?;

    // Show 返回 HRESULT_FROM_WIN32(ERROR_CANCELLED) 表示用户取消，这是正常出口，不是失败。
    // SAFETY: owner 归当前 UI 线程所有，模态循环期间本对话框的消息由它自己泵。
    let shown = unsafe { dialog.Show(Some(owner)) };
    if let Err(error) = shown {
        if error.code() == ERROR_CANCELLED.to_hresult() {
            return Ok(None);
        }
        return Err(error).context("打开文件夹选择器失败");
    }

    // SAFETY: Show 成功后 GetResult 返回一个 IShellItem，由 `item` 持有并自动 Release。
    let item = unsafe { dialog.GetResult() }.context("读取所选文件夹失败")?;
    // SAFETY: GetDisplayName 返回的 PWSTR 由 CoTaskMemFree 释放，下面无论走哪条分支都会释放；
    // 指针在释放前一直有效。
    let raw =
        unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.context("读取所选文件夹路径失败")?;
    // 先把宽字符拷成 Rust 字符串，再释放 COM 分配的内存：释放之后 raw 就悬空了。
    let text = unsafe { raw.display() }.to_string();
    // SAFETY: raw 由本次 GetDisplayName 分配、尚未释放，且只释放一次。
    unsafe { CoTaskMemFree(Some(raw.0 as *const c_void)) };

    let path = PathBuf::from(text);
    // 拿到路径后再过一遍设置层的校验：选择器给的一般是绝对文件系统路径，
    // 但"一般是"不等于"一定是"，而这条路径接下来会被当成缓存根目录写进配置文件。
    crate::settings::parse_large_cache_dir(&path.display().to_string())
        .map(Some)
        .context("所选目录不是可用的缓存位置")
}

/// 「清空缓存」确认框。走与「恢复默认」同一套 `TaskDialogIndirect` 范式，
/// **默认落点是「否」**：这是一次不可撤销的删除，回车不该等于确认。
fn confirm_clear_cache(owner: HWND, reading: &CacheUsageReading) -> Result<bool> {
    let title = WideString::new(t(TextKey::SettingsTitle));
    let heading = WideString::new(p(PageKey::SettingsCacheClearHeading));
    let (bytes, entries) = match reading {
        CacheUsageReading::Value { bytes, entries } => (*bytes, *entries),
        // 空缓存或读不出来时按 0 / 0 报：确认框仍然要弹，
        // 让用户自己看到「这里没东西可清」，而不是按钮点了没反应。
        _ => (0, 0),
    };
    let body_text = formatted(
        PageKey::SettingsCacheClearBody,
        &[
            &crate::window::info::file_size_label(bytes),
            &entries.to_string(),
        ],
    );
    let body = WideString::new(&body_text);
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        pszWindowTitle: title.pcwstr(),
        pszMainInstruction: heading.pcwstr(),
        pszContent: body.pcwstr(),
        dwCommonButtons: TDCBF_YES_BUTTON | TDCBF_NO_BUTTON,
        // 默认落在「否」。删除类操作的默认值必须是那个不改任何东西的选项。
        nDefaultButton: IDNO.0,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        ..Default::default()
    };
    let mut pressed = 0i32;
    // SAFETY: config 及其所有字符串指针在同步 TaskDialogIndirect 期间保持有效。
    let hr = unsafe { TaskDialogIndirect(&raw const config, Some(&raw mut pressed), None, None) };
    hr.context("TaskDialogIndirect 调用失败")?;
    Ok(pressed == IDYES.0)
}

/// 清空缓存的完整流程：确认 → 删除 → 回刷读数 → 报结果。
///
/// 与 `handle_restore_defaults` 同一形状：嵌套模态框一律在**没有**持 `RefCell<Session>`
/// 借用时运行，否则确认框泵消息重入本对话框就会撞可变借用。
fn handle_clear_cache(dialog: HWND) {
    // 读数取自会话里那份（切到本页时刚刷过），确认框上显示的就是用户此刻看到的数字。
    let reading = match with_session(dialog, |session| session.cache_usage.clone()) {
        Some(reading) => reading,
        None => return,
    };
    // 本来就没东西可清时不弹确认框：让用户在「这将删除 0 B / 共 0 份缓存」上点是或否，
    // 是在拿一次模态打断换一句废话。直接如实回一句「还没有缓存」。
    // 注意 `Failed`（读不出来）**不算**空——那种情况下我们不知道有没有东西，
    // 仍然要走确认框，让用户自己决定。
    if reading.is_empty() {
        show_notice(dialog, p(PageKey::SettingsCacheUsageEmpty));
        return;
    }
    let confirmed = match confirm_clear_cache(dialog, &reading) {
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
    // 再取一次根目录：确认框期间用户可能改了缓存位置（不会，但读一遍比假设便宜）。
    let Some(root) = with_session(dialog, |session| session.cache_root.clone()).flatten() else {
        return;
    };
    let outcome = crate::large::cache::purge_all(&root);
    with_session(dialog, |session| {
        refresh_cache_page(session);
    });
    match outcome {
        Ok(report) => {
            // 有东西没删掉时必须说出来：正被占用或归属不明的条目会留在盘上，
            // 只报「已清空」会让用户以为磁盘该立刻空出来。
            let retained = if report.retained_entries == 0 {
                String::new()
            } else {
                format!(
                    "{} · {}",
                    report.retained_entries,
                    crate::window::info::file_size_label(report.retained_bytes)
                )
            };
            let message = formatted(
                PageKey::SettingsCacheCleared,
                &[
                    &crate::window::info::file_size_label(report.removed_bytes),
                    &report.removed_entries.to_string(),
                    &retained,
                ],
            );
            // 有残留时用警告图标：那件事没完全做成，用户该知道。
            if report.retained_entries == 0 {
                show_notice(dialog, &message);
            } else {
                show_warning(dialog, &message);
            }
        }
        Err(error) => show_warning(
            dialog,
            &formatted(PageKey::SettingsCacheClearFailed, &[&format!("{error:#}")]),
        ),
    }
}

fn show_warning(owner: HWND, message: &str) {
    show_message(owner, message, MB_ICONWARNING);
}

/// 报告一件**做成了**的事。与 `show_warning` 分开是因为图标语义不同：
/// 「已清掉 1.4 GiB」配一个黄色警告三角，用户会以为自己刚做错了什么。
fn show_notice(owner: HWND, message: &str) {
    show_message(owner, message, MB_ICONINFORMATION);
}

fn show_message(owner: HWND, message: &str, icon: MESSAGEBOX_STYLE) {
    let text = WideString::new(message);
    let title = WideString::new(t(TextKey::SettingsTitle));
    // SAFETY: text/title 活到同步 MessageBoxW 返回，owner 归当前 UI 线程所有。
    unsafe {
        let _ = MessageBoxW(Some(owner), text.pcwstr(), title.pcwstr(), MB_OK | icon);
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

#[cfg(test)]
thread_local! {
    static OPENED_URLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn shell_open(_owner: HWND, target: &str) -> bool {
    OPENED_URLS.with_borrow_mut(|urls| urls.push(target.to_owned()));
    true
}

#[cfg(not(test))]
fn shell_open(owner: HWND, target: &str) -> bool {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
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
    use crate::settings::JumpWindow;
    use crate::view_transform::ViewMode;

    fn with_hidden_settings(
        check: impl FnOnce(HWND, &RefCell<Session<'_>>, &dyn Fn(Tab)) -> Result<()>,
    ) -> Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        struct Dialog(HWND);
        impl Drop for Dialog {
            fn drop(&mut self) {
                // SAFETY: HWND 由当前线程创建且仅由此守卫销毁，回调所需的 Session 仍在。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        ensure_common_controls();
        let mut prefs = Preferences::default();
        let session = RefCell::new(Session::new(HWND::default(), &mut prefs, Tab::General));
        let sheet = DialogTemplate::new(t(TextKey::SettingsTitle), 260, 200);
        // SAFETY: 对话框从未显示，回调与全部测试消息均在此线程执行；Session 活到销毁之后。
        let dialog = Dialog(unsafe {
            sheet.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&session) as isize),
            )?
        });
        let hwnd = dialog.0;
        let switch = |tab: Tab| {
            let tabs = session.borrow().tab_hwnd;
            let header = NMHDR {
                hwndFrom: tabs,
                idFrom: TAB_CONTROL.into(),
                code: TCN_SELCHANGE,
            };
            // SAFETY: tabs 和 hwnd 都由当前线程持有，header 在同步 WM_NOTIFY 返回前有效。
            unsafe {
                SendMessageW(tabs, TCM_SETCURSEL, Some(WPARAM(tab as usize)), None);
                SendMessageW(
                    hwnd,
                    WM_NOTIFY,
                    Some(WPARAM(TAB_CONTROL.into())),
                    Some(LPARAM((&raw const header) as isize)),
                );
            }
            assert_eq!(session.borrow().tab, tab);
        };

        check(hwnd, &session, &switch)
    }

    #[test]
    #[ignore = "在私有桌面运行，浏览器请求由测试程序截获"]
    fn hidden_about_credit_opens_only_the_author() -> Result<()> {
        use windows::Win32::UI::{
            Controls::{LHITTESTINFO, LM_HITTEST},
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{
                GetNextDlgTabItem, IsWindowVisible, WM_GETFONT, WM_KEYDOWN, WM_KEYUP,
                WM_LBUTTONDOWN, WM_LBUTTONUP,
            },
        };

        // SAFETY: 仅在独立测试进程创建第一个窗口前设置进程 DPI 感知。
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
        with_hidden_settings(|hwnd, session, switch| {
            let page = session.borrow().page_host;
            let link = dlg_item(page, LINK_CREDIT).context("缺少作者链接")?;
            let heart = dlg_item(page, LBL_HEART).context("缺少粉心")?;
            let style = |control| {
                // SAFETY: 只读本测试线程的设置子控件样式。
                unsafe { GetWindowLongPtrW(control, GWL_STYLE) as u32 }
            };
            let rect = |control| {
                let mut r = RECT::default();
                // SAFETY: 控件在当前线程存活，r 在同步调用期间可写。
                unsafe { GetWindowRect(control, &mut r).unwrap() };
                r
            };
            for locale in [Locale::En, Locale::ZhCn] {
                switch(Tab::General);
                assert_eq!((style(link) | style(heart)) & WS_VISIBLE.0, 0);
                switch(Tab::About);
                let old = session.borrow().fonts.as_ref().unwrap().regular();
                i18n::with_locale(locale, || {
                    session.borrow_mut().dpi = 0;
                    refresh_all_texts(hwnd, &mut session.borrow_mut());
                });
                let regular = session.borrow().fonts.as_ref().unwrap().regular();
                assert_ne!(old, regular);
                assert!(font::font_descriptor(old).is_none());
                // SAFETY: 仅读取当前线程的隐藏对话框和 SysLink 字体。
                unsafe {
                    assert!(!IsWindowVisible(hwnd).as_bool());
                    assert_eq!(GetNextDlgTabItem(page, None, false)?, link);
                    assert_eq!(
                        SendMessageW(link, WM_GETFONT, None, None).0,
                        regular.0 as isize
                    );
                }
                assert_ne!(style(link) & style(heart) & WS_VISIBLE.0, 0);
                assert_ne!(style(link) & WS_TABSTOP.0, 0);
                assert_eq!(style(heart) & WS_TABSTOP.0, 0);
                let r = rect(link);
                let h = rect(heart);
                let y = (r.bottom - r.top) / 2;
                let width = r.right - r.left;
                eprintln!(
                    "{locale:?} dpi={} credit={r:?} heart={h:?}",
                    session.borrow().dpi
                );
                assert!(rect(dlg_item(page, LBL_ABOUT_VERSION).unwrap()).bottom <= r.top);
                assert!(r.right <= h.left && h.right <= rect(page).right);
                assert!(h.bottom <= rect(dlg_item(page, SEP_ABOUT).unwrap()).top);
                let hits: Vec<_> = (0..width)
                    .filter(|&x| {
                        let mut hit = LHITTESTINFO {
                            pt: POINT { x, y },
                            ..Default::default()
                        };
                        // SAFETY: hit 在 SysLink 同步命中测试期间有效，坐标相对该控件。
                        unsafe {
                            SendMessageW(
                                link,
                                LM_HITTEST,
                                None,
                                Some(LPARAM((&raw mut hit) as isize)),
                            )
                            .0 != 0
                        }
                    })
                    .collect();
                let start = font::text_width(regular, "Made by ");
                let end = start + font::text_width(regular, "Pachi");
                eprintln!(
                    "hits={:?}..{:?} expected={start}..{end}",
                    hits.first(),
                    hits.last()
                );
                assert!(!hits.is_empty());
                assert!(
                    (hits[0] - start).abs() <= 2 && (hits[hits.len() - 1] + 1 - end).abs() <= 2
                );
                assert_eq!(hits.len() as i32, hits[hits.len() - 1] - hits[0] + 1);
                let click = |control, x| {
                    let pos = Some(LPARAM(((y << 16) | x) as isize));
                    // SAFETY: 消息只发给本线程的隐藏子控件，不移动鼠标或注入系统输入。
                    unsafe {
                        SendMessageW(control, WM_LBUTTONDOWN, Some(WPARAM(1)), pos);
                        SendMessageW(control, WM_LBUTTONUP, None, pos);
                    }
                };
                click(link, start / 2);
                click(link, (end + width) / 2);
                click(heart, (h.right - h.left) / 2);
                assert!(OPENED_URLS.take().is_empty());
                click(link, (start + end) / 2);
                assert_eq!(OPENED_URLS.take(), ["https://github.com/pachi-qwq"]);
                // SAFETY: 回车只发送给当前测试的 SysLink，测试版本在 ShellExecuteW 前记录目标。
                unsafe {
                    SendMessageW(link, WM_KEYDOWN, Some(WPARAM(13)), None);
                    SendMessageW(link, WM_KEYUP, Some(WPARAM(13)), None);
                }
                assert_eq!(OPENED_URLS.take(), ["https://github.com/pachi-qwq"]);
                eprintln!("non-link=0 click=1 enter=1");
            }
            Ok(())
        })
    }

    #[test]
    #[ignore = "在私有桌面运行，并将 PIXSTRIDE_TILE_CACHE 与 LOCALAPPDATA 指向测试目录"]
    fn hidden_settings_cache_page_keeps_message_fonts_and_path_tail() -> Result<()> {
        use windows::Win32::UI::{
            Controls::{EM_GETMARGINS, EM_POSFROMCHAR},
            WindowsAndMessaging::{IsWindowVisible, WM_GETFONT},
        };

        let root = std::env::var("PIXSTRIDE_TILE_CACHE")?;
        anyhow::ensure!(root.ends_with("SyntheticCacheTailXYZ"), "需要合成缓存路径");
        let length = root.encode_utf16().count();
        with_hidden_settings(|hwnd, session, switch| {
            let inspect = |stage: &str, check_path: bool| -> Result<(usize, bool)> {
                let state = session.borrow();
                let regular = state
                    .fonts
                    .as_ref()
                    .context("设置窗口未初始化字体")?
                    .regular();
                let descriptor = font::font_descriptor(regular).context("系统消息字体已失效")?;
                let get_font = |control| {
                    // SAFETY: 只向当前线程拥有的有效控件读取字体句柄。
                    HFONT(unsafe { SendMessageW(control, WM_GETFONT, None, None) }.0 as *mut c_void)
                };
                for control in [
                    state.tab_hwnd,
                    dlg_item(hwnd, BTN_RESTORE_DEFAULTS).context("缺少页脚按钮")?,
                    dlg_item(state.page_host, CMB_LANGUAGE).context("缺少常规页控件")?,
                ] {
                    assert_eq!(get_font(control), regular);
                }
                let mut missing = Vec::new();
                for &id in LARGE_CACHE_CONTROLS {
                    if matches!(id, SEP_CACHE_1 | SEP_CACHE_2) {
                        continue;
                    }
                    let control = dlg_item(state.page_host, id).context("缺少大图缓存页控件")?;
                    if get_font(control) != regular {
                        missing.push((id, font::font_descriptor(get_font(control)).is_some()));
                    }
                }
                // SAFETY: hwnd 归当前线程所有；只检查顶层对话框从未变为可见。
                assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
                let mut tail_visible = true;
                if check_path {
                    let edit =
                        dlg_item(state.page_host, EDT_CACHE_DIR).context("缺少缓存路径框")?;
                    let mut rect = RECT::default();
                    // SAFETY: edit 属于当前线程，rect 在同步 GetClientRect 调用期间可写；其余消息只读。
                    unsafe {
                        GetClientRect(edit, &mut rect)?;
                        let margins = SendMessageW(edit, EM_GETMARGINS, None, None).0 as u32;
                        let left = (margins & 0xffff) as i32;
                        let right = rect.right - (margins >> 16) as i32;
                        let pos = |index| {
                            let raw =
                                SendMessageW(edit, EM_POSFROMCHAR, Some(WPARAM(index)), None).0;
                            if raw == -1 {
                                None
                            } else {
                                Some((raw as i16) as i32)
                            }
                        };
                        let start = pos(length - "SyntheticCacheTailXYZ".len());
                        let end = pos(length - 1);
                        tail_visible = matches!((start, end), (Some(a), Some(b)) if a >= left && b < right && b > a);
                        println!(
                            "{stage}: path viewport={left}..{right} suffix={start:?}..{end:?}"
                        );
                    }
                }
                println!(
                    "{stage}: regular={} height={} weight={} mismatched={missing:?}",
                    font::face_name(&descriptor),
                    descriptor.lfHeight,
                    descriptor.lfWeight,
                );
                Ok((missing.len(), tail_visible))
            };

            let initial = inspect("initial-general", false)?;
            switch(Tab::LargeCache);
            let first = inspect("first-cache", true)?;
            switch(Tab::General);
            switch(Tab::LargeCache);
            let switched = inspect("return-to-cache", true)?;
            refresh_cache_page(&mut session.borrow_mut());
            let usage_refresh = inspect("usage-refresh", true)?;
            let old = session.borrow().fonts.as_ref().unwrap().regular();
            {
                let mut state = session.borrow_mut();
                state.dpi = 0;
                refresh_all_texts(hwnd, &mut state);
            }
            let refreshed = inspect("refreshed-cache", true)?;
            assert_ne!(session.borrow().fonts.as_ref().unwrap().regular(), old);
            assert!(font::font_descriptor(old).is_none(), "旧字体仍未释放");
            assert_eq!(
                [initial, first, switched, usage_refresh, refreshed],
                [(0, true); 5]
            );
            Ok(())
        })
    }

    fn sample_inputs() -> LayoutInputs {
        LayoutInputs {
            has_config_path: true,
            has_explorer_status: false,
            lang_label_w: 84,
            boundary_label_w: 96,
            info_file_label_w: 96,
            cache_label_w: 96,
            cache_browse_w: 96,
            cache_clear_w: 96,
            cache_guide_h: 48,
            cache_guide_narrow_h: 64,
            open_folder_w: 96,
            add_btn_w: 92,
            remove_btn_w: 92,
            about_key_w: 76,
            credit_size: (194, 16),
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
        // 页内控件号段必须两两不重叠，否则一页显示控件会把另一页的同号控件一起带出来。
        for group in [
            &[TAB_CONTROL][..],
            GENERAL_CONTROLS,
            LARGE_CACHE_CONTROLS,
            DEFAULTS_CONTROLS,
            ABOUT_CONTROLS,
        ] {
            for id in group {
                assert!(!seen.contains(id), "控件号 {id} 重复分配");
                seen.push(*id);
            }
        }
        // 页脚按钮允许**恰好一处**重叠：`BTN_RESTORE_DEFAULTS` 同时属于「常规」与
        // 「大图缓存」两页，因为它本来就是同一颗控件，两页从不同时显示它
        // （`apply_tab` 按 `footer_controls(tab)` 决定谁可见）。除此之外不许再有第二处重叠，
        // 否则就是真的把一颗按钮分给了两页。
        let mut footer_seen = Vec::new();
        let mut shared = Vec::new();
        for group in [
            FOOTER_GENERAL,
            FOOTER_LARGE_CACHE,
            FOOTER_DEFAULTS,
            FOOTER_ABOUT,
        ] {
            for id in group {
                if footer_seen.contains(id) {
                    shared.push(*id);
                } else {
                    footer_seen.push(*id);
                }
            }
        }
        assert_eq!(
            shared,
            vec![BTN_RESTORE_DEFAULTS],
            "页脚重叠的按钮应当只有「恢复默认」这一颗"
        );

        assert!(DEFAULTS_CONTROLS.contains(&LBL_DEFAULTS_GUIDE));
        assert_eq!(Tab::ALL.len(), 4);
        assert_eq!(Tab::from_index(0), Some(Tab::General));
        assert_eq!(Tab::from_index(1), Some(Tab::LargeCache));
        assert_eq!(Tab::from_index(2), Some(Tab::Defaults));
        assert_eq!(Tab::from_index(3), Some(Tab::About));
        assert_eq!(Tab::from_index(4), None);

        // 每一页的控件集合与页脚都能按 Tab 取到，且 `page_controls` 覆盖全部四页。
        for tab in Tab::ALL {
            assert!(!page_controls(tab).is_empty(), "{tab:?} 一个页内控件都没有");
            assert!(
                !footer_controls(tab).is_empty(),
                "{tab:?} 页脚一个按钮都没有"
            );
        }
        // 「恢复默认」按钮只出现在有恢复范围的那两页，其余页不许有——
        // 一颗点了没反应的按钮比没有按钮更糟。
        for tab in Tab::ALL {
            let has_button = footer_controls(tab).contains(&BTN_RESTORE_DEFAULTS);
            assert_eq!(
                has_button,
                tab.restore_scope().is_some(),
                "{tab:?} 的恢复默认按钮与它的恢复范围对不上"
            );
        }
    }

    #[test]
    fn about_credit_fits_the_scrollable_page_at_common_scales() {
        for dpi in [96, 120, 144, 168, 192] {
            let fonts = FontSet::new(dpi);
            let mut inputs = sample_inputs();
            inputs.line_h = unpip_up(font::line_height(fonts.regular()), dpi);
            let text = font::text_width(fonts.regular(), "Made by Pachi with Codex and");
            inputs.credit_size = (unpip_up(text, dpi) + 2, inputs.line_h);
            for budget in [MIN_CLIENT_H, MAX_SHEET_H] {
                let layout = layout_tab(Tab::About, inputs, budget);
                let slot = |id| {
                    layout
                        .page_slots
                        .iter()
                        .find(|(key, _)| *key == id)
                        .unwrap()
                        .1
                };
                let (x, y, w, h) = slot(LINK_CREDIT);
                let (hx, hy, hw, hh) = slot(LBL_HEART);
                let reserve = if layout.page_scrollable {
                    SCROLLBAR_RESERVE
                } else {
                    0
                };
                assert!(sc(dpi, w) >= text && x + w < hx);
                assert!(hx + hw + PAGE_PAD + reserve <= layout.page_rect.2);
                assert_eq!(y + h, hy + hh);
                assert!(hy + hh < slot(SEP_ABOUT).1);
            }
        }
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

    /// 「大图缓存」页的排版：四行按顺序、不重叠、左列对齐，路径行的编辑框与按钮
    /// 垂直居中方式与常规页「配置文件」那一行一致。
    ///
    /// 这条用例盯的是**既有防线不退化**：分页隔离、自适应高度、工作区夹紧、
    /// DPI 变化重排都建立在「每页的槽位由 `layout_page_slots` 算出来」这个前提上，
    /// 新页只要槽位算错，那四道防线在它身上就都是空的。
    #[test]
    fn large_cache_page_lays_out_four_rows_in_order_without_overlap() {
        let inputs = sample_inputs();
        let layout = layout_tab(Tab::LargeCache, inputs, MAX_SHEET_H);

        // 正常预算下不该需要滚动：这一页只有四行加一段说明，内容高度远小于 640 DIP。
        assert!(
            !layout.page_scrollable,
            "常规预算下大图缓存页不该出现滚动条"
        );
        assert!(layout.client_h <= MAX_SHEET_H);
        assert!(!layout.list_clamped, "这一页没有 ListView，不该报压缩");

        // 页内每个登记的控件都必须拿到槽位，否则它在界面上就是一个看不见也点不着的幽灵。
        let slot = |id: u16| -> DipRect {
            layout
                .page_slots
                .iter()
                .find(|(slot_id, _)| *slot_id == id)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("控件 {id} 没有槽位"))
        };
        for id in LARGE_CACHE_CONTROLS {
            let rect = slot(*id);
            assert!(
                rect.2 > 0 && rect.3 > 0,
                "控件 {id} 的槽位宽高非正：{rect:?}"
            );
        }
        assert_eq!(
            layout.page_slots.len(),
            LARGE_CACHE_CONTROLS.len(),
            "槽位数与登记控件数不一致：多出来的槽位不属于这一页"
        );

        // 四行自上而下：路径行 → 上限行 → 清理行 → 占用行。
        let rows = [
            (BTN_CACHE_BROWSE, "缓存位置"),
            (CMB_CACHE_LIMIT, "缓存上限"),
            (CMB_CACHE_EXPIRY, "自动清理"),
            (BTN_CACHE_CLEAR, "当前占用"),
        ];
        for window in rows.windows(2) {
            let (upper_id, upper_name) = window[0];
            let (lower_id, lower_name) = window[1];
            let upper = slot(upper_id);
            let lower = slot(lower_id);
            assert!(
                upper.1 + upper.3 <= lower.1,
                "「{upper_name}」行与「{lower_name}」行重叠：{upper:?} vs {lower:?}"
            );
        }

        // 左列四个标签共用一个 x 与宽度，右边缘因此对齐。
        let labels = [
            LBL_CACHE_DIR,
            LBL_CACHE_LIMIT,
            LBL_CACHE_EXPIRY,
            LBL_CACHE_USAGE,
        ];
        let first = slot(labels[0]);
        for id in labels.iter().skip(1) {
            let rect = slot(*id);
            assert_eq!(rect.0, first.0, "标签 {id} 的左边缘与第一行不齐");
            assert_eq!(rect.2, first.2, "标签 {id} 的宽度与第一行不齐");
        }

        // 路径行：编辑框与浏览按钮按中心对齐，与常规页 EDT_CONFIG_PATH 同一套写法。
        // 单行 EDIT 从上边框排字，多给的高度只会留在字下方，所以必须显式居中而不是顶对齐。
        let edit = slot(EDT_CACHE_DIR);
        let browse = slot(BTN_CACHE_BROWSE);
        assert_eq!(edit.3, EDIT_H, "路径框高度应当是单行 EDIT 的高度");
        assert_eq!(browse.3, BTN_H);
        assert_eq!(
            edit.1,
            browse.1 + (BTN_H - EDIT_H + 1) / 2,
            "路径框没有与浏览按钮垂直居中"
        );
        assert_eq!(
            edit.0 + edit.2 + BTN_GAP,
            browse.0,
            "路径框与浏览按钮之间应当正好留 BTN_GAP"
        );

        // 占用行：读数在左、按钮贴右边缘。
        let usage = slot(LBL_CACHE_USAGE_VAL);
        let clear = slot(BTN_CACHE_CLEAR);
        assert_eq!(
            clear.0 + clear.2,
            PAGE_PAD + (SHEET_W - 2 * OUTER_PAD - 8 - 2 * PAGE_PAD),
            "清空按钮应当贴住页面内容右边缘"
        );
        assert!(
            usage.0 + usage.2 <= clear.0,
            "占用读数与清空按钮重叠：{usage:?} vs {clear:?}"
        );

        // 页脚只有一颗「恢复默认」，位置与常规页那颗一致（切页时不跳）。
        assert_eq!(layout.footer_slots.len(), 1);
        let (footer_id, footer_rect) = layout.footer_slots[0];
        assert_eq!(footer_id, BTN_RESTORE_DEFAULTS);
        let general = layout_tab(Tab::General, inputs, MAX_SHEET_H);
        let general_restore = general
            .footer_slots
            .iter()
            .find(|(id, _)| *id == BTN_RESTORE_DEFAULTS)
            .map(|(_, rect)| *rect)
            .expect("常规页页脚必须有恢复默认按钮");
        assert_eq!(
            footer_rect.0, general_restore.0,
            "两页的恢复默认按钮 x 不一致，切页时按钮会横向跳动"
        );
        assert_eq!(footer_rect.2, general_restore.2);
    }

    /// 顶部说明在窄内容宽度下必须用 narrow 那一档高度重算，否则滚动条一出现
    /// 就会把说明的最后一行裁掉。这是「默认应用」页已有的防线，新页同样要有。
    #[test]
    fn large_cache_guide_reflows_when_the_page_becomes_scrollable() {
        let mut inputs = sample_inputs();
        inputs.cache_guide_h = 32;
        inputs.cache_guide_narrow_h = 64;

        let wide = layout_tab(Tab::LargeCache, inputs, MAX_SHEET_H);
        assert!(!wide.page_scrollable);
        let wide_guide = wide
            .page_slots
            .iter()
            .find(|(id, _)| *id == LBL_CACHE_GUIDE)
            .map(|(_, rect)| rect.3)
            .expect("必须有说明标签");
        assert_eq!(wide_guide, 32);

        // 预算压到内容装不下：滚动条出现，内容宽度收窄，说明改用 narrow 高度。
        let narrow = layout_tab(Tab::LargeCache, inputs, 200);
        assert!(narrow.page_scrollable, "极短预算下必须启用垂直滚动");
        assert!(narrow.client_h <= 200, "客户区高度顶出预算");
        let narrow_guide = narrow
            .page_slots
            .iter()
            .find(|(id, _)| *id == LBL_CACHE_GUIDE)
            .map(|(_, rect)| rect.3)
            .expect("必须有说明标签");
        assert_eq!(narrow_guide, 64, "滚动条出现后说明没有按窄宽度重排");

        // 页脚必须仍在客户区内——滚动是页面的事，页脚不参与滚动。
        for (_, (_, fy, _, fh)) in &narrow.footer_slots {
            assert!(fy + fh <= narrow.client_h, "页脚按钮顶出客户区下边界");
        }
    }

    /// DPI 变化时整页按同一套 DIP 槽位放大一次，不重复缩放。
    /// 这条钉的是既有的 `sc()` 单次换算约定在新页上同样成立。
    #[test]
    fn large_cache_layout_scales_once_across_dpi() {
        let inputs = sample_inputs();
        let layout = layout_tab(Tab::LargeCache, inputs, MAX_SHEET_H);
        for dpi in [96u32, 120, 144, 192] {
            let scale = dpi.max(96) as i32;
            for (id, (x, y, w, h)) in &layout.page_slots {
                let px = (sc(dpi, *x), sc(dpi, *y), sc(dpi, *w), sc(dpi, *h));
                // 每个值都应当等于「DIP 乘一次比例」，而不是乘两次。
                assert_eq!(
                    px.0,
                    (*x * scale + 48) / 96,
                    "控件 {id} 的 x 在 {dpi} DPI 下缩放异常"
                );
                assert_eq!(
                    px.2,
                    (*w * scale + 48) / 96,
                    "控件 {id} 的宽在 {dpi} DPI 下缩放异常"
                );
                assert!(px.2 > 0 && px.3 > 0, "控件 {id} 在 {dpi} DPI 下宽高非正");
            }
        }
    }

    /// 缓存上限下拉的档位表：四档之内原样给出；表外但合法的值（1..=10 内的 3、5 等）
    /// 必须按序插进去，否则下拉会显示一个与真实生效值不符的档位。
    #[test]
    fn cache_limit_choices_insert_off_table_but_valid_values() {
        assert_eq!(cache_limit_choices(2), vec![2, 4, 8, 10]);
        assert_eq!(cache_limit_choices(4), vec![2, 4, 8, 10]);
        assert_eq!(cache_limit_choices(10), vec![2, 4, 8, 10]);
        // 手改配置文件写成 3：解析层认（在 1..=10 内），下拉也必须显示 3。
        assert_eq!(cache_limit_choices(3), vec![2, 3, 4, 8, 10]);
        assert_eq!(cache_limit_choices(1), vec![1, 2, 4, 8, 10]);
        assert_eq!(cache_limit_choices(7), vec![2, 4, 7, 8, 10]);
        // 表内档位时列表长度不变，命令处理按下标反查才不会错位。
        for gib in CACHE_LIMIT_CHOICES {
            assert_eq!(cache_limit_choices(gib).len(), CACHE_LIMIT_CHOICES.len());
        }
    }

    /// 「当前占用」三种状态的读数必须彼此可区分：空缓存、有缓存、读不出来。
    /// 把「读不出来」显示成 0 B 是最坏的选择——用户会以为缓存是空的。
    #[test]
    fn cache_usage_reading_distinguishes_empty_from_unreadable() {
        i18n::with_locale(Locale::ZhCn, || {
            assert_eq!(
                CacheUsageReading::NoRoot.text(),
                p(PageKey::SettingsCacheUsageEmpty)
            );
            assert_eq!(
                CacheUsageReading::Empty.text(),
                p(PageKey::SettingsCacheUsageEmpty)
            );
            let value = CacheUsageReading::Value {
                bytes: 3 * 1024 * 1024 * 1024 / 2,
                entries: 7,
            }
            .text();
            assert!(
                value.contains("1.5 GiB"),
                "读数应当用与信息窗同一个格式化：{value}"
            );
            assert!(value.contains('7'), "读数应当带上缓存份数：{value}");
            let failed = CacheUsageReading::Failed("拒绝访问".to_owned()).text();
            assert!(
                failed.contains("拒绝访问"),
                "失败原因必须出现在读数里：{failed}"
            );
            assert_ne!(
                failed,
                CacheUsageReading::Empty.text(),
                "读不出来不能与「还没有缓存」显示成同一句话"
            );
        });
        // 英文侧同样要三态可分。
        i18n::with_locale(Locale::En, || {
            assert_ne!(
                CacheUsageReading::Failed("denied".to_owned()).text(),
                CacheUsageReading::Empty.text()
            );
            assert!(
                CacheUsageReading::Value {
                    bytes: 1024,
                    entries: 1
                }
                .text()
                .contains("1.0 KiB")
            );
        });
        assert!(CacheUsageReading::NoRoot.is_empty());
        assert!(CacheUsageReading::Empty.is_empty());
        assert!(!CacheUsageReading::Failed("x".to_owned()).is_empty());
    }

    /// 占用读数走的是 `cache::usage`，而它只统计**能证明归属**的成员。
    /// 目录还不存在时按空缓存算，不报错；里面放着别人的目录时也不算进读数。
    #[test]
    fn cache_usage_ignores_missing_root_and_foreign_entries() {
        // 还不存在的根目录：空缓存，不是错误。
        let missing = crate::large::stream::tests::root("settings-usage-missing").join("nope");
        assert_eq!(
            CacheUsageReading::read(Some(&missing)),
            CacheUsageReading::Empty
        );
        assert_eq!(CacheUsageReading::read(None), CacheUsageReading::NoRoot);

        // 根目录存在，但里面只有一个归属不明的目录（没有 owner 文件、名字也不合规）：
        // 读数必须仍然是「空」，绝不能把别人的文件算成我们的缓存。
        let root = crate::large::stream::tests::root("settings-usage-foreign");
        let foreign = root.join("someone-elses-folder");
        std::fs::create_dir_all(&foreign).expect("建测试目录失败");
        std::fs::write(foreign.join("pixels.bin"), vec![0u8; 4096]).expect("写测试文件失败");
        assert_eq!(
            CacheUsageReading::read(Some(&root)),
            CacheUsageReading::Empty,
            "归属不明的目录被算进了缓存占用"
        );
        std::fs::remove_dir_all(&root).ok();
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
        // 「关于」页内容本来就短，极短预算下不必滚动；其余三页都必须能滚。
        for tab in [Tab::General, Tab::LargeCache, Tab::Defaults] {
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
        // 升级后按类型选默认会落在格式组上，设置页必须仍认作 Pixstride。
        assert_eq!(
            classify(Some("Pixstride.Jpeg"), Some("Pixstride JPEG 图片"), false),
            OwnerState::Pixstride
        );
        assert_eq!(
            classify(Some("Pixstride.Ico"), None, false),
            OwnerState::Pixstride
        );
        // 前缀相近但非本家的 ProgID 不能被误认。
        assert_eq!(
            classify(Some("PixstrideImages"), None, false),
            OwnerState::Other {
                friendly: None,
                prog_id: Some("PixstrideImages".to_owned()),
            }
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
            jump_window: Some(JumpWindow {
                width: 700,
                height: 520,
            }),
            large_cache_dir: Some(std::path::PathBuf::from(concat!("E:", r"\pixstride-tiles"))),
            large_cache_gib: 10,
            cache_expiry: crate::settings::CacheExpiry::Never,
            ask_before_large_cache: false,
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
        // 跳转框记住的尺寸归「常规」页管：恢复默认要把这条记录清掉，下次打开回默认尺寸。
        assert_eq!(dirty.jump_window, None);
        assert!(
            !dirty.encode().contains("jump_window"),
            "恢复默认之后 settings.ini 里不该还留着 jump_window：{}",
            dirty.encode()
        );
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
            scroll_edit_to_tail(host, EDT_CONFIG_PATH);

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
