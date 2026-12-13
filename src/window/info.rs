//! 图片信息窗口（非模态）。
//!
//! 三条主线，各自的坑不一样：
//!
//! 1. **基础信息**（文件名、摘要、可展开的「文件信息」段）在 UI 线程算，切图时就地刷新——
//!    这些数据本来就在 `InfoTarget` 里，重算一次比维护"哪里变了"的增量状态便宜。
//! 2. **EXIF 一律后台线程读**。`read_exif` 要翻 JPEG 段表、可能读几 MB，压在 UI 线程上会
//!    让切图掉帧；窗口先显示「正在读取拍摄信息…」，结果回来再替换。
//! 3. **代际认领**。后台结果带着它出发时的 `generation`，只有与窗口当前 target 同代的结果
//!    才允许写进界面，迟到的旧图结果直接丢弃——否则快速连按方向键会把上一张的机身型号
//!    刷到这一张上。判定收在 [`accepts_result`] 里，可单测。
//!
//! 排版（设计稿 §12「图片信息」）：信息区是**一张两列表单**，承载体仍是原生 ListBox，但加了
//! `LBS_OWNERDRAWFIXED` 自己画行——列对齐与分隔线是这页可读性的全部来源，单列文本堆上去
//! 就退化成一段甩在左上角的说明文字。行文本在控件里仍以 `标签 \t 值` 存着（`LBS_HASSTRINGS`），
//! 所以读屏走 `LB_GETTEXT` 照样能逐行朗读；绘制时按第一个制表符切两列：标签列右对齐，
//! 列宽取全部标签里最宽的那条（`GetTextExtentPoint32W` 实测，不猜），值列左对齐、放不下时
//! 路径类用 `DT_PATH_ELLIPSIS`、其它用 `DT_END_ELLIPSIS`。窗口尺寸按内容算（表头 + 行数 ×
//! 行高 + 页脚 + 留白，钳到工作区 80%），布局一律用像素：模板里的 DLU 只是占位，
//! `WM_INITDIALOG` 里按 `GetDpiForWindow` 换算一次后用 `SetWindowPos` 落到真实尺寸。
//!
//! 列表是**单选**（不给 `LBS_EXTENDEDSEL`，也不给 `LBS_NOSEL`）：这里没有"多项操作"，但必须有
//! 一个"当前行"。当前行由系统光标承担——方向键、`LB_GETCURSEL` 与绘制端的 `ODS_SELECTED`
//! 都跟着它走，所以这张表能用键盘一行一行读，也能用 `Ctrl+C` 把当前行、`Ctrl+Shift+C` 把整张表
//! 复制成纯文本（见 [`copy_rows`]）。未选中行不铺任何自绘底色，只有当前行画系统高亮。
//!
//! 所有权：`Session` 由 `GWLP_USERDATA` 持有。`show` 用 `Box::into_raw` 把所有权交给窗口，
//! `WM_DESTROY` 用 `Box::from_raw` 取回并释放（`Surface` 的画刷随 `Drop` 删除）。后台线程
//! 只拿 `Arc` 结果槽和 HWND 的**整数值**，从不持有裸指针：窗口已销毁时 `PostMessageW` 失败，
//! 载荷留在槽里随 `Arc` 一起回收，因此不存在"发给死窗口"的悬垂路径。

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::Win32::{
    Foundation::{COLORREF, GlobalFree, HANDLE, HWND, LPARAM, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        CreateFontIndirectW, CreateSolidBrush, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CALCRECT,
        DT_EDITCONTROL, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT,
        DT_SINGLELINE, DT_TOP, DT_WORDBREAK, DeleteObject, DrawTextW, ETO_OPAQUE, ExtTextOutW,
        FillRect, GetDC, GetMonitorInfoW, GetObjectW, GetTextExtentPoint32W, HBRUSH, HDC, HFONT,
        HGDIOBJ, InvalidateRect, LOGFONTW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MonitorFromWindow, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor,
        TRANSPARENT,
    },
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::{
        // `DRAWITEMSTRUCT` / `MEASUREITEMSTRUCT` / `ODS_*` 在 windows 0.62 归 Controls 模块。
        Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED},
        HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
        Input::KeyboardAndMouse::{
            GetKeyState, SetFocus, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_ESCAPE, VK_SHIFT,
        },
        WindowsAndMessaging::{
            BN_CLICKED, DestroyWindow, GWLP_USERDATA, GetClientRect, GetDlgCtrlID, GetDlgItem,
            GetWindowLongPtrW, GetWindowRect, IDCANCEL, IsWindow, LB_ADDSTRING, LB_GETCURSEL,
            LB_GETITEMHEIGHT, LB_RESETCONTENT, LB_SETCURSEL, LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT,
            LBS_NOTIFY, LBS_OWNERDRAWFIXED, NONCLIENTMETRICSW, PostMessageW,
            SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
            SendDlgItemMessageW, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW, SetWindowPos,
            SetWindowTextW, ShowWindow, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORDLG,
            WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORMSGBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
            WM_DRAWITEM, WM_GETFONT, WM_INITDIALOG, WM_KEYDOWN, WM_MEASUREITEM, WM_SETFONT,
            WM_SETTINGCHANGE, WM_THEMECHANGED, WM_USER, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::PCWSTR;

use crate::{
    i18n::{self, Locale, TextKey, WideString, t},
    image::exif::{Exif, ExifRead, Gps, read_exif},
    page_text::{PageKey, formatted, p},
    settings::Preferences,
    theme::{self, Palette, ResolvedAppearance, Rgb, ThemeMode, contrast_ratio, readable_text_on},
    window::{
        dialog_template::{BUTTON, DialogTemplate, LISTBOX, STATIC},
        surface::Surface,
    },
};

/// 一次信息展示的目标快照。由 `src/app.rs` 在当前图像代际上组装。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InfoTarget {
    pub(crate) generation: u64,
    pub(crate) file_name: String,
    pub(crate) location: String,
    pub(crate) archive_member: Option<String>,
    pub(crate) source_path: PathBuf,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) zoom_percent: u32,
    pub(crate) file_size: Option<u64>,
    pub(crate) format_label: String,
}

// ---------------------------------------------------------------------------
// 对外的两个入口
// ---------------------------------------------------------------------------

/// 打开或刷新图片信息窗口。**非模态**：用户可以一边翻图一边看信息。
///
/// 返回当前应当记录的句柄；窗口已经不在时主控自己会用 `IsWindow` 兜底清理。
/// 已有窗口时只就地刷新，绝不叠第二个窗口。
pub(crate) fn show(
    owner: HWND,
    current: Option<HWND>,
    target: &InfoTarget,
) -> anyhow::Result<Option<HWND>> {
    if let Some(dialog) = current.filter(|dialog| live(*dialog)) {
        // SAFETY: 句柄刚过 `IsWindow`，且窗口由本线程创建。
        if let Some(session) = unsafe { session_of(dialog) } {
            apply_target(session, target.clone());
            render(dialog, session);
            start_read(dialog, session);
        }
        return Ok(current);
    }

    let session = Box::new(Session::new(owner, target.clone()));
    let sheet = template(t(TextKey::InfoTitle));
    let init = LPARAM(Box::into_raw(session) as isize);
    // SAFETY: owner 属于当前 UI 线程；`init` 指向的 Box 在 `WM_INITDIALOG` 里被窗口接走，
    // 创建失败（回调没跑到）时由下面的错误分支收回。
    let dialog = match unsafe { sheet.create_modeless(owner, Some(handle), init) } {
        Ok(dialog) => dialog,
        Err(error) => {
            // 创建失败时 `WM_INITDIALOG` 不会执行，槽位仍归这个 Box，就地释放避免泄漏。
            drop(unsafe { Box::from_raw(init.0 as *mut Session) });
            // 错误文案在 `page_text` 里，不在这里硬编码。
            return Err(error.context(p(PageKey::ErrorInfoOpen)));
        }
    };
    Ok(Some(dialog))
}

/// 窗口在就刷新，不在就是空操作。主控在每次切图、每次缩放后都可以无条件调用。
pub(crate) fn update(current: Option<HWND>, target: &InfoTarget) {
    let Some(dialog) = current.filter(|dialog| live(*dialog)) else {
        return;
    };
    // SAFETY: 句柄刚过 `IsWindow`。
    let Some(session) = (unsafe { session_of(dialog) }) else {
        return;
    };
    apply_target(session, target.clone());
    render(dialog, session);
    start_read(dialog, session);
}

fn live(dialog: HWND) -> bool {
    // SAFETY: `IsWindow` 只判句柄有效性，不解引用任何内存。
    unsafe { IsWindow(Some(dialog)) }.as_bool()
}

// ---------------------------------------------------------------------------
// 窗口状态
// ---------------------------------------------------------------------------

/// 后台线程投进结果槽的载荷。`generation` 是它出发时看到的图像代际。
#[derive(Clone, Debug, PartialEq)]
struct Payload {
    generation: u64,
    state: ReadState,
}

/// EXIF 读取状态机。`Idle` 只出现在窗口建好但还没起线程的一瞬间。
// 不装箱：`ReadState` 只住在 `Session::state` 与结果槽 `Payload::state` 各一份，从不进数组或
// 集合，648 字节既不会成倍铺开也不是拷贝热点；`Loaded(ExifRead)` 的 Clone 仍要深拷贝 Exif 本体，
// 装箱只会多一次堆分配而省不掉拷贝。改 `Loaded(Box<ExifRead>)` 还要动 21 处 `ReadState::Loaded(`
// 的写法（构造点大都在用例里），收益不抵风险，故保留原形状。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
enum ReadState {
    Idle,
    Reading,
    Loaded(ExifRead),
    /// 连文件都没读到（IO 失败）：与"记录损坏"共用一句提示，详情行放原始错误文本。
    Failed(String),
}

struct Session {
    owner: HWND,
    target: InfoTarget,
    theme_mode: ThemeMode,
    appearance: ResolvedAppearance,
    /// 上一次渲染生效的语言。与 `current_locale()` 不同就要按新语言重写固定文案。
    locale: Locale,
    surface: Surface,
    /// 已经贴过子主题的深浅档。`Some` 且未变时跳过逐个控件的 `SetWindowTheme`。
    themed_dark: Option<bool>,
    basic_expanded: bool,
    gps_expanded: bool,
    state: ReadState,
    /// 起过读取线程的代际。同一代只起一次，切代际才重读。
    read_for: Option<u64>,
    slot: Arc<Mutex<Option<Payload>>>,
    /// 当前列表的行，下标就是 `LB_*` 的 itemID。绘制靠它判断行型（标题 / 字段 / 提示），
    /// 每次 `fill_list` 之前先换掉这份，两边因此不会错行。
    rows: Vec<Row>,
    /// 像素几何。`None` 只出现在 `WM_INITDIALOG` 布局完成之前，那时绘制退回单列。
    geometry: Option<Geometry>,
    /// 本窗口的 DPI。创建时读一次，之后所有换算都从这里走，不做二次缩放。
    dpi: i32,
    /// 列表正在使用的对话框字体。句柄归控件所有，这里只借来看，**不删除**。
    body_font: HFONT,
    /// 自建字体：文件名（大号半粗）与分区标题（正文字号半粗）。生命周期跟着窗口走，
    /// `WM_DESTROY` 统一 `DeleteObject`——绘制路径里绝不创建字体。
    name_font: HFONT,
    heading_font: HFONT,
    brushes: RowBrushes,
}

impl Session {
    fn new(owner: HWND, target: InfoTarget) -> Self {
        let theme_mode = Preferences::load().theme;
        Self {
            owner,
            target,
            theme_mode,
            appearance: ResolvedAppearance::current(theme_mode),
            locale: i18n::current_locale(),
            surface: Surface::new(),
            themed_dark: None,
            basic_expanded: false,
            gps_expanded: false,
            state: ReadState::Idle,
            read_for: None,
            slot: Arc::new(Mutex::new(None)),
            rows: Vec::new(),
            geometry: None,
            dpi: 96,
            body_font: HFONT::default(),
            name_font: HFONT::default(),
            heading_font: HFONT::default(),
            brushes: RowBrushes::new(),
        }
    }
}

/// 换图（代际变化）时重置读取态；同一代的内容变化（例如缩放）保留读取结果，只重画数值。
fn apply_target(session: &mut Session, target: InfoTarget) {
    let changed = session.target.generation != target.generation;
    session.target = target;
    if changed {
        session.state = ReadState::Idle;
        session.read_for = None;
        // 新图片未必有坐标，展开态不能带过去。
        session.gps_expanded = false;
    }
}

/// 结果能否写进当前页面。纯函数，判据只有一条：代际必须相等。
///
/// 不等意味着这是上一张图的迟到结果——丢掉，绝不写进当前页。
fn accepts_result(current_generation: u64, result_generation: u64) -> bool {
    current_generation == result_generation
}

/// 后台线程唯一的写入口。只在代际不落后于槽内已有结果时覆盖，
/// 免得旧图的线程把新图已经算好的结果挤掉。
fn write_result(slot: &Arc<Mutex<Option<Payload>>>, payload: Payload) {
    let mut guard = slot
        .lock()
        // 锁中毒只可能来自某次渲染里的 panic，槽内值本身仍然是合法的。
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard
        .as_ref()
        .is_some_and(|older| older.generation > payload.generation)
    {
        return;
    }
    *guard = Some(payload);
}

/// 起一次后台读取。每个代际最多一次。
fn start_read(dialog: HWND, session: &mut Session) {
    let generation = session.target.generation;
    if session.read_for == Some(generation) {
        return;
    }
    session.read_for = Some(generation);
    session.state = ReadState::Reading;

    let path = session.target.source_path.clone();
    let slot = Arc::clone(&session.slot);
    // HWND 以整数交给线程：线程不持有任何指针，窗口销毁后 PostMessageW 自然失败。
    let target = dialog.0 as usize;
    if let Err(error) = std::thread::Builder::new()
        .name("pixstride-exif".to_owned())
        .spawn(move || {
            // 读取本身不该 panic，但一次 panic 会把窗口的「正在读取」永远留在那儿，
            // 所以兜住它，按读取失败呈现。
            let state =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read_exif(&path))) {
                    Ok(Ok(read)) => ReadState::Loaded(read),
                    Ok(Err(error)) => ReadState::Failed(format!("{error:#}")),
                    Err(_) => ReadState::Failed("EXIF 读取线程异常终止".to_owned()),
                };
            write_result(&slot, Payload { generation, state });
            // SAFETY: 只发整数消息，不带指针载荷；窗口若已销毁，返回值被忽略，载荷随 Arc 回收。
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut c_void)),
                    WM_APP_EXIF,
                    WPARAM(generation as usize),
                    LPARAM(0),
                )
            };
        })
    {
        // 起线程失败也要给出一句解释，而不是把窗口停在「正在读取」。
        session.state = ReadState::Failed(format!("{error:#}"));
        render(dialog, session);
    }
}

const WM_APP_EXIF: u32 = WM_USER + 0x62;

/// 诊断输出：`PIXSTRIDE_INFO_TRACE` 指到哪个文件就追加到哪，没设这个环境变量时零开销直接返回。
///
/// 保留它的理由不是"以后再删"：这个窗口的三类问题（翻页没生效、行高与列宽算错、后台结果
/// 代际不匹配）在屏幕上全都表现为"看着像没画"，只有把 `WM_COMMAND` 的通知码、`LB_GETCOUNT`
/// 与算出的几何打出来才能分清是被吞了还是没重画。今晚就是靠它把两条"缺陷"判成量具错误。
/// 写日志的失败一律忽略——诊断通道坏掉不能影响窗口本身。
fn trace(text: &str) {
    let Ok(path) = std::env::var("PIXSTRIDE_INFO_TRACE") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{text}");
    }
}

// ---------------------------------------------------------------------------
// 控件标识与模板
// ---------------------------------------------------------------------------

const NAME_TEXT: u16 = 101;
const SUMMARY_TEXT: u16 = 102;
const BASIC_TOGGLE: u16 = 103;
const ROWS_LIST: u16 = 104;
const GPS_TOGGLE: u16 = 105;
const FOOTER_TEXT: u16 = 106;
/// 页脚里那句「Ctrl+C 复制当前行」的提示。与 `FOOTER_TEXT` 分两个控件而不是拼成一句长文案：
/// 两句说的是不同的事（数据去向 vs 键盘操作），挤在一行会先被截掉后一句。
const COPY_HINT_TEXT: u16 = 107;
/// 页脚的「关闭」按钮直接占用 `IDCANCEL`：点它、按 Esc、按 Alt+F4 三条路径都汇到同一条命令，
/// 不需要在 [`command`] 里再开一个分支，也不会出现「按钮能点但 Esc 不管用」的两套真相。
const CLOSE_BUTTON: u16 = IDCANCEL.0 as u16;

/// 需要贴通用控件子主题的窗口控件（列表框 + 三个按钮）。
const THEMED_CONTROLS: [u16; 4] = [ROWS_LIST, BASIC_TOGGLE, GPS_TOGGLE, CLOSE_BUTTON];

