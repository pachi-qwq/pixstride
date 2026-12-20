//! 画布上的原生反馈层：慢加载进度条、暂停态动图控制条、可继续浏览的失败提示。
//!
//! 职责边界：
//! - **何时显示**完全由 `src/app.rs::desired_feedback` 决定：无图启动时画布只留干净棋盘，
//!   常规快图不出现进度条，动图正常播放时不遮挡画面。本层只负责把交来的 `Notice` 按原生
//!   `STATIC` / `BUTTON` / `msctls_progress32` 子窗口物化到画布左下角。
//! - **绝不抢焦点**：卡片容器先以不可见创建，子控件全部就位后再 `ShowWindow(SW_SHOWNA)`，
//!   移动一律带 `SWP_NOACTIVATE`，从不调用 `SetForegroundWindow` 或 `SetFocus`。
//! - **号段隔离**：控件 ID 独占 `600..=699`，与菜单条（1、20–319）及右键菜单（400–409）
//!   互不重叠；`command` 仅承认当前卡片上实际在世的控件 ID。

use std::ffi::c_void;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::{
        COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
    },
    Graphics::Gdi::{
        BeginPaint, COLOR_3DSHADOW, COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_WINDOWTEXT, CreatePen,
        CreateRoundRectRgn, CreateSolidBrush, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
        DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetStockObject, GetSysColor,
        HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, RoundRect,
        SelectObject, SetBkColor, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{
            DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED, PBM_GETPOS, PBM_GETRANGE, PBM_SETMARQUEE,
            PBM_SETPOS, PBM_SETRANGE32, PBS_SMOOTH, WM_MOUSELEAVE,
        },
        Input::KeyboardAndMouse::{
            GetFocus, GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
            VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            BS_OWNERDRAW, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
            DestroyWindow, GW_CHILD, GW_HWNDNEXT, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
            GetParent, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, HMENU,
            IDC_ARROW, IsChild, KillTimer, LoadCursorW, PostMessageW, RegisterClassW, SW_SHOWNA,
            SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos,
            SetWindowTextW, ShowWindow, WINDOW_STYLE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
            WM_CTLCOLORDLG, WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND, WM_GETFONT, WM_KEYDOWN,
            WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_TIMER, WNDCLASSW,
            WS_CHILD, WS_CLIPCHILDREN, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
        },
    },
};
use windows::core::{PCWSTR, w};

use crate::{
    i18n::{TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    window::font::{self, FontSet},
};

// ---------------------------------------------------------------------------
// 对外契约：三类反馈与按钮意图
// ---------------------------------------------------------------------------

/// 画布左下角此刻该显示的一块反馈。三类互斥，优先级由 `src/app.rs::desired_feedback` 定死。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// 真正耗时的读取 / 大图构建进度。`done` 与 `total` 缺任一项时显示忙碌进度条。
    Progress {
        heading: PageKey,
        subject: String,
        done: Option<u32>,
        total: Option<u32>,
        unit: PageKey,
    },
    /// 动图暂停时的紧凑单帧控制条。`frames == 0` 时不画假帧号读数。
    Playback {
        paused: bool,
        frame: usize,
        frames: usize,
    },
    /// 可继续浏览的失败提示。`occurrence` 为每次独立失败的单调序号，保证关闭一次失败不会
    /// 静默隐藏后续重新触发的同类错误；`detail` 为原始错误链，仅在用户点「错误详情」后展开。
    Alert {
        occurrence: u64,
        heading: PageKey,
        summary: String,
        detail: Option<String>,
    },
}

/// 反馈层按钮映射到的已有主控动作。本层不发明第二套业务语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeIntent {
    Open,
    RecentFolders,
    Previous,
    Next,
    Dismiss,
    TogglePlay,
    FrameBack,
    FrameForward,
}

/// 反馈种类。布局规则与重建判定都以它为键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Progress,
    Playback,
    Alert,
}

#[cfg(test)]
const ALL_INTENTS: [NoticeIntent; 8] = [
    NoticeIntent::Open,
    NoticeIntent::RecentFolders,
    NoticeIntent::Previous,
    NoticeIntent::Next,
    NoticeIntent::Dismiss,
    NoticeIntent::TogglePlay,
    NoticeIntent::FrameBack,
    NoticeIntent::FrameForward,
];

impl Notice {
    fn kind(&self) -> Kind {
        match self {
            Self::Progress { .. } => Kind::Progress,
            Self::Playback { .. } => Kind::Playback,
            Self::Alert { .. } => Kind::Alert,
        }
    }

    /// 失败提示的关闭记账键。以单调 `occurrence` 区分每一次独立失败，进度条与播放条不记账。
    fn dismiss_key(&self) -> Option<DismissKey> {
        match self {
            Self::Alert { occurrence, .. } => Some(DismissKey::Alert {
                occurrence: *occurrence,
            }),
            Self::Progress { .. } | Self::Playback { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DismissKey {
    Alert { occurrence: u64 },
}

/// 画布上的反馈层。一个主窗口持有一份，只在 UI 线程访问。
#[derive(Default)]
pub(crate) struct Notices {
    owner: HWND,
    want: Option<Notice>,
    kind: Option<Kind>,
    card: HWND,
    items: Vec<(u32, HWND, Role, bool)>,
    plan: Option<Plan>,
    painted: Option<(u32, u32, u32, bool)>,
    fonts: Fonts,
    dismissed: Option<DismissKey>,
    details_open: bool,
}

// ---------------------------------------------------------------------------
// 控件 ID（600..=699）
// ---------------------------------------------------------------------------

const ID_SEGMENT: (u32, u32) = (600, 699);

const ID_OPEN: u32 = 600;
const ID_RECENT_FOLDERS: u32 = 601;
const ID_PREVIOUS: u32 = 602;
const ID_NEXT: u32 = 603;
pub(crate) const ID_DISMISS: u32 = 610;
const ID_TOGGLE_PLAY: u32 = 620;
const ID_FRAME_BACK: u32 = 621;
const ID_FRAME_FORWARD: u32 = 622;
/// 展开 / 收起错误原文。层内自处理，不映射 `NoticeIntent`。
const ID_ALERT_DETAILS: u32 = 631;

pub(crate) const ID_TEXT_HEADING: u32 = 640;
const ID_TEXT_SUBJECT: u32 = 641;
const ID_TEXT_READOUT: u32 = 642;
const ID_TEXT_DETAIL: u32 = 643;
const ID_TEXT_BAR_LABEL: u32 = 645;
const ID_PROGRESS_BAR: u32 = 646;

const HINT_IDS: [u32; 4] = [
    ID_TEXT_SUBJECT,
    ID_TEXT_READOUT,
    ID_TEXT_DETAIL,
    ID_TEXT_BAR_LABEL,
];

const INTENT_IDS: [(u32, NoticeIntent); 8] = [
    (ID_OPEN, NoticeIntent::Open),
    (ID_RECENT_FOLDERS, NoticeIntent::RecentFolders),
    (ID_PREVIOUS, NoticeIntent::Previous),
    (ID_NEXT, NoticeIntent::Next),
    (ID_DISMISS, NoticeIntent::Dismiss),
    (ID_TOGGLE_PLAY, NoticeIntent::TogglePlay),
    (ID_FRAME_BACK, NoticeIntent::FrameBack),
    (ID_FRAME_FORWARD, NoticeIntent::FrameForward),
];

fn intent_of(id: u32) -> Option<NoticeIntent> {
    INTENT_IDS
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, intent)| *intent)
}

fn is_hint(id: u32) -> bool {
    HINT_IDS.contains(&id)
}

fn in_segment(id: u32) -> bool {
    id >= ID_SEGMENT.0 && id <= ID_SEGMENT.1
}

/// `BN_CLICKED`（`winuser.h`）。
const NOTIFICATION_CLICKED: u32 = 0;
/// `SS_ENDELLIPSIS`（`winuser.h`）：超宽单行自动以省略号截断，避免越界裁字。
const SS_ENDELLIPSIS: u32 = 0x4000;
/// `PBS_MARQUEE`（`commctrl.h`）：无总数进度条必须带此样式，`PBM_SETMARQUEE` 才会驱动动画。
const PBS_MARQUEE: u32 = 0x0008;

fn desired_kind(want: Option<&Notice>, dismissed: Option<&DismissKey>) -> Option<Kind> {
    let notice = want?;
    if let Some(dismissed) = dismissed
        && notice.dismiss_key().as_ref() == Some(dismissed)
    {
        return None;
    }
    Some(notice.kind())
}

// ---------------------------------------------------------------------------
// 内容模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct Label {
    id: u32,
    text: String,
}

#[derive(Clone, PartialEq, Eq)]
struct Button {
    id: u32,
    text: String,
}

#[derive(Clone, PartialEq, Eq)]
struct Sheet {
    heading: Label,
    lines: Vec<Label>,
    bar: bool,
    indeterminate: bool,
    readout: Option<Label>,
    counts: (u32, u32),
    buttons: Vec<Button>,
}

impl Sheet {
    fn build(notice: &Notice, details_open: bool) -> Self {
        match notice {
            Notice::Progress {
                heading,
                subject,
                done,
                total,
                unit,
            } => Self::progress(*heading, subject, *done, *total, *unit),
            Notice::Playback {
                paused,
                frame,
                frames,
            } => Self::playback(*paused, *frame, *frames),
            Notice::Alert {
                heading,
                summary,
                detail,
                ..
            } => Self::alert(*heading, summary, detail.as_deref(), details_open),
        }
    }

    /// 紧凑进度条：标题 +（文件名或计数读数）+ 细进度条，不占额外按钮行。
    fn progress(
        heading: PageKey,
        subject: &str,
        done: Option<u32>,
        total: Option<u32>,
        unit: PageKey,
    ) -> Self {
        let counted = done.zip(total);
        let heading_text = if subject.is_empty() {
            p(heading).to_owned()
        } else if counted.is_none() {
            // 常规慢加载收拢成一行「正在打开图片 · 文件名」，减少高度与视觉干扰。
            format!("{} · {subject}", p(heading))
        } else {
            p(heading).to_owned()
        };
        let lines = if counted.is_some() && !subject.is_empty() {
            vec![Label {
                id: ID_TEXT_SUBJECT,
                text: subject.to_owned(),
            }]
        } else {
            Vec::new()
        };
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: heading_text,
            },
            lines,
            bar: true,
            indeterminate: counted.is_none(),
            readout: counted.map(|(done, total)| Label {
                id: ID_TEXT_READOUT,
                text: formatted(
                    PageKey::StatusProgressValue,
                    &[&group_thousands(done), &group_thousands(total), p(unit)],
                ),
            }),
            counts: counted.unwrap_or((0, 0)),
            buttons: Vec::new(),
        }
    }

    /// 暂停态动图控制条：三颗原生按钮；`frames == 0` 时不虚构帧号。
    fn playback(paused: bool, frame: usize, frames: usize) -> Self {
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: p(PageKey::PlaybackGroup).to_owned(),
            },
            lines: Vec::new(),
            bar: false,
            indeterminate: false,
            readout: (frames > 0).then(|| Label {
                id: ID_TEXT_BAR_LABEL,
                text: formatted(
                    PageKey::StatusProgressValue,
                    &[
                        &group_thousands((frame + 1).min(frames) as u32),
                        &group_thousands(frames as u32),
                        p(PageKey::UnitFrames),
                    ],
                ),
            }),
            counts: (0, 0),
            buttons: vec![
                Button {
                    id: ID_FRAME_BACK,
                    text: t(TextKey::ActionFramePrevious).to_owned(),
                },
                Button {
                    id: ID_TOGGLE_PLAY,
                    text: p(if paused {
                        PageKey::PlaybackResume
                    } else {
                        PageKey::PlaybackPause
                    })
                    .to_owned(),
                },
                Button {
                    id: ID_FRAME_FORWARD,
                    text: t(TextKey::ActionFrameNext).to_owned(),
                },
            ],
        }
    }

    /// 失败提示卡：标题 + 去重摘要 +（按需展开的原文）+ 按主次排列的可继续动作。
    fn alert(heading: PageKey, summary: &str, detail: Option<&str>, details_open: bool) -> Self {
        let mut buttons = Vec::new();
        match heading {
            PageKey::ErrorFolderHeading => buttons.extend([
                Button {
                    id: ID_RECENT_FOLDERS,
                    text: t(TextKey::MenuRecentFolders).to_owned(),
                },
                Button {
                    id: ID_OPEN,
                    text: p(PageKey::EmptyOpenAnother).to_owned(),
                },
            ]),
            PageKey::ErrorCopyHeading => {}
            _ => buttons.extend([
                Button {
                    id: ID_NEXT,
                    text: p(PageKey::ErrorNextImage).to_owned(),
                },
                Button {
                    id: ID_OPEN,
                    text: p(PageKey::EmptyOpenAnother).to_owned(),
                },
            ]),
        }
        if detail.is_some() {
            buttons.push(Button {
                id: ID_ALERT_DETAILS,
                text: p(if heading == PageKey::ErrorCopyHeading {
                    PageKey::ErrorCause
                } else {
                    PageKey::ErrorDetails
                })
                .to_owned(),
            });
        }
        buttons.push(Button {
            id: ID_DISMISS,
            text: p(PageKey::ErrorDismiss).to_owned(),
        });
        let heading_text = p(heading);
        let cleaned_summary = compact_alert_summary(heading_text, summary);
        let mut lines = Vec::new();
        if !cleaned_summary.is_empty() {
            lines.push(Label {
                id: ID_TEXT_SUBJECT,
                text: cleaned_summary,
            });
        }
        if let (true, Some(text)) = (details_open, detail) {
            lines.push(Label {
                id: ID_TEXT_DETAIL,
                text: text.to_owned(),
            });
        }
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: heading_text.to_owned(),
            },
            lines,
            bar: false,
            indeterminate: false,
            readout: None,
            counts: (0, 0),
            buttons,
        }
    }
}