/// 需要换成自建字体的静态控件（文件名用大号半粗）。
const NAME_FONT_IDS: [u16; 1] = [NAME_TEXT];

// ---------------------------------------------------------------------------
// 尺寸常量（设计稿 DIP，96 DPI 基准；用 [`sc`] 按窗口 DPI 换算一次）
// ---------------------------------------------------------------------------

/// 稿子 `.detail-sheet` 宽度：`width:min(490px,100%-24px)`。
const SHEET_DIP: i32 = 490;
/// 正文区左右留白（稿子 `.metadata` padding `17px 19px`）。
const MARGIN_DIP: i32 = 18;
/// 表头 / 列表 / 页脚三段之间的距离。
const BLOCK_DIP: i32 = 10;
/// 页脚里「复制提示」与「文件只在本机读取 + 关闭按钮」两行之间的行距。
const HINT_GAP_DIP: i32 = 6;
/// 表头里文件名与摘要之间的小间距。
const NAME_GAP_DIP: i32 = 4;
/// 两个开关按钮之间的间距。
const TOGGLE_GAP_DIP: i32 = 6;
/// 列表行内的左右留白。
const PAD_X_DIP: i32 = 10;
/// 标签列与值列之间的间隙（交接要求：最宽标签 + 4px）。
const LABEL_GAP_DIP: i32 = 4;
/// 行内上下留白。
const ROW_PAD_DIP: i32 = 6;
/// 标题行比正文行多让出的顶部留白。固定行高下这是拉开分区感的唯一手段，
/// 配合「标题行不画分隔线、标题行上方那条线也不画」使用。
const HEADING_LEAD_DIP: i32 = 3;
/// 按钮高度、文字左右留白与最小宽度。宽度按文字实测，绝不用定宽把文案截掉。
const BUTTON_H_DIP: i32 = 24;
const BUTTON_PAD_DIP: i32 = 12;
const BUTTON_MIN_DIP: i32 = 64;
/// 文件名最多折两行（稿子 `overflow-wrap:anywhere`）。
const NAME_LINES: i32 = 2;
/// 标签列最多占掉列表可用宽度的这一成。稿子 `minmax(84px,35%)` 的本意就是别把值列挤没，
/// 这里放宽到 45% 以容纳「曝光补偿 / Exposure compensation」这类长标签。
const LABEL_SHARE: i32 = 45;
/// 列表控件边框占掉的宽度，量列宽前先扣掉。
const LIST_FRAME_DIP: i32 = 2;
/// 窗口高度上限：工作区高度的 80%。
const HEIGHT_CAP: i32 = 80;

/// DIP → 该 DPI 下的像素。整数除法，与 `src/window/settings.rs` 的字号换算同一条口径。
fn sc(dpi: i32, dip: i32) -> i32 {
    (dip * dpi.max(96)) / 96
}

/// 像素 → DLU。`DialogTemplate` 只收 DLU，模板阶段的矩形是占位值（见 [`template`]），
/// 真实布局在 `WM_INITDIALOG` 里用像素做，所以这里只需要「别差得太离谱」。
fn dlu(px: i32) -> u16 {
    u16::try_from((px * 2 / 3).max(1)).unwrap_or(u16::MAX)
}

fn dlu_rect(rect: [i32; 4]) -> [u16; 4] {
    [dlu(rect[0]), dlu(rect[1]), dlu(rect[2]), dlu(rect[3])]
}

/// 按钮点击的通知码。`IDCANCEL` 由对话框管理器在 Esc / 关闭时代发。
const CLICKED: u16 = BN_CLICKED as u16;

/// 建模板。控件文字在创建时就位（按钮不再以空串建出来），尺寸随后由 [`relayout`] 按实测重排。
fn template(title: &str) -> DialogTemplate {
    // 模板阶段拿不到 DC，量不了文字：先按 96 DPI 与估算宽度放一版占位矩形。
    // `WM_INITDIALOG` 的 `relayout` 会用实测值重排并按窗口 DPI 换算，用户看不到这一版。
    let metrics = estimated_metrics(96);
    let sheet = arrange(
        96,
        PLACEHOLDER_ROWS,
        &metrics,
        row_height_of(&metrics, 96),
        i32::MAX,
    );
    let mut template = DialogTemplate::new(title, dlu(sheet.width), dlu(sheet.height));
    template.add(STATIC, NAME_TEXT, "", dlu_rect(sheet.name), 0);
    template.add(STATIC, SUMMARY_TEXT, "", dlu_rect(sheet.summary), 0);
    // 两个展开开关放在右上角，正文区从头到尾一条列表读下来没有断点。
    template.add(
        BUTTON,
        BASIC_TOGGLE,
        p(PageKey::InfoBasicExpand),
        dlu_rect(sheet.basic_toggle),
        WS_TABSTOP.0,
    );
    template.add(
        BUTTON,
        GPS_TOGGLE,
        t(TextKey::InfoGpsExpand),
        dlu_rect(sheet.gps_toggle),
        WS_TABSTOP.0,
    );
    // 单选，且**必须留一个当前行**：早先这里挂的是 `LBS_NOSEL`（"信息面板不是选择器，反白只会
    // 让人误以为能拿走什么"），但那个样式连行光标一起取消了——方向键没有落点（读不了表），
    // 而且每行都画同一种底色，整列看着像被 Ctrl 多选。去掉之后系统代劳键盘导航，
    // "能拿走什么"由页脚那行复制提示说清楚，选中态由 [`draw_row`] 画成原生单行高亮。
    // 不给 `LBS_EXTENDEDSEL`：这张表没有任何"多项操作"，多选只会让 Ctrl+C 的语义变成猜测。
    // `LBS_OWNERDRAWFIXED` + `LBS_HASSTRINGS`：自己画行，但文本仍存进控件——无障碍要的正是
    // `LB_GETTEXT` 能取到 `标签 \t 值`，见 `src/window/choice.rs` 对虚拟化的取舍说明。
    // （owner-draw 列表默认**不**存字符串，`LBS_HASSTRINGS` 必须显式给，否则读屏拿到空串。）
    template.add(
        LISTBOX,
        ROWS_LIST,
        "",
        dlu_rect(sheet.list),
        WS_TABSTOP.0
            | WS_BORDER.0
            | WS_VSCROLL.0
            | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32,
    );
    template.add(STATIC, FOOTER_TEXT, "", dlu_rect(sheet.note), 0);
    // 复制提示单独一行，放在数据表与「文件只在本机读取」之间：键盘快捷键不写进界面就等于没有。
    template.add(STATIC, COPY_HINT_TEXT, "", dlu_rect(sheet.hint), 0);
    template.add(
        BUTTON,
        CLOSE_BUTTON,
        t(TextKey::DialogClose),
        dlu_rect(sheet.close),
        WS_TABSTOP.0,
    );
    template
}

/// 模板占位用的行数。取一个「文件段展开 + 几条 EXIF」的量级，只为让首帧尺寸不离谱。
const PLACEHOLDER_ROWS: usize = 8;

// ---------------------------------------------------------------------------
// 几何（纯计算，可单测）
// ---------------------------------------------------------------------------

/// 两列表单在列表客户区里的列位置（像素，相对列表控件左上角）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Columns {
    /// 标签列起点（行内左留白）。
    left: i32,
    /// 最宽标签的实测宽度。
    label_width: i32,
    /// 标签列右边界——所有标签共用的右对齐线。
    label_right: i32,
    /// 值列起点 = 标签列右边界 + 间隙。
    value_left: i32,
    /// 值列右边界。
    value_right: i32,
}

/// 算列位置：标签列宽 = 全部标签里最宽的那条（实测），值列起点 = 右边界 + 间隙。
///
/// `measure` 注入进来是为了让这条排版规则能脱离 GDI 单测；生产路径传
/// `GetTextExtentPoint32W` 的包装（见 [`text_width`]）。
fn column_geometry(
    labels: &[&str],
    list_width: i32,
    pad_x: i32,
    gap: i32,
    mut measure: impl FnMut(&str) -> i32,
) -> Columns {
    let left = pad_x;
    let right = (list_width - pad_x).max(left);
    let available = (right - left).max(0);
    let widest = labels
        .iter()
        .map(|label| measure(label).max(0))
        .max()
        .unwrap_or(0);
    // 长标签不能把值列挤没：超过可用宽度的 `LABEL_SHARE`% 就截到该上限，多出来的标签文字
    // 交给绘制端省略。稿子 `minmax(84px,35%)` 是同一个意图。
    let cap = available * LABEL_SHARE / 100;
    let label_width = widest.min(cap);
    let label_right = left + label_width;
    Columns {
        left,
        label_width,
        label_right,
        value_left: label_right + gap,
        value_right: right,
    }
}

/// 客户区高度 = 表头 + 行数 × 行高 + 页脚 + 上下留白，再钳到 `limit`。
///
/// 行数变化（展开/折叠、EXIF 到达）就重算一次，窗口跟着内容走。0 行时高度正好落在
/// `表头 + 页脚 + 留白`，不会留出一屏死白；`limit` 由调用方按工作区 80% 给出。
fn content_height(
    rows: usize,
    header: i32,
    row_height: i32,
    footer: i32,
    gaps: i32,
    limit: i32,
) -> i32 {
    let fixed = header + footer + gaps;
    let wanted = rows
        .saturating_mul(row_height.max(0) as usize)
        .min(i32::MAX as usize) as i32;
    fixed + wanted.min((limit - fixed).max(0))
}

/// 行高 = 真实字高 + 上下内边距。`WM_MEASUREITEM` 与 [`relayout`] 都走这条式子；
/// 布局阶段优先用 `LB_GETITEMHEIGHT` 读回控件实际采用的值，两边因此不可能错行。
fn row_height_of(metrics: &Metrics, dpi: i32) -> i32 {
    metrics.line + sc(dpi, ROW_PAD_DIP) * 2
}

/// 排版输入：除模板占位那一版外，全部来自 GDI 实测。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Metrics {
    columns: Columns,
    /// 正文字号下的真实字高（含内部行距），用于静态控件高度与行内垂直居中。
    line: i32,
    /// 文件名折行后的实际高度（1~2 行）。
    name_height: i32,
    /// 表头里文件名与摘要可用的宽度（扣掉右侧两个开关之后）。放在度量阶段算，
    /// 因为「折几行」要先知道宽度，而 [`arrange`] 摆放时不能再改一次宽度。
    text_room: i32,
    /// 列表控件的非客户区（边框）占掉的 `[宽, 高]`。从控件本身量回来，不猜常量：
    /// 差一像素列表就会在行数明明装得下时挂出一根滚动条。
    chrome: [i32; 2],
    basic_width: i32,
    /// 「收起位置信息」按钮宽度；没有坐标、按钮隐藏时为 0，表头也就不为它留两行高度。
    gps_width: i32,
    close_width: i32,
}

/// 一版完整布局，客户区像素坐标。`list`/`note`/`close` 之类是各控件的 `[x, y, w, h]`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    dpi: i32,
    width: i32,
    height: i32,
    row_height: i32,
    line: i32,
    heading_lead: i32,
    pad_x: i32,
    columns: Columns,
    name: [i32; 4],
    summary: [i32; 4],
    basic_toggle: [i32; 4],
    gps_toggle: [i32; 4],
    list: [i32; 4],
    hint: [i32; 4],
    note: [i32; 4],
    close: [i32; 4],
}

/// 把度量结果摆成一张表单。纯函数：同样的 DPI、行数与度量必然得到同样的几何，
/// 因此高度贴合内容与列对齐两条判据都能在没有窗口的前提下验证。
fn arrange(dpi: i32, rows: usize, metrics: &Metrics, row_height: i32, limit: i32) -> Geometry {
    let margin = sc(dpi, MARGIN_DIP);
    let block = sc(dpi, BLOCK_DIP);
    let width = sc(dpi, SHEET_DIP);
    let inner = (width - margin * 2).max(1);
    let button_h = sc(dpi, BUTTON_H_DIP);
    let toggle_gap = sc(dpi, TOGGLE_GAP_DIP);
    let name_gap = sc(dpi, NAME_GAP_DIP);
    let header = (metrics.name_height + name_gap + metrics.line).max(
        button_h
            + if metrics.gps_width > 0 {
                button_h + toggle_gap
            } else {
                0
            },
    );
    // 页脚现在是「复制提示」一行 + 「隐私说明与关闭按钮」一行，两行都要为总高让出位置，
    // 否则提示行会被挤到窗口外面——`content_height` 的 `footer` 参数就是为这种分段准备的。
    let hint_gap = sc(dpi, HINT_GAP_DIP);
    let footer = metrics.line + hint_gap + button_h;
    let gaps = margin * 2 + block * 2;
    let height = content_height(rows, header, row_height, footer, gaps, limit);
    // `content_height` 算的是列表**客户区**能装几行；控件窗口还要再加上边框那一档，
    // 否则内容刚好装得下时列表也会差一线、平白无故挂出一根滚动条。边框伸进段间距里，
    // 页脚位置仍按内容高度排，窗口总高因此不受影响。
    let list_height = (height - gaps - header - footer).max(0);
    let list_frame = metrics.chrome[1].max(0);
    let list_top = margin + header + block;
    let list_bottom = list_top + list_height;
    // 页脚两行的起点：提示行紧贴列表，按钮行（连同隐私说明）再往下走一行加一个行距。
    let hint_top = list_bottom + block;
    let footer_top = hint_top + metrics.line + hint_gap;
    let right = width - margin;
    let text_room = metrics.text_room.min(inner).max(1);
    let note_room = (inner - metrics.close_width - block).max(sc(dpi, 100));
    Geometry {
        dpi,
        width,
        height,
        row_height,
        line: metrics.line,
        heading_lead: sc(dpi, HEADING_LEAD_DIP),
        pad_x: metrics.columns.left,
        columns: metrics.columns,
        name: [margin, margin, text_room, metrics.name_height],
        summary: [
            margin,
            margin + metrics.name_height + name_gap,
            text_room,
            metrics.line,
        ],
        basic_toggle: [
            right - metrics.basic_width,
            margin,
            metrics.basic_width,
            button_h,
        ],
        gps_toggle: [
            right - metrics.gps_width,
            margin + button_h + toggle_gap,
            metrics.gps_width,
            button_h,
        ],
        list: [margin, list_top, inner, list_height + list_frame],
        hint: [margin, hint_top, note_room, metrics.line],
        note: [
            margin,
            footer_top + (button_h - metrics.line) / 2,
            note_room,
            metrics.line,
        ],
        close: [
            right - metrics.close_width,
            footer_top,
            metrics.close_width,
            button_h,
        ],
    }
}

/// 模板阶段的估算度量：那时还没有 DC，量不了文字，只能按 DIP 常量估一版。
fn estimated_metrics(dpi: i32) -> Metrics {
    let list_width = sc(dpi, SHEET_DIP) - sc(dpi, MARGIN_DIP) * 2 - sc(dpi, LIST_FRAME_DIP);
    Metrics {
        columns: column_geometry(
            &[],
            list_width,
            sc(dpi, PAD_X_DIP),
            sc(dpi, LABEL_GAP_DIP),
            |_| sc(dpi, 96),
        ),
        line: sc(dpi, 16),
        name_height: sc(dpi, 20),
        text_room: sc(dpi, SHEET_DIP)
            - sc(dpi, MARGIN_DIP) * 2
            - (sc(dpi, BUTTON_MIN_DIP) + sc(dpi, 24))
            - sc(dpi, BLOCK_DIP),
        chrome: [sc(dpi, LIST_FRAME_DIP), sc(dpi, LIST_FRAME_DIP)],
        basic_width: sc(dpi, BUTTON_MIN_DIP) + sc(dpi, 24),
        gps_width: sc(dpi, BUTTON_MIN_DIP) + sc(dpi, 24),
        close_width: sc(dpi, BUTTON_MIN_DIP),
    }
}

/// 本轮渲染的固定文案。集中一份是为了让「量宽度」与「写文字」用的是同一串：
/// 按钮宽度按这里的实测值给，不会出现按旧文案定宽、新文案被截掉的情况。
struct Labels {
    name: String,
    summary: String,
    basic: &'static str,
    gps: &'static str,
    close: &'static str,
    note: &'static str,
    /// 页脚那句复制快捷键提示。
    hint: &'static str,
}

/// 窗口位置怎么落。首帧按主窗口居中，之后只改高度、保留用户拖过去的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    Initial,
    Keep,
}

// ---------------------------------------------------------------------------
// 消息处理
// ---------------------------------------------------------------------------

/// 取回挂在窗口上的状态。槽位由 `WM_INITDIALOG` 装填、`WM_DESTROY` 清空，非零即有效。
///
/// # Safety
/// 只能在 `dialog` 确实由本文件创建、且尚未进入 `WM_DESTROY` 的上下文中调用。
unsafe fn session_of<'window>(dialog: HWND) -> Option<&'window mut Session> {
    // SAFETY: 调用方保证句柄归属；这里只读一个整数字段。
    let pointer = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *mut Session;
    (!pointer.is_null()).then(|| unsafe { &mut *pointer })
}

unsafe extern "system" fn handle(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == 0x004E {
        // WM_NOTIFY: 读 NMHDR 的 idFrom/code，看按钮到底发了什么。
        if lparam.0 != 0 {
            #[repr(C)]
            struct Hdr {
                hwnd: usize,
                id: usize,
                code: i32,
            }
            // SAFETY: 临时诊断，`WM_NOTIFY` 的 lparam 保证指向 NMHDR，仅本条消息内有效。
            let hdr = unsafe { &*(lparam.0 as *const Hdr) };
            trace(&format!(
                "WM_NOTIFY id={} code={} hwndFrom={:#X}",
                (hdr.id & 0xFFFF) as u16,
                hdr.code,
                hdr.hwnd
            ));
        }
    }
    if !matches!(
        message,
        0x0013 | 0x0014 | 0x0015 | 0x0020 | 0x0036 | 0x00B0 | 0x00BA | 0x00BF | 0x00C1 | 0x0231
    ) {
        trace(&format!(
            "msg 0x{message:04X} w={:#X} l={:#X}",
            wparam.0, lparam.0
        ));
    }
    // 列表是 owner-draw，行高在控件创建期就要定下来，而这条消息到得比 `WM_INITDIALOG` 还早
    // （子控件是在对话框初始化之前被建出来的），所以必须放在状态槽位之前判。
    if message == WM_MEASUREITEM {
        return measure_item(dialog, lparam);
    }
    if message == WM_INITDIALOG {
        // SAFETY: lparam 是 `show` 交下来的 `Box::into_raw` 指针，所有权到此转给窗口。
        unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
        // SAFETY: 上一行刚装填槽位。
        let Some(session) = (unsafe { session_of(dialog) }) else {
            return 1;
        };
        initialize(dialog, session);
        render(dialog, session);
        start_read(dialog, session);
        // 初始焦点落在数据表上，不是落在第一个按钮上：这个窗口的本职是让人读参数，打开就能用
        // 方向键逐行看，比先跳到一个开关更顺。列表拿不到时退回对话框本身。
        let target = control(dialog, ROWS_LIST).unwrap_or(dialog);
        // SAFETY: target 是本线程刚创建的对话框或其子控件；SetFocus 只改焦点，不移动窗口也不改 Z 序。
        let _ = unsafe { SetFocus(Some(target)) };
        return 1;
    }
    if message == WM_DESTROY {
        // SAFETY: 槽位由本回调装填，`destroy` 取回所有权并释放。
        return unsafe { destroy(dialog) };
    }
    // SAFETY: 槽位在 `WM_INITDIALOG` 装填、`WM_DESTROY` 清空，这里两个分支都已排除。
    let Some(session) = (unsafe { session_of(dialog) }) else {
        return 0;
    };
    if message == WM_DRAWITEM {
        // SAFETY: 系统保证 owner-draw 列表的 `lparam` 指向 `DRAWITEMSTRUCT`，只在本条消息内有效。
        let Some(item) = (lparam.0 != 0).then(|| unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) })
        else {
            return 1;
        };
        if item.CtlID == u32::from(ROWS_LIST) {
            draw_row(session, item);
        }
        return 1;
    }
    if message == WM_APP_EXIF {
        // 载荷走结果槽，消息本身只负责"该来看一眼了"；`wparam` 的代际仅用于日志性判断。
        let payload = session
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(payload) = payload
            && accepts_result(session.target.generation, payload.generation)
        {
            session.state = payload.state;
            render(dialog, session);
        }
        // 代际不符：这是上一张图的迟到结果，页面一个字都不改。
        return 1;
    }
    match message {
        // 六类着色消息先问 `Surface`，三套外观因此走同一条分发（见 `src/window/surface.rs`）。
        // 静态文本再单独降一档：摘要与页脚说明是次要文字，用 `hint` 才分得出层次。
        // 高对比度下 `hint == text`（`src/theme.rs` 保证），所以那里不会变淡。
        WM_CTLCOLORSTATIC => {
            let answer =
                session
                    .surface
                    .paint_message(message, wparam, &session.appearance.palette);
            // SAFETY: `WM_CTLCOLORSTATIC` 的 wparam 是系统交来的子控件 DC，lparam 是子控件句柄，
            // 两者只在本条消息处理期间有效；这里只改这个 DC 的文字色。
            let child_is_hint = (lparam.0 != 0)
                && matches!(
                    unsafe { GetDlgCtrlID(HWND(lparam.0 as *mut c_void)) } as u16,
                    SUMMARY_TEXT | FOOTER_TEXT | COPY_HINT_TEXT
                );
            if child_is_hint {
                unsafe {
                    SetTextColor(
                        HDC(wparam.0 as *mut _),
                        COLORREF(session.appearance.palette.hint.to_colorref()),
                    );
                }
            }
            answer.map_or(0, |answer| answer.0)
        }
        WM_CTLCOLORDLG | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT | WM_CTLCOLORBTN
        | WM_CTLCOLORMSGBOX => session
            .surface
            .paint_message(message, wparam, &session.appearance.palette)
            .map_or(0, |answer| answer.0),
        WM_COMMAND => command(dialog, session, wparam),
        WM_KEYDOWN => key_down(dialog, session, wparam),
        WM_CLOSE => {
            close(dialog);
            1
        }
        // 用户在 Windows 里换主题/强调色，或在设置页改了主题与语言：本窗口自己接广播。
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            refresh_appearance(dialog, session);
            1
        }
        _ => 0,
    }
}

fn command(dialog: HWND, session: &mut Session, wparam: WPARAM) -> isize {
    let control = wparam.0 as u16;
    let notification = (wparam.0 >> 16) as u16;
    trace(&format!(
        "WM_COMMAND control={control} notification={notification}"
    ));
    match control {
        BASIC_TOGGLE if notification == CLICKED => {
            session.basic_expanded = !session.basic_expanded;
            trace(&format!("  basic -> {}", session.basic_expanded));
            render(dialog, session);
            1
        }
        GPS_TOGGLE if notification == CLICKED => {
            session.gps_expanded = !session.gps_expanded;
            trace(&format!("  gps -> {}", session.gps_expanded));
            render(dialog, session);
            1
        }
        // 页脚那个「关闭」按钮用的就是 `IDCANCEL`，所以点它、按 Esc、按 Alt+F4 三条路径
        // 全部汇到这一支（Alt+F4 先变成 `WM_CLOSE`，那里也走 [`close`]）。
        CLOSE_BUTTON => {
            close(dialog);
            1
        }
        _ => 0,
    }
}

/// 对话框层收到的按键。
///
/// 方向键、`Home` / `End`、`PageUp` / `PageDown` 都不在这里：列表是单选样式，行光标由控件
/// 自己移动（对话框管理器先把按键交给有焦点的控件，控件处理完就不会再往上走），实测见本轮回执。
/// 这里只接控件不管的两类键，并且**先判 Esc**：Esc 关窗口是既有约定，任何修饰键都不改它，
/// 也绝不能因为新加了复制分支而被截走。
fn key_down(dialog: HWND, session: &mut Session, wparam: WPARAM) -> isize {
    let key = wparam.0 as u32;
    if key == VK_ESCAPE.0 as u32 {
        close(dialog);
        return 1;
    }
    // 只在按住 Ctrl 时截下 `C`：裸按 C 继续放行，别把输入框/别处的按键语义改掉了。
    // `Shift` 只区分「当前行」与「整张表」，不参与是否响应这条键。
    if key == VK_C.0 as u32 && pressed(VK_CONTROL) {
        copy_rows(dialog, session, pressed(VK_SHIFT));
        return 1;
    }
    0
}

/// 修饰键此刻是否按下。`GetKeyState` 返回值的符号位表示"按下"（与 `src/window.rs` 同一判法）。
fn pressed(key: VIRTUAL_KEY) -> bool {
    // SAFETY: 只读当前 UI 线程的键盘状态表，不接收指针，也不改任何系统状态。
    // 先落成局部量再比较：`unsafe { … } < 0` 在语句位置会被解析成"块语句 + 一条比较"。
    let state = unsafe { GetKeyState(key.0 as i32) };
    state < 0
}

/// 复制快捷键的落点：`all = false` 复制当前行，`all = true` 复制整张表。
///
/// 文本一律由 [`clipboard_line`] / [`clipboard_table`] 这两个纯函数算好——剪贴板是整机共享
/// 资源，默认用例不碰它，所以排版规则必须能在没有窗口的情况下钉住。这里只剩「取当前行」
/// 与「调用剪贴板 API」。
fn copy_rows(dialog: HWND, session: &Session, all: bool) {
    let payload = if all {
        clipboard_table(&session.rows)
    } else {
        let current = dialog_message(dialog, ROWS_LIST, LB_GETCURSEL, 0, 0);
        // 没有当前行（-1）或行集被换短：复制空串等于什么都没做，直接返回。
        session
            .rows
            .get(current.max(0) as usize)
            .map_or_else(String::new, clipboard_line)
    };
    if payload.is_empty() {
        return;
    }
    // 失败不提示、不 panic：剪贴板被别的程序占着属于正常竞争，而这几行字本来就摊在屏幕上，
    // 一次没复制成功不该打断正在读参数的人。
    let _ = write_text_to_clipboard(dialog, &payload);
}

/// `CF_UNICODETEXT` 的标准格式编号（winuser.h 定义为 13）。windows 0.62 把这个常量放在
/// `Win32_System_Ole` 里，为一个文档固定的编号开整个 OLE 特性面不划算——与 `src/window.rs`
/// 的 `CF_DIB` / `CF_BITMAP` 同一取舍：按头文件的原值就地定义。
const CLIPBOARD_FORMAT_UNICODE_TEXT: u32 = 13;

/// 把一段纯文本放进剪贴板，返回是否成功。
///
/// 所有权与 `src/window.rs` 的图像复制同一条口径：`SetClipboardData` **成功之后 HGLOBAL 归系统**，
/// 再 `GlobalFree` 就是双重释放，所以只有移交失败才由本函数回收；`CloseClipboard` 无论成败都
/// 要执行，否则会把整机的剪贴板锁死。
fn write_text_to_clipboard(dialog: HWND, text: &str) -> bool {
    // `CF_UNICODETEXT` 的负载是 UTF-16 且以 NUL 结尾，块大小按字节算。
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * size_of::<u16>();
    // SAFETY: GMEM_MOVEABLE 是交给 SetClipboardData 的唯一合法形态；长度就是本次负载长度。
    let Ok(handle) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }) else {
        return false;
    };
    if handle.is_invalid() {
        return false;
    }
    // SAFETY: 句柄有效；返回指针的可用容量就是上面分配的字节数。
    let pointer = unsafe { GlobalLock(handle) } as *mut u16;
    if pointer.is_null() {
        // SAFETY: 还没有交给任何人，所有权仍在本函数，必须由这里回收。
        unsafe {
            let _ = GlobalFree(Some(handle));
        }
        return false;
    }
    // SAFETY: 源是本函数刚收集的 `units`，目标容量就是上面分配的 `bytes`，两段内存不重叠。
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), pointer, units.len()) };
    // SAFETY: 与上面的 GlobalLock 配对，只做解锁。返回 FALSE 也可能只是"块还有别的锁"，
    // 不能当失败判据（与 `src/window.rs` 同一口径），所以这里不判返回值。
    unsafe {
        let _ = GlobalUnlock(handle);
    }
    // 开不了剪贴板 = 别的程序正占着它。这是竞争，不是本窗口的缺陷，放弃这一次即可。
    if unsafe { OpenClipboard(Some(dialog)) }.is_err() {
        // SAFETY: 移交还没开始，块仍归本函数。
        unsafe {
            let _ = GlobalFree(Some(handle));
        }
        return false;
    }
    // SAFETY: 已持有剪贴板所有权；格式编号是标准格式；句柄由本线程分配且尚未移交。
    // HGLOBAL 与 HANDLE 在 windows-rs 里是同一个指针宽度的不透明句柄，这里只做类型转写。
    let cleared = unsafe { EmptyClipboard() }.is_ok();
    let handed_over = cleared
        && unsafe { SetClipboardData(CLIPBOARD_FORMAT_UNICODE_TEXT, Some(HANDLE(handle.0))) }
            .is_ok();
    // SAFETY: 与 OpenClipboard 配对，无论上面成败都必须释放整机的剪贴板锁。
    unsafe {
        let _ = CloseClipboard();
    }
    if !handed_over {
        // SAFETY: 移交失败，所有权还在本函数手上；成功时已归系统，绝不能再释放。
        unsafe {
            let _ = GlobalFree(Some(handle));
        }
    }
    handed_over
}

/// 非模态窗口不能用 `EndDialog`，只能销毁；清理集中在 `WM_DESTROY`。
fn close(dialog: HWND) {
    // SAFETY: 本对话框由当前线程创建，此刻不在销毁流程中。
    let _ = unsafe { DestroyWindow(dialog) };
}

/// 释放窗口状态并把焦点交还主窗口。
unsafe fn destroy(dialog: HWND) -> isize {
    // SAFETY: 槽位由本回调装填，这里取回所有权并立刻清零，之后不会再有第二条路径碰它。
    let pointer = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *mut Session;
    unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
    if pointer.is_null() {
        return 1;
    }
    let session = unsafe { *Box::from_raw(pointer) };
    let owner = session.owner;
    // `Surface::drop` 负责删除缓存画刷，GDI 对象不会跟着窗口一起漏掉。
    drop(session);
    // SAFETY: owner 是创建本对话框的主窗口；焦点不交还就会掉进「没有焦点窗口」的空档。
    let _ = unsafe { SetFocus(Some(owner)) };
    1
}

fn refresh_appearance(dialog: HWND, session: &mut Session) {
    session.theme_mode = Preferences::load().theme;
    session.appearance = ResolvedAppearance::current(session.theme_mode);
    // 语言也可能在设置页里改过，`render` 会比较 `locale` 并重写固定文案。
    render(dialog, session);
    // SAFETY: dialog 属于当前线程；整窗重绘让新的底色与文字色立即生效。
    let _ = unsafe { InvalidateRect(Some(dialog), None, true) };
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

impl Drop for Session {
    fn drop(&mut self) {
        // 自建字体与行画刷跟着窗口一起走。`Surface` 只负责它自己那批着色画刷，
        // `body_font` 归列表控件所有，这里绝不删除。
        for font in [self.heading_font, self.name_font] {
            if !font.is_invalid() {
                // SAFETY: 这两个句柄由本文件的 `CreateFontIndirectW` 创建，窗口已不再绘制。
                let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
            }
        }
        self.heading_font = HFONT::default();
        self.name_font = HFONT::default();
        self.brushes.release();
    }
}

/// 建自建字体。只在 `WM_INITDIALOG` 跑一次：绘制路径每次 `CreateFont` 是 GDI 泄漏的常见写法。
fn initialize(dialog: HWND, session: &mut Session) {
    let Some(list) = control(dialog, ROWS_LIST) else {
        return;
    };
    // SAFETY: 查询本线程刚创建的对话框 DPI，只读；`WM_GETFONT` 返回控件正在使用的字体句柄，
    // 由控件持有，这里只借句柄、不释放。
    let dpi = unsafe { GetDpiForWindow(dialog) }.max(96) as i32;
    session.dpi = dpi;
    session.body_font =
        HFONT(unsafe { SendMessageW(list, WM_GETFONT, None, None) }.0 as *mut c_void);
    // 分区标题：同族同尺寸，字重提到半粗（稿子 `.metadata h3` = 600）。
    session.heading_font = unsafe { variant_of(session.body_font, font_pixels(dpi), 600) };
    // 文件名：稿子 `.info-name` = 16px/700，原生取 16 DIP / 600，避免与正文字号差得太远。
    session.name_font = unsafe { variant_of(session.body_font, sc(dpi, 16), 600) };
    apply_fonts(dialog, session);
}

/// 文件名换成自建的大号半粗字体，其余控件继续用模板里的对话框字体。
fn apply_fonts(dialog: HWND, session: &Session) {
    if session.name_font.is_invalid() {
        return;
    }
    for id in NAME_FONT_IDS {
        // SAFETY: 字体句柄由本 Session 创建、活到 `WM_DESTROY`；`WM_SETFONT` 只换控件的字体，
        // lParam=1 让它立即重算字高并重绘。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(id),
                WM_SETFONT,
                WPARAM(session.name_font.0 as usize),
                LPARAM(1),
            );
        };
    }
}