/// 去掉摘要末尾与卡片标题完全重复的 ` · <标题>` 片段，避免失败卡两行文字念同一句话。
fn compact_alert_summary(heading: &str, summary: &str) -> String {
    let trimmed = summary.trim();
    if trimmed.is_empty() || trimmed == heading {
        return String::new();
    }
    let suffix = format!(" · {heading}");
    if let Some(prefix) = trimmed.strip_suffix(&suffix) {
        let subject = prefix.trim();
        if !subject.is_empty() {
            return subject.to_owned();
        }
    }
    trimmed.to_owned()
}

fn group_thousands(value: u32) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

// ---------------------------------------------------------------------------
// 布局（纯函数，物理像素输出）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Heading,
    Line,
    Readout,
    Bar,
    Button,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Placed {
    id: u32,
    role: Role,
    rect: Rect,
    text: String,
    counts: (u32, u32),
    indeterminate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Plan {
    kind: Kind,
    frame: Rect,
    controls: Vec<Placed>,
    degraded: bool,
}

type Rect = (i32, i32, i32, i32);

const CARD_LEFT: i32 = 14;
const CARD_BOTTOM: i32 = 14;
const CARD_RIGHT_MARGIN: i32 = 8;
const PROGRESS_MIN_WIDTH: i32 = 220;
const PROGRESS_MAX_WIDTH: i32 = 360;
const ALERT_MIN_WIDTH: i32 = 250;
const ALERT_MAX_WIDTH: i32 = 440;
const CARD_PAD_X: i32 = 10;
const CARD_PAD_Y: i32 = 9;
const ALERT_ACCENT_W: i32 = 3;
const ALERT_LEFT_PAD: i32 = CARD_PAD_X + ALERT_ACCENT_W;
const CARD_RADIUS: i32 = 6;
const BTN_RADIUS: i32 = 4;
const BUTTON_ROW: i32 = 26;
const DETAIL_ROWS: i32 = 2;
const BAR_ROW: i32 = 4;
const ROW_GAP: i32 = 6;
const BUTTON_GAP: i32 = 6;
const LINE_GAP: i32 = 4;
const BAR_PAD_X: i32 = 7;
const BAR_PAD_Y: i32 = 5;
const BAR_GAP: i32 = 6;
const BAR_SIDE_KEEP: i32 = 14;
const MIN_INNER: i32 = 120;
const MIN_DEGRADED_INNER: i32 = 88;
const MIN_BUTTON: i32 = 36;

fn dip(value: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as i32;
    (value * scale + 48) / 96
}

fn unpip(px: i32, dpi: u32) -> i32 {
    px * 96 / dpi.max(96) as i32
}

fn unpip_up(px: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as i32;
    (px * 96 + scale - 1) / scale
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    Heading,
    Body,
}

impl Tier {
    fn nominal_dip(self) -> i32 {
        match self {
            Tier::Heading | Tier::Body => 12,
        }
    }
}

trait Measure {
    fn width_dip(&self, text: &str, tier: Tier) -> i32;
    fn line_dip(&self, tier: Tier) -> i32;
}

fn estimated_line_dip(size_dip: i32) -> i32 {
    (size_dip * 155 / 100).max(size_dip)
}

#[cfg(test)]
struct EstimateMeasurer;

#[cfg(test)]
impl Measure for EstimateMeasurer {
    fn width_dip(&self, text: &str, tier: Tier) -> i32 {
        text_dip(text, tier.nominal_dip())
    }

    fn line_dip(&self, tier: Tier) -> i32 {
        estimated_line_dip(tier.nominal_dip())
    }
}

fn text_dip(text: &str, size_dip: i32) -> i32 {
    let units: i32 = text
        .chars()
        .map(|ch| if (ch as u32) >= 0x2E80 { 2 } else { 1 })
        .sum();
    (units * size_dip + 1) / 2
}

fn layout(
    kind: Kind,
    sheet: &Sheet,
    client: Rect,
    dpi: u32,
    measure: &dyn Measure,
) -> Option<Plan> {
    let width = client.2.max(0);
    let height = client.3.max(0);
    if width <= 0 || height <= 0 {
        return None;
    }
    match kind {
        Kind::Playback => layout_bar(sheet, (width, height), dpi, measure),
        Kind::Progress | Kind::Alert => layout_card(kind, sheet, (width, height), dpi, measure),
    }
}

fn layout_card(
    kind: Kind,
    sheet: &Sheet,
    client: (i32, i32),
    dpi: u32,
    m: &dyn Measure,
) -> Option<Plan> {
    let (client_width, client_height) = client;
    let (min_width, max_width) = match kind {
        Kind::Progress => (PROGRESS_MIN_WIDTH, PROGRESS_MAX_WIDTH),
        Kind::Alert | Kind::Playback => (ALERT_MIN_WIDTH, ALERT_MAX_WIDTH),
    };
    let left_pad = if kind == Kind::Alert {
        ALERT_LEFT_PAD
    } else {
        CARD_PAD_X
    };
    let pad_sum = left_pad + CARD_PAD_X;
    let heading_row = m.line_dip(Tier::Heading);
    let body_row = m.line_dip(Tier::Body);
    let detail_row = body_row * DETAIL_ROWS + LINE_GAP * (DETAIL_ROWS - 1);
    let room = unpip(client_width, dpi) - CARD_LEFT - CARD_RIGHT_MARGIN;
    if room - pad_sum < MIN_DEGRADED_INNER {
        return None;
    }
    let desired = desired_width(sheet, min_width, max_width, pad_sum, m);
    let mut width_dip = desired.clamp(min_width, max_width).min(room);
    let mut inner = width_dip - pad_sum;
    let degraded = inner < MIN_INNER;
    if degraded {
        inner = room - pad_sum;
        width_dip = inner + pad_sum;
    }
    if inner < 24 {
        return None;
    }

    let mut cursor = CARD_PAD_Y;
    let mut placed: Vec<Placed> = Vec::new();
    placed.push(Placed {
        id: sheet.heading.id,
        role: Role::Heading,
        rect: (left_pad, cursor, inner, heading_row),
        text: sheet.heading.text.clone(),
        counts: (0, 0),
        indeterminate: false,
    });
    cursor += heading_row + LINE_GAP;

    if !degraded {
        for line in &sheet.lines {
            let row = if line.id == ID_TEXT_DETAIL {
                detail_row
            } else {
                body_row
            };
            placed.push(Placed {
                id: line.id,
                role: Role::Line,
                rect: (left_pad, cursor, inner, row),
                text: line.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            cursor += row + LINE_GAP;
        }
    }
    if sheet.bar {
        cursor += 2;
        placed.push(Placed {
            id: ID_PROGRESS_BAR,
            role: Role::Bar,
            rect: (left_pad, cursor, inner, BAR_ROW),
            text: String::new(),
            counts: sheet.counts,
            indeterminate: sheet.indeterminate,
        });
        cursor += BAR_ROW + LINE_GAP;
    }
    if !degraded && let Some(readout) = &sheet.readout {
        placed.push(Placed {
            id: readout.id,
            role: Role::Readout,
            rect: (left_pad, cursor, inner, body_row),
            text: readout.text.clone(),
            counts: (0, 0),
            indeterminate: false,
        });
        cursor += body_row + LINE_GAP;
    }

    let mut buttons: Vec<&Button> = sheet.buttons.iter().collect();
    if degraded {
        buttons.retain(|button| button.id == ID_DISMISS);
    }
    if !buttons.is_empty() {
        cursor += LINE_GAP + 2;
        let mut x = left_pad;
        let mut row_top = cursor;
        for button in &buttons {
            let take = (m.width_dip(&button.text, Tier::Body) + 18)
                .min(inner)
                .max(MIN_BUTTON.min(inner));
            if x > left_pad && x + take > left_pad + inner {
                x = left_pad;
                row_top += BUTTON_ROW + ROW_GAP;
            }
            placed.push(Placed {
                id: button.id,
                role: Role::Button,
                rect: (x, row_top, take, BUTTON_ROW),
                text: button.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            x += take + BUTTON_GAP;
        }
        cursor = row_top + BUTTON_ROW;
    }

    let height_dip = cursor + CARD_PAD_Y;
    let frame_width = dip(width_dip, dpi);
    let frame_height = dip(height_dip, dpi);
    let frame = clamp_frame(
        (
            dip(CARD_LEFT, dpi),
            client_height - dip(CARD_BOTTOM, dpi) - frame_height,
            frame_width,
            frame_height,
        ),
        (client_width, client_height),
    )?;
    project(kind, Role::Heading, placed, frame, dpi, degraded)
}

fn project(
    kind: Kind,
    heading_role: Role,
    placed: Vec<Placed>,
    frame: Rect,
    dpi: u32,
    degraded: bool,
) -> Option<Plan> {
    let controls: Vec<Placed> = placed
        .into_iter()
        .filter_map(|item| {
            let rect = contain(
                (
                    dip(item.rect.0, dpi),
                    dip(item.rect.1, dpi),
                    dip(item.rect.2, dpi),
                    dip(item.rect.3, dpi),
                ),
                (frame.2, frame.3),
            )?;
            Some(Placed {
                id: item.id,
                role: item.role,
                rect,
                text: item.text,
                counts: item.counts,
                indeterminate: item.indeterminate,
            })
        })
        .collect();
    if !controls.iter().any(|item| item.role == heading_role) {
        return None;
    }
    Some(Plan {
        kind,
        frame,
        controls,
        degraded,
    })
}

fn desired_width(
    sheet: &Sheet,
    min_width: i32,
    max_width: i32,
    pad_sum: i32,
    m: &dyn Measure,
) -> i32 {
    let mut widest = m.width_dip(&sheet.heading.text, Tier::Heading) + pad_sum + 8;
    for line in &sheet.lines {
        let cap = if line.id == ID_TEXT_DETAIL {
            280
        } else {
            max_width - pad_sum
        };
        widest = widest.max(m.width_dip(&line.text, Tier::Body).min(cap) + pad_sum);
    }
    if let Some(readout) = &sheet.readout {
        widest = widest.max(m.width_dip(&readout.text, Tier::Body) + pad_sum);
    }
    if sheet.bar {
        widest = widest.max(min_width);
    }
    if !sheet.buttons.is_empty() {
        let row: i32 = sheet
            .buttons
            .iter()
            .map(|button| m.width_dip(&button.text, Tier::Body) + 18)
            .sum::<i32>()
            + BUTTON_GAP * sheet.buttons.len().saturating_sub(1) as i32
            + pad_sum;
        widest = widest.max(row.min(max_width));
    }
    widest
}

/// 暂停态动图控制条：贴左下角的原生单排紧凑条。
fn layout_bar(sheet: &Sheet, client: (i32, i32), dpi: u32, m: &dyn Measure) -> Option<Plan> {
    let (client_width, client_height) = client;
    let max_dip = unpip(client_width, dpi) - BAR_SIDE_KEEP - CARD_RIGHT_MARGIN;
    if max_dip <= 2 * BAR_PAD_X + 2 * MIN_BUTTON {
        return None;
    }
    let mut rows: Vec<(Role, u32, String, i32)> = sheet
        .buttons
        .iter()
        .map(|button| {
            (
                Role::Button,
                button.id,
                button.text.clone(),
                (m.width_dip(&button.text, Tier::Body) + 18).max(MIN_BUTTON),
            )
        })
        .collect();
    if let Some(readout) = &sheet.readout {
        rows.push((
            Role::Readout,
            readout.id,
            readout.text.clone(),
            m.width_dip(&readout.text, Tier::Body) + 8,
        ));
    }
    let gaps = |count: usize| BAR_GAP * count.saturating_sub(1) as i32;
    if rows.iter().map(|row| row.3).sum::<i32>() + gaps(rows.len()) + 2 * BAR_PAD_X > max_dip {
        rows.retain(|row| row.0 != Role::Readout);
    }
    let budget = max_dip - 2 * BAR_PAD_X - gaps(rows.len());
    let natural: i32 = rows.iter().map(|row| row.3).sum();
    let ratio = if natural > budget && natural > 0 {
        (budget * 1000 / natural).clamp(120, 1000)
    } else {
        1000
    };
    let mut kept: Vec<(Role, u32, String, i32)> = Vec::with_capacity(rows.len());
    for row in rows {
        let scaled = row.3 * ratio / 1000;
        if scaled < MIN_BUTTON {
            continue;
        }
        kept.push((row.0, row.1, row.2, scaled));
    }
    if kept.is_empty() {
        return None;
    }
    let bar_width_dip =
        kept.iter().map(|row| row.3).sum::<i32>() + gaps(kept.len()) + 2 * BAR_PAD_X;
    let bar_height_dip = BUTTON_ROW + 2 * BAR_PAD_Y;
    let frame_width = dip(bar_width_dip, dpi);
    let frame_height = dip(bar_height_dip, dpi);
    let frame = clamp_frame(
        (
            dip(CARD_LEFT, dpi),
            client_height - dip(CARD_BOTTOM, dpi) - frame_height,
            frame_width,
            frame_height,
        ),
        (client_width, client_height),
    )?;
    let mut x = BAR_PAD_X;
    let body_line = m.line_dip(Tier::Body).min(BUTTON_ROW);
    let controls: Vec<Placed> = kept
        .iter()
        .filter_map(|(role, id, text, width)| {
            let (top, height) = if *role == Role::Readout {
                (BAR_PAD_Y + (BUTTON_ROW - body_line) / 2, body_line)
            } else {
                (BAR_PAD_Y, BUTTON_ROW)
            };
            let rect = contain(
                (
                    dip(x, dpi),
                    dip(top, dpi),
                    dip(*width, dpi),
                    dip(height, dpi),
                ),
                (frame.2, frame.3),
            )?;
            x += width + BAR_GAP;
            Some(Placed {
                id: *id,
                role: *role,
                rect,
                text: text.clone(),
                counts: (0, 0),
                indeterminate: false,
            })
        })
        .collect();
    if controls.is_empty() {
        return None;
    }
    Some(Plan {
        kind: Kind::Playback,
        frame,
        controls,
        degraded: false,
    })
}

fn clamp_frame(frame: Rect, client: (i32, i32)) -> Option<Rect> {
    let (x, y, width, height) = frame;
    let (client_width, client_height) = client;
    let width = width.max(0).min(client_width);
    let height = height.max(0).min(client_height);
    if width <= 0 || height <= 0 {
        return None;
    }
    let x = x.clamp(0, (client_width - width).max(0));
    let y = y.clamp(0, (client_height - height).max(0));
    Some((x, y, width, height))
}

fn contain(rect: Rect, host: (i32, i32)) -> Option<Rect> {
    let (x, y, width, height) = rect;
    let (host_width, host_height) = host;
    let x = x.clamp(0, (host_width - 1).max(0));
    let y = y.clamp(0, (host_height - 1).max(0));
    let width = width.min(host_width - x);
    let height = height.min(host_height - y);
    if width <= 0 || height <= 0 {
        return None;
    }
    Some((x, y, width, height))
}

// ---------------------------------------------------------------------------
// Win32：暗房画布 HUD 表面（高对比度下自动完整回落系统原生配色与按钮）
// ---------------------------------------------------------------------------

const LAYER_CLASS_NAME: &str = "PixstrideNoticeCard";

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HudPalette {
    high_contrast: bool,
    surface: u32,
    border: u32,
    text_primary: u32,
    text_secondary: u32,
    btn_surface: u32,
    btn_hover: u32,
    btn_pressed: u32,
    btn_border: u32,
    btn_primary: u32,
    btn_primary_hover: u32,
    btn_primary_pressed: u32,
    btn_primary_border: u32,
    btn_primary_text: u32,
    focus_ring: u32,
    alert_accent: u32,
    progress_track: u32,
    progress_fill: u32,
}

impl HudPalette {
    /// 常规主题下使用与深灰棋盘（#262626/#2E2E2E）协调的暗房炭灰浮层色板；
    /// Windows 开启高对比度时全部改用系统色，并关闭自绘按钮与圆角裁剪。
    fn resolve(high_contrast: bool) -> Self {
        if high_contrast {
            // SAFETY: GetSysColor 只读当前系统配色表。
            let (surface, text, hint, border) = unsafe {
                (
                    GetSysColor(COLOR_BTNFACE),
                    GetSysColor(COLOR_WINDOWTEXT),
                    GetSysColor(COLOR_GRAYTEXT),
                    GetSysColor(COLOR_3DSHADOW),
                )
            };
            return Self {
                high_contrast: true,
                surface,
                border,
                text_primary: text,
                text_secondary: hint,
                btn_surface: surface,
                btn_hover: surface,
                btn_pressed: surface,
                btn_border: border,
                btn_primary: surface,
                btn_primary_hover: surface,
                btn_primary_pressed: surface,
                btn_primary_border: border,
                btn_primary_text: text,
                focus_ring: text,
                alert_accent: border,
                progress_track: surface,
                progress_fill: text,
            };
        }
        Self {
            high_contrast: false,
            surface: rgb(0x1E, 0x1F, 0x22),
            border: rgb(0x3E, 0x41, 0x48),
            text_primary: rgb(0xF1, 0xF3, 0xF5),
            text_secondary: rgb(0xAE, 0xB4, 0xBE),
            btn_surface: rgb(0x2B, 0x2E, 0x34),
            btn_hover: rgb(0x38, 0x3C, 0x44),
            btn_pressed: rgb(0x23, 0x25, 0x2A),
            btn_border: rgb(0x49, 0x4D, 0x56),
            btn_primary: rgb(0x25, 0x63, 0xC4),
            btn_primary_hover: rgb(0x2E, 0x6E, 0xD0),
            btn_primary_pressed: rgb(0x1E, 0x52, 0xA3),
            btn_primary_border: rgb(0x46, 0x82, 0xDF),
            btn_primary_text: rgb(0xFF, 0xFF, 0xFF),
            focus_ring: rgb(0x88, 0xB8, 0xFF),
            alert_accent: rgb(0xE0, 0x6C, 0x5A),
            progress_track: rgb(0x31, 0x34, 0x3B),
            progress_fill: rgb(0x5A, 0x9B, 0xFF),
        }
    }
}

fn is_primary_button(kind: Kind, id: u32) -> bool {
    match kind {
        Kind::Playback => id == ID_TOGGLE_PLAY,
        Kind::Alert => id == ID_NEXT || id == ID_RECENT_FOLDERS,
        Kind::Progress => false,
    }
}

struct CardState {
    palette: HudPalette,
    kind: Kind,
    dpi: u32,
    fill: HBRUSH,
    edge: HBRUSH,
    accent: HBRUSH,
    hovered_button: HWND,
    /// 最近一次按钮交互是否来自鼠标点击（而非键盘 Tab/Enter/Space）。
    /// 鼠标点击后把键盘焦点交回主画布，保证空格、方向键等画布快捷键立即可用；
    /// 键盘导航触发按钮时保留按钮焦点，不破坏键盘操作体验。
    pointer_click: bool,
}

impl CardState {
    fn new(high_contrast: bool) -> Self {
        let palette = HudPalette::resolve(high_contrast);
        // SAFETY: CreateSolidBrush 失败仅返回空画刷，后续 FillRect/FrameRect 安全跳过。
        let (fill, edge, accent) = unsafe {
            (
                CreateSolidBrush(COLORREF(palette.surface)),
                CreateSolidBrush(COLORREF(palette.border)),
                CreateSolidBrush(COLORREF(palette.alert_accent)),
            )
        };
        Self {
            palette,
            kind: Kind::Progress,
            dpi: 96,
            fill,
            edge,
            accent,
            hovered_button: HWND::default(),
            pointer_click: false,
        }
    }

    fn foreground(&self, id: u32) -> u32 {
        if is_hint(id) {
            self.palette.text_secondary
        } else {
            self.palette.text_primary
        }
    }
}

impl Drop for CardState {
    fn drop(&mut self) {
        for brush in [self.fill, self.edge, self.accent] {
            // SAFETY: 三个画刷由本结构创建，卡片窗口正在销毁，不再被绘制引用。
            let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        }
    }
}

/// 仅在非重入的局部作用域内借用 `CardState`，禁止把 `&mut` 跨任何可能触发窗口回调的 Win32 API 保留。
fn with_card_state<R>(hwnd: HWND, f: impl FnOnce(&mut CardState) -> R) -> Option<R> {
    // SAFETY: 槽位只由本窗口 WM_CREATE 写入、WM_NCDESTROY 清零并释放。
    let stored = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if stored == 0 {
        return None;
    }
    // SAFETY: 指针由本窗口持有，回调只在所属 UI 线程执行；`f` 内不触发重入 `card_proc`。
    Some(f(unsafe { &mut *(stored as *mut CardState) }))
}

fn apply_card_region(card: HWND, width: i32, height: i32, dpi: u32, high_contrast: bool) {
    if card.is_invalid() || width <= 0 || height <= 0 {
        return;
    }
    if high_contrast {
        // SAFETY: 高对比度方案下取消圆角裁剪，保持系统标准直角矩形。
        let _ = unsafe { SetWindowRgn(card, None, true) };
        return;
    }
    let diameter = dip(CARD_RADIUS, dpi).max(2) * 2;
    // SAFETY: CreateRoundRectRgn 创建的 HRGN 在 SetWindowRgn 成功返回非零后移交给系统，
    // 绝不再次 DeleteObject；仅失败返回 0 时由本函数释放。
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
        if !rgn.is_invalid() && SetWindowRgn(card, Some(rgn), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(rgn.0));
        }
    }
}

fn focus_inside(card: HWND) -> bool {
    if card.is_invalid() {
        return false;
    }
    // SAFETY: GetFocus / IsChild 只读当前 UI 线程的焦点与窗口父子关系。
    let focused = unsafe { GetFocus() };
    !focused.is_invalid() && (focused == card || unsafe { IsChild(card, focused) }.as_bool())
}

fn tab_button_in_card(card: HWND, current: HWND, reverse: bool) {
    let mut buttons: Vec<HWND> = Vec::new();
    // SAFETY: 遍历本线程卡片容器的直接子窗口列表，仅收集按钮号段内的有效控件。
    let mut child = unsafe { GetWindow(card, GW_CHILD) }.unwrap_or_default();
    while !child.is_invalid() {
        // SAFETY: child 为卡片当前子窗口。
        let id = unsafe { GetDlgCtrlID(child) }.max(0) as u32;
        if intent_of(id).is_some() || id == ID_ALERT_DETAILS {
            buttons.push(child);
        }
        // SAFETY: 沿兄弟链前进，读不到时返回无效句柄结束循环。
        child = unsafe { GetWindow(child, GW_HWNDNEXT) }.unwrap_or_default();
    }
    let Some(pos) = buttons.iter().position(|&h| h == current) else {
        return;
    };
    let next = if reverse {
        pos.checked_sub(1).map(|i| buttons[i])
    } else {
        buttons.get(pos + 1).copied()
    };
    if let Some(target) = next {
        // SAFETY: target 为本卡片内下一个可聚焦按钮，与当前 UI 线程一致。
        let _ = unsafe { SetFocus(Some(target)) };
    } else if let Ok(parent) = unsafe { GetParent(card) }
        && !parent.is_invalid()
    {
        // 越过首尾按钮后把焦点交回主画布，避免键盘陷在浮条内出不去。
        // SAFETY: parent 为本线程主窗口，SetFocus 只转移焦点不抢前台。
        let _ = unsafe { SetFocus(Some(parent)) };
    }
}

const BUTTON_SUBCLASS_ID: usize = 0x5058_4E42;
const PROGRESS_SUBCLASS_ID: usize = 0x5058_4E50;
const PROGRESS_MARQUEE_TIMER: usize = 1;

unsafe extern "system" fn button_subclass(
    button: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    _ref_data: usize,
) -> LRESULT {
    match message {
        WM_MOUSEMOVE => {
            // SAFETY: button 为本线程卡片子按钮，查询其父卡片并登记一次离开追踪。
            if let Ok(card) = unsafe { GetParent(button) } {
                let changed = with_card_state(card, |state| {
                    if state.palette.high_contrast || state.hovered_button == button {
                        false
                    } else {
                        state.hovered_button = button;
                        true
                    }
                })
                .unwrap_or(false);
                if changed {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: button,
                        dwHoverTime: 0,
                    };
                    // SAFETY: track 位于当前栈帧且仅在同步调用期间有效。
                    let _ = unsafe { TrackMouseEvent(&raw mut track) };
                    // SAFETY: button 为本模块创建的按钮子控件，悬停态切换时请求重绘。
                    let _ = unsafe { InvalidateRect(Some(button), None, false) };
                }
            }
        }
        WM_MOUSELEAVE => {
            // SAFETY: button 为本线程卡片子按钮，清除悬停标记并触发重绘。
            if let Ok(card) = unsafe { GetParent(button) } {
                let changed = with_card_state(card, |state| {
                    if state.hovered_button == button {
                        state.hovered_button = HWND::default();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if changed {
                    // SAFETY: button 为本模块创建的按钮子控件，鼠标离开后请求重绘。
                    let _ = unsafe { InvalidateRect(Some(button), None, false) };
                }
            }
        }
        WM_LBUTTONDOWN => {
            // SAFETY: 读取按钮所属卡片句柄，只写入本线程的 pointer_click 标记。
            if let Ok(card) = unsafe { GetParent(button) } {
                let _ = with_card_state(card, |state| state.pointer_click = true);
            }
        }
        WM_KEYDOWN => {
            // SAFETY: 键盘操作按钮时清除鼠标标记，保留键盘用户的控件焦点。
            let card = unsafe { GetParent(button) }.unwrap_or_default();
            if !card.is_invalid() {
                let _ = with_card_state(card, |state| state.pointer_click = false);
            }
            let key = wparam.0 as u32;
            if key == VK_ESCAPE.0 as u32 {
                // SAFETY: 读取卡片宿主主窗口并归还焦点。
                if let Ok(owner) = unsafe { GetParent(card) }
                    && !owner.is_invalid()
                {
                    let _ = unsafe { SetFocus(Some(owner)) };
                }
                return LRESULT(0);
            }
            if key == VK_TAB.0 as u32 && !card.is_invalid() {
                // SAFETY: GetKeyState 只读当前线程 Shift 键状态。
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                tab_button_in_card(card, button, shift);
                return LRESULT(0);
            }
            if key == VK_RETURN.0 as u32 && !card.is_invalid() {
                // SAFETY: 键盘 Enter 激活按钮时直接以 BN_CLICKED 发给卡片，不置 pointer_click。
                let id = unsafe { GetDlgCtrlID(button) }.max(0) as usize;
                let _ = unsafe {
                    SendMessageW(
                        card,
                        WM_COMMAND,
                        Some(WPARAM(id | ((NOTIFICATION_CLICKED as usize) << 16))),
                        Some(LPARAM(button.0 as isize)),
                    )
                };
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            // SAFETY: 按钮销毁前清理父卡片里可能残留的悬停句柄并卸载自身子类过程。
            if let Ok(card) = unsafe { GetParent(button) } {
                let _ = with_card_state(card, |state| {
                    if state.hovered_button == button {
                        state.hovered_button = HWND::default();
                    }
                });
            }
            // SAFETY: 按钮即将销毁，解除本模块挂接的子类回调再交还默认处理。
            let _ = unsafe { RemoveWindowSubclass(button, Some(button_subclass), subclass_id) };
        }
        _ => {}
    }
    // SAFETY: 交由原 BUTTON 窗口过程处理其余消息。
    unsafe { DefSubclassProc(button, message, wparam, lparam) }
}

fn marquee_epoch_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

unsafe extern "system" fn progress_subclass(
    bar: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let indeterminate = ref_data != 0;
    match message {
        WM_ERASEBKGND => return LRESULT(1),
        WM_TIMER if wparam.0 == PROGRESS_MARQUEE_TIMER => {
            // SAFETY: bar 属于当前 UI 线程，仅标记重绘驱动暗房忙碌条流动。
            let _ = unsafe { InvalidateRect(Some(bar), None, false) };
            return LRESULT(0);
        }
        WM_PAINT => {
            let palette = HudPalette::resolve(false);
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: BeginPaint/EndPaint 在 UI 线程配对调用，所有临时画刷在本函数返回前释放。
            unsafe {
                let dc = BeginPaint(bar, &mut paint);
                if dc.0.is_null() {
                    return LRESULT(0);
                }
                let mut bounds = RECT::default();
                let _ = GetClientRect(bar, &mut bounds);
                let width = (bounds.right - bounds.left).max(0);
                let height = (bounds.bottom - bounds.top).max(0);
                let track = CreateSolidBrush(COLORREF(palette.progress_track));
                let fill = CreateSolidBrush(COLORREF(palette.progress_fill));
                let _ = FillRect(dc, &bounds, track);
                if width > 0 && height > 0 {
                    let segment = if indeterminate {
                        let span = (width * 32 / 100).max(24).min(width);
                        let travel = width + span;
                        let phase = ((marquee_epoch_ms() / 16) as i32) % travel.max(1);
                        let left = (phase - span).clamp(0, width);
                        let right = phase.clamp(0, width);
                        RECT {
                            left,
                            top: 0,
                            right,
                            bottom: height,
                        }
                    } else {
                        let pos = SendMessageW(bar, PBM_GETPOS, None, None).0.max(0) as i64;
                        let high = SendMessageW(bar, PBM_GETRANGE, Some(WPARAM(0)), None)
                            .0
                            .max(1) as i64;
                        let filled = ((pos.min(high) * i64::from(width)) / high) as i32;
                        RECT {
                            left: 0,
                            top: 0,
                            right: filled.clamp(0, width),
                            bottom: height,
                        }
                    };
                    if segment.right > segment.left {
                        let _ = FillRect(dc, &segment, fill);
                    }
                }
                let _ = DeleteObject(HGDIOBJ(fill.0));
                let _ = DeleteObject(HGDIOBJ(track.0));
                let _ = EndPaint(bar, &paint);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            // SAFETY: 进度条销毁时停止定时器并卸载自身子类过程。
            unsafe {
                let _ = KillTimer(Some(bar), PROGRESS_MARQUEE_TIMER);
                let _ = RemoveWindowSubclass(bar, Some(progress_subclass), subclass_id);
            }
        }
        _ => {}
    }
    // SAFETY: 其余消息（如 PBM_SETRANGE32 / PBM_SETPOS / PBM_SETMARQUEE）交由原生进度条处理。
    unsafe { DefSubclassProc(bar, message, wparam, lparam) }
}

fn draw_hud_button(card: HWND, item: &DRAWITEMSTRUCT) {
    let Some((palette, kind, dpi, hovered)) = with_card_state(card, |state| {
        (
            state.palette,
            state.kind,
            state.dpi,
            state.hovered_button == item.hwndItem,
        )
    }) else {
        return;
    };
    let dc = item.hDC;
    let rect = item.rcItem;
    let pressed = (item.itemState.0 & ODS_SELECTED.0) != 0;
    let focused = (item.itemState.0 & ODS_FOCUS.0) != 0;
    let primary = is_primary_button(kind, item.CtlID);

    let (fill_color, border_color, text_color) = if primary {
        let bg = if pressed {
            palette.btn_primary_pressed
        } else if hovered {
            palette.btn_primary_hover
        } else {
            palette.btn_primary
        };
        (bg, palette.btn_primary_border, palette.btn_primary_text)
    } else {
        let bg = if pressed {
            palette.btn_pressed
        } else if hovered {
            palette.btn_hover
        } else {
            palette.btn_surface
        };
        (bg, palette.btn_border, palette.text_primary)
    };

    let radius = dip(BTN_RADIUS, dpi).max(2) * 2;
    // SAFETY: item.hDC 与 item.hwndItem 由系统在 WM_DRAWITEM 期间提供；所有临时 GDI 对象
    // 均在函数退出前恢复原选中对象并调用 DeleteObject 释放。
    unsafe {
        let outer = CreateSolidBrush(COLORREF(palette.surface));
        let _ = FillRect(dc, &rect, outer);
        let _ = DeleteObject(HGDIOBJ(outer.0));

        let fill = CreateSolidBrush(COLORREF(fill_color));
        let border = CreatePen(PS_SOLID, 1, COLORREF(border_color));
        let old_brush = SelectObject(dc, HGDIOBJ(fill.0));
        let old_pen = SelectObject(dc, HGDIOBJ(border.0));
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(HGDIOBJ(border.0));
        let _ = DeleteObject(HGDIOBJ(fill.0));

        if focused {
            let ring = CreatePen(PS_SOLID, 1, COLORREF(palette.focus_ring));
            let null_brush = GetStockObject(NULL_BRUSH);
            let prev_pen = SelectObject(dc, HGDIOBJ(ring.0));
            let prev_brush = SelectObject(dc, null_brush);
            let _ = RoundRect(
                dc,
                rect.left + 1,
                rect.top + 1,
                rect.right - 1,
                rect.bottom - 1,
                (radius - 2).max(2),
                (radius - 2).max(2),
            );
            SelectObject(dc, prev_pen);
            SelectObject(dc, prev_brush);
            let _ = DeleteObject(HGDIOBJ(ring.0));
        }

        let len = GetWindowTextLengthW(item.hwndItem).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let written = GetWindowTextW(item.hwndItem, &mut buf).max(0) as usize;
        if written > 0 {
            let font_raw = SendMessageW(item.hwndItem, WM_GETFONT, None, None).0;
            let old_font = if font_raw != 0 {
                SelectObject(dc, HGDIOBJ(font_raw as *mut c_void))
            } else {
                HGDIOBJ::default()
            };
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, COLORREF(text_color));
            let mut text_rect = rect;
            let _ = DrawTextW(
                dc,
                &mut buf[..written],
                &raw mut text_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if !old_font.is_invalid() {
                SelectObject(dc, old_font);
            }
        }
    }
}

unsafe extern "system" fn card_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CREATE => {
            let state = Box::new(CardState::new(font::high_contrast_active()));
            // SAFETY: 槽位归本窗口过程独占，WM_NCDESTROY 负责取回释放。
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: 读回并清零槽位后释放，防止重复释放。
            let stored = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if stored != 0 {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(stored as *mut CardState));
                }
            }
            // SAFETY: 其余非客户区销毁交还系统默认处理。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let snapshot = with_card_state(hwnd, |state| {
                (
                    state.palette,
                    state.kind,
                    state.dpi,
                    state.fill,
                    state.edge,
                    state.accent,
                )
            });
            // SAFETY: BeginPaint/EndPaint 在 UI 线程配对调用，只使用本窗口拥有的画刷与临时画笔。
            unsafe {
                let dc = BeginPaint(hwnd, &mut paint);
                if dc.0.is_null() {
                    return LRESULT(0);
                }
                let mut bounds = RECT::default();
                let _ = GetClientRect(hwnd, &mut bounds);
                if let Some((palette, kind, dpi, fill, edge, accent)) = snapshot {
                    let _ = FillRect(dc, &bounds, fill);
                    if palette.high_contrast {
                        let _ = FrameRect(dc, &bounds, edge);
                    } else {
                        if kind == Kind::Alert {
                            let strip = RECT {
                                left: 0,
                                top: 0,
                                right: dip(ALERT_ACCENT_W, dpi).max(2),
                                bottom: bounds.bottom,
                            };
                            let _ = FillRect(dc, &strip, accent);
                        }
                        let diameter = dip(CARD_RADIUS, dpi).max(2) * 2;
                        let pen = CreatePen(PS_SOLID, 1, COLORREF(palette.border));
                        let null_brush = GetStockObject(NULL_BRUSH);
                        let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                        let old_brush = SelectObject(dc, null_brush);
                        let _ = RoundRect(
                            dc,
                            bounds.left,
                            bounds.top,
                            bounds.right,
                            bounds.bottom,
                            diameter,
                            diameter,
                        );
                        SelectObject(dc, old_pen);
                        SelectObject(dc, old_brush);
                        let _ = DeleteObject(HGDIOBJ(pen.0));
                    }
                }
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let ptr = lparam.0 as *const DRAWITEMSTRUCT;
            if !ptr.is_null() {
                // SAFETY: 系统保证 lParam 在 WM_DRAWITEM 同步回调期间指向有效 DRAWITEMSTRUCT。
                let item = unsafe { &*ptr };
                draw_hud_button(hwnd, item);
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORDLG => {
            let control = HWND(lparam.0 as *mut c_void);
            // SAFETY: control 是系统传入的本卡片子控件句柄。
            let id = unsafe { GetDlgCtrlID(control) }.max(0) as u32;
            let Some((fg, bg, fill)) = with_card_state(hwnd, |state| {
                (state.foreground(id), state.palette.surface, state.fill)
            }) else {
                // SAFETY: 绘制状态尚未装上，交回默认处理。
                return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            };
            let dc = HDC(wparam.0 as *mut _);
            // SAFETY: dc 由系统在当前着色消息期间提供。
            unsafe {
                let _ = SetTextColor(dc, COLORREF(fg));
                let _ = SetBkColor(dc, COLORREF(bg));
            }
            LRESULT(fill.0 as isize)
        }
        WM_COMMAND => {
            let from_pointer =
                with_card_state(hwnd, |state| std::mem::take(&mut state.pointer_click))
                    .unwrap_or(false);
            // SAFETY: 只向本线程宿主窗口异步转发子控件命令，避免点击回调重入。
            let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
            if !parent.is_invalid() {
                // 鼠标点击播放条或失败卡按钮后立刻把焦点交回画布（仅当焦点确实在本卡片内），
                // 这样用户紧接着按空格、方向键等画布快捷键立刻生效，且绝不抢占其他应用的前台。
                if from_pointer && focus_inside(hwnd) {
                    // SAFETY: parent 为本线程主窗口，SetFocus 只转移同线程焦点。
                    let _ = unsafe { SetFocus(Some(parent)) };
                }
                let _ = unsafe { PostMessageW(Some(parent), WM_COMMAND, wparam, lparam) };
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: 其余消息保持系统默认行为。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn ensure_card_class() -> Result<()> {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    if REGISTERED.get().is_some() {
        return Ok(());
    }
    // SAFETY: 读取当前进程模块句柄与系统箭头光标。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.context("加载系统箭头光标失败")?;
    let name = wide(LAYER_CLASS_NAME);
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(card_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: HINSTANCE(module.0),
        hIcon: windows::Win32::UI::WindowsAndMessaging::HICON::default(),
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(name.as_ptr()),
    };
    // SAFETY: name 缓冲活到 RegisterClassW 返回；card_proc 为静态函数。
    if unsafe { RegisterClassW(&raw const class) } == 0 {
        // SAFETY: 读取当前线程最后一次错误码。
        if unsafe { windows::Win32::Foundation::GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            bail!("注册画布反馈层窗口类失败");
        }
    }
    let _ = REGISTERED.set(());
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    units
}

// ---------------------------------------------------------------------------
// 层的四个入口
// ---------------------------------------------------------------------------

impl Notices {
    /// 幂等同步画布反馈层。内容不变不碰句柄，同类提示变化时保留卡片容器原地更新不闪烁。
    pub(crate) fn sync(&mut self, owner: HWND, want: Option<&Notice>) -> Result<()> {
        if owner.is_invalid() {
            self.teardown();
            return Ok(());
        }
        if self.owner != owner {
            self.destroy();
        }
        self.owner = owner;
        self.want = want.cloned();
        // 离开该失败（切图、出图或产生新的独立失败）时清除已关闭记账，
        // 避免关闭一次错误后，下次独立触发同一错误被静默吞掉。
        match want.and_then(Notice::dismiss_key) {
            Some(key) => {
                if self.dismissed.as_ref().is_some_and(|known| *known != key) {
                    self.dismissed = None;
                }
            }
            None => {
                self.dismissed = None;
            }
        }
        if !matches!(want, Some(Notice::Alert { .. })) {
            self.details_open = false;
        }
        self.reconcile();
        Ok(())
    }

    /// 键盘用户按 Tab 时把焦点移入当前可见卡片的首颗可交互按钮；没有按钮则返回 false。
    pub(crate) fn focus_first_button(&self) -> bool {
        if self.card.is_invalid() {
            return false;
        }
        let Some((_, hwnd, _, _)) = self
            .items
            .iter()
            .find(|(_, hwnd, role, _)| *role == Role::Button && !hwnd.is_invalid())
        else {
            return false;
        };
        // SAFETY: hwnd 为当前 UI 线程所属卡片里的原生按钮，SetFocus 只转移同线程焦点。
        let _ = unsafe { SetFocus(Some(*hwnd)) };
        true
    }

    #[cfg(test)]
    pub(crate) fn card_hwnd(&self) -> HWND {
        self.card
    }

    #[cfg(test)]
    pub(crate) fn control_hwnd(&self, id: u32) -> Option<HWND> {
        self.items
            .iter()
            .find(|(known, _, _, _)| *known == id)
            .map(|(_, hwnd, _, _)| *hwnd)
    }

    pub(crate) fn relayout(&mut self, owner: HWND) {
        if self.owner != owner || owner.is_invalid() {
            return;
        }
        self.reconcile();
    }

    pub(crate) fn command(&mut self, wparam: WPARAM) -> Option<NoticeIntent> {
        let id = (wparam.0 & 0xFFFF) as u32;
        let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
        if code != NOTIFICATION_CLICKED || !in_segment(id) {
            return None;
        }
        if !self.items.iter().any(|(known, _, _, _)| *known == id) {
            return None;
        }
        if id == ID_ALERT_DETAILS {
            self.details_open = !self.details_open;
            self.reconcile();
            return None;
        }
        let intent = intent_of(id)?;
        if intent == NoticeIntent::Dismiss {
            self.dismissed = self.want.as_ref().and_then(Notice::dismiss_key);
            self.details_open = false;
            self.reconcile();
        }
        Some(intent)
    }

    pub(crate) fn destroy(&mut self) {
        self.teardown();
        self.fonts.clear();
        self.want = None;
        self.kind = None;
        self.painted = None;
        self.dismissed = None;
        self.details_open = false;
        self.owner = HWND::default();
    }

    fn reconcile(&mut self) {
        let owner = self.owner;
        if owner.is_invalid() {
            self.teardown();
            return;
        }
        let dpi = super::window_dpi(owner).max(96);
        let mut bounds = RECT::default();
        // SAFETY: owner 属于本线程，bounds 是本次调用的可写缓冲区。
        if unsafe { GetClientRect(owner, &mut bounds) }.is_err() {
            return;
        }
        let client = (
            0,
            0,
            (bounds.right - bounds.left).max(0),
            (bounds.bottom - bounds.top).max(0),
        );
        let want = self.want.clone();
        let kind = desired_kind(want.as_ref(), self.dismissed.as_ref());
        self.kind = kind;
        let current_locale = crate::i18n::current_locale();
        let high_contrast = font::high_contrast_active();
        let fonts_stale = self.fonts.dpi != dpi.max(96)
            || self.fonts.locale != Some(current_locale)
            || self.fonts.quality
                != font::dark_surface_quality(high_contrast, font::font_smoothing_enabled())
            || self.fonts.message.is_none();
        // 先拆除引用旧字体的子控件与卡片，再更新/释放旧 FontSet，严格遵守
        // 「子控件生命周期不越过字体句柄」的 GDI 安全前提。
        if fonts_stale && !self.card.is_invalid() {
            self.teardown();
        }
        let plan = match (kind, want.as_ref()) {
            (Some(kind), Some(notice)) => {
                self.fonts.ensure(dpi, high_contrast);
                layout(
                    kind,
                    &Sheet::build(notice, self.details_open),
                    client,
                    dpi,
                    &self.fonts,
                )
            }
            _ => None,
        };
        let Some(plan) = plan else {
            self.teardown();
            return;
        };
        let fingerprint = self.appearance_fingerprint();
        let full_rebuild_needed = self.card.is_invalid()
            || self.painted != Some(fingerprint)
            || fonts_stale
            || self.plan.as_ref().map(|old| old.kind) != Some(plan.kind);
        if full_rebuild_needed {
            if let Err(error) = self.rebuild(owner, &plan, dpi, fingerprint) {
                eprintln!("画布反馈层重建失败：{error:#}");
                self.teardown();
            }
        } else if let Err(error) = self.update_in_place(&plan, dpi, fingerprint.3) {
            eprintln!("画布反馈层原地更新失败：{error:#}");
            if let Err(rebuild_error) = self.rebuild(owner, &plan, dpi, fingerprint) {
                eprintln!("画布反馈层回退重建失败：{rebuild_error:#}");
                self.teardown();
            }
        }
    }

    fn appearance_fingerprint(&self) -> (u32, u32, u32, bool) {
        // SAFETY: 读取当前系统配色表与高对比度开关，切换高对比度或主题色时触发卡片重建。
        unsafe {
            (
                GetSysColor(COLOR_BTNFACE),
                GetSysColor(COLOR_WINDOWTEXT),
                GetSysColor(COLOR_3DSHADOW),
                font::high_contrast_active(),
            )
        }
    }

    fn teardown(&mut self) {
        // 卡片消失（如恢复播放、关闭提示或切 DPI 重建）前若焦点正停在卡片或其按钮上，
        // 主动把焦点交回主画布，避免 DestroyWindow 把当前线程焦点清空成 NULL。
        if focus_inside(self.card) && !self.owner.is_invalid() {
            // SAFETY: owner 为本线程主窗口，SetFocus 只转移同线程焦点不抢前台。
            let _ = unsafe { SetFocus(Some(self.owner)) };
        }
        for (_, child, _, _) in self.items.drain(..) {
            if !child.is_invalid() {
                // SAFETY: 句柄由本模块创建，宿主窗口仍存活。
                let _ = unsafe { DestroyWindow(child) };
            }
        }
        if !self.card.is_invalid() {
            // SAFETY: 卡片由本模块创建，子控件已逐个销毁。
            let _ = unsafe { DestroyWindow(self.card) };
        }
        self.card = HWND::default();
        self.plan = None;
        self.painted = None;
    }

    fn rebuild(
        &mut self,
        owner: HWND,
        plan: &Plan,
        dpi: u32,
        fingerprint: (u32, u32, u32, bool),
    ) -> Result<()> {
        self.teardown();
        ensure_card_class()?;
        let high_contrast = fingerprint.3;
        // 质量档要按这一张卡片实际用的底色决定，所以 `high_contrast` 必须先取到再建字体。
        self.fonts.ensure(dpi, high_contrast);
        // SAFETY: 读取当前进程模块句柄。
        let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
        let instance = HINSTANCE(module.0);
        let card = create_card(owner, plan, dpi, high_contrast, instance)?;
        let mut items = Vec::with_capacity(plan.controls.len());
        for placed in &plan.controls {
            match create_child(card, placed, &self.fonts, high_contrast, instance) {
                Ok(hwnd) => items.push((placed.id, hwnd, placed.role, placed.indeterminate)),
                Err(error) => {
                    eprintln!("画布反馈层控件创建失败：{error:#}");
                    for (_, hwnd, _, _) in &items {
                        // SAFETY: 清理已建好的子控件。
                        let _ = unsafe { DestroyWindow(*hwnd) };
                    }
                    // SAFETY: 清理本次建好的卡片容器。
                    let _ = unsafe { DestroyWindow(card) };
                    return Err(error).context("创建画布反馈层控件失败");
                }
            }
        }
        self.card = card;
        self.items = items;
        self.plan = Some(plan.clone());
        self.painted = Some(fingerprint);
        Ok(())
    }

    /// 同类提示变化时保留卡片容器 HWND，按需原地增删/挪动个别子控件并更新文案与进度，
    /// 解决连续慢图（短名换长名、未知进度转计数进度）反复拆建卡片造成的闪烁。
    fn update_in_place(&mut self, plan: &Plan, dpi: u32, high_contrast: bool) -> Result<()> {
        let frame_changed = self.plan.as_ref().map(|old| old.frame) != Some(plan.frame);
        let (x, y, width, height) = plan.frame;
        if frame_changed && !self.card.is_invalid() {
            // SAFETY: 卡片由本层创建，SWP_NOACTIVATE 保持不抢焦点。
            let _ = unsafe {
                SetWindowPos(
                    self.card,
                    None,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            apply_card_region(self.card, width, height, dpi, high_contrast);
        }

        // 先移除新方案不再需要、或控件样式位（如进度条 PBS_MARQUEE）已变化的旧子控件。
        let mut retained = Vec::with_capacity(plan.controls.len());
        for (id, hwnd, role, indeterminate) in self.items.drain(..) {
            let reusable = plan.controls.iter().any(|placed| {
                placed.id == id
                    && placed.role == role
                    && (role != Role::Bar || placed.indeterminate == indeterminate)
            });
            if reusable {
                retained.push((id, hwnd, role, indeterminate));
            } else if !hwnd.is_invalid() {
                if focus_inside(hwnd) && !self.owner.is_invalid() {
                    // SAFETY: 被移除的子控件恰好持有焦点时，把焦点还给主画布。
                    let _ = unsafe { SetFocus(Some(self.owner)) };
                }
                // SAFETY: 控件由本层创建且不再属于当前方案。
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }

        // 仅在确实出现新增控件时获取模块句柄，避免无变化路径的多余系统调用。
        let mut instance: Option<HINSTANCE> = None;
        let mut next_items = Vec::with_capacity(plan.controls.len());
        for placed in &plan.controls {
            if let Some(pos) = retained.iter().position(|(id, _, _, _)| *id == placed.id) {
                let (id, hwnd, role, indeterminate) = retained.swap_remove(pos);
                let old_placed = self
                    .plan
                    .as_ref()
                    .and_then(|old| old.controls.iter().find(|item| item.id == id));
                if !hwnd.is_invalid() && old_placed.map(|item| item.rect) != Some(placed.rect) {
                    let (cx, cy, cw, ch) = placed.rect;
                    // SAFETY: 控件由本层创建，只改矩形不激活。
                    let _ = unsafe {
                        SetWindowPos(hwnd, None, cx, cy, cw, ch, SWP_NOZORDER | SWP_NOACTIVATE)
                    };
                }
                if role == Role::Bar {
                    let unchanged = old_placed.is_some_and(|item| {
                        item.counts == placed.counts && item.indeterminate == placed.indeterminate
                    });
                    if !unchanged {
                        apply_counts(hwnd, placed, high_contrast);
                    }
                } else if old_placed.map(|item| item.text.as_str()) != Some(placed.text.as_str()) {
                    let label = WideString::new(&placed.text);
                    // SAFETY: label 活到调用返回，hwnd 属于当前 UI 线程。
                    let _ = unsafe { SetWindowTextW(hwnd, label.pcwstr()) };
                }
                next_items.push((id, hwnd, role, indeterminate));
            } else {
                let inst = match instance {
                    Some(inst) => inst,
                    None => {
                        // SAFETY: 读取当前进程模块句柄。
                        let module =
                            unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
                        let inst = HINSTANCE(module.0);
                        instance = Some(inst);
                        inst
                    }
                };
                let hwnd = create_child(self.card, placed, &self.fonts, high_contrast, inst)?;
                next_items.push((placed.id, hwnd, placed.role, placed.indeterminate));
            }
        }
        self.items = next_items;
        self.plan = Some(plan.clone());
        if frame_changed && !self.card.is_invalid() {
            // SAFETY: 卡片尺寸变更后整卡重绘，避免旧边框残留。
            let _ = unsafe { InvalidateRect(Some(self.card), None, true) };
        }
        Ok(())
    }
}

fn create_card(
    owner: HWND,
    plan: &Plan,
    dpi: u32,
    high_contrast: bool,
    instance: HINSTANCE,
) -> Result<HWND> {
    let name = wide(LAYER_CLASS_NAME);
    let (x, y, width, height) = plan.frame;
    // SAFETY: name 在同步 CreateWindowExW 调用期间有效；owner 属于当前 UI 线程。
    let card = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(name.as_ptr()),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_CLIPCHILDREN.0),
            x,
            y,
            width,
            height,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }
    .context("创建画布反馈层卡片窗口失败")?;
    let _ = with_card_state(card, |state| {
        state.kind = plan.kind;
        state.dpi = dpi.max(96);
    });
    apply_card_region(card, width, height, dpi, high_contrast);
    // SAFETY: SW_SHOWNA 只显示不激活，不夺取键盘焦点。
    let _ = unsafe { ShowWindow(card, SW_SHOWNA) };
    Ok(card)
}

fn control_style(role: Role, indeterminate: bool, high_contrast: bool) -> (PCWSTR, WINDOW_STYLE) {
    match role {
        Role::Heading | Role::Line | Role::Readout => (
            w!("STATIC"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_GROUP.0 | SS_ENDELLIPSIS),
        ),
        Role::Bar => {
            let marquee = if indeterminate { PBS_MARQUEE } else { 0 };
            (
                w!("msctls_progress32"),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | PBS_SMOOTH | marquee),
            )
        }
        Role::Button => {
            let button_style = if high_contrast {
                BS_PUSHBUTTON as u32
            } else {
                BS_OWNERDRAW as u32
            };
            (
                w!("BUTTON"),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | button_style),
            )
        }
    }
}

fn create_child(
    card: HWND,
    placed: &Placed,
    fonts: &Fonts,
    high_contrast: bool,
    instance: HINSTANCE,
) -> Result<HWND> {
    let (class, style) = control_style(placed.role, placed.indeterminate, high_contrast);
    let label = WideString::new(&placed.text);
    let (x, y, width, height) = placed.rect;
    // SAFETY: class 为静态宽串，label 活到 CreateWindowExW 返回；card 属于当前 UI 线程。
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class,
            label.pcwstr(),
            style,
            x,
            y,
            width,
            height,
            Some(card),
            Some(HMENU(placed.id as *mut core::ffi::c_void)),
            Some(instance),
            None,
        )
    }
    .context("创建画布反馈层子控件失败")?;
    let font = fonts.font_for(placed.role);
    if !font.is_invalid() {
        // SAFETY: font 由 Fonts 持有，析构顺序保证先拆子控件再删字体。
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(windows::Win32::Foundation::LPARAM(1)),
            );
        }
    }
    if placed.role == Role::Bar {
        if !high_contrast {
            // SAFETY: hwnd 为本层创建的进度条子控件；子类在 WM_NCDESTROY 自卸载并停定时器。
            let _ = unsafe {
                SetWindowSubclass(
                    hwnd,
                    Some(progress_subclass),
                    PROGRESS_SUBCLASS_ID,
                    usize::from(placed.indeterminate),
                )
            };
        }
        apply_counts(hwnd, placed, high_contrast);
    } else if placed.role == Role::Button {
        // SAFETY: hwnd 为当前 UI 线程创建的原生 BUTTON 子控件；子类过程在 WM_NCDESTROY 自卸载，
        // 仅记录鼠标/键盘来源与 Tab/Esc/Enter 导航，不持有任何外部指针。
        let _ = unsafe { SetWindowSubclass(hwnd, Some(button_subclass), BUTTON_SUBCLASS_ID, 0) };
    }
    Ok(hwnd)
}

fn apply_counts(hwnd: HWND, placed: &Placed, high_contrast: bool) {
    // SAFETY: hwnd 是本层创建的进度条控件，消息只写自身范围、进度值与定时器。
    unsafe {
        if placed.indeterminate {
            let _ = SendMessageW(
                hwnd,
                PBM_SETMARQUEE,
                Some(WPARAM(1)),
                Some(windows::Win32::Foundation::LPARAM(30)),
            );
            if !high_contrast {
                let _ = SetTimer(Some(hwnd), PROGRESS_MARQUEE_TIMER, 30, None);
            }
            return;
        }
        let _ = KillTimer(Some(hwnd), PROGRESS_MARQUEE_TIMER);
        let _ = SendMessageW(hwnd, PBM_SETMARQUEE, Some(WPARAM(0)), None);
        let (done, total) = placed.counts;
        let total = total.max(1);
        let _ = SendMessageW(
            hwnd,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(windows::Win32::Foundation::LPARAM(total as isize)),
        );
        let _ = SendMessageW(
            hwnd,
            PBM_SETPOS,
            Some(WPARAM(done.min(total) as usize)),
            None,
        );
        if !high_contrast {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

#[derive(Default)]
struct Fonts {
    dpi: u32,
    locale: Option<crate::i18n::Locale>,
    /// 这批字体用的抗锯齿质量档覆盖（`None` = 跟随系统）。它决定卡片文字的像素，
    /// 不进缓存键的话，切换高对比度会沿用旧质量档，`body_line`/`heading_line` 也停在旧度量上。
    quality: Option<windows::Win32::Graphics::Gdi::FONT_QUALITY>,
    message: Option<FontSet>,
    body_line: i32,
    heading_line: i32,
}

impl Fonts {
    /// `high_contrast` 必须进缓存键，也必须决定质量档：高对比度下卡片退回系统配色，
    /// 字体质量就该跟着系统走；常规主题下卡片是炭灰深底，浅字要灰度抗锯齿才不带彩边。
    fn ensure(&mut self, dpi: u32, high_contrast: bool) {
        let dpi = dpi.max(96);
        let locale = crate::i18n::current_locale();
        let quality = font::dark_surface_quality(high_contrast, font::font_smoothing_enabled());
        if self.dpi == dpi
            && self.locale == Some(locale)
            && self.quality == quality
            && self.message.is_some()
        {
            return;
        }
        self.clear();
        let set = FontSet::with_quality(dpi, quality);
        self.body_line = measured_line_dip(set.regular(), Tier::Body, dpi);
        self.heading_line = measured_line_dip(set.semibold(), Tier::Heading, dpi);
        self.message = Some(set);
        self.dpi = dpi;
        self.locale = Some(locale);
        self.quality = quality;
    }

    fn font_for(&self, role: Role) -> HFONT {
        let Some(set) = self.message.as_ref() else {
            return HFONT::default();
        };
        match role {
            Role::Heading => set.semibold(),
            _ => set.regular(),
        }
    }

    fn handle(&self, tier: Tier) -> HFONT {
        match tier {
            Tier::Heading => self
                .message
                .as_ref()
                .map_or(HFONT::default(), FontSet::semibold),
            Tier::Body => self
                .message
                .as_ref()
                .map_or(HFONT::default(), FontSet::regular),
        }
    }

    fn clear(&mut self) {
        self.message = None;
        self.body_line = 0;
        self.heading_line = 0;
        self.dpi = 0;
    }
}

impl Measure for Fonts {
    fn width_dip(&self, text: &str, tier: Tier) -> i32 {
        let handle = self.handle(tier);
        if handle.is_invalid() {
            return text_dip(text, tier.nominal_dip());
        }
        let pixels = font::text_width(handle, text);
        if pixels <= 0 {
            return text_dip(text, tier.nominal_dip());
        }
        unpip_up(pixels, self.dpi)
    }

    fn line_dip(&self, tier: Tier) -> i32 {
        match tier {
            Tier::Heading => self.heading_line,
            Tier::Body => self.body_line,
        }
        .max(1)
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        self.clear();
    }
}

fn measured_line_dip(handle: HFONT, tier: Tier, dpi: u32) -> i32 {
    let pixels = font::line_height(handle);
    if pixels <= 0 {
        return estimated_line_dip(tier.nominal_dip());
    }
    unpip_up(pixels, dpi)
}

impl Drop for Notices {
    fn drop(&mut self) {
        self.destroy();
    }
}

// ---------------------------------------------------------------------------
// 单测：纯逻辑 + 生产字体实测
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const ESTIMATE: EstimateMeasurer = EstimateMeasurer;

    fn client(width: i32, height: i32) -> Rect {
        (0, 0, width, height)
    }

    fn progress(subject: &str, heading: PageKey) -> Notice {
        Notice::Progress {
            heading,
            subject: subject.to_owned(),
            done: Some(13_760),
            total: Some(32_768),
            unit: PageKey::UnitRows,
        }
    }

    fn playback(frames: usize) -> Notice {
        Notice::Playback {
            paused: true,
            frame: 0,
            frames,
        }
    }

    fn alert(heading: PageKey) -> Notice {
        alert_with_occurrence(1, heading)
    }

    fn alert_with_occurrence(occurrence: u64, heading: PageKey) -> Notice {
        Notice::Alert {
            occurrence,
            heading,
            summary: "01-valley.jpg · 图像数据无法读取".to_owned(),
            detail: Some("Could not read image data.".to_owned()),
        }
    }

    fn every_notice() -> Vec<Notice> {
        vec![
            progress("山脊全景.tif", PageKey::StatusScanning),
            Notice::Progress {
                heading: PageKey::StatusOpening,
                subject: "slow-photo.png".to_owned(),
                done: None,
                total: None,
                unit: PageKey::UnitImages,
            },
            playback(5),
            playback(0),
            alert(PageKey::ErrorImageHeading),
            alert(PageKey::ErrorFolderHeading),
            alert(PageKey::ErrorCopyHeading),
        ]
    }

    fn assert_contained(plan: &Plan, client: Rect) {
        let (cx, cy, cw, ch) = client;
        let (x, y, w, h) = plan.frame;
        assert!(x >= cx && y >= cy, "卡片原点跑负了：{plan:?}");
        assert!(
            x + w <= cx + cw && y + h <= cy + ch,
            "卡片画出客户区：card={:?} client={:?}",
            plan.frame,
            client
        );
        for item in &plan.controls {
            assert!(item.rect.0 >= 0 && item.rect.1 >= 0);
            assert!(item.rect.2 > 0 && item.rect.3 > 0);
            assert!(item.rect.0 + item.rect.2 <= w && item.rect.1 + item.rect.3 <= h);
        }
    }

    #[test]
    fn layout_clamps_inside_client_area() {
        for dpi in [96u32, 144, 192] {
            for (width, height) in [(360, 240), (1280, 720), (200, 160), (360, 90), (64, 64)] {
                for notice in every_notice() {
                    let kind = notice.kind();
                    let sheet = Sheet::build(&notice, true);
                    let area = client(width, height);
                    if let Some(plan) = layout(kind, &sheet, area, dpi, &ESTIMATE) {
                        assert_contained(&plan, area);
                    }
                }
            }
        }
        let narrow = layout(
            Kind::Progress,
            &Sheet::build(&progress("山脊全景.tif", PageKey::StatusScanning), false),
            client(260, 240),
            192,
            &ESTIMATE,
        )
        .expect("窄窗应降级但保留进度条");
        assert!(narrow.degraded);
        assert!(
            narrow
                .controls
                .iter()
                .any(|item| item.id == ID_PROGRESS_BAR)
        );
        assert_contained(&narrow, client(260, 240));
    }

    #[test]
    fn progress_bar_is_compact_and_marquee_uses_pbs_marquee() {
        let simple = Notice::Progress {
            heading: PageKey::StatusOpening,
            subject: "photo.png".to_owned(),
            done: None,
            total: None,
            unit: PageKey::UnitImages,
        };
        let sheet = Sheet::build(&simple, false);
        assert!(sheet.buttons.is_empty(), "紧凑进度条不放多余按钮");
        assert!(sheet.heading.text.contains("photo.png"));
        assert!(sheet.lines.is_empty(), "无总数进度条收拢为一行文案");
        let (_, style_marquee) = control_style(Role::Bar, true, false);
        let (_, style_counted) = control_style(Role::Bar, false, false);
        assert_ne!(style_marquee.0 & PBS_MARQUEE, 0);
        assert_eq!(style_counted.0 & PBS_MARQUEE, 0);
        let (_, style_hud_btn) = control_style(Role::Button, false, false);
        let (_, style_hc_btn) = control_style(Role::Button, false, true);
        assert_ne!(style_hud_btn.0 & BS_OWNERDRAW as u32, 0);
        assert_eq!(style_hc_btn.0 & BS_OWNERDRAW as u32, 0);
    }

    #[test]
    fn dismissed_alert_only_hides_its_own_occurrence() {
        let first = alert_with_occurrence(1, PageKey::ErrorImageHeading);
        let key = first.dismiss_key().expect("失败卡必须可关闭");
        assert_eq!(desired_kind(Some(&first), Some(&key)), None);
        // 再次独立触发完全相同的错误（新的 occurrence）必须重新显示，不再被上次关闭隐藏。
        let same_error_again = alert_with_occurrence(2, PageKey::ErrorImageHeading);
        assert_ne!(key, same_error_again.dismiss_key().unwrap());
        assert_eq!(
            desired_kind(Some(&same_error_again), Some(&key)),
            Some(Kind::Alert)
        );
        assert_eq!(
            desired_kind(
                Some(&progress("a.tif", PageKey::StatusScanning)),
                Some(&key)
            ),
            Some(Kind::Progress)
        );
        assert_eq!(playback(5).dismiss_key(), None);
        assert_eq!(
            progress("a.tif", PageKey::StatusScanning).dismiss_key(),
            None
        );
    }

    #[test]
    fn intent_ids_are_unique_and_total() {
        assert_eq!(INTENT_IDS.len(), ALL_INTENTS.len());
        let mut ids: Vec<u32> = INTENT_IDS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        for pair in ids.windows(2) {
            assert_ne!(pair[0], pair[1]);
        }
        for intent in ALL_INTENTS {
            assert_eq!(
                INTENT_IDS
                    .iter()
                    .filter(|(_, known)| *known == intent)
                    .count(),
                1
            );
        }
        for (id, _) in INTENT_IDS {
            assert!(in_segment(id));
        }
        assert!(intent_of(ID_ALERT_DETAILS).is_none());
        assert_eq!(intent_of(1), None);
        assert_eq!(intent_of(401), None);
    }

    #[test]
    fn zero_frame_count_draws_no_readout() {
        let sheet = Sheet::build(&playback(0), false);
        assert!(sheet.readout.is_none());
        let plan =
            layout(Kind::Playback, &sheet, client(1280, 720), 96, &ESTIMATE).expect("播放条要画");
        assert!(
            !plan
                .controls
                .iter()
                .any(|item| item.role == Role::Readout || item.id == ID_TEXT_BAR_LABEL)
        );
        let ids: Vec<u32> = plan.controls.iter().map(|item| item.id).collect();
        for id in [ID_FRAME_BACK, ID_TOGGLE_PLAY, ID_FRAME_FORWARD] {
            assert!(ids.contains(&id));
        }
        assert!(
            plan.controls.iter().all(|item| item.role == Role::Button),
            "播放条按钮应统一使用原生按钮而非自绘"
        );
    }

    #[test]
    fn same_content_lays_out_identically() {
        let notice = progress("山脊全景.tif", PageKey::StatusScanning);
        let sheet = Sheet::build(&notice, false);
        let area = client(1280, 720);
        let first = layout(Kind::Progress, &sheet, area, 144, &ESTIMATE);
        let second = layout(Kind::Progress, &sheet, area, 144, &ESTIMATE);
        assert_eq!(first, second);
    }

    /// 质量档判据本身：四种组合各自的落点。刻意不读系统状态，全部走参数，
    /// 这样换机器、换主题都不会让这条用例变成随机数。
    #[test]
    fn dark_surface_quality_only_overrides_on_the_dark_card() {
        use windows::Win32::Graphics::Gdi::{ANTIALIASED_QUALITY, CLEARTYPE_QUALITY};
        // 常规主题 + 开着平滑：这是唯一该接管的情况。
        assert_eq!(
            font::dark_surface_quality(false, true),
            Some(ANTIALIASED_QUALITY)
        );
        // 高对比度：不动。用户在辅助功能里给自己定的东西，程序不替他改。
        assert_eq!(font::dark_surface_quality(true, true), None);
        // 关掉字体平滑：不动，此时系统本来就是非子像素，没有彩边可去。
        assert_eq!(font::dark_surface_quality(false, false), None);
        assert_eq!(font::dark_surface_quality(true, false), None);
        // 这条断言钉的是「我们没把质量档改成 ClearType」——上面三条若被改成 Some(CLEARTYPE_*)
        // 就会在这里连带红，而不是靠肉眼看图发现。
        assert_ne!(
            font::dark_surface_quality(false, true),
            Some(CLEARTYPE_QUALITY)
        );
    }

    /// 暗房卡片的像素级证据：用本模块真正建出来的字体，在卡片实际底色上画一行白字，
    /// 彩边像素必须为 0。同一处强制改用 ClearType 档画一遍作为对照组，彩边必须明显大于 0
    /// ——对照组也是 0 就说明这块测量根本没牙，断言是空转的。
    #[test]
    fn dark_card_text_draws_without_subpixel_fringing() {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CreateCompatibleDC,
            CreateDIBSection, DIB_RGB_COLORS, DT_LEFT, DT_SINGLELINE, DeleteDC, DeleteObject,
            HGDIOBJ, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        };
        const W: i32 = 640;
        const H: i32 = 96;
        let sample = "已暂停 · landscape-sample-001.png";
        let surface = HudPalette::resolve(false).surface;

        let fringe = |build: &dyn Fn() -> HFONT| -> usize {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: W,
                    biHeight: -H,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: 内存 DC 与本线程配对创建与删除；pixels 由 CreateDIBSection 分配，
            // 大小与 W*H*4 一致，只在本闭包内读写。
            unsafe {
                let dc = CreateCompatibleDC(None);
                let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)
                    .expect("应能建出 32bpp DIB");
                let bytes = (W * H * 4) as usize;
                let data = std::slice::from_raw_parts_mut(pixels as *mut u8, bytes);
                let r = (surface & 0xff) as u8;
                let g = ((surface >> 8) & 0xff) as u8;
                let b = ((surface >> 16) & 0xff) as u8;
                for chunk in data.chunks_mut(4) {
                    chunk[0] = b;
                    chunk[1] = g;
                    chunk[2] = r;
                    chunk[3] = 0xff;
                }
                // 必须把这块 DIB 选进内存 DC，否则字是画在 DC 自带的 1×1 单色位图上，
                // 下面这片缓冲区永远保持底色，彩边测出来恒为 0，两条断言都会空转通过。
                let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
                let font = build();
                let old_font = SelectObject(dc, HGDIOBJ(font.0));
                let mut rect = windows::Win32::Foundation::RECT {
                    left: 8,
                    top: 8,
                    right: W,
                    bottom: H,
                };
                let mut units: Vec<u16> = sample.encode_utf16().collect();
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                let _ = DrawTextW(dc, &mut units, &raw mut rect, DT_SINGLELINE | DT_LEFT);
                let mut counted = 0usize;
                for y in 0..H {
                    for x in 0..W {
                        let i = ((y * W + x) * 4) as usize;
                        let (b, g, r) = (data[i] as i32, data[i + 1] as i32, data[i + 2] as i32);
                        if (r - g).abs().max((b - g).abs()) > 30 {
                            counted += 1;
                        }
                    }
                }
                SelectObject(dc, old_font);
                SelectObject(dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(font.0));
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                counted
            }
        };

        // 生产通路：卡片实际用的那套字体。
        let mut fonts = Fonts::default();
        fonts.ensure(168, false);
        let handle = fonts.handle(Tier::Body);
        let production = fringe(&|| handle);
        assert_eq!(
            production, 0,
            "暗房卡片的字体在炭灰底上仍有 {production} 个彩边像素"
        );

        // 对照组：强制 ClearType，必须能量出彩边，否则上面那条 0 是空转出来的。
        let control = fringe(&|| {
            font::create_font_with_quality(168, font::WEIGHT_REGULAR, Some(CLEARTYPE_QUALITY))
        });
        assert!(
            control > 0,
            "对照组彩边为 0，说明这块测量抓不到 ClearType 的彩边，上面的断言没有牙"
        );
    }

    #[test]
    fn production_measure_reads_the_real_font() {
        let mut fonts = Fonts::default();
        fonts.ensure(96, false);
        let sample = "正在读取图像数据 · landscape-sample-001.png";
        let expected_px = font::text_width(fonts.handle(Tier::Heading), sample);
        assert!(expected_px > 0);
        assert_eq!(
            fonts.width_dip(sample, Tier::Heading),
            unpip_up(expected_px, 96)
        );
        let plan = layout(
            Kind::Progress,
            &Sheet::build(
                &progress("landscape-sample-001.png", PageKey::StatusScanning),
                false,
            ),
            client(1280, 720),
            96,
            &fonts,
        )
        .expect("生产量尺应能排出进度条");
        assert_contained(&plan, client(1280, 720));
    }

    #[test]
    fn readout_groups_thousands_and_keeps_unit() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_000), "1,000");
        assert_eq!(group_thousands(13_760), "13,760");
    }

    struct HiddenOwner(HWND);
    impl Drop for HiddenOwner {
        fn drop(&mut self) {
            // SAFETY: 测试独占隐藏宿主窗口，归本线程销毁。
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    impl HiddenOwner {
        fn new() -> Self {
            // SAFETY: 创建隐藏宿主窗口供 Notices 子窗口挂接，不显示也不抢前台。
            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("notice-test-owner"),
                    WS_CLIPCHILDREN,
                    0,
                    0,
                    800,
                    600,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("测试宿主窗口应可创建");
            Self(hwnd)
        }
    }

    #[test]
    fn fullscreen_dpi_change_refreshes_notices_checker_and_output_without_resize() -> Result<()> {
        use crate::window::{create_main_window, fullscreen, monitor_physical_size, window_dpi};
        use windows::Win32::UI::{
            Input::KeyboardAndMouse::VK_F11,
            WindowsAndMessaging::{IsWindowVisible, WM_DPICHANGED},
        };

        let _dpi = fullscreen::tests::Dpi::new();
        let (shared, _wake) = crate::app::tests::test_shared()?;
        let mut context = crate::app::tests::window_context(shared.clone());
        // 隐藏主窗口先于 context 析构，窗口过程始终能访问原来的 Box。
        let owner = HiddenOwner(create_main_window(&mut context)?);
        let hwnd = owner.0;
        // SAFETY: 本线程只向自有的隐藏窗口同步发送 F11，不调用显示窗口的入口。
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_F11.0 as usize)), None) };
        assert!(context.fullscreen.is_fullscreen());
        let bounds = fullscreen::window_rect(hwnd)?;
        let dpi = window_dpi(hwnd);
        let (width, height) = monitor_physical_size(hwnd, &shared).unwrap();
        assert_eq!(
            (bounds.right - bounds.left, bounds.bottom - bounds.top),
            (width as i32, height as i32)
        );
        let cell = crate::checker::cell_px_for_screen(width, height, dpi);
        let notice = progress("a.png", PageKey::StatusScanning);
        context.notices.sync(hwnd, Some(&notice))?;
        assert!(!context.notices.card_hwnd().is_invalid());

        // 注入上一屏留下的字体、格宽和显示器标识。合成消息不会改变系统 DPI。
        context.notices.fonts.dpi = dpi + 48;
        shared.set_checker_cell_px(if cell == 32 { 48 } else { 32 });
        shared.update_monitor(0);
        assert!(shared.take_output_change());
        let mut suggested = RECT {
            right: 500,
            bottom: 300,
            ..Default::default()
        };
        // SAFETY: 同线程同步调用，栈上的 RECT 在消息处理结束前有效。
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM((dpi | dpi << 16) as usize)),
                Some(LPARAM((&raw mut suggested) as isize)),
            )
        };
        // SAFETY: owner 仍持有本线程的隐藏主窗口。
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert_eq!(fullscreen::window_rect(hwnd)?, bounds);
        assert!(!context.notices.card_hwnd().is_invalid());
        assert_eq!(
            (
                context.notices.fonts.dpi,
                shared.current_snapshot().checker_cell_px,
                shared.take_output_change()
            ),
            (dpi, cell, true),
        );
        Ok(())
    }

    /// B6 与 B10：进度提示从短名不定进度切到长名确定进度时，原地复用 `card` HWND 不闪烁重建；
    /// 字体失配（DPI 或语言变更）时先拆除引用旧字体的子控件再替换 `FontSet`。
    #[test]
    fn progress_updates_in_place_preserving_card_hwnd_and_rebuilds_fonts_safely() {
        let owner = HiddenOwner::new();
        let mut notices = Notices::default();
        let first = Notice::Progress {
            subject: "a.png".to_owned(),
            heading: PageKey::StatusScanning,
            done: None,
            total: None,
            unit: PageKey::UnitImages,
        };
        notices.sync(owner.0, Some(&first)).unwrap();
        let first_card = notices.card_hwnd();
        assert!(!first_card.is_invalid(), "进度卡片窗口应已创建");
        assert!(notices.control_hwnd(ID_PROGRESS_BAR).is_some());

        // 切到更长文件名并从 marquee 转为确定计数：卡片 HWND 必须保持不变。
        let second = Notice::Progress {
            subject: "very-long-photograph-archive-page-00012.tif".to_owned(),
            heading: PageKey::StatusScanning,
            done: Some(320),
            total: Some(1000),
            unit: PageKey::UnitRows,
        };
        notices.sync(owner.0, Some(&second)).unwrap();
        assert_eq!(
            notices.card_hwnd(),
            first_card,
            "进度内容与宽度变化时应原地更新，不应销毁重建卡片 HWND"
        );
        assert!(notices.control_hwnd(ID_PROGRESS_BAR).is_some());

        // 模拟 DPI 过期：reconcile 必须先拆除旧子控件再释放/重建 FontSet，不留失效字体引用。
        notices.fonts.dpi = notices.fonts.dpi.saturating_add(48);
        let third = Notice::Progress {
            subject: "very-long-photograph-archive-page-00012.tif".to_owned(),
            heading: PageKey::StatusScanning,
            done: Some(640),
            total: Some(1000),
            unit: PageKey::UnitRows,
        };
        notices.sync(owner.0, Some(&third)).unwrap();
        assert!(!notices.card_hwnd().is_invalid());
        // SAFETY: owner.0 为本测试线程持有的宿主窗口，GetDpiForWindow 只读其 DPI。
        let expected_dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(owner.0) }.max(96);
        assert_eq!(notices.fonts.dpi, expected_dpi);
        notices.destroy();
        assert!(notices.card_hwnd().is_invalid());
    }

    /// B4：鼠标点击暂停态播放条按钮后应立刻把键盘焦点还给主画布；键盘 Tab 仍可进入控制条按钮。
    #[test]
    fn playback_bar_mouse_click_returns_focus_to_owner_while_tab_focuses_buttons() {
        use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;

        let owner = HiddenOwner::new();
        let mut notices = Notices::default();
        let bar = playback(4);
        notices.sync(owner.0, Some(&bar)).unwrap();
        let card = notices.card_hwnd();
        let next_btn = notices
            .control_hwnd(ID_FRAME_FORWARD)
            .expect("暂停态播放条必须存在下一帧按钮");

        // 键盘路径：Tab 入口可以把焦点送入控制条首个按钮。
        assert!(notices.focus_first_button());
        assert!(focus_inside(card));

        // 鼠标路径：点击「下一帧」后通知发出且焦点归还宿主画布，不残留在按钮上。
        // SAFETY: next_btn 和 card 归当前测试线程所有。
        unsafe {
            let _ = SetFocus(Some(next_btn));
            let _ = SendMessageW(next_btn, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(
                card,
                WM_COMMAND,
                Some(WPARAM(ID_FRAME_FORWARD as usize)),
                Some(LPARAM(next_btn.0 as isize)),
            );
        }
        assert!(
            !focus_inside(card),
            "鼠标点击播放条按钮后焦点不应停留在提示卡片内部"
        );
        // SAFETY: GetFocus 只读当前线程焦点窗口，无指针解引用。
        let focused = unsafe { GetFocus() };
        assert_eq!(focused, owner.0, "鼠标点击播放条按钮后焦点应归还给主画布");
        notices.destroy();
    }

    fn contrast_ratio(fg: u32, bg: u32) -> f64 {
        fn channel(byte: u8) -> f64 {
            let s = f64::from(byte) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        fn luminance(color: u32) -> f64 {
            let r = (color & 0xFF) as u8;
            let g = ((color >> 8) & 0xFF) as u8;
            let b = ((color >> 16) & 0xFF) as u8;
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        }
        let l1 = luminance(fg);
        let l2 = luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// 暗房画布 HUD 必须满足 WCAG 对比度下限，且高对比度开启时完整回落到系统色。
    #[test]
    fn darkroom_hud_palette_meets_wcag_contrast_and_high_contrast_uses_system_colors() {
        let dark = HudPalette::resolve(false);
        assert!(!dark.high_contrast);
        assert!(
            contrast_ratio(dark.text_primary, dark.surface) >= 7.0,
            "主文案相对暗房底色对比度应达到 AAA"
        );
        assert!(
            contrast_ratio(dark.text_secondary, dark.surface) >= 4.5,
            "次要文案相对暗房底色对比度应达到 AA"
        );
        assert!(
            contrast_ratio(dark.text_primary, dark.btn_surface) >= 7.0,
            "常规按钮文字对比度应充足"
        );
        assert!(
            contrast_ratio(dark.btn_primary_text, dark.btn_primary) >= 4.5,
            "主动作按钮文字对比度应达到 AA"
        );
        assert!(
            contrast_ratio(dark.btn_primary_text, dark.btn_primary_hover) >= 4.5,
            "主动作按钮悬停态对比度应达到 AA"
        );
        assert!(
            contrast_ratio(dark.focus_ring, dark.surface) >= 3.0,
            "键盘焦点框相对底色对比度应达到 3:1"
        );

        let hc = HudPalette::resolve(true);
        assert!(hc.high_contrast);
        // SAFETY: GetSysColor 只读当前系统配色表。
        let (sys_face, sys_text) =
            unsafe { (GetSysColor(COLOR_BTNFACE), GetSysColor(COLOR_WINDOWTEXT)) };
        assert_eq!(hc.surface, sys_face);
        assert_eq!(hc.text_primary, sys_text);
    }

    /// 失败卡自动去掉与标题重复的尾缀，并在常规宽度下把全部动作按钮收进单排。
    #[test]
    fn alert_summary_deduplicates_heading_and_keeps_buttons_single_row() {
        assert_eq!(
            compact_alert_summary(
                "Unable to read archive",
                "broken-archive.cbz · Unable to read archive"
            ),
            "broken-archive.cbz"
        );
        assert_eq!(
            compact_alert_summary("这张图片无法打开", "01-valley.jpg · 图像数据无法读取"),
            "01-valley.jpg · 图像数据无法读取"
        );
        let notice = Notice::Alert {
            occurrence: 1,
            heading: PageKey::ErrorArchiveOpenFailed,
            summary: format!(
                "broken-archive.cbz · {}",
                p(PageKey::ErrorArchiveOpenFailed)
            ),
            detail: Some("invalid zip".to_owned()),
        };
        let sheet = Sheet::build(&notice, false);
        assert_eq!(sheet.lines.len(), 1);
        assert_eq!(sheet.lines[0].text, "broken-archive.cbz");
        let plan =
            layout(Kind::Alert, &sheet, client(1280, 720), 96, &ESTIMATE).expect("失败卡要排出");
        let button_tops: Vec<i32> = plan
            .controls
            .iter()
            .filter(|item| item.role == Role::Button)
            .map(|item| item.rect.1)
            .collect();
        assert_eq!(button_tops.len(), 4);
        assert!(
            button_tops.iter().all(|&y| y == button_tops[0]),
            "常规窗口宽度下失败卡 4 颗动作按钮应排在同一行：{button_tops:?}"
        );
    }
}