fn render(dialog: HWND, session: &mut Session) {
    let locale = i18n::current_locale();
    let relabeled = locale != session.locale;
    session.locale = locale;

    let rows = panel_rows(
        &session.target,
        &session.state,
        session.basic_expanded,
        session.gps_expanded,
    );
    // 没有有效经纬度就不给按钮：一个点开什么都没有的开关比没有开关更糟。
    let has_location = location_available(&session.state);
    if !has_location {
        session.gps_expanded = false;
    }
    // 两个开关的文案永远非空，且随展开态改字——按钮上不会出现空框，也不会「写着展开、内容已展开」。
    let labels = Labels {
        name: session.target.file_name.clone(),
        summary: summary_line(&session.target),
        basic: if session.basic_expanded {
            p(PageKey::InfoBasicCollapse)
        } else {
            p(PageKey::InfoBasicExpand)
        },
        gps: if session.gps_expanded {
            t(TextKey::InfoGpsCollapse)
        } else {
            t(TextKey::InfoGpsExpand)
        },
        close: t(TextKey::DialogClose),
        note: p(PageKey::InfoPrivacyNote),
        hint: p(PageKey::InfoCopyHint),
    };
    set_text(dialog, NAME_TEXT, &labels.name);
    set_text(dialog, SUMMARY_TEXT, &labels.summary);
    set_text(dialog, BASIC_TOGGLE, labels.basic);
    set_text(dialog, GPS_TOGGLE, labels.gps);
    set_text(dialog, CLOSE_BUTTON, labels.close);
    set_text(dialog, FOOTER_TEXT, labels.note);
    set_text(dialog, COPY_HINT_TEXT, labels.hint);
    set_visible(dialog, GPS_TOGGLE, has_location);
    if relabeled {
        set_title(dialog, t(TextKey::InfoTitle));
    }
    // 先换 `session.rows` 再填控件：`WM_DRAWITEM` 按下标取行型，两边必须同一份。
    session.rows = rows;
    trace(&format!(
        "render basic={} gps={} rows={} state={:?}",
        session.basic_expanded,
        session.gps_expanded,
        session.rows.len(),
        std::mem::discriminant(&session.state)
    ));
    session.brushes.ensure(&session.appearance.palette);
    // `LB_RESETCONTENT` 会把当前行一起清掉：先记下重填前的行光标，填完再放回去。
    // 换语言、改缩放、展开收起分段都不该让用户正在读的那一行跳没；行集变短就把光标钳回
    // 第一个字段行，本来没有当前行（刚建窗口）也同样落在那里，方向键与 Ctrl+C 于是总有落点。
    let previous = dialog_message(dialog, ROWS_LIST, LB_GETCURSEL, 0, 0);
    fill_list(dialog, &session.rows);
    // 下标由 [`caret_after_refill`] 保证落在行集之内（空表时是 0，控件自己会拒绝这次选中）。
    let caret = caret_after_refill(previous, &session.rows);
    dialog_message(dialog, ROWS_LIST, LB_SETCURSEL, caret, 0);
    trace(&format!(
        "  lb count={}",
        dialog_message(dialog, ROWS_LIST, 0x018B, 0, 0)
    ));
    relayout(dialog, session, &labels, has_location);
    if let Some(geometry) = session.geometry {
        trace(&format!(
            "  geometry {}x{}",
            geometry.width, geometry.height
        ));
    }
    apply_theme(dialog, session);
    // 行高与列宽都变了，列表必须整体重画，否则会留着上一版的分隔线与省略号位置。
    // SAFETY: dialog 属于当前线程。
    let _ = unsafe { InvalidateRect(Some(dialog), None, false) };
}

/// 按实测重排：量文字 → 算几何 → `SetWindowPos` 落到控件与窗口上。
///
/// 布局一律用像素，模板里的 DLU 只是占位；DPI 在这里换算一次，之后不再二次缩放。
fn relayout(dialog: HWND, session: &mut Session, labels: &Labels, has_location: bool) {
    let Some(list) = control(dialog, ROWS_LIST) else {
        return;
    };
    // SAFETY: dialog 与 list 同属本线程且正在处理消息；`GetDpiForWindow` / `GetDC` 只读，
    // `GetDC` 取到的 DC 在本函数末尾 `ReleaseDC` 配对归还。
    let dpi = unsafe { GetDpiForWindow(dialog) }.max(96) as i32;
    let dc = unsafe { GetDC(Some(dialog)) };
    if dc.0.is_null() {
        return;
    }
    // 边框那一档从控件本身量：主题不同、有无滚动条都会改它，猜常量就会差出一根滚动条。
    let chrome = non_client(list);
    let list_width = (sc(dpi, SHEET_DIP) - sc(dpi, MARGIN_DIP) * 2 - chrome.0).max(1);
    let meter = Meter {
        dc,
        body: session.body_font,
        name: session.name_font,
        dpi,
    };
    let metrics = measure_metrics(
        &meter,
        &session.rows,
        labels,
        has_location,
        list_width,
        chrome,
    );
    // SAFETY: 控件已创建，`WM_MEASUREITEM` 定下的行高可以直接读回；读不到（0 或负）才回退到式子。
    let measured = unsafe { SendMessageW(list, LB_GETITEMHEIGHT, Some(WPARAM(0)), None) }.0;
    let row_height = if measured > 0 {
        measured as i32
    } else {
        row_height_of(&metrics, dpi)
    };
    let limit = height_limit(dialog, session.owner);
    let placement = if session.geometry.is_some() {
        Placement::Keep
    } else {
        Placement::Initial
    };
    let geometry = arrange(dpi, session.rows.len(), &metrics, row_height, limit);
    // SAFETY: 上面取到的 DC 到此不再使用。
    unsafe { ReleaseDC(Some(dialog), dc) };
    session.geometry = Some(geometry);
    apply_geometry(dialog, session.owner, &geometry, placement);
}

/// 一次布局的度量上下文：DC + 两个字体 + DPI。打包成一个结构是为了让 [`measure_metrics`]
/// 的参数表读得下去，也为了让「量宽度」与「量字高」共用同一个选好字体的 DC。
/// DC 由 `relayout` 取得并归还，`Meter` 只是借用者，绝不释放它。
struct Meter {
    dc: HDC,
    body: HFONT,
    name: HFONT,
    dpi: i32,
}

impl Meter {
    /// 正文字体下的文字像素宽度。量不出来按 0 计——列宽宁可窄一点，也不能凭空撑开。
    fn width(&self, text: &str) -> i32 {
        text_size(self.dc, self.body, text).map_or(0, |(width, _)| width)
    }

    /// 正文字体下的样本字高；问不到就退回按磅值换算的像素字号。
    fn body_line(&self) -> i32 {
        text_size(self.dc, self.body, PROBE)
            .map_or_else(|| font_pixels(self.dpi), |(_, height)| height)
    }

    /// 文件名字体下的样本字高；问不到就沿用正文行高，免得折行数算飞。
    fn name_line(&self, fallback: i32) -> i32 {
        text_size(self.dc, self.name, PROBE).map_or(fallback, |(_, height)| height)
    }

    /// 文件名在给定宽度里折行后的像素高度。
    fn wrapped(&self, text: &str, room: i32) -> i32 {
        // SAFETY: dc 由 `relayout` 在本函数返回前保持有效；字体句柄只借不释放。
        unsafe { wrapped_height(self.dc, self.name, text, room) }
    }
}

/// 量这一版需要的所有宽度与高度。文字一律实测，绝不按字符数猜宽度。
fn measure_metrics(
    meter: &Meter,
    rows: &[Row],
    labels: &Labels,
    has_location: bool,
    list_width: i32,
    chrome: (i32, i32),
) -> Metrics {
    let dpi = meter.dpi;
    let margin = sc(dpi, MARGIN_DIP);
    let block = sc(dpi, BLOCK_DIP);
    let inner = (sc(dpi, SHEET_DIP) - margin * 2).max(1);
    let line = meter.body_line();
    let field_labels: Vec<&str> = rows.iter().filter_map(Row::label).collect();
    let columns = column_geometry(
        &field_labels,
        list_width,
        sc(dpi, PAD_X_DIP),
        sc(dpi, LABEL_GAP_DIP),
        |label| meter.width(label),
    );
    let basic_width = button_width(meter.dc, meter.body, labels.basic, dpi);
    let gps_width = if has_location {
        button_width(meter.dc, meter.body, labels.gps, dpi)
    } else {
        0
    };
    let close_width = button_width(meter.dc, meter.body, labels.close, dpi);
    let text_room = (inner - basic_width.max(gps_width) - block).max(sc(dpi, 120));
    let name_line = meter.name_line(line);
    // 文件名可以折两行（稿子 `overflow-wrap:anywhere`）；再长就交给 STATIC 裁掉。
    let wrapped = meter.wrapped(&labels.name, text_room);
    Metrics {
        columns,
        line,
        name_height: wrapped.clamp(name_line, name_line * NAME_LINES),
        text_room,
        chrome: [chrome.0.max(0), chrome.1.max(0)],
        basic_width,
        gps_width,
        close_width,
    }
}

/// 按钮宽度 = 文字实测 + 左右留白，不小于最小宽度。定宽截字是最掉价的一种痕迹。
fn button_width(dc: HDC, font: HFONT, text: &str, dpi: i32) -> i32 {
    let label = text_size(dc, font, text).map_or(sc(dpi, BUTTON_MIN_DIP), |(width, _)| width);
    (label + sc(dpi, BUTTON_PAD_DIP) * 2).max(sc(dpi, BUTTON_MIN_DIP))
}

/// 把几何落到控件与窗口上。子控件按客户区像素摆放，窗口尺寸 = 客户区 + 标题栏边框实测差值。
fn apply_geometry(dialog: HWND, owner: HWND, geometry: &Geometry, placement: Placement) {
    let parts = [
        (NAME_TEXT, geometry.name),
        (SUMMARY_TEXT, geometry.summary),
        (BASIC_TOGGLE, geometry.basic_toggle),
        (GPS_TOGGLE, geometry.gps_toggle),
        (ROWS_LIST, geometry.list),
        (COPY_HINT_TEXT, geometry.hint),
        (FOOTER_TEXT, geometry.note),
        (CLOSE_BUTTON, geometry.close),
    ];
    let (extra_w, extra_h) = non_client(dialog);
    let width = geometry.width + extra_w;
    let height = geometry.height + extra_h;
    // SAFETY: 这些句柄都是本对话框自己的子控件与它本身；只改位置与尺寸，
    // 不激活、不改 Z 序，用户正在看图时不会被这个非模态窗口抢走前台。
    unsafe {
        for (id, rect) in parts {
            let Some(child) = control(dialog, id) else {
                continue;
            };
            let _ = SetWindowPos(
                child,
                None,
                rect[0],
                rect[1],
                rect[2].max(1),
                rect[3].max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        match placement {
            // 首帧：`DS_CENTER` 是按整块工作区摆的，尺寸一改就会偏，这里按主窗口重新居中。
            Placement::Initial => {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                match centered_over(owner, width, height) {
                    Some((x, y)) => {
                        let _ = SetWindowPos(dialog, None, x, y, width, height, flags);
                    }
                    None => {
                        let _ = SetWindowPos(dialog, None, 0, 0, width, height, flags | SWP_NOMOVE);
                    }
                }
            }
            // 之后：只改高度，保留用户拖过去的位置。
            Placement::Keep => {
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
    }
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

/// 标题栏 + 边框占掉的像素：窗口尺寸与客户区尺寸之差（实测，不用常量猜）。
fn non_client(dialog: HWND) -> (i32, i32) {
    let mut window = RECT::default();
    let mut client = RECT::default();
    // SAFETY: 两个 RECT 是本函数的可写局部量，大小与接口约定一致。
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

/// 高度上限：所在显示器**工作区**高度的 80%。
///
/// 工作区一律从 `MonitorFromWindow` + `GetMonitorInfoW` 拿（与 `src/window/fullscreen.rs`
/// 同一条通路）。原先这里问的是 `SystemParametersInfoForDpi(SPI_GETWORKAREA, …, dpi)`，
/// 本机实测这条调用**直接失败**（返回 FALSE，`GetLastError` = 87 `ERROR_INVALID_PARAMETER`：
/// `SPI_GETWORKAREA` 不在它支持的参数表里），于是每次都掉进兜底分支，把上限算成主窗口高度的
/// 80%。主窗口 760 px 高 → 上限 608 px → 展开「文件信息」多出的那几行根本撑不开窗口，
/// 只能在列表内部滚动。这就是「窗口不长高」那条缺陷的根因：高度公式生效了，上限取错了。
fn height_limit(dialog: HWND, owner: HWND) -> i32 {
    // 先按正在改尺寸的窗口找显示器，再退到主窗口；两条都问不到才用主窗口自身高度兜底
    // （信息窗口不该比看图窗口还高，但那是退路，不该是常态）。
    let base = work_height(dialog)
        .or_else(|| work_height(owner))
        .or_else(|| window_height(owner));
    height_cap(base.unwrap_or(0))
}

/// 把可用高度换算成窗口上限：取它的 `HEIGHT_CAP`%；问不到（0 或负）按 600 px 的保守工作区算。
fn height_cap(base: i32) -> i32 {
    (if base <= 0 { 600 } else { base }) * HEIGHT_CAP / 100
}

/// 窗口所在显示器的工作区高度（物理像素）。多显示器时按"窗口所在的那块"算，不按主屏猜。
fn work_height(window: HWND) -> Option<i32> {
    // SAFETY: `MONITOR_DEFAULTTONEAREST` 保证窗口完全屏外时也会返回一块显示器；
    // 句柄只在本函数内用于下一次查询，不被持有。
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `cbSize` 已按结构大小填好（这是 `GetMonitorInfoW` 唯一的入参校验），
    // monitor 来自上一行，系统只在本次调用期间写入这块栈内存。
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let height = info.rcWork.bottom - info.rcWork.top;
    (height > 0).then_some(height)
}

/// 窗口自身的高度（物理像素），含标题栏与边框。
fn window_height(window: HWND) -> Option<i32> {
    let mut rect = RECT::default();
    // SAFETY: rect 是本函数的可写局部量，大小与接口约定一致。
    unsafe { GetWindowRect(window, &mut rect) }
        .ok()
        .map(|()| rect.bottom - rect.top)
        .filter(|height| *height > 0)
}

/// 回答 `WM_MEASUREITEM`：定下这张表的固定行高。
fn measure_item(dialog: HWND, lparam: LPARAM) -> isize {
    // SAFETY: 系统保证这条消息的 lparam 指向 `MEASUREITEMSTRUCT`，只在本条消息内有效。
    let Some(item) = (lparam.0 != 0).then(|| unsafe { &*(lparam.0 as *const MEASUREITEMSTRUCT) })
    else {
        return 0;
    };
    if item.CtlID != u32::from(ROWS_LIST) {
        return 0;
    }
    let height = unsafe { row_height_for(dialog) }.max(1) as u32;
    // SAFETY: 同一个结构，本条消息内可写。
    unsafe { &mut *(lparam.0 as *mut MEASUREITEMSTRUCT) }.itemHeight = height;
    1
}

/// 固定行高（像素）= 真实字高 + 上下内边距。
///
/// `WM_MEASUREITEM` 到得比 `WM_INITDIALOG` 早：那时状态还没挂上、控件字体也还没装上，
/// 只能现建一份同参数字体去量。建一次、量完立刻删——绘制路径不再创建任何 GDI 对象。
unsafe fn row_height_for(window: HWND) -> i32 {
    // SAFETY: 查询本线程窗口的 DPI，只读。
    let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    let pixels = font_pixels(dpi);
    let font = unsafe { create_font(pixels, 400) };
    // SAFETY: 取本窗口的 DC 只为量字，同函数内 `ReleaseDC` 配对归还。
    let dc = unsafe { GetDC(Some(window)) };
    let line = if font.is_invalid() || dc.0.is_null() {
        pixels
    } else {
        text_size(dc, font, PROBE).map_or(pixels, |(_, height)| height)
    };
    if !dc.0.is_null() {
        // SAFETY: dc 是本函数上一次 `GetDC` 的返回值。
        unsafe { ReleaseDC(Some(window), dc) };
    }
    if !font.is_invalid() {
        // SAFETY: font 由本函数 `CreateFontIndirectW` 创建，已用完且没有选进任何 DC。
        let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
    }
    line + sc(dpi, ROW_PAD_DIP) * 2
}

/// 画一行两列表单。列位置来自布局阶段的实测，所以整张表的标签右边界落在同一条竖线上。
fn draw_row(session: &Session, item: &DRAWITEMSTRUCT) {
    let Some(row) = session.rows.get(item.itemID as usize) else {
        return;
    };
    let dc = item.hDC;
    if dc.0.is_null() {
        return;
    }
    let palette = &session.appearance.palette;
    let rect = item.rcItem;
    // 单选语义：整张表只有一行是「当前行」，也只有它铺底色。未选中行**不铺任何自绘底色**——
    // 每行都填一遍 `palette.control` 正是「整列看着像被 Ctrl 多选」的来源。
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    if selected {
        // 原生单行选中：系统高亮底 + 成对的选中文字色（对比度不够时按底色重挑，见 `readable_ink`）。
        if !session.brushes.selected.is_invalid() {
            // SAFETY: dc 与 rect 只在本条 `WM_DRAWITEM` 内有效；画刷由 `RowBrushes` 按当前调色板创建。
            unsafe { FillRect(dc, &rect, session.brushes.selected) };
        }
    } else {
        // 不铺底色不等于不擦：列表滚动时系统只把新暴露的行交给我们画，行内残留的上一行文字与
        // 分隔线会留在原位。这里用 `ExtTextOut` 的 `ETO_OPAQUE` 把本行擦回列表自己的背景色
        // （就是 `WM_CTLCOLORLISTBOX` 交回去的那把画刷的颜色），既不引入第二种底色，也不留影。
        // SAFETY: dc 只在本条绘制消息内有效；rect 是系统给的行矩形；空串加 ETO_OPAQUE 只擦不画字。
        unsafe {
            SetBkColor(dc, COLORREF(palette.control.to_colorref()));
            let _ = ExtTextOutW(dc, 0, 0, ETO_OPAQUE, Some(&rect), PCWSTR::null(), 0, None);
        }
    }
    let back = if selected {
        palette.selection
    } else {
        palette.control
    };
    let ink = readable_ink(
        if selected {
            palette.selection_text
        } else {
            palette.text
        },
        back,
    );
    let secondary = readable_ink(palette.hint, back);
    let (label, value, style) = row.parts();
    let row_height = (rect.bottom - rect.top).max(1);
    let Some(geometry) = session.geometry else {
        // 布局还没跑（只可能是首帧之前的一次重绘）：整串左对齐，但绝不画成看不见。
        let pad = sc(session.dpi, PAD_X_DIP);
        draw_text(
            dc,
            [
                rect.left + pad,
                rect.top,
                (rect.right - pad).max(rect.left + pad),
                rect.top + row_height,
            ],
            &row.line(),
            ink,
            session.body_font,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        return;
    };
    // 垂直位置自己算，不用 `DT_VCENTER`：它的值与 `DT_END_PUNCTUATION` 相同（0x0004），
    // 两个一起传等于悄悄把垂直对齐换成了行尾标点规则。
    let text_top = rect.top + ((row_height - geometry.line) / 2).max(0);
    let columns = geometry.columns;
    let line = geometry.line;
    let heading = style == Style::Heading;
    let font = if heading {
        session.heading_font
    } else {
        session.body_font
    };
    let top = text_top + if heading { geometry.heading_lead } else { 0 };
    if heading {
        draw_text(
            dc,
            [columns.left, top, columns.value_right, top + line],
            value,
            ink,
            font,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    } else {
        if let Some(label) = label {
            draw_text(
                dc,
                [columns.left, top, columns.label_right, top + line],
                label,
                secondary,
                font,
                DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }
        // 路径类保住末段（`DT_PATH_ELLIPSIS` 折中间），其它从尾部省略；
        // `DT_END_PUNCTUATION` 让中日韩标点不会被甩到行尾外面。
        let ellipsis = if value_is_path(value) {
            DT_PATH_ELLIPSIS | DT_END_PUNCTUATION
        } else {
            DT_END_ELLIPSIS
        };
        // 提示行从左边距起（它不是字段），详情行缩到值列起点，与它解释的那条提示对齐。
        let from = if style == Style::Note {
            columns.left
        } else {
            columns.value_left
        };
        draw_text(
            dc,
            [from, top, columns.value_right, top + line],
            value,
            if style == Style::Note || style == Style::Detail {
                secondary
            } else {
                ink
            },
            font,
            DT_LEFT | DT_SINGLELINE | ellipsis,
        );
    }
    // 每行底部一条 1px 分隔线；标题行自己不画，它上面那条也不画——固定行高下这就是
    // 「分区上下留白更大」的实现方式，读起来才像分段而不是一堵线墙。
    // 当前行也不画：高亮条本身就是一条边界，再压一条深色线上去会让选中行像被切掉一截。
    let next_is_heading = session
        .rows
        .get(item.itemID as usize + 1)
        .is_some_and(Row::is_heading);
    if !heading && !next_is_heading && !selected && !session.brushes.divider.is_invalid() {
        let rule = RECT {
            left: rect.left,
            top: rect.bottom - 1,
            right: rect.right,
            bottom: rect.bottom,
        };
        // SAFETY: 同上一次 `FillRect`；画刷由 `RowBrushes` 按当前调色板创建。
        unsafe { FillRect(dc, &rule, session.brushes.divider) };
    }
    // 焦点框不在这里画：单选列表里带焦点的那一行就是被高亮的那一行，再叠一圈虚线只会让
    // 高亮条看起来脏。原生列表框（以及本项目的跳转列表 `src/window/choice.rs`）同样只靠
    // 高亮表示落点，键盘用户要看的「当前行」由上面那一档选中底色给足。
}

/// 文字色兜底：对比度不够 4.5 就按底色重挑（高对比度下系统给的成对颜色实测只有 3.19:1）。
fn readable_ink(wanted: Rgb, back: Rgb) -> Rgb {
    if contrast_ratio(wanted, back) >= 4.5 {
        wanted
    } else {
        readable_text_on(back)
    }
}

/// 在矩形里画一行文字：选入字体 → `DrawTextW` → 立刻选回原字体。
fn draw_text(
    dc: HDC,
    bounds: [i32; 4],
    text: &str,
    ink: Rgb,
    font: HFONT,
    format: DRAW_TEXT_FORMAT,
) {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: bounds[0],
        top: bounds[1],
        right: bounds[2].max(bounds[0]),
        bottom: bounds[3].max(bounds[1]),
    };
    // SAFETY: dc 由调用方保证只在本条绘制消息内使用；units 与 rect 都是本函数的局部量；
    // 字体选入后在同一作用域还原成 DC 原来的对象，句柄本身不由这里释放。
    // `DT_NOPREFIX` 一律加上：分区标题与值里都可能出现 `&`（「Camera & lens」、文件名 `Tom & Jerry.jpg`），
    // 不加就会被当成助记符前缀吃掉一个字符并给下一个字加下划线——实测「Camera & lens」画成了
    // 「Camera _lens」。这里的文字是数据，不是菜单项，没有助记符可言。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, COLORREF(ink.to_colorref()));
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut units, &mut rect, DT_TOP | DT_NOPREFIX | format);
        SelectObject(dc, previous);
    }
}

// ---------------------------------------------------------------------------
// GDI 度量、字体与画刷
// ---------------------------------------------------------------------------

/// 量字高用的样本串：带上伸部、降部、竖线与汉字，覆盖中英混排下最高的那一档。
const PROBE: &str = "Agp|中文";

/// `DT_END_PUNCTUATION`（Winuser.h `0x00000004`）：省略/折行时不把句点标点甩在行尾。
/// windows 0.62 没生成这个常量——它与 `DT_VCENTER` 同值，crate 只收了垂直对齐那一组，
/// 所以按 Winuser.h 的原值就地定义（`DRAW_TEXT_FORMAT` 的字段是公开的）。
const DT_END_PUNCTUATION: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(0x0004);

/// 系统消息字体的磅值（96 DPI 基准），与 `dialog_template` 装进模板的是同一份字体。
fn message_font_points() -> i32 {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: metrics 是本函数的可写局部量，cbSize 与其大小一致；问 96 DPI 的基准磅值，
    // 像素高度再由窗口 DPI 放大一次，避免两处各缩放一遍。
    let available = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut c_void),
            0,
            96,
        )
    };
    let height = available
        .map(|()| metrics.lfMessageFont.lfHeight)
        .unwrap_or(-12);
    let height = if height == 0 { 12 } else { height.abs() };
    ((height * 72) + 48) / 96
}

/// 系统消息字体在给定 DPI 下的像素字号（磅 → 像素，只换算这一次）。
fn font_pixels(dpi: i32) -> i32 {
    (message_font_points() * dpi + 36) / 72
}

/// 建一份指定像素字号与字重的字体。`pixels` 由调用方按窗口 DPI 换算好传进来。
/// 负 `lfHeight` 按 em 高度匹配，与系统消息字体同一取法，中文字形才不会挑到衬线体。
unsafe fn create_font(pixels: i32, weight: i32) -> HFONT {
    let mut face = [0u16; 32];
    for (slot, unit) in face.iter_mut().zip("Segoe UI".encode_utf16()) {
        *slot = unit;
    }
    let descriptor = LOGFONTW {
        lfHeight: -pixels.max(1),
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfFaceName: face,
        ..Default::default()
    };
    // SAFETY: descriptor 是本次调用期间有效的栈结构，`CreateFontIndirectW` 会把定义复制进新对象。
    unsafe { CreateFontIndirectW(&descriptor) }
}

/// 与 `base` 同族同字符集、只改字号与字重的字体。取不到 `base` 定义时退回 [`create_font`]。
///
/// 分区标题要的就是「同族加粗一档」：换字族会让中英混排的行宽对不上，换字号会让固定行高兜不住。
unsafe fn variant_of(base: HFONT, pixels: i32, weight: i32) -> HFONT {
    let mut log = LOGFONTW::default();
    // SAFETY: base 是控件正在使用的字体句柄（可能为空句柄，此时 GetObjectW 直接返回 0）；
    // log 是本函数的可写局部量，第三个参数与它的大小一致。
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(base.0),
            size_of::<LOGFONTW>() as i32,
            Some(&mut log as *mut LOGFONTW as *mut c_void),
        )
    };
    if read != size_of::<LOGFONTW>() as i32 {
        // 拿不到定义（空句柄）就退回系统消息字体族；`pixels` 已由调用方按窗口 DPI 换算过。
        return unsafe { create_font(pixels, weight) };
    }
    log.lfHeight = -pixels.max(1);
    log.lfWeight = weight;
    // SAFETY: log 是栈上的字体定义，`CreateFontIndirectW` 复制一份进新对象。
    unsafe { CreateFontIndirectW(&log) }
}

/// 用给定字体量一段文字的像素包围盒（选入 → `GetTextExtentPoint32W` → 立刻选回原字体）。
fn text_size(dc: HDC, font: HFONT, text: &str) -> Option<(i32, i32)> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    // SAFETY: dc 由调用方保证在本函数期间有效；units 是本地只读缓冲；选入的字体在同一
    // 作用域里换回 DC 原来的对象。字体句柄本身不属于这里，不释放。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let measured = GetTextExtentPoint32W(dc, &units, &raw mut size).as_bool();
        SelectObject(dc, previous);
        measured.then_some((size.cx, size.cy))
    }
}

/// 用 `DT_CALCRECT` 量一段文字折行后的像素高度（只算不画）。
unsafe fn wrapped_height(dc: HDC, font: HFONT, text: &str, width: i32) -> i32 {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width.max(1),
        bottom: 0,
    };
    // SAFETY: dc 由调用方保证有效；units 与 rect 都是本函数局部量；字体选入后同处还原。
    // `DT_EDITCONTROL` 让换行规则与编辑框/静态控件一致，量出来的高度才是控件真正会占的高度。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        DrawTextW(
            dc,
            &mut units,
            &mut rect,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(dc, previous);
    }
    rect.bottom.max(0)
}

/// 值是不是路径：含 `\` 或 `/` 就算。路径类走 `DT_PATH_ELLIPSIS` 保住末段文件名，
/// 其它值从尾部省略——把 `照片库\2026 春\IMG_0001.jpg` 省成 `照片库\2026 春\…`
/// 比省掉文件名有用得多。
fn value_is_path(value: &str) -> bool {
    value.contains(['\\', '/'])
}

/// 行绘制要用的两把画刷：当前行的选中底色、分隔线。
///
/// 没有「行底色」那一把：未选中行不铺自绘底色，要擦干净时用的是 DC 自带的背景色
/// （`ExtTextOut` 的 `ETO_OPAQUE`），再建一把与列表背景同色的画刷只会让每行看起来都一样。
///
/// 按调色板取值复用，换主题（`WM_SETTINGCHANGE`）才重建。每条 `WM_DRAWITEM` 都
/// `CreateSolidBrush` 是 GDI 对象泄漏最常见的一种写法；`Surface` 虽然也缓存画刷，
/// 但它不对外借句柄，`FillRect` 需要真句柄，所以这里自己持有一份。
struct RowBrushes {
    colors: Option<[Rgb; 2]>,
    selected: HBRUSH,
    divider: HBRUSH,
}

impl RowBrushes {
    fn new() -> Self {
        Self {
            colors: None,
            selected: HBRUSH::default(),
            divider: HBRUSH::default(),
        }
    }

    /// 让两把画刷对上当前调色板。颜色没变就一个 GDI 对象也不建。
    fn ensure(&mut self, palette: &Palette) {
        let wanted = [palette.selection, palette.divider];
        if self.colors == Some(wanted) {
            return;
        }
        self.release();
        for (slot, color) in [
            (&mut self.selected, wanted[0]),
            (&mut self.divider, wanted[1]),
        ] {
            // SAFETY: COLORREF 由本项目的 `Rgb` 打包，失败只会得到空句柄，
            // 调用方按「不画这一层」处理，不会越界写。
            *slot = unsafe { CreateSolidBrush(COLORREF(color.to_colorref())) };
        }
        self.colors = Some(wanted);
    }

    fn release(&mut self) {
        for brush in [&mut self.selected, &mut self.divider] {
            if !brush.is_invalid() {
                // SAFETY: 这三把画刷全部由本结构 `CreateSolidBrush` 产生，且已不再选入任何 DC。
                let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
            }
            *brush = HBRUSH::default();
        }
        self.colors = None;
    }
}

/// 重填列表之后，行光标应当落在哪一行。纯函数，可脱离窗口单测。
///
/// `previous` 是重填前 `LB_GETCURSEL` 的返回值：`-1` 表示当时没有当前行（刚建好窗口）。
/// 规则只有一条：**重填之后当前行不许停在分区标题上**。标题没有值可复制，把它高亮成
/// 「当前行」等于给用户一条看着能选、选了就什么都没有的行。于是原地保留的条件是
/// 「还在行集内、且那一行不是标题」，否则就落到第一个字段行（整张表都没有字段行时才回 0）。
fn caret_after_refill(previous: isize, rows: &[Row]) -> usize {
    let in_place = usize::try_from(previous)
        .ok()
        .filter(|index| rows.get(*index).is_some_and(|row| !row.is_heading()));
    in_place
        .or_else(|| rows.iter().position(|row| matches!(row, Row::Field(..))))
        .unwrap_or(0)
}

/// 行文本一次性替换：先清空再逐条 `LB_ADDSTRING`。
fn fill_list(dialog: HWND, rows: &[Row]) {
    let buffers: Vec<WideString> = rows
        .iter()
        .map(|row| WideString::new(&row.line()))
        .collect();
    dialog_message(dialog, ROWS_LIST, LB_RESETCONTENT, 0, 0);
    for buffer in &buffers {
        // SAFETY: 缓冲区活过整个循环，`LB_ADDSTRING` 只读字符串不写。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(ROWS_LIST),
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(buffer.pcwstr().0 as isize),
            )
        };
    }
}

/// 三套外观落到窗口上：标题栏深浅 + 通用控件子主题 + `Surface` 调色板（着色消息里）。
fn apply_theme(dialog: HWND, session: &mut Session) {
    let dark = session.appearance.dark;
    if session.themed_dark == Some(dark) {
        return;
    }
    session.themed_dark = Some(dark);
    theme::apply_title_bar(dialog, dark);
    // 子控件的子主题要逐个贴：父窗口上的主题名不会自动作用到已经存在的子窗口。
    for id in THEMED_CONTROLS {
        if let Some(control) = control(dialog, id) {
            theme::apply_control_theme(control, dark);
        }
    }
    theme::apply_control_theme(dialog, dark);
}

fn control(dialog: HWND, id: u16) -> Option<HWND> {
    // SAFETY: 只查询本模板里的控件。
    unsafe { GetDlgItem(Some(dialog), i32::from(id)).ok() }
}

fn set_visible(dialog: HWND, id: u16, visible: bool) {
    let Some(target) = control(dialog, id) else {
        return;
    };
    // SAFETY: 控件由本对话框创建；只改可见性。
    let _ = unsafe { ShowWindow(target, if visible { SW_SHOW } else { SW_HIDE }) };
}

fn set_text(dialog: HWND, id: u16, text: &str) {
    let wide = WideString::new(text);
    // SAFETY: id 来自本文件的模板，缓冲活到调用结束。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(id), wide.pcwstr()) };
}

fn set_title(dialog: HWND, text: &str) {
    let wide = WideString::new(text);
    // SAFETY: 缓冲活到调用结束。
    let _ = unsafe { SetWindowTextW(dialog, wide.pcwstr()) };
}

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

// ---------------------------------------------------------------------------
// 内容模型（纯函数，不碰窗口）
// ---------------------------------------------------------------------------

/// 一行信息。`Heading` 是分段标题，`Field` 是「标签 → 值」，`Note` 是读取态提示，
/// `Detail` 是提示的次级说明（损坏原因、IO 错误原文）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Heading(String),
    Field(String, String),
    Note(String),
    Detail(String),
}

/// 行型。绘制端据此决定字体、颜色、缩进与要不要画分隔线。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Heading,
    Field,
    Note,
    Detail,
}

impl Row {
    /// 存进列表的行文本：字段行是 `标签 \t 值`，其余是整串。读屏走 `LB_GETTEXT` 拿到的
    /// 就是这个串，制表符是两列的分隔标记，也是 [`Row::parts`] 的切分点。
    fn line(&self) -> String {
        match self {
            Self::Heading(text) | Self::Note(text) | Self::Detail(text) => text.clone(),
            Self::Field(label, value) => format!("{label}\t{value}"),
        }
    }

    /// `line()` 的逆：按**第一个**制表符切成两列，外加行型。
    ///
    /// 标签取自本项目自己的文案表、不含制表符，所以「第一个制表符」就是两列的边界；
    /// 文件名里就算有制表符也只会落在值那一侧，不会把列切错。
    fn parts(&self) -> (Option<&str>, &str, Style) {
        match self {
            Self::Field(label, value) => (Some(label), value, Style::Field),
            Self::Heading(text) => (None, text, Style::Heading),
            Self::Note(text) => (None, text, Style::Note),
            Self::Detail(text) => (None, text, Style::Detail),
        }
    }

    /// 参与标签列宽度测量的标签（只有字段行有标签）。
    fn label(&self) -> Option<&str> {
        match self {
            Self::Field(label, _) => Some(label),
            _ => None,
        }
    }

    fn is_heading(&self) -> bool {
        matches!(self, Self::Heading(_))
    }
}

/// 当前行 → 剪贴板载荷：字段行是 `标签: 值` 一行纯文本，标题 / 提示 / 详情行就是它自己那一串。
///
/// 这里用冒号而不是控件里那个制表符：单行复制的用途是粘进聊天、文档或工单里给人读，
/// `File size\t38.6 KiB` 粘出去会被表格软件拆成两格，`File size: 38.6 KiB` 才是一句话。
/// 值里本来就带制表符（文件名可以有）时原样保留——那是数据，不是这个窗口造的排版。
fn clipboard_line(row: &Row) -> String {
    match row {
        Row::Field(label, value) => format!("{label}: {value}"),
        Row::Heading(text) | Row::Note(text) | Row::Detail(text) => text.clone(),
    }
}

/// 整张表 → 剪贴板载荷：每行一条，字段行用制表符分成「标签 / 值」两列，其余行只有一列。
///
/// 与 [`clipboard_line`] 的差别是刻意的：整表复制的用途是粘进表格或另存成清单，
/// 那时「一列一项」比一句可读的话更有用。行分隔用 `\r\n`——剪贴板上的纯文本按 Windows
/// 口径给，粘到记事本里才不会挤成一行。行数恒等于面板里的可见行数，不做任何折叠或去重。
fn clipboard_table(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| match row {
            Row::Field(label, value) => format!("{label}\t{value}"),
            Row::Heading(text) | Row::Note(text) | Row::Detail(text) => text.clone(),
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// EXIF 分组。渲染顺序即此处声明顺序：相机与镜头 → 拍摄参数 → 图像属性。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Camera,
    Capture,
    Image,
}

const GROUP_ORDER: [Group; 3] = [Group::Camera, Group::Capture, Group::Image];

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Camera => p(PageKey::InfoGroupCamera),
            Self::Capture => p(PageKey::InfoGroupCapture),
            Self::Image => p(PageKey::InfoGroupImage),
        }
    }
}

/// 文件没有已知大小时摘要里放的那个符号。文案表里没有「未知大小」这一句，先用中性破折号。
const UNKNOWN: &str = "—";

fn summary_line(target: &InfoTarget) -> String {
    let size = target
        .file_size
        .map_or_else(|| UNKNOWN.to_owned(), file_size_label);
    formatted(
        PageKey::InfoSummary,
        &[&target.width.to_string(), &target.height.to_string(), &size],
    )
}

/// 面板的全部行：文件段（可展开）在前，EXIF 段在后。两种状态都要有内容，
/// 因此 `basic_section` 与 `exif_section` 互不依赖。
fn panel_rows(
    target: &InfoTarget,
    state: &ReadState,
    basic_expanded: bool,
    gps_expanded: bool,
) -> Vec<Row> {
    let mut rows = basic_section(target, basic_expanded);
    rows.extend(exif_section(state, gps_expanded));
    rows
}

fn basic_section(target: &InfoTarget, expanded: bool) -> Vec<Row> {
    if !expanded {
        // 收起时窗口仍显示顶部的文件名与摘要，那两行不在列表里重复一遍。
        return Vec::new();
    }
    let mut rows = vec![Row::Heading(t(TextKey::InfoFileSection).to_owned())];
    if let Some(bytes) = target.file_size {
        rows.push(Row::Field(
            t(TextKey::InfoFileSize).to_owned(),
            file_size_label(bytes),
        ));
    }
    rows.push(Row::Field(
        t(TextKey::InfoPixelSize).to_owned(),
        format!("{} × {}", target.width, target.height),
    ));
    rows.push(Row::Field(
        t(TextKey::InfoFormat).to_owned(),
        target.format_label.clone(),
    ));
    rows.push(Row::Field(
        t(TextKey::InfoZoom).to_owned(),
        format!("{}%", target.zoom_percent),
    ));
    match &target.archive_member {
        // 压缩包成员：位置就是压缩包，再补一条包内路径，不把缓存出来的临时路径当位置。
        Some(member) => {
            rows.push(Row::Field(
                p(PageKey::InfoArchive).to_owned(),
                target.location.clone(),
            ));
            rows.push(Row::Field(
                t(TextKey::InfoArchiveMember).to_owned(),
                member.clone(),
            ));
        }
        None => rows.push(Row::Field(
            t(TextKey::InfoFolder).to_owned(),
            target.location.clone(),
        )),
    }
    // 「完整路径」放最后：上一条是「在哪」，这一条是「这个文件的全路径」，读的顺序就是由短到长。
    // 值取 `source_path` 的**全串**，一个字都不裁——显示放不下时由 `DT_PATH_ELLIPSIS` 折中间、
    // 保住末段文件名（见 [`draw_row`]），复制走 [`clipboard_line`]，给的仍是这条完整串。
    // 压缩包成员这里显示的是解盘后的临时文件路径：那确实是当前正在解码、正在被 EXIF 读取的
    // 那个文件的全路径，而真正的出处已经由上面「压缩包」与「包内路径」两条说清了。
    rows.push(Row::Field(
        p(PageKey::InfoFullPath).to_owned(),
        target.source_path.display().to_string(),
    ));
    rows
}

fn exif_section(state: &ReadState, gps_expanded: bool) -> Vec<Row> {
    let mut rows = vec![Row::Heading(p(PageKey::InfoExifHeading).to_owned())];
    rows.extend(status_lines(state));
    let ReadState::Loaded(ExifRead::Present(exif)) = state else {
        return rows;
    };
    let fields = exif_fields(exif);
    for group in GROUP_ORDER {
        let picked: Vec<&(Group, String, String)> =
            fields.iter().filter(|(row, _, _)| *row == group).collect();
        if picked.is_empty() {
            continue;
        }
        rows.push(Row::Heading(group.label().to_owned()));
        for (_, label, value) in picked {
            rows.push(Row::Field(label.clone(), value.clone()));
        }
    }
    if gps_expanded && let Some((latitude, longitude)) = exif.gps.as_ref().and_then(coordinates) {
        rows.push(Row::Field(
            t(TextKey::InfoGps).to_owned(),
            coordinate_label(latitude, longitude),
        ));
    }
    rows
}

/// 四种读取态各自的说法。基础信息不依赖这里，任何一种状态都保留（要求 3）。
fn status_lines(state: &ReadState) -> Vec<Row> {
    match state {
        ReadState::Idle | ReadState::Reading => vec![Row::Note(t(TextKey::InfoReading).to_owned())],
        ReadState::Failed(detail) => vec![
            Row::Note(t(TextKey::InfoBrokenCapture).to_owned()),
            Row::Detail(detail.clone()),
        ],
        ReadState::Loaded(ExifRead::NoRecord) => {
            vec![Row::Note(t(TextKey::InfoNoCapture).to_owned())]
        }
        ReadState::Loaded(ExifRead::Invalid(reason)) => vec![
            Row::Note(t(TextKey::InfoBrokenCapture).to_owned()),
            Row::Detail(reason.label().to_owned()),
        ],
        ReadState::Loaded(ExifRead::Present(exif)) => {
            let mut rows = Vec::new();
            if record_is_partial(exif) {
                rows.push(Row::Note(t(TextKey::InfoPartialCapture).to_owned()));
            }
            if exif_fields(exif).is_empty() && !has_coordinates(exif) {
                rows.push(Row::Note(p(PageKey::InfoNoFields).to_owned()));
            }
            rows
        }
    }
}

/// 「部分记录」＝只录了一半：机身/镜头/时间这一半有，光圈·快门·感光度那一半完全没有
/// （或反过来）。两边都有算完整，两边都没有交给 `PageKey::InfoNoFields`。
/// 单纯缺镜头不在此列——手机照片普遍不写镜头，那是完整记录。
fn record_is_partial(exif: &Exif) -> bool {
    let identity = present(exif.make.as_ref()).is_some()
        || present(exif.model.as_ref()).is_some()
        || present(exif.lens_make.as_ref()).is_some()
        || present(exif.lens_model.as_ref()).is_some()
        || present(exif.capture_time.as_ref()).is_some();
    let exposure =
        exif.f_number.is_some() || exif.exposure_time_seconds.is_some() || exif.iso.is_some();
    identity != exposure
}

/// 有值才成行：缺失、空串、纯空白都不出行（要求 4）。
fn present(value: Option<&String>) -> Option<&str> {
    let text = value?.trim();
    (!text.is_empty()).then_some(text)
}

/// 有限正数。NaN / inf / 0 一律当没有——`0 EV` 是合法值，走的是另一个函数。
fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite())
}

/// EXIF 里能落到界面上的字段 → (分组, 标签, 值)。GPS 不在这里，它受展开态控制。
fn exif_fields(exif: &Exif) -> Vec<(Group, String, String)> {
    let mut rows: Vec<(Group, String, String)> = Vec::new();

    // 相机与镜头
    match (present(exif.make.as_ref()), present(exif.model.as_ref())) {
        (Some(make), Some(model)) => rows.push((
            Group::Camera,
            t(TextKey::InfoCamera).to_owned(),
            format!("{make} {model}"),
        )),
        (Some(make), None) => rows.push((
            Group::Camera,
            p(PageKey::InfoManufacturer).to_owned(),
            make.to_owned(),
        )),
        (None, Some(model)) => rows.push((
            Group::Camera,
            t(TextKey::InfoCamera).to_owned(),
            model.to_owned(),
        )),
        (None, None) => {}
    }
    let lens = pair(exif.lens_make.as_ref(), exif.lens_model.as_ref());
    if let Some(lens) = lens {
        rows.push((Group::Camera, t(TextKey::InfoLens).to_owned(), lens));
    }

    // 拍摄参数
    if let Some(time) = present(exif.capture_time.as_ref()) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoCaptureTime).to_owned(),
            time.to_owned(),
        ));
    }
    if let Some(mm) = finite(exif.focal_length_mm).filter(|value| *value > 0.0) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoFocalLength).to_owned(),
            focal_label(mm),
        ));
    }
    if let Some(number) = finite(exif.f_number).filter(|value| *value > 0.0) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoAperture).to_owned(),
            aperture_label(number),
        ));
    }
    if let Some(seconds) = finite(exif.exposure_time_seconds).filter(|value| *value > 0.0) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoShutter).to_owned(),
            shutter_label(seconds),
        ));
    }
    if let Some(iso) = exif.iso.filter(|value| *value > 0) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoIso).to_owned(),
            format!("ISO {iso}"),
        ));
    }
    // 0 EV 是真实取值（测光没补偿），不能按「没有值」滤掉。
    if let Some(ev) = finite(exif.exposure_bias_ev) {
        rows.push((
            Group::Capture,
            t(TextKey::InfoExposureBias).to_owned(),
            ev_label(ev),
        ));
    }

    // 图像属性
    if let Some(code) = exif.color_space {
        rows.push((
            Group::Image,
            p(PageKey::InfoColorSpace).to_owned(),
            color_space_label(code),
        ));
    }
    if let Some(orientation) = exif.orientation.filter(|value| (1..=8).contains(value)) {
        rows.push((
            Group::Image,
            p(PageKey::InfoOrientation).to_owned(),
            orientation.to_string(),
        ));
    }
    rows
}

fn has_coordinates(exif: &Exif) -> bool {
    exif.gps.as_ref().and_then(coordinates).is_some()
}

/// 「展开位置信息」按钮的出现条件：经纬度都读得出且都是有限值（要求 5）。
fn location_available(state: &ReadState) -> bool {
    matches!(state, ReadState::Loaded(ExifRead::Present(exif)) if has_coordinates(exif))
}

/// 度/分/秒三段合成十进制度；参照缺失按 N/E 处理（多数写入器不写 'N'）。
fn degrees(
    degree: Option<f64>,
    minute: Option<f64>,
    second: Option<f64>,
    reference: Option<char>,
) -> Option<f64> {
    let magnitude = finite(degree)?
        + finite(minute).unwrap_or(0.0) / 60.0
        + finite(second).unwrap_or(0.0) / 3600.0;
    if !magnitude.is_finite() {
        return None;
    }
    let sign = match reference.map(|value| value.to_ascii_uppercase()) {
        Some('S') | Some('W') => -magnitude,
        _ => magnitude,
    };
    Some(sign)
}

fn coordinates(gps: &Gps) -> Option<(f64, f64)> {
    let latitude = degrees(gps.lat_deg, gps.lat_min, gps.lat_sec, gps.lat_ref)?;
    let longitude = degrees(gps.lon_deg, gps.lon_min, gps.lon_sec, gps.lon_ref)?;
    (latitude.is_finite() && longitude.is_finite()).then_some((latitude, longitude))
}

fn coordinate_label(latitude: f64, longitude: f64) -> String {
    formatted(
        PageKey::InfoCoordValue,
        &[&format!("{latitude:.5}"), &format!("{longitude:.5}")],
    )
}

// ---------------------------------------------------------------------------
// 取值格式（设计稿口径）
// ---------------------------------------------------------------------------

/// 去掉小数尾巴上多余的 0：`5.60` → `5.6`，`23.00` → `23`。只在有小数点时裁剪，
/// 免得把 `500` 削成 `5`。
fn trimmed(value: f64, precision: usize) -> String {
    let text = format!("{value:.precision$}");
    match text.split_once('.') {
        Some((head, tail)) => {
            let tail = tail.trim_end_matches('0');
            if tail.is_empty() {
                head.to_owned()
            } else {
                format!("{head}.{tail}")
            }
        }
        None => text,
    }
}

/// `ƒ/5.6`。用 U+0192 而不是字母 f，与设计稿一致。
fn aperture_label(number: f64) -> String {
    format!("\u{192}/{}", trimmed(number, 2))
}

/// 快门：`1/250 s`、`0.5 s`、`2 s`。0.5 s 以上写成秒的小数，以下写成 1/N 的分母
/// （0.5 s 是分母为 2 的边界，写 `1/2 s` 反而不如原值直白）。
fn shutter_label(seconds: f64) -> String {
    if seconds >= 0.5 {
        return format!("{} s", trimmed(seconds, 1));
    }
    let denominator = (1.0 / seconds).round();
    if (2.0..=1_000_000.0).contains(&denominator) {
        format!("1/{} s", denominator as i64)
    } else {
        format!("{} s", trimmed(seconds, 2))
    }
}

fn focal_label(millimetres: f64) -> String {
    format!("{} mm", trimmed(millimetres, 1))
}

/// 曝光补偿。`0 EV` 必须显示，所以不做数值过滤。
fn ev_label(ev: f64) -> String {
    format!("{} EV", trimmed(ev, 2))
}

/// 摘要与设计稿同口径：一位小数加单位（`110.1 KiB`）。
fn file_size_label(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KIB {
        return format!("{bytes} B");
    }
    if value < KIB * KIB {
        return format!("{:.1} KiB", value / KIB);
    }
    if value < KIB * KIB * KIB {
        return format!("{:.1} MiB", value / (KIB * KIB));
    }
    format!("{:.1} GiB", value / (KIB * KIB * KIB))
}

/// 色彩空间只用标准里的名字（`sRGB`、`AdobeRGB`），其余给十六进制原值——
/// 文案表里没有"未标定"这类词，宁可显示原始代码也不自己造译名。
fn color_space_label(code: u32) -> String {
    match code {
        1 => "sRGB".to_owned(),
        2 => "AdobeRGB".to_owned(),
        other => format!("0x{other:04X}"),
    }
}

/// 把「厂商 + 型号」合成一行：都有就拼，只有一个就用那一个，都没有就不出行。
fn pair(make: Option<&String>, model: Option<&String>) -> Option<String> {
    match (present(make), present(model)) {
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (Some(make), None) => Some(make.to_owned()),
        (None, Some(model)) => Some(model.to_owned()),
        (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// 单测：只测纯逻辑，不建窗口
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::with_locale;
    use crate::image::exif::{ExifInvalid, Gps};

    fn target() -> InfoTarget {
        InfoTarget {
            generation: 7,
            file_name: "IMG_0281.jpg".to_owned(),
            // 夹具路径刻意不带盘符：仓库规则禁止把本地绝对路径写进代码，
            // 而这里要验的是排版（长中文路径 + 空格），与盘符无关。
            location: "照片\\2026 春".to_owned(),
            archive_member: None,
            source_path: PathBuf::from("照片\\2026 春\\IMG_0281.jpg"),
            width: 4032,
            height: 3024,
            zoom_percent: 100,
            file_size: Some(112_742),
            format_label: "JPEG".to_owned(),
        }
    }

    fn full_exif() -> Exif {
        Exif {
            capture_time: Some("2026:04:18 09:12:44".to_owned()),
            make: Some("Canon".to_owned()),
            model: Some("EOS R5".to_owned()),
            lens_model: Some("RF24-105mm F4 L IS USM".to_owned()),
            focal_length_mm: Some(23.0),
            f_number: Some(5.6),
            exposure_time_seconds: Some(1.0 / 250.0),
            exposure_bias_ev: Some(0.0),
            iso: Some(160),
            color_space: Some(1),
            orientation: Some(1),
            gps: Some(Gps {
                lat_deg: Some(36.0),
                lat_min: Some(7.0),
                lat_sec: Some(24.42),
                lat_ref: Some('N'),
                lon_deg: Some(138.0),
                lon_min: Some(32.0),
                lon_sec: Some(35.556),
                lon_ref: Some('E'),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// 设计稿给的写法逐条对上：`ƒ/5.6`、`1/250 s`、`0.5 s`、`23 mm`、`ISO 160`、`0 EV`。
    #[test]
    fn formats_exif_values_as_designed() {
        assert_eq!(aperture_label(5.6), "ƒ/5.6");
        assert_eq!(aperture_label(2.0), "ƒ/2");
        assert_eq!(shutter_label(1.0 / 250.0), "1/250 s");
        assert_eq!(shutter_label(0.5), "0.5 s");
        assert_eq!(shutter_label(2.0), "2 s");
        assert_eq!(focal_label(23.0), "23 mm");
        assert_eq!(focal_label(18.5), "18.5 mm");
        assert_eq!(ev_label(0.0), "0 EV");
        assert_eq!(ev_label(-0.3), "-0.3 EV");
        assert_eq!(file_size_label(112_742), "110.1 KiB");
        assert_eq!(file_size_label(512), "512 B");
        assert_eq!(file_size_label(3 * 1024 * 1024), "3.0 MiB");
        // 摘要行与设计稿同形：`4032 × 3024 · 110.1 KiB`
        with_locale(Locale::En, || {
            assert_eq!(summary_line(&target()), "4032 × 3024 · 110.1 KiB");
        });
    }

    /// 只列有值字段：缺的不出行、空串不出行，而 `0 EV` 这种"看起来像没有"的真值必须出行。
    #[test]
    fn only_present_fields_get_rows() {
        with_locale(Locale::En, || {
            let mut exif = full_exif();
            exif.lens_model = None;
            exif.lens_make = Some("   ".to_owned()); // 纯空白等同缺失
            exif.focal_length_mm = None;
            let rows = exif_fields(&exif);
            let labels: Vec<&str> = rows.iter().map(|(_, label, _)| label.as_str()).collect();
            assert!(!labels.contains(&"Lens"), "镜头缺失却出了行：{labels:?}");
            assert!(
                !labels.contains(&"Focal length"),
                "焦距缺失却出了行：{labels:?}"
            );
            let bias = rows
                .iter()
                .find(|(_, label, _)| label == "Exposure bias")
                .expect("0 EV 必须出行");
            assert_eq!(bias.2, "0 EV");
            // 机身仍是完整的，不受镜头/焦距缺失影响。
            assert!(
                rows.iter()
                    .any(|(_, label, value)| label == "Camera" && value == "Canon EOS R5")
            );

            // 全空的记录一行都不该有。
            assert!(exif_fields(&Exif::default()).is_empty());
            // 只有机身没有型号时改用「制造商」标签，不至于把型号栏留空。
            let only_make = Exif {
                make: Some("Nikon".to_owned()),
                ..Default::default()
            };
            let rows = exif_fields(&only_make);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].1, "Manufacturer");
            assert_eq!(rows[0].2, "Nikon");
        });
    }

    /// 四种读取态各说各的话。把 `InfoNoCapture` 与 `InfoBrokenCapture` 映射成同一句，
    /// 这条用例会立即变红——「没有」与「坏了」在界面上必须分得开。
    #[test]
    fn four_read_states_are_distinct() {
        with_locale(Locale::En, || {
            let broken = ReadState::Loaded(ExifRead::Invalid(ExifInvalid::BadTiffHeader));
            let mut partial = full_exif();
            partial.iso = None;
            partial.f_number = None;
            partial.exposure_time_seconds = None;
            let states = [
                ReadState::Reading,
                ReadState::Loaded(ExifRead::NoRecord),
                broken.clone(),
                ReadState::Loaded(ExifRead::Present(partial)),
            ];
            let heads: Vec<String> = states
                .iter()
                .map(|state| {
                    status_lines(state)
                        .first()
                        .expect("每个状态都要有一句提示")
                        .line()
                })
                .collect();
            for (left, right) in heads.iter().enumerate().flat_map(|(a, left)| {
                heads
                    .iter()
                    .enumerate()
                    .filter(move |(b, _)| *b > a)
                    .map(move |(_, right)| (left, right))
            }) {
                assert_ne!(left, right, "两种读取态说了同一句话：{heads:?}");
            }
            // 损坏态额外带原因（详情行只是缩进不同，文本原样取 `ExifInvalid::label()`）；
            // 无记录态不带原因。
            assert_eq!(
                status_lines(&broken)[1].line().trim(),
                ExifInvalid::BadTiffHeader.label()
            );
            assert_eq!(
                status_lines(&ReadState::Loaded(ExifRead::NoRecord)).len(),
                1,
                "无记录不该编出一条损坏原因"
            );
            // 任何一种状态都保留基础信息：文件段展开后始终有四行以上。
            for state in &states {
                let rows = panel_rows(&target(), state, true, false);
                let fields = rows
                    .iter()
                    .filter(|row| matches!(row, Row::Field(_, _)))
                    .count();
                assert!(
                    fields >= 5,
                    "{state:?} 状态下基础信息被吃掉了，只剩 {fields} 行"
                );
                assert!(
                    rows.iter()
                        .any(|row| row.line().contains("IMG_0281.jpg")
                            || row.line().contains("JPEG")),
                    "{state:?} 状态下文件信息不在面板里"
                );
            }
        });
    }

    /// 代际守卫：只有同代结果才允许写进当前页。
    #[test]
    fn accepts_result_rejects_stale_generation() {
        assert!(accepts_result(7, 7), "同代结果被丢了");
        assert!(!accepts_result(7, 6), "上一张图的迟到结果被写进了当前页");
        assert!(!accepts_result(7, 8), "更晚代际的结果不该提前落地");
        assert!(!accepts_result(0, 1));

        // 槽的覆盖规则同样按代际：旧结果不能把新结果挤掉。
        let slot = Arc::new(Mutex::new(None));
        write_result(
            &slot,
            Payload {
                generation: 8,
                state: ReadState::Loaded(ExifRead::NoRecord),
            },
        );
        write_result(
            &slot,
            Payload {
                generation: 7,
                state: ReadState::Reading,
            },
        );
        let held = slot.lock().unwrap();
        assert_eq!(held.as_ref().map(|payload| payload.generation), Some(8));
    }

    /// 每个字段只落进一个分组，分组顺序固定且不重复。
    #[test]
    fn groups_partition_every_field_once() {
        with_locale(Locale::En, || {
            let fields = exif_fields(&full_exif());
            assert!(!fields.is_empty(), "满记录的字段表是空的");
            let labels: Vec<&str> = fields.iter().map(|(_, label, _)| label.as_str()).collect();
            for label in &labels {
                assert_eq!(
                    labels.iter().filter(|other| **other == *label).count(),
                    1,
                    "「{label}」被分到多个组里出了两次行"
                );
            }
            // 每个字段都能归到三组之一，且只有一个组。
            for (group, label, _) in &fields {
                let matches = GROUP_ORDER.iter().filter(|other| *other == group).count();
                assert_eq!(matches, 1, "「{label}」的分组 {group:?} 不明确");
            }

            let rows = exif_section(&ReadState::Loaded(ExifRead::Present(full_exif())), false);
            let headings: Vec<String> = rows
                .iter()
                .filter_map(|row| match row {
                    Row::Heading(text) => Some(text.clone()),
                    _ => None,
                })
                .collect();
            let expected = vec![
                p(PageKey::InfoExifHeading).to_owned(),
                p(PageKey::InfoGroupCamera).to_owned(),
                p(PageKey::InfoGroupCapture).to_owned(),
                p(PageKey::InfoGroupImage).to_owned(),
            ];
            assert_eq!(headings, expected, "分组顺序或分组数量与设计稿不符");
            for heading in &expected[1..] {
                assert_eq!(
                    headings.iter().filter(|other| *other == heading).count(),
                    1,
                    "分组「{heading}」出现了多次"
                );
            }
            // 空组不出标题：只有拍摄参数的记录不该挂着「相机与镜头」。
            let mut capture_only = full_exif();
            capture_only.make = None;
            capture_only.model = None;
            capture_only.lens_model = None;
            capture_only.color_space = None;
            capture_only.orientation = None;
            let rows = exif_section(&ReadState::Loaded(ExifRead::Present(capture_only)), false);
            let headings: Vec<String> = rows
                .iter()
                .filter_map(|row| match row {
                    Row::Heading(text) => Some(text.clone()),
                    _ => None,
                })
                .collect();
            assert!(!headings.contains(&p(PageKey::InfoGroupCamera).to_owned()));
            assert!(!headings.contains(&p(PageKey::InfoGroupImage).to_owned()));
        });
    }

    /// 中英两侧都要覆盖到面板上的每一行：不留空行、不留没填的占位符。
    #[test]
    fn localization_covers_every_row_in_both_languages() {
        let cases = [
            ReadState::Reading,
            ReadState::Loaded(ExifRead::NoRecord),
            ReadState::Loaded(ExifRead::Invalid(ExifInvalid::Truncated)),
            ReadState::Loaded(ExifRead::Present(full_exif())),
        ];
        let built: Vec<Vec<Row>> = [Locale::ZhCn, Locale::En]
            .iter()
            .map(|locale| {
                cases
                    .iter()
                    .map(|state| with_locale(*locale, || panel_rows(&target(), state, true, true)))
                    .collect::<Vec<_>>()
                    .concat()
            })
            .collect();
        for (locale, rows) in [Locale::ZhCn, Locale::En].iter().zip(&built) {
            assert!(!rows.is_empty(), "{locale:?} 下面板是空的");
            for row in rows {
                let line = row.line();
                assert!(
                    !line.trim().is_empty(),
                    "{locale:?} 下有一行是空的：{row:?}"
                );
                assert!(
                    !line.contains('{') && !line.contains('}'),
                    "{locale:?} 下「{line}」留着没填的占位符"
                );
            }
        }
        assert_eq!(
            built[0].len(),
            built[1].len(),
            "中英两侧行数不一致，说明有文案在某侧漏了"
        );
        // 结构对齐后逐行比：分组标题、字段标签、读取态提示都取自本项目自己的文案表，
        // 两侧同形就等于漏翻。唯一例外是 `Detail`——它放的是 `ExifInvalid::label()`，
        // 那张表在 `src/image/exif.rs` 里只有中文，切语言不会变（已记入回执的缺文案清单）。
        for (zh, en) in built[0].iter().zip(&built[1]) {
            let (left, right) = (zh.line(), en.line());
            let exempt = matches!(zh, Row::Detail(_));
            if exempt {
                assert!(
                    left == right && !left.trim().is_empty(),
                    "详情行应当原样带出诊断文本：{left:?} / {right:?}"
                );
                continue;
            }
            let label = match zh {
                Row::Field(zh_label, _) => zh_label.clone(),
                Row::Heading(_) | Row::Note(_) => left.clone(),
                Row::Detail(_) => String::new(),
            };
            let other = match en {
                Row::Field(en_label, _) => en_label.clone(),
                Row::Heading(_) | Row::Note(_) => right.clone(),
                Row::Detail(_) => String::new(),
            };
            if label == other {
                // 允许两侧同形的只有技术名「EXIF」——`src/page_text.rs` 自己也是这样放的。
                assert_eq!(
                    label,
                    p(PageKey::InfoExifHeading).to_owned(),
                    "「{label}」中英两侧一模一样，需要确认是否漏翻（行：{left:?} / {right:?}）"
                );
            }
        }
    }

    /// 位置按钮只在经纬度都为有限值时出现；展开后才出坐标行（要求 5）。
    #[test]
    fn location_button_needs_both_axes() {
        with_locale(Locale::En, || {
            let state = ReadState::Loaded(ExifRead::Present(full_exif()));
            assert!(location_available(&state));
            let collapsed = panel_rows(&target(), &state, false, false);
            assert!(
                !collapsed
                    .iter()
                    .any(|row| row.label() == Some(t(TextKey::InfoGps))),
                "收起态不该出现坐标行"
            );
            let expanded = panel_rows(&target(), &state, false, true);
            assert!(
                expanded
                    .iter()
                    .any(|row| row.line() == "Location (GPS)\t36.12345, 138.54321"),
                "坐标写法不对：{:?}",
                expanded.iter().map(Row::line).collect::<Vec<_>>()
            );

            // 缺经度 / NaN 都不该给按钮。
            let mut half = full_exif();
            half.gps.as_mut().unwrap().lon_deg = None;
            assert!(!location_available(&ReadState::Loaded(ExifRead::Present(
                half
            ))));
            let mut nan = full_exif();
            nan.gps.as_mut().unwrap().lat_deg = Some(f64::NAN);
            assert!(!location_available(&ReadState::Loaded(ExifRead::Present(
                nan
            ))));
            // 南纬走负号。
            let southern = Gps {
                lat_deg: Some(33.0),
                lat_min: Some(51.0),
                lat_ref: Some('S'),
                lon_deg: Some(151.0),
                lon_ref: Some('E'),
                ..Default::default()
            };
            let (lat, lon) = coordinates(&southern).expect("度分合成十进制度失败");
            assert!((lat + 33.85).abs() < 0.01, "南纬应当是负值：{lat}");
            assert!(lon > 0.0);
            // 读取中/无记录/损坏三种状态都没有坐标可谈。
            assert!(!location_available(&ReadState::Reading));
            assert!(!location_available(&ReadState::Loaded(ExifRead::NoRecord)));
            assert!(!location_available(&ReadState::Loaded(ExifRead::Invalid(
                ExifInvalid::Truncated,
            ))));
        });
    }

    /// 两列对齐的第一条判据：标签列宽 = 全部标签里**最宽那条的实测宽度**，
    /// 值列起点 = 标签列右边界 + 间隙。`measure` 用「一字符 8 像素」当替身，
    /// 生产路径换成 `GetTextExtentPoint32W`——列规则本身与字体无关，所以能离线钉住。
    #[test]
    fn label_column_is_the_widest_measured_label() {
        let measure = |text: &str| text.chars().count() as i32 * 8;
        let labels = ["格式", "曝光补偿", "ISO", "位置"];
        let widest = labels
            .iter()
            .map(|label| label.chars().count() as i32 * 8)
            .max()
            .expect("夹具里就该有标签");
        let columns = column_geometry(&labels, 460, 10, 4, measure);
        assert_eq!(
            columns.label_width, widest,
            "标签列宽不是最宽标签的实测宽度"
        );
        assert_eq!(columns.left, 10);
        assert_eq!(columns.label_right, columns.left + columns.label_width);
        assert_eq!(
            columns.value_left,
            columns.label_right + 4,
            "值列起点没有贴着标签列右边界 + 间隙"
        );
        assert_eq!(columns.value_right, 460 - 10);

        // 空表不炸：列宽 0，值列仍然铺满。
        let empty = column_geometry(&[], 460, 10, 4, measure);
        assert_eq!(empty.label_width, 0);
        assert!(
            empty.value_right > empty.value_left,
            "空表把值列挤没了：{empty:?}"
        );

        // 长标签钳到可用宽度的一部分，值列不会归零。
        let long = ["一个非常非常非常非常非常非常长的标签用来测试上限"];
        let capped = column_geometry(&long, 460, 10, 4, measure);
        assert!(capped.label_width < widest * 100, "长标签没被钳住");
        assert!(
            capped.value_right - capped.value_left >= 40,
            "长标签把值列挤没了：{capped:?}"
        );
    }

    /// 把真实面板的标签喂给列宽函数：所有标签共用一条右对齐线，且 `line()` 与 `parts()`
    /// 说的必须是同一件事——这是「两列表单」而不是「一坨文本」的判据。
    #[test]
    fn panel_rows_split_into_the_two_columns() {
        with_locale(Locale::En, || {
            let rows = panel_rows(
                &target(),
                &ReadState::Loaded(ExifRead::Present(full_exif())),
                true,
                true,
            );
            let labels: Vec<&str> = rows.iter().filter_map(Row::label).collect();
            assert!(labels.len() >= 5, "面板里字段太少：{labels:?}");
            let columns =
                column_geometry(&labels, 460, 10, 4, |text| text.chars().count() as i32 * 8);
            assert!(
                labels
                    .iter()
                    .all(|label| label.chars().count() as i32 * 8 <= columns.label_width),
                "有条标签比列宽还宽，右对齐会撞进值列"
            );
            for row in &rows {
                let (label, value, style) = row.parts();
                assert!(!value.is_empty(), "{row:?} 的值是空的");
                if style == Style::Field {
                    assert!(label.is_some(), "字段行没有标签，两列无从对齐");
                } else {
                    assert!(label.is_none(), "{row:?} 不该占标签列");
                }
                let joined = row.line();
                let split = joined
                    .split_once('\t')
                    .map_or((None, joined.as_str()), |(head, rest)| (Some(head), rest));
                assert_eq!(
                    split,
                    (label, value),
                    "line() 与 parts() 说的不是同一件事：{joined:?}"
                );
            }
        });
    }

    /// 行文本的制表符语义：值里带制表符也不会把列切错；详情行不再靠空格缩进。
    #[test]
    fn row_text_uses_one_tab_as_the_column_split() {
        let field = Row::Field(
            "位置".to_owned(),
            "照片库\\2026 春\tIMG_0001.jpg".to_owned(),
        );
        assert_eq!(field.line(), "位置\t照片库\\2026 春\tIMG_0001.jpg");
        let (label, value, style) = field.parts();
        assert_eq!(
            (label, value, style),
            (Some("位置"), "照片库\\2026 春\tIMG_0001.jpg", Style::Field)
        );
        assert!(value_is_path(value), "带反斜杠的值应当按路径省略");
        assert!(!value_is_path("ISO 160"), "普通数值不该走路径省略");
        assert_eq!(Row::Heading("EXIF".to_owned()).line(), "EXIF");
        assert_eq!(
            Row::Heading("EXIF".to_owned()).parts(),
            (None, "EXIF", Style::Heading)
        );
        assert!(Row::Heading("EXIF".to_owned()).is_heading());
        assert!(!Row::Note("提示".to_owned()).is_heading());
        // 缩进由绘制端给，读屏拿到的文本不留无意义的前导空白。
        assert_eq!(Row::Detail("坏".to_owned()).line(), "坏");
        assert_eq!(Row::Detail("坏".to_owned()).parts().2, Style::Detail);
    }

    /// 高度贴合内容：行数越多窗口越高；0 行时只剩「表头 + 页脚 + 留白」，不留整屏死白。
    #[test]
    fn window_height_follows_the_row_count() {
        let (header, row_height, footer, gaps) = (64, 26, 24, 56);
        let uncapped = 100_000;
        let zero = content_height(0, header, row_height, footer, gaps, uncapped);
        let five = content_height(5, header, row_height, footer, gaps, uncapped);
        let sixty = content_height(60, header, row_height, footer, gaps, uncapped);
        assert!(
            zero < five && five < sixty,
            "行数变多而高度没跟着涨：{zero} / {five} / {sixty}"
        );
        assert_eq!(
            zero,
            header + footer + gaps,
            "0 行还占着一屏高度，那就是那片死白"
        );
        assert_eq!(five - zero, 5 * row_height, "每行没有按行高计入");
        assert_eq!(sixty - five, 55 * row_height);
        // 钳制：行数再多也不超过上限（调用方按工作区 80% 给），列表自己滚动。
        assert_eq!(
            content_height(600, header, row_height, footer, gaps, 400),
            400
        );
        // 上限比表头加页脚还小也不会算出负高度。
        assert_eq!(
            content_height(600, header, row_height, footer, gaps, 100),
            header + footer + gaps
        );
    }

    /// 布局换算只做一次，各控件都落在客户区内，且列表底部紧贴页脚（中间不许有空档）。
    #[test]
    fn geometry_scales_once_and_leaves_no_dead_space() {
        for dpi in [96, 144, 192] {
            let metrics = estimated_metrics(dpi);
            let row_height = row_height_of(&metrics, dpi);
            let geometry = arrange(dpi, 5, &metrics, row_height, i32::MAX);
            assert_eq!(
                geometry.width,
                sc(dpi, SHEET_DIP),
                "宽度没按 DPI 换算：{dpi}"
            );
            assert_eq!(
                geometry.list[3],
                5 * row_height + sc(dpi, LIST_FRAME_DIP),
                "列表高度不等于行数 × 行高（加边框那 2px）"
            );
            assert_eq!(
                geometry.list[1] + geometry.list[3] - sc(dpi, LIST_FRAME_DIP)
                    + sc(dpi, BLOCK_DIP)
                    + geometry.hint[3]
                    + sc(dpi, HINT_GAP_DIP)
                    + geometry.close[3]
                    + sc(dpi, MARGIN_DIP),
                geometry.height,
                "列表底部到窗口底之间有空档或重叠"
            );
            // 快捷键提示紧贴列表下方，且整行落在客户区里——放不下就等于没写。
            assert_eq!(
                geometry.hint[1],
                geometry.list[1] + geometry.list[3] - sc(dpi, LIST_FRAME_DIP) + sc(dpi, BLOCK_DIP),
                "提示行没有紧贴列表下方：{dpi}"
            );
            assert!(
                geometry.hint[1] + geometry.hint[3] <= geometry.height
                    && geometry.hint[2] >= sc(dpi, 120),
                "提示行伸出客户区或窄到写不下一个字：{dpi}"
            );
            for button in [geometry.basic_toggle, geometry.gps_toggle, geometry.close] {
                assert!(
                    button[2] >= sc(dpi, BUTTON_MIN_DIP),
                    "按钮宽度被压到最小值以下：{button:?}"
                );
                assert!(
                    button[3] >= sc(dpi, BUTTON_H_DIP),
                    "按钮太矮点不到：{button:?}"
                );
                assert!(
                    button[0] + button[2] <= geometry.width && button[0] >= 0,
                    "按钮伸出客户区：{button:?}"
                );
            }
            assert!(geometry.columns.value_left > geometry.columns.label_right);
            assert!(geometry.columns.value_right <= sc(dpi, SHEET_DIP));
            assert!(geometry.row_height >= geometry.line);
        }
    }

    /// 两个展开开关与页脚关闭按钮在任何一态、任一语言下都有可见文字——
    /// 「以空串建按钮、某些分支才补文字」正是那条最掉价的痕迹。
    #[test]
    fn toggle_and_close_buttons_always_carry_text() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                for expanded in [false, true] {
                    let basic = if expanded {
                        p(PageKey::InfoBasicCollapse)
                    } else {
                        p(PageKey::InfoBasicExpand)
                    };
                    let gps = if expanded {
                        t(TextKey::InfoGpsCollapse)
                    } else {
                        t(TextKey::InfoGpsExpand)
                    };
                    for label in [basic, gps, t(TextKey::DialogClose)] {
                        assert!(
                            !label.trim().is_empty() && !label.contains('{'),
                            "{locale:?} 下按钮文案不可用：{label:?}"
                        );
                    }
                    // 展开与收起要说不同的话，否则按钮看不出自己刚干了什么。
                    assert_ne!(
                        p(PageKey::InfoBasicExpand),
                        p(PageKey::InfoBasicCollapse),
                        "{locale:?} 下两态同字"
                    );
                    assert_ne!(
                        t(TextKey::InfoGpsExpand),
                        t(TextKey::InfoGpsCollapse),
                        "{locale:?} 下两态同字"
                    );
                }
            });
        }
    }

    /// 当前行 → 剪贴板载荷：字段行是 `标签: 值` 一行；标题 / 提示 / 详情行原样带出自己那串，
    /// 不许编出「File: 」这种只有冒号没有值的半截句子。这条只算文本，不碰剪贴板。
    #[test]
    fn clipboard_line_is_label_colon_value() {
        with_locale(Locale::En, || {
            let field = Row::Field("File size".to_owned(), "38.6 KiB".to_owned());
            assert_eq!(clipboard_line(&field), "File size: 38.6 KiB");
            // 值里带制表符也照原样给：那是数据，不是这里造的排版。
            let tabbed = Row::Field("Folder".to_owned(), "a\tb".to_owned());
            assert_eq!(clipboard_line(&tabbed), "Folder: a\tb");
            for row in [
                Row::Heading("EXIF".to_owned()),
                Row::Note("Reading…".to_owned()),
                Row::Detail("bad tiff".to_owned()),
            ] {
                let text = clipboard_line(&row);
                assert_eq!(text, row.line(), "{row:?} 的载荷应当就是它自己那串");
                assert!(!text.ends_with(": "), "{row:?} 复制出了半截句子");
            }
            // 真实面板：把当前行复制出去，得到的必须是「标签: 值」，不是列表里那个制表符串。
            let rows = panel_rows(
                &target(),
                &ReadState::Loaded(ExifRead::Present(full_exif())),
                true,
                false,
            );
            let field = rows
                .iter()
                .find(|row| matches!(row, Row::Field(..)))
                .expect("面板里就该有字段行");
            let (label, value, _) = field.parts();
            assert_eq!(
                clipboard_line(field),
                format!("{}: {}", label.expect("字段行有标签"), value)
            );
            assert!(
                !clipboard_line(field).contains('\t'),
                "单行复制不该把列表内部的制表符带给用户"
            );
        });
    }

    /// 整表复制：行数恒等于可见行数、字段行按制表符分两列、行分隔是 `\r\n`。
    #[test]
    fn clipboard_table_keeps_one_line_per_visible_row() {
        with_locale(Locale::En, || {
            for (state, gps) in [
                (ReadState::Reading, false),
                (ReadState::Loaded(ExifRead::Present(full_exif())), true),
            ] {
                let rows = panel_rows(&target(), &state, true, gps);
                let text = clipboard_table(&rows);
                let lines: Vec<&str> = text.split("\r\n").collect();
                assert_eq!(
                    lines.len(),
                    rows.len(),
                    "整表复制的行数 {:#?} 不等于可见行数 {}",
                    lines.len(),
                    rows.len()
                );
                for (line, row) in lines.iter().zip(&rows) {
                    match row {
                        Row::Field(label, value) => assert_eq!(
                            *line,
                            format!("{label}\t{value}"),
                            "字段行没有按制表符分成两列"
                        ),
                        other => assert_eq!(*line, other.line(), "非字段行应当原样带出"),
                    }
                }
                // 字段行确实带制表符——粘进表格才拆得开两列。
                assert!(
                    lines.iter().any(|line| line.contains('\t')),
                    "整张表没有一个制表符分列，说明列丢了"
                );
            }
        });
    }

    /// 「完整路径」这一行：值是当前图片的全串（不裁不缩），且必须被 `value_is_path` 认成路径行
    /// ——这是它走 `DT_PATH_ELLIPSIS`、显示放不下时保住末段文件名的唯一判据。
    #[test]
    fn full_path_row_carries_the_whole_path_and_reads_as_a_path() {
        with_locale(Locale::En, || {
            let rows = panel_rows(
                &target(),
                &ReadState::Loaded(ExifRead::Present(full_exif())),
                true,
                false,
            );
            let label = p(PageKey::InfoFullPath);
            let row = rows
                .iter()
                .find(|row| row.label() == Some(label))
                .unwrap_or_else(|| panic!("展开的文件段里没有「{label}」这一行"));
            let (row_label, value, style) = row.parts();
            assert_eq!(
                style,
                Style::Field,
                "完整路径得是「标签 → 值」行，才有右对齐那列"
            );
            assert_eq!(row_label.expect("字段行有标签"), label);
            // 全串：与 `InfoTarget::source_path` 一字不差，末尾的文件名也在。
            assert_eq!(
                value, "照片\\2026 春\\IMG_0281.jpg",
                "值被裁了，复制出去就是假路径"
            );
            assert!(
                value_is_path(value),
                "完整路径行没被认成路径行，显示时走不到 DT_PATH_ELLIPSIS"
            );
            // 复制给出去的也是这一整串。
            assert_eq!(clipboard_line(row), format!("{label}: {value}"));
            // 它属于文件段：收起时不该出现，展开时必须有。
            let folded = panel_rows(&target(), &ReadState::Reading, false, false);
            assert!(
                !folded.iter().any(|row| row.label() == Some(label)),
                "收起态不该有完整路径行"
            );
            // 压缩包成员同样出行（值是正在解码的那个文件的全路径）。
            let archived = InfoTarget {
                archive_member: Some("内层/第 3 张.jpg".to_owned()),
                ..target()
            };
            let rows = panel_rows(&archived, &ReadState::Reading, true, false);
            assert!(
                rows.iter()
                    .any(|row| row.label() == Some(label) && value_is_path(row.parts().1)),
                "压缩包成员缺了完整路径行"
            );
        });
    }

    /// 展开「文件信息」必须真的让窗口长高：高度差 = 多出来的行数 × 行高。
    ///
    /// 上一版两态同高（本机实测都是 608 px）不是公式没生效，而是上限取错——
    /// `SystemParametersInfoForDpi(SPI_GETWORKAREA)` 实测失败后掉进「按主窗口高度算」的兜底分支。
    /// 这里按工作区给 `limit`（1200 DIP，本机 4K/175% 实测 2076 px ≈ 1185 DIP），
    /// 钉住「公式生效 + 上限不该钳住两态」这一半；另一半（上限的来源）只能实测，见回执。
    #[test]
    fn expanding_the_file_section_grows_the_window() {
        let state = ReadState::Loaded(ExifRead::Present(full_exif()));
        let collapsed = panel_rows(&target(), &state, false, false).len();
        let expanded = panel_rows(&target(), &state, true, false).len();
        assert!(
            expanded > collapsed,
            "展开后行数没变多：{collapsed} → {expanded}"
        );
        for dpi in [96, 144, 168, 192] {
            let metrics = estimated_metrics(dpi);
            let row_height = row_height_of(&metrics, dpi);
            let limit = height_cap(sc(dpi, 1200));
            let folded = arrange(dpi, collapsed, &metrics, row_height, limit);
            let spread = arrange(dpi, expanded, &metrics, row_height, limit);
            assert!(
                spread.height > folded.height,
                "dpi={dpi} 下展开没有让窗口长高：{} vs {}",
                folded.height,
                spread.height
            );
            assert_eq!(
                spread.height - folded.height,
                ((expanded - collapsed) * row_height as usize) as i32,
                "dpi={dpi} 下高度差不等于多出来的行数 × 行高"
            );
            assert!(
                spread.height < limit,
                "dpi={dpi} 下展开态仍被上限钳住（{}/{}），列表只会内部滚动",
                spread.height,
                limit
            );
        }
        // 上限本身：工作区问不到才退回 600 px 那一档，问得到就严格按 80% 算。
        assert_eq!(height_cap(2076), 1660);
        assert_eq!(height_cap(0), 480);
        assert!(height_cap(2076) > 608, "上限不该再是主窗口高度那一档");
    }

    /// 行光标在重填列表前后的落点。单选以后这是"当前行"唯一的真相：重填不能把它弄丢，
    /// 也不能一上来就停在标题行上（那样看着像选中了一行没有值的东西）。
    #[test]
    fn current_row_survives_a_refill() {
        let rows = vec![
            Row::Heading("File".to_owned()),
            Row::Field("a".to_owned(), "1".to_owned()),
            Row::Field("b".to_owned(), "2".to_owned()),
        ];
        assert_eq!(
            caret_after_refill(-1, &rows),
            1,
            "首次要落在第一个字段行，不是标题行"
        );
        assert_eq!(caret_after_refill(2, &rows), 2, "重填不该弄丢当前行");
        assert_eq!(
            caret_after_refill(0, &rows),
            1,
            "重填之后当前行不许停在分区标题上——标题没有值可复制"
        );
        // 提示行不是标题，用户停在那里就留在那里（复制出去是那句提示本身，仍然有意义）。
        let with_note = vec![
            Row::Heading("File".to_owned()),
            Row::Note("Reading…".to_owned()),
        ];
        assert_eq!(
            caret_after_refill(1, &with_note),
            1,
            "停在提示行是用户自己的落点，不该被挪走"
        );
        assert_eq!(caret_after_refill(9, &rows), 1, "行集变短要钳回合法范围");
        assert_eq!(caret_after_refill(-1, &[]), 0, "空表不能算出越界下标");
    }

    /// 页脚那句快捷键提示：两种语言都得有字、都得两个键一起说，且能塞进那一行的宽度。
    #[test]
    fn copy_hint_names_both_shortcuts() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                let hint = p(PageKey::InfoCopyHint);
                assert!(!hint.trim().is_empty(), "{locale:?} 下没有复制提示");
                assert!(
                    hint.contains("Ctrl+C") && hint.contains("Ctrl+Shift+C"),
                    "{locale:?} 下提示漏了一个键：{hint:?}"
                );
                assert!(!hint.contains('{'), "{locale:?} 下提示留着占位符：{hint:?}");
                // 提示与隐私说明得是两句话，否则页脚那行会被拼到截断。
                assert_ne!(hint, p(PageKey::InfoPrivacyNote));
            });
        }
    }
}
