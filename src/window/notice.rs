//! 画布上的反馈层：空窗口提示、加载/构建进度卡、动画播放控制条、失败提示卡。
//!
//! 为什么用 Win32 子窗口而不是在 D3D 里画字：这四块内容全是**文字加按钮**。走 GPU 就得再养一套
//! 字体图集、命中测试与焦点环，三套外观（浅色 / 深色 / 高对比度）还要各自保证对比度。换成
//! `STATIC` / `BUTTON` / `msctls_progress32` 之后，字形缓存、空格与 Enter 激活、焦点框、
//! 高对比度回退全部由系统负责，本层只回答三件事：**该不该显示、显示在哪、按下算哪个动作**。
//!
//! 真相归属：该显示哪一块由 `src/app.rs::desired_feedback` 决定，本层只把交来的 `Notice`
//! 物化一次，不推断「有没有图」「读到哪一步」。
//!
//! **有图时不得出现空态**（定稿硬约束）是本层唯一的自主否决：`desired_kind` 把「画布上是否已经
//! 有画面」和 `Notice` 的类型一起判。主控算错、或者上一张空态卡还没收掉，这里也不会把「打开一张
//! 图片」压到用户的照片上。`empty_state_never_shows_with_image` 钉住这条。
//!
//! 生命周期：`sync` 幂等（内容不变就不重建任何句柄，只改文本与进度值）、`relayout` 只管位置、
//! `command` 只认自己创建的控件 ID、`destroy` 可重复调用、`Drop` 兜底。
//!
//! # 命令号段
//!
//! 本层控件 ID 一律落在 **600..=699**。已经占用的号段：`window::OPEN_COMMAND = 1`、画布右键
//! `CONTEXT_BASE = 400` 起的九项（400..409）、`window/menu_bar.rs` 的 20–39 / 100–107 /
//! 200–219 / 250–279 / 300–319。`command` 要求该号**此刻确实挂在当前卡片上**（见
//! `Notices::items`），再查 `INTENT_IDS`，因此同号的菜单或 accelerator 通知不会被本层解释。
//! 段内另有一条约定：`ID_ALERT_DETAILS`（631）是层内开关（展开/收起错误原文），不映射成任何
//! `NoticeIntent`，所以它故意不进 `INTENT_IDS`。
//!
//! # 不抢前台
//!
//! 本文件不调用 `SetForegroundWindow`，也不调用 `SetFocus`。卡片与子控件都带 `WS_CHILD`，卡片
//! 创建时先不带 `WS_VISIBLE`，等子控件齐了再 `ShowWindow(SW_SHOWNA)`（显示但不激活）；移动一律
//! 带 `SWP_NOACTIVATE`。子窗口的创建与显示不会激活顶层窗口，宿主不在前台时本层也不会把它拉到
//! 前台。按钮带 `WS_TABSTOP` 进 Tab 环，但卡片出现时不夺键盘焦点。
//!
//! # 已知边界（留给真机验收）
//!
//! 定稿的 Tab 环把层内按钮排在菜单之后。`WS_TABSTOP` 已经就位，但真正的 Tab 循环需要主消息泵
//! 在 `TranslateMessage` 之前调一次 `IsDialogMessageW`（`src/window.rs` 归主控，本轮不改），
//! 否则 Tab 会走系统的对话框导航默认路径。

use std::ffi::c_void;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::{
        COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
    },
    // BeginPaint / EndPaint / DrawTextW / FillRect / FrameRect 都在 Gdi 模块下（0.62 的归属），
    // WindowsAndMessaging 里没有它们。
    Graphics::Gdi::{
        BeginPaint, CreateFontIndirectW, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
        DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FillRect,
        FrameRect, HBRUSH, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, SetBkColor, SetBkMode, SetTextColor,
        TRANSPARENT,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        // 进度条消息与自绘结构体在 0.62 归 Controls；`DT_*` 在 Gdi（上面那一组），
        // `SS_CENTER` / `SS_ENDELLIPSIS` 两者都不在已启用的 feature 里，见下面的本地定义。
        Controls::{
            DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, PBM_SETBARCOLOR, PBM_SETBKCOLOR,
            PBM_SETMARQUEE, PBM_SETPOS, PBM_SETRANGE32, PBS_SMOOTH,
        },
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            BS_DEFPUSHBUTTON, BS_OWNERDRAW, BS_PUSHBUTTON, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
            CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
            GetDlgCtrlID, GetParent, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
            HMENU, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassW, SW_SHOWNA, SWP_NOACTIVATE,
            SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
            ShowWindow, WINDOW_STYLE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLORDLG,
            WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY, WM_PAINT,
            WM_SETFONT, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_GROUP, WS_TABSTOP, WS_VISIBLE,
        },
    },
};
use windows::core::{PCWSTR, w};

use crate::{
    i18n::{TextKey, WideString, t},
    page_text::{PageKey, formatted, p},
    theme::{Palette, ResolvedAppearance, Rgb, apply_control_theme, readable_text_on},
    window::{
        font::{self, FontSet, WEIGHT_SEMIBOLD},
        surface,
    },
};

// ---------------------------------------------------------------------------
// 对外契约：四类反馈、按钮意图、层本身
// ---------------------------------------------------------------------------

/// 画布此刻该有的一块反馈。四类互斥，优先级由 `src/app.rs::desired_feedback` 定死。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// 没有可看的内容。`folder = true` 是「目录读到了，但里面没有可浏览的图」。
    Empty { folder: bool },
    /// 读取 / 构建进行中。`done` 与 `total` 缺任何一个都退化成忙碌条。
    Progress {
        heading: PageKey,
        subject: String,
        done: Option<u32>,
        total: Option<u32>,
        unit: PageKey,
    },
    /// 动画播放控制条。`frame` / `frames` 为 0 表示主控**故意不给**帧号：帧序号的唯一真值在
    /// `image::animation` 的有界流水线里，UI 再存一份会在步进与连播之间漂走。此时不画读数。
    Playback {
        paused: bool,
        frame: usize,
        frames: usize,
    },
    /// 一次可以继续浏览的失败。`detail` 是未经本地化的原文，只在用户点「错误详情」后显示。
    Alert {
        heading: PageKey,
        summary: String,
        detail: Option<String>,
    },
}

/// 反馈层上被按下的按钮对应到哪个**已有**动作。本层不发明第二套语义。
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

/// 画布上四块之一。布局规则、着色规则与收起记账都以它为键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Empty,
    Progress,
    Playback,
    Alert,
}

/// 八个意图的完整枚举。只喂给交叉用例（`intent_ids_are_unique_and_total`）判 `INTENT_IDS`
/// 有没有漏项，不参与任何运行时逻辑，因此正式构建里不必存在。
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
            Self::Empty { .. } => Kind::Empty,
            Self::Progress { .. } => Kind::Progress,
            Self::Playback { .. } => Kind::Playback,
            Self::Alert { .. } => Kind::Alert,
        }
    }

    /// 「同一轮」的判据，也是收起记账的键。进度卡按**当前文件名**归轮：同一张图从「正在打开
    /// 图片」走到「正在读取图像数据」仍是同一轮，不该再弹第二次卡。失败卡按**标题 + 摘要**归轮：
    /// 换一条失败就是新的一轮。空态与播放条没有可收起的按钮，返回 `None`。
    fn dismiss_key(&self) -> Option<DismissKey> {
        match self {
            Self::Progress { subject, .. } => Some(DismissKey::Progress {
                subject: subject.clone(),
            }),
            Self::Alert {
                heading, summary, ..
            } => Some(DismissKey::Alert {
                heading: *heading,
                summary: summary.clone(),
            }),
            Self::Empty { .. } | Self::Playback { .. } => None,
        }
    }
}

/// 用户点过「收起」的那一轮。
#[derive(Clone, Debug, PartialEq, Eq)]
enum DismissKey {
    Progress { subject: String },
    Alert { heading: PageKey, summary: String },
}

/// 画布上的反馈层。一个主窗口一份，只在 UI 线程上动。
#[derive(Default)]
pub(crate) struct Notices {
    /// 当前贴着的宿主窗口。宿主换了，旧句柄与旧记账整体作废。
    owner: HWND,
    /// 上一次交来的内容。`relayout` 与层内开关（收起、展开详情）靠它自己重排版面。
    want: Option<Notice>,
    appearance: ResolvedAppearance,
    /// 已物化的卡片种类。`None` 表示画布上现在干净。
    kind: Option<Kind>,
    /// 卡片容器（本层注册的窗口类）。
    card: HWND,
    /// 卡片内的子控件：`(控件 ID, 句柄, 角色)`。销毁、更新与通知过滤都靠这份记录。
    items: Vec<(u32, HWND, Role)>,
    /// 上次真正画出来的版面。几何一致时只改文本，不重建句柄。
    plan: Option<Plan>,
    /// 上次建句柄时的取色指纹。外观换了要重建：画刷与控件底色都跟着外观走。
    painted: Option<(u32, u32, u32, bool)>,
    fonts: Fonts,
    dismissed: Option<DismissKey>,
    /// 失败卡的「错误详情」是否展开。层内状态，不参与主控的真相。
    details_open: bool,
}

// ---------------------------------------------------------------------------
// 控件 ID：唯一识别与意图映射
// ---------------------------------------------------------------------------

/// 号段上下界。`command` 与本层建控件都以此为界，越界即不是本层的东西。
const ID_SEGMENT: (u32, u32) = (600, 699);

const ID_EMPTY_OPEN: u32 = 600;
const ID_RECENT_FOLDERS: u32 = 601;
const ID_PREVIOUS: u32 = 602;
const ID_NEXT: u32 = 603;
const ID_DISMISS: u32 = 610;
const ID_TOGGLE_PLAY: u32 = 620;
const ID_FRAME_BACK: u32 = 621;
const ID_FRAME_FORWARD: u32 = 622;
/// 展开 / 收起错误原文。层内自处理，**不在** `INTENT_IDS` 里。
const ID_ALERT_DETAILS: u32 = 631;

/// 静态文字与进度条的槽位号。它们不会发 `WM_COMMAND`（没带 `SS_NOTIFY`），给号是为了让着色
/// 消息能从 `GetDlgCtrlID` 反查这一格该用哪个颜色角色。
const ID_TEXT_HEADING: u32 = 640;
const ID_TEXT_SUBJECT: u32 = 641;
const ID_TEXT_READOUT: u32 = 642;
const ID_TEXT_DETAIL: u32 = 643;
const ID_TEXT_HINT: u32 = 644;
const ID_TEXT_BAR_LABEL: u32 = 645;
const ID_PROGRESS_BAR: u32 = 646;

/// 次要文字（文件名、摘要、错误原文、空态说明、播放条读数）的槽位。高对比度下
/// `palette.hint == palette.text`，由 `theme::build_palette` 保证，本层不再自己淡化。
const HINT_IDS: [u32; 5] = [
    ID_TEXT_SUBJECT,
    ID_TEXT_READOUT,
    ID_TEXT_DETAIL,
    ID_TEXT_HINT,
    ID_TEXT_BAR_LABEL,
];

/// ID → 意图。八个意图八个号，一一对应：既不会有一个号两种解释，也不会出现某个意图在画布上
/// 永远点不出来。
const INTENT_IDS: [(u32, NoticeIntent); 8] = [
    (ID_EMPTY_OPEN, NoticeIntent::Open),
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

/// `winuser.h` 的按钮点击通知码（`BN_CLICKED`）。本层只创建按钮，别的通知码不归这里解释。
const NOTIFICATION_CLICKED: u32 = 0;

/// 静态文本样式（`winuser.h`）。windows 0.62 把 `SS_*` 放在本项目没启用的
/// `Win32_System_SystemServices` 命名空间里，因此按头文件原值就地定义——这些值属于 Win32 ABI，
/// 不随 crate 版本变化。
const SS_CENTER: u32 = 0x0001;
const SS_ENDELLIPSIS: u32 = 0x4000;

// ---------------------------------------------------------------------------
// 决策：此刻允许出现哪一块
// ---------------------------------------------------------------------------

/// 决定画布上此刻**允许**出现哪一块反馈。`has_image` 是「画布上已经有画面」这件事的输入：
///
/// * 有图时永不出现空态（定稿硬约束），没有图时也不出现播放条；
/// * 进度卡与失败卡若正好命中收起记账，这一轮不再出现。
fn desired_kind(
    has_image: bool,
    want: Option<&Notice>,
    dismissed: Option<&DismissKey>,
) -> Option<Kind> {
    let notice = want?;
    let kind = notice.kind();
    if kind == Kind::Empty && has_image {
        return None;
    }
    if kind == Kind::Playback && !has_image {
        return None;
    }
    if let Some(dismissed) = dismissed {
        if notice.dismiss_key().as_ref() == Some(dismissed) {
            return None;
        }
    }
    Some(kind)
}

/// 「画布上是否已经有画面」。本层能观察到的最强证据：四类反馈里只有 `Empty` 表示没有画面，
/// 其余三类都只在有内容可看时才会交过来；`None` 表示画布干净、什么块都不该留。
/// 主控另有 `navigation.current_path` 这份真相，这里不复述它，只挡住「空态压在画面上」。
fn has_canvas_image(want: Option<&Notice>) -> bool {
    !matches!(want, None | Some(Notice::Empty { .. }))
}

// ---------------------------------------------------------------------------
// 文案：在这一步一次定稿，布局只处理字符串
// ---------------------------------------------------------------------------

/// 一行要画的文字。`center` 只影响静态文本的水平对齐。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Label {
    id: u32,
    text: String,
    center: bool,
}

/// 一颗按钮：控件 ID 与可见文案。动作由 `intent_of(id)` 查表得到，不在这里重复携带。
#[derive(Clone, PartialEq, Eq)]
struct Button {
    id: u32,
    text: String,
}

/// 一页反馈的内容模型。
#[derive(Clone, PartialEq, Eq)]
struct Sheet {
    heading: Label,
    /// 标题之下的正文行：文件名、摘要、展开后的错误原文。
    lines: Vec<Label>,
    /// 这条卡要不要画进度条，以及要不要退化成忙碌条。
    bar: bool,
    indeterminate: bool,
    /// 计数读数与进度条的数值（`bar` 为真时有效）。
    readout: Option<Label>,
    counts: (u32, u32),
    buttons: Vec<Button>,
}

impl Sheet {
    fn build(notice: &Notice, details_open: bool) -> Self {
        match notice {
            Notice::Empty { folder } => Self::empty(*folder),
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
            } => Self::alert(*heading, summary, detail.as_deref(), details_open),
        }
    }

    /// 空态：标题 + 一句说明 + 两颗按钮（设计稿 2026-12-13 §5 的 Snipaste 读法）。
    ///
    /// 文案本身不带任何对齐与字号信息：`center = false` 只说明「这两行左对齐」，标题与正文同字号、
    /// 靠字重分层级，以及按钮排在右下，都由 `layout_empty` 决定。
    /// `folder` 同时换掉标题与主按钮文案（定稿要求两条资源不共用），两颗按钮都落在已有的浏览动作上。
    fn empty(folder: bool) -> Self {
        let heading = if folder {
            PageKey::EmptyFolderHeading
        } else {
            PageKey::EmptyHeading
        };
        let primary = if folder {
            PageKey::EmptyOpenAnother
        } else {
            PageKey::EmptySelectFile
        };
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: p(heading).to_owned(),
                center: false,
            },
            lines: vec![Label {
                id: ID_TEXT_HINT,
                text: p(PageKey::EmptyArchiveHint).to_owned(),
                center: false,
            }],
            bar: false,
            indeterminate: false,
            readout: None,
            counts: (0, 0),
            buttons: vec![
                Button {
                    id: ID_EMPTY_OPEN,
                    text: p(primary).to_owned(),
                },
                Button {
                    id: ID_RECENT_FOLDERS,
                    text: t(TextKey::MenuRecentFolders).to_owned(),
                },
            ],
        }
    }

    /// 进度卡：阶段标题 + 文件名 + 条 + 有总数时的读数 + 收起。
    fn progress(
        heading: PageKey,
        subject: &str,
        done: Option<u32>,
        total: Option<u32>,
        unit: PageKey,
    ) -> Self {
        let counted = done.zip(total);
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: p(heading).to_owned(),
                center: false,
            },
            // 文件名与路径永不翻译，原样上屏；没有当前文件就不占一行。
            lines: if subject.is_empty() {
                Vec::new()
            } else {
                vec![Label {
                    id: ID_TEXT_SUBJECT,
                    text: subject.to_owned(),
                    center: false,
                }]
            },
            bar: true,
            // 没有总数就画忙碌条：用户需要知道「还在动」，但不该看到一条永远空着的槽。
            indeterminate: counted.is_none(),
            readout: counted.map(|(done, total)| Label {
                id: ID_TEXT_READOUT,
                text: formatted(
                    PageKey::StatusProgressValue,
                    &[&group_thousands(done), &group_thousands(total), p(unit)],
                ),
                center: false,
            }),
            counts: counted.unwrap_or((0, 0)),
            buttons: vec![Button {
                id: ID_DISMISS,
                text: p(PageKey::StatusDismiss).to_owned(),
            }],
        }
    }

    /// 播放条：三颗按钮 + 读数。`frames == 0` 时**不画读数**——帧号的唯一真值在解码侧，
    /// 这里造第二份一定漂。
    fn playback(paused: bool, frame: usize, frames: usize) -> Self {
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: p(PageKey::PlaybackGroup).to_owned(),
                center: false,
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
                center: false,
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

    /// 失败卡：标题 + 摘要 +（按需展开的原文）+ 可继续的动作。
    /// 动作按标题挑：目录读取失败给「最近文件夹 / 打开其他文件…」，图片读取失败给
    /// 「查看下一张 / 打开其他文件…」，尚不能复制只给「返回看图」（走收起记账）。
    fn alert(heading: PageKey, summary: &str, detail: Option<&str>, details_open: bool) -> Self {
        let mut buttons = vec![
            Button {
                id: ID_DISMISS,
                text: p(PageKey::ErrorDismiss).to_owned(),
            },
            Button {
                id: ID_ALERT_DETAILS,
                text: p(if heading == PageKey::ErrorCopyHeading {
                    PageKey::ErrorCause
                } else {
                    PageKey::ErrorDetails
                })
                .to_owned(),
            },
        ];
        match heading {
            PageKey::ErrorFolderHeading => buttons.extend([
                Button {
                    id: ID_RECENT_FOLDERS,
                    text: t(TextKey::MenuRecentFolders).to_owned(),
                },
                Button {
                    id: ID_EMPTY_OPEN,
                    text: p(PageKey::EmptyOpenAnother).to_owned(),
                },
            ]),
            // 复制失败不是浏览失败：没有「下一张」可给，收卡就回到看图。
            PageKey::ErrorCopyHeading => {}
            _ => buttons.extend([
                Button {
                    id: ID_NEXT,
                    text: p(PageKey::ErrorNextImage).to_owned(),
                },
                Button {
                    id: ID_EMPTY_OPEN,
                    text: p(PageKey::EmptyOpenAnother).to_owned(),
                },
            ]),
        }
        let mut lines = vec![Label {
            id: ID_TEXT_SUBJECT,
            text: summary.to_owned(),
            center: false,
        }];
        // 原文只在展开时上屏，并且不翻译：读屏与远程协助要看到同一段文本。
        if let (true, Some(text)) = (details_open, detail) {
            lines.push(Label {
                id: ID_TEXT_DETAIL,
                text: text.to_owned(),
                center: false,
            });
        }
        Self {
            heading: Label {
                id: ID_TEXT_HEADING,
                text: p(heading).to_owned(),
                center: false,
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

/// 千分位。设计稿走 `Intl.NumberFormat`，原生没有现成的分组函数，这里手写成组：
/// 进度读数要一眼能比大小（`13,760 / 32,768 行`）。
fn group_thousands(value: u32) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        // 项目 MSRV 是 1.85，`u32::is_multiple_of` 要 1.87 才稳定，这里用取模等价写法。
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

// ---------------------------------------------------------------------------
// 布局（纯函数，物理像素输出）
// ---------------------------------------------------------------------------

/// 控件角色：决定窗口类、样式、字体与着色角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// 空态卡标题：与正文同字号、字重 600 的左对齐 `STATIC`（§5「层级靠字重，不靠放大」）。
    Display,
    /// 卡片标题（`STATIC`）。
    Heading,
    /// 正文行：文件名、摘要、错误原文（`STATIC`）。
    Line,
    /// 计数读数（`STATIC`）。
    Readout,
    /// 进度条（`msctls_progress32`）。
    Bar,
    /// 跟随主题的标准按钮（`BUTTON` + `BS_PUSHBUTTON`）。
    Button,
    /// 播放条上的按钮：深底白字不随主题反转，只能自绘（`BUTTON` + `BS_OWNERDRAW`）。
    Glyph,
    /// 一张卡上的**主按钮**（`BUTTON` + `BS_DEFPUSHBUTTON`）。空态卡用它把「该点哪个」标在右下，
    /// 一张卡最多一颗——`empty_card_has_one_primary_action_right_aligned` 钉住这条。
    /// 重边框由系统画，不新增任何配色；Enter 真正触发要靠主消息泵的 `IsDialogMessageW`
    /// （见文件头「已知边界」），本层不为此抢焦点。
    Primary,
}

/// 一个已排好版的控件。`rect` 是**相对卡片客户区左上角**的物理像素。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Placed {
    id: u32,
    role: Role,
    rect: Rect,
    center: bool,
    text: String,
    /// 进度条数值 `(done, total)`，仅 `Role::Bar` 有意义。
    counts: (u32, u32),
    indeterminate: bool,
}

impl Placed {
    /// 结构指纹：ID、角色与矩形。文本不在里面——改文本不需要重建句柄。
    fn geometry(&self) -> (u32, u8, Rect) {
        (self.id, role_code(self.role), self.rect)
    }
}

fn role_code(role: Role) -> u8 {
    match role {
        Role::Display => 0,
        Role::Heading => 1,
        Role::Line => 2,
        Role::Readout => 3,
        Role::Bar => 4,
        Role::Button => 5,
        Role::Glyph => 6,
        Role::Primary => 7,
    }
}

/// 一次排版的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Plan {
    kind: Kind,
    /// 卡片在宿主客户区里的物理像素矩形。
    frame: Rect,
    controls: Vec<Placed>,
    /// 客户区窄到放不下整卡内容时降级：只留标题（和进度条），次要文字与动作撤下。
    degraded: bool,
}

/// 矩形 `(x, y, width, height)`。用元组而不是 RECT，方便纯函数比较与断言。
type Rect = (i32, i32, i32, i32);

/// 设计稿量出来的常数，单位一律 DIP（`DESIGN-SPEC.md` §0.3 / §5 / §14 / §15，
/// 空态一档见 `DESIGN-snipaste-ui-20261213.md` §5）。
///
/// **行高不在这里**：`HEADING_ROW / BODY_ROW / DISPLAY_ROW / DETAIL_ROW` 一组常数已删，
/// 一行多高改由 `font::line_height` 现量（§6.6）——写死的 16/20/23 与系统消息字体的真实
/// 行盒对不上，要么切字要么留出空洞。
const CARD_LEFT: i32 = 18;
const CARD_BOTTOM: i32 = 17;
const CARD_MIN_WIDTH: i32 = 260;
const CARD_MAX_WIDTH: i32 = 390;
/// 卡片与右边缘的最小留白。定稿是 `width:max-content`，贴死右边缘会被读成一条窗口分隔线。
const CARD_RIGHT_MARGIN: i32 = 8;
const CARD_PAD_X: i32 = 13;
const CARD_PAD_Y: i32 = 12;
/// 按钮自身的行高（进度卡、失败卡、播放条）。控制高度不是文字行高，仍按定稿写死。
const BUTTON_ROW: i32 = 26;
/// 错误原文块按几行算（原 `DETAIL_ROW = 42` ＝ 两行正文 + 一次行距，这里换成行数×实测行高）。
const DETAIL_ROWS: i32 = 2;
const BAR_ROW: i32 = 4;
const ROW_GAP: i32 = 6;
const BUTTON_GAP: i32 = 9;
/// 正文行之间的间距（DIP）：原版面每行后 `+2`，本轮版式不动，只把行高换成实测值。
const LINE_GAP: i32 = 2;

// --- 空态卡（§5 的 Snipaste 读法）---
/// 四周内边距（DIP）。原 `pad_x 20 / pad_y 18` 两档收成一处。
const EMPTY_PAD: i32 = 16;
/// 标题→说明的间距。
const EMPTY_HEAD_GAP: i32 = 6;
/// 说明→页脚带的间距。
const EMPTY_FOOT_GAP: i32 = 12;
/// 页脚带高度（单排按钮时）；按钮叠成两排时按实测行高长出去。
const EMPTY_FOOT_BAND: i32 = 32;
/// 页脚带里一颗按钮的高度。
const EMPTY_BUTTON_H: i32 = 24;
/// 一颗按钮的最小宽度（DIP）；实测文案再加 `2 * BUTTON_TEXT_PAD` 得到自然宽。
const BUTTON_TEXT_PAD: i32 = 12;
/// 卡片宽度上下限：内容自然宽夹在这两档之间，再让位给客户区可用宽。
const EMPTY_MIN_WIDTH: i32 = 240;
const EMPTY_MAX_WIDTH: i32 = 420;
/// 说明最多给几行。高度上限本来就会压它，这里是防病态文案把卡撑成一堵墙。
const EMPTY_HINT_MAX_LINES: i32 = 4;
/// 播放条：距底 17 DIP 居中，padding `5px 9px`，`max-width: 100% - 20px`。
const BAR_HEIGHT: i32 = 39;
const BAR_PAD_X: i32 = 9;
const BAR_GAP: i32 = 5;
const BAR_SIDE_KEEP: i32 = 10;
/// 内容宽度低于这个 DIP 值就降级。定稿没有这么窄的卡：宁可少画，也不能画出客户区。
const MIN_INNER: i32 = 132;
/// 降级卡也要保住的最小内容宽度（DIP）：一行截断的标题加一颗能点的按钮。
const MIN_DEGRADED_INNER: i32 = 96;
/// 每颗按钮的最小宽度（DIP），再窄就宁可少画一颗。
const MIN_BUTTON: i32 = 30;

/// DIP → 物理像素，四舍五入。DPI 一律取 `GetDpiForWindow(owner)`，96 为下限。
fn dip(value: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as i32;
    (value * scale + 48) / 96
}

/// 物理像素 → DIP（向下取整），用来把客户区宽度换算成排版单位。
/// 客户区要往下取整：宁可少用一 DIP，也不能算出画到界外的版面。
fn unpip(px: i32, dpi: u32) -> i32 {
    px * 96 / dpi.max(96) as i32
}

/// 物理像素 → DIP（向上取整）。实测字宽与实测行高用它：往下取整会把「刚好放得下」变成
/// 差一个像素，字就被切掉一笔——与 89e2b08 修的「筛选标签切字」同一类错。
fn unpip_up(px: i32, dpi: u32) -> i32 {
    let scale = dpi.max(96) as i32;
    (px * 96 + scale - 1) / scale
}

/// 排版要用的字号档。每档在 `Fonts` 里对应一个真实字体句柄，字宽与行高都从该字体实测。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    /// 进度 / 失败卡的阶段标题：系统消息字体按 14/12 放大，字重 600。
    Heading,
    /// 空态卡标题：与正文同字号、字重 600（§5）。
    Display,
    /// 正文、说明、读数、按钮文字：系统消息字体常规档。
    Body,
}

impl Tier {
    /// 拿不到设备上下文时估算用的名义字号（DIP）。与 `Fonts` 的三档一一对应，
    /// 只喂给 `EstimateMeasurer`，不参与生产排版。
    fn nominal_dip(self) -> i32 {
        match self {
            Tier::Heading => 14,
            Tier::Display | Tier::Body => 12,
        }
    }
}

/// 排版期间的量字口径。
///
/// * 生产路径 = [`Fonts`]：字体来自 `window::font`（系统消息字体），宽度走 `font::text_width`、
///   行高走 `font::line_height`，都是 GDI 实测值（§6.5 / §6.6）。
/// * 单元测试 = `EstimateMeasurer`（只在 `cfg(test)` 里存在）：`text_dip` 粗估 + 名义行高。
///   版面用例因此不碰设备上下文，在任何机器（包括量不到字的环境）上都可重复。
trait Measure {
    /// 单行文字宽度（DIP）。
    fn width_dip(&self, text: &str, tier: Tier) -> i32;
    /// 一行的高度（DIP）。
    fn line_dip(&self, tier: Tier) -> i32;
}

/// 字号 → 估算行高（约 1.65 倍，与改动前 CSS 的 `line-height` 同一档）。
/// 只在 GDI 量不到行高时兜底，正常排版用 `font::line_height` 的实测值。
fn estimated_line_dip(size_dip: i32) -> i32 {
    (size_dip * 165 / 100).max(size_dip)
}

/// [`Measure`] 的估算实现，只给单元测试用。生产路径不许用它——
/// `empty_card_width_is_measured_not_estimated` 用一把故意失真的量尺钉住
/// 「版面跟的是传进来的实测值，不是这组估算」。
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

/// 一段文字大概占多宽（DIP）。按「表意字一格、其余约半格」粗估，**不参与生产排版**：
/// 排版一律走 [`Measure`]（生产实现是 `font::text_width` 的 GDI 实测，§6.5）。
///
/// 留着它只为两件事：单元测试没有设备上下文，需要一个确定的字数函数把版面算式复现出来；
/// 以及 GDI 真的量不到宽时（`Measure for Fonts` 的兜底分支）版面不至于退化成 0 宽。
/// 估宽偏大偏小都不会画到客户区外——控件矩形先钳进卡片，超出部分交给 `SS_ENDELLIPSIS`
/// 与 `DT_END_ELLIPSIS`。生产量尺真的走 GDI 由 `production_measure_reads_the_real_font` 钉住，
/// 「版面用的是传进来的量尺、不是这组估算」由 `empty_card_width_is_measured_not_estimated` 钉住。
fn text_dip(text: &str, size_dip: i32) -> i32 {
    let mut units = 0i32;
    for ch in text.chars() {
        units += if (ch as u32) >= 0x2E80 { 100 } else { 58 };
    }
    (units * size_dip + 99) / 100
}

/// 每块反馈的排版参数。**只有间距与宽幅是常数**，行高一律现量（见 `Measure::line_dip`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Metrics {
    /// 标题用哪一档字体：标题行高与标题字宽都跟着它实测。
    heading: Tier,
    button_row: i32,
    pad_x: i32,
    pad_y: i32,
    min_width: i32,
    max_width: i32,
    /// 收起按钮挂在标题右侧（进度卡），还是与其它动作同排（失败卡）。
    dismiss_inline: bool,
}

fn metrics(kind: Kind) -> Metrics {
    match kind {
        Kind::Empty => Metrics {
            // §5：标题与正文同字号（层级靠字重 600），四边内缩 16，宽度夹 [240, 420]。
            heading: Tier::Display,
            button_row: EMPTY_FOOT_BAND,
            pad_x: EMPTY_PAD,
            pad_y: EMPTY_PAD,
            min_width: EMPTY_MIN_WIDTH,
            max_width: EMPTY_MAX_WIDTH,
            dismiss_inline: false,
        },
        Kind::Progress => Metrics {
            heading: Tier::Heading,
            button_row: BUTTON_ROW,
            pad_x: CARD_PAD_X,
            pad_y: CARD_PAD_Y,
            min_width: CARD_MIN_WIDTH,
            max_width: CARD_MAX_WIDTH,
            dismiss_inline: true,
        },
        Kind::Alert => Metrics {
            heading: Tier::Heading,
            button_row: BUTTON_ROW,
            pad_x: CARD_PAD_X,
            pad_y: CARD_PAD_Y,
            min_width: CARD_MIN_WIDTH,
            max_width: CARD_MAX_WIDTH,
            dismiss_inline: false,
        },
        // 播放条走独立的一横排布局，这里只取按钮行高。
        Kind::Playback => Metrics {
            heading: Tier::Body,
            button_row: BUTTON_ROW,
            pad_x: BAR_PAD_X,
            pad_y: 0,
            min_width: 120,
            max_width: CARD_MAX_WIDTH,
            dismiss_inline: false,
        },
    }
}

/// 表意字（含中日韩标点）起点：与 `text_dip` 的「表意字一格」同一档判据。
fn is_wide_char(ch: char) -> bool {
    (ch as u32) >= 0x2E80
}

/// 按「允许断行的位置」切句：表意字后面能断（一格一字），空格后面能断（空格归前一单元），
/// 拉丁词整体不拆。折行数因此与 `STATIC` 自己的折行结果一致。
fn break_units(text: &str) -> Vec<&str> {
    let mut units = Vec::new();
    let mut start = 0usize;
    for (offset, ch) in text.char_indices() {
        if ch == ' ' || is_wide_char(ch) {
            let end = offset + ch.len_utf8();
            units.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        units.push(&text[start..]);
    }
    units
}

/// 一句文案按 `inner` 宽折行需要几行（量不到宽度时按一行算）。
fn wrapped_lines(measure: &dyn Measure, tier: Tier, text: &str, inner: i32) -> i32 {
    if inner <= 0 {
        return 0;
    }
    let mut lines = 1;
    let mut used = 0;
    for unit in break_units(text) {
        let width = measure.width_dip(unit, tier);
        if width <= 0 {
            continue;
        }
        if used > 0 && used + width > inner {
            lines += 1;
            used = width;
        } else {
            used += width;
        }
    }
    lines
}

/// 把内容排版进客户区。`client` 是宿主客户区的物理像素宽高（`(0, 0, w, h)`）。
/// 返回 `None` 表示这块地方连降级卡都放不下——那就什么都不画。
///
/// `measure` 是量字口径：生产走 `Fonts`（实测），单测走 `EstimateMeasurer`（估算）。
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
        Kind::Empty => layout_empty(sheet, (width, height), dpi, measure),
        _ => layout_card(kind, sheet, (width, height), dpi, measure),
    }
}

/// 进度卡 / 失败卡。宽度按**实测**内容宽，再用 `min/max` 与客户区宽度收口；
/// 位置：贴画布左下（距左 18、距底 17）。空态卡不走这里（见 `layout_empty`）。
///
/// 本轮这张卡的版式不动，换的只有取数来源：行高与字宽来自实测（§6.5 / §6.6），
/// 于是 `HEADING_ROW / BODY_ROW / DETAIL_ROW` 三个常数从通式里消失了。
fn layout_card(
    kind: Kind,
    sheet: &Sheet,
    client: (i32, i32),
    dpi: u32,
    m: &dyn Measure,
) -> Option<Plan> {
    let (client_width, client_height) = client;
    let metrics = metrics(kind);
    let heading_row = m.line_dip(metrics.heading);
    let body_row = m.line_dip(Tier::Body);
    let detail_row = body_row * DETAIL_ROWS + LINE_GAP * (DETAIL_ROWS - 1);
    let room = unpip(client_width, dpi) - CARD_LEFT - CARD_RIGHT_MARGIN;
    if room - 2 * metrics.pad_x < MIN_DEGRADED_INNER {
        // 连「一行截断标题 + 一颗按钮」都摆不下：不画。
        return None;
    }
    let desired = desired_width(sheet, &metrics, m);
    let mut width_dip = desired
        .clamp(metrics.min_width, metrics.max_width)
        .min(room);
    let mut inner = width_dip - 2 * metrics.pad_x;
    let degraded = inner < MIN_INNER;
    if degraded {
        // 降级：丢掉次要文字与多余动作，宽度取可用最大值，别再按内容估。
        inner = room - 2 * metrics.pad_x;
        width_dip = inner + 2 * metrics.pad_x;
    }
    if inner < 24 {
        return None;
    }

    let inline_dismiss = metrics.dismiss_inline && !degraded;
    let mut cursor = metrics.pad_y;
    let mut placed: Vec<Placed> = Vec::new();
    let dismiss_width = (m.width_dip(p(PageKey::StatusDismiss), Tier::Body) + 18)
        .min(inner / 2)
        .max(28);
    placed.push(Placed {
        id: sheet.heading.id,
        role: Role::Heading,
        rect: (
            metrics.pad_x,
            cursor,
            (inner
                - if inline_dismiss {
                    dismiss_width + ROW_GAP
                } else {
                    0
                })
            .max(16),
            heading_row,
        ),
        center: sheet.heading.center,
        text: sheet.heading.text.clone(),
        counts: (0, 0),
        indeterminate: false,
    });
    if inline_dismiss {
        // 进度卡的收起入口挂在标题右侧：它是这张卡唯一的退出方式，宽度优先给足。
        placed.push(Placed {
            id: ID_DISMISS,
            role: Role::Button,
            rect: (
                metrics.pad_x + inner - dismiss_width,
                (cursor - 1).max(0),
                dismiss_width,
                metrics.button_row,
            ),
            center: true,
            text: p(PageKey::StatusDismiss).to_owned(),
            counts: (0, 0),
            indeterminate: false,
        });
    }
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
                rect: (metrics.pad_x, cursor, inner, row),
                center: line.center,
                text: line.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            cursor += row + LINE_GAP;
        }
    }
    // 进度条在降级卡里也保留：用户靠它判断「还在动」。
    if sheet.bar {
        placed.push(Placed {
            id: ID_PROGRESS_BAR,
            role: Role::Bar,
            rect: (metrics.pad_x, cursor, inner, BAR_ROW),
            center: false,
            text: String::new(),
            counts: sheet.counts,
            indeterminate: sheet.indeterminate,
        });
        cursor += BAR_ROW + ROW_GAP;
    }
    if !degraded {
        if let Some(readout) = &sheet.readout {
            placed.push(Placed {
                id: readout.id,
                role: Role::Readout,
                rect: (metrics.pad_x, cursor, inner, body_row),
                center: false,
                text: readout.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            cursor += body_row + LINE_GAP;
        }
    }

    // 动作按钮：降级时只留收起（不然卡片再也关不掉）；正常时按内容顺序横排，放不下换行。
    let mut buttons: Vec<&Button> = sheet
        .buttons
        .iter()
        .filter(|button| !(inline_dismiss && button.id == ID_DISMISS))
        .collect();
    if degraded {
        buttons.retain(|button| button.id == ID_DISMISS);
    }
    if !buttons.is_empty() {
        cursor += LINE_GAP;
        let mut x = metrics.pad_x;
        let mut row_top = cursor;
        for button in &buttons {
            let take = (m.width_dip(&button.text, Tier::Body) + 22)
                .min(inner)
                .max(MIN_BUTTON.min(inner));
            if x > metrics.pad_x && x + take > metrics.pad_x + inner {
                x = metrics.pad_x;
                row_top += metrics.button_row + ROW_GAP;
            }
            placed.push(Placed {
                id: button.id,
                role: Role::Button,
                rect: (x, row_top, take, metrics.button_row),
                center: true,
                text: button.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            x += take + BUTTON_GAP;
        }
        cursor = row_top + metrics.button_row;
    }

    let height_dip = cursor + metrics.pad_y;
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

/// 空态卡（§5 的 Snipaste 读法）。与另两类卡的三处不同：
///
/// * **对齐**：标题、说明全部左对齐（`Sheet::empty` 里 `center = false`），不再居中排成一块大字；
/// * **动作**：两颗按钮按实测文案宽排在**右下角**，主按钮（`ID_EMPTY_OPEN`）用 `BS_DEFPUSHBUTTON`，
///   一行放不下就往上叠一排——按钮永远保留，宁可卡变高；
/// * **尺寸**：宽度 = 实测内容自然宽夹 `[240, 420]`；高度内容驱动，上限取**主窗口客户区高度**
///   （不是监视器工作区：卡片贴在画布内，画布之外没有它的位置），超上限时只压说明块
///   ——少给一行折行，一行都放不下就把说明撤掉——标题与按钮不压。
fn layout_empty(sheet: &Sheet, client: (i32, i32), dpi: u32, m: &dyn Measure) -> Option<Plan> {
    let (client_width, client_height) = client;
    let metrics = metrics(Kind::Empty);
    let pad = metrics.pad_x;
    let heading_line = m.line_dip(Tier::Display);
    let body_line = m.line_dip(Tier::Body);
    // 居中卡的可用宽高：左右各留 CARD_LEFT，上下各留 CARD_BOTTOM，不贴死窗口边缘。
    let room_w = unpip(client_width, dpi) - 2 * CARD_LEFT;
    let room_h = unpip(client_height, dpi) - 2 * CARD_BOTTOM;
    if heading_line <= 0 || body_line <= 0 || room_w - 2 * pad < MIN_BUTTON {
        return None;
    }

    // 视觉顺序：次选在左、主按钮在最右（Windows 惯例）。Tab 序随之从次选开始。
    let mut ordered: Vec<&Button> = sheet
        .buttons
        .iter()
        .filter(|button| button.id != ID_EMPTY_OPEN)
        .collect();
    if let Some(primary) = sheet
        .buttons
        .iter()
        .find(|button| button.id == ID_EMPTY_OPEN)
    {
        ordered.push(primary);
    }
    let inner_room = (room_w - 2 * pad).max(1);
    // 按钮宽 = 实测文案宽 + 左右内边距，不再用等宽大方块；再窄也不低于 `MIN_BUTTON`。
    let widths: Vec<i32> = ordered
        .iter()
        .map(|button| {
            (m.width_dip(&button.text, Tier::Body) + 2 * BUTTON_TEXT_PAD)
                .clamp(MIN_BUTTON, inner_room)
        })
        .collect();
    let one_row = widths.iter().sum::<i32>() + BUTTON_GAP * widths.len().saturating_sub(1) as i32;

    // 自然宽：标题、说明整句、按钮行三条里最宽的，再加左右内边距——全部按实测。
    let mut natural = 2 * pad + one_row;
    natural = natural.max(2 * pad + m.width_dip(&sheet.heading.text, Tier::Display));
    for line in &sheet.lines {
        natural = natural.max(2 * pad + m.width_dip(&line.text, Tier::Body));
    }
    let width_dip = natural
        .clamp(metrics.min_width, metrics.max_width)
        .min(room_w);
    let inner = width_dip - 2 * pad;
    if inner < MIN_BUTTON {
        return None;
    }
    // 页脚排法：单排放得下就一排；放不下让每颗各占一排（主按钮仍在最下排右端），不裁按钮。
    let rows: Vec<Vec<usize>> = if widths.len() <= 1 || one_row <= inner {
        vec![(0..widths.len()).collect()]
    } else {
        (0..widths.len()).map(|index| vec![index]).collect()
    };
    let block_h = EMPTY_BUTTON_H * rows.len() as i32 + ROW_GAP * (rows.len() as i32 - 1).max(0);
    let foot_band = block_h.max(EMPTY_FOOT_BAND);

    // 说明块行数：先按 inner 折行算需要几行，再由高度上限往下压（只压说明）。
    let mut hints: Vec<(usize, i32)> = sheet
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            (
                index,
                wrapped_lines(m, Tier::Body, &line.text, inner).clamp(1, EMPTY_HINT_MAX_LINES),
            )
        })
        .collect();
    let fixed = 2 * pad + heading_line + EMPTY_HEAD_GAP + EMPTY_FOOT_GAP + foot_band;
    let hint_block =
        |hints: &[(usize, i32)]| -> i32 { hints.iter().map(|(_, lines)| lines * body_line).sum() };
    let mut total = fixed + hint_block(&hints);
    if total > room_h {
        // 超上限：按整行退回，先从后面那条说明退起；一行都不剩就把那一块撤掉。
        for entry in hints.iter_mut().rev() {
            if total <= room_h {
                break;
            }
            let drop = ((total - room_h) + body_line - 1)
                .div_euclid(body_line)
                .min(entry.1);
            entry.1 -= drop;
            total -= drop * body_line;
        }
        hints.retain(|(_, lines)| *lines > 0);
        total = fixed + hint_block(&hints);
    }
    if total > room_h {
        // 连「标题 + 按钮」都塞不进客户区：画一张点不到按钮的卡比不画更糟。
        return None;
    }
    let degraded = hints.len() < sheet.lines.len();

    let mut cursor = pad;
    let mut placed: Vec<Placed> = Vec::new();
    placed.push(Placed {
        id: sheet.heading.id,
        role: Role::Display,
        rect: (pad, cursor, inner, heading_line),
        center: sheet.heading.center,
        text: sheet.heading.text.clone(),
        counts: (0, 0),
        indeterminate: false,
    });
    cursor += heading_line + EMPTY_HEAD_GAP;
    for (index, lines) in &hints {
        let line = &sheet.lines[*index];
        placed.push(Placed {
            id: line.id,
            role: Role::Line,
            rect: (pad, cursor, inner, lines * body_line),
            center: line.center,
            text: line.text.clone(),
            counts: (0, 0),
            indeterminate: false,
        });
        cursor += lines * body_line;
    }
    cursor += EMPTY_FOOT_GAP;
    // 页脚带：每排内部都从右往左贴，主按钮因此落在右下角；带内多余高度上下均分，不留空边。
    let band_top = cursor + (foot_band - block_h) / 2;
    for (row_index, row) in rows.iter().enumerate() {
        let top = band_top + row_index as i32 * (EMPTY_BUTTON_H + ROW_GAP);
        let mut right = pad + inner;
        for index in row.iter().rev() {
            let button = ordered[*index];
            let width = widths[*index].min(inner);
            placed.push(Placed {
                id: button.id,
                role: if button.id == ID_EMPTY_OPEN {
                    Role::Primary
                } else {
                    Role::Button
                },
                rect: (right - width, top, width, EMPTY_BUTTON_H),
                center: true,
                text: button.text.clone(),
                counts: (0, 0),
                indeterminate: false,
            });
            right -= width + BUTTON_GAP;
        }
    }
    let frame_width = dip(width_dip, dpi);
    let frame_height = dip(total, dpi);
    let frame = clamp_frame(
        (
            (client_width - frame_width) / 2,
            (client_height - frame_height) / 2,
            frame_width,
            frame_height,
        ),
        (client_width, client_height),
    )?;
    project(Kind::Empty, Role::Display, placed, frame, dpi, degraded)
}

/// 把 DIP 版面投成物理像素：逐格 `dip` 后钳进卡片矩形，越界的整格撤掉。
/// `heading_role` 是这张卡的「最小集合」——标题都放不下，卡就没有存在的意义。
fn project(
    kind: Kind,
    heading_role: Role,
    placed: Vec<Placed>,
    frame: Rect,
    dpi: u32,
    degraded: bool,
) -> Option<Plan> {
    // 卡片被钳过（客户区太矮）时，超出卡片行界的控件整排撤掉：宁可不画，也不画出界。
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
                center: item.center,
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

/// 卡片宽度的**期望**值（DIP）。定稿是 `width:max-content`，原生没有内容尺寸可问，
/// 只能自己量：标题行、最长正文、读数、按钮行取最大，再由 260/390 与客户区宽度收口。
///
/// 宽度全部走 `Measure`（生产 = GDI 实测，§6.5），不再吃 `text_dip` 的粗估。
fn desired_width(sheet: &Sheet, metrics: &Metrics, m: &dyn Measure) -> i32 {
    let mut widest = m.width_dip(&sheet.heading.text, metrics.heading) + 2 * metrics.pad_x + 24;
    for line in &sheet.lines {
        // 错误原文最多占三行、摘要最多两行：都按可用宽度封顶，剩下的交给截断。
        let cap = if line.id == ID_TEXT_DETAIL {
            240
        } else {
            metrics.max_width - 2 * metrics.pad_x
        };
        widest = widest.max(m.width_dip(&line.text, Tier::Body).min(cap) + 2 * metrics.pad_x);
    }
    if let Some(readout) = &sheet.readout {
        widest = widest.max(m.width_dip(&readout.text, Tier::Body) + 2 * metrics.pad_x);
    }
    if sheet.bar {
        widest = widest.max(metrics.min_width);
    }
    let row: i32 = sheet
        .buttons
        .iter()
        .map(|button| m.width_dip(&button.text, Tier::Body) + 22 + BUTTON_GAP)
        .sum();
    if row > 0 {
        // 动作多于两颗时不让它把卡撑到上限之外：读数与标题比按钮更值得占宽。
        widest = widest.max(row.min(metrics.max_width));
    }
    widest
}

/// 播放条：画布底部居中、深底白字的一整条。超宽先丢读数，再等比压窄按钮；文字超出由
/// `DT_END_ELLIPSIS` 截断，绝不画到客户区外。
fn layout_bar(sheet: &Sheet, client: (i32, i32), dpi: u32, m: &dyn Measure) -> Option<Plan> {
    let (client_width, client_height) = client;
    let max_dip = unpip(client_width, dpi) - 2 * BAR_SIDE_KEEP;
    if max_dip <= 2 * BAR_PAD_X + 2 * MIN_BUTTON {
        return None;
    }
    // 这一条本轮只换取数来源（实测字宽），版式常数一律不动。
    let mut rows: Vec<(Role, u32, String, i32)> = sheet
        .buttons
        .iter()
        .map(|button| {
            (
                Role::Glyph,
                button.id,
                button.text.clone(),
                m.width_dip(&button.text, Tier::Body) + 20,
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
    // 读数是最先让位的信息：它只服务「看到第几帧」，三颗按钮才是控制条的本体。
    if rows.iter().map(|row| row.3).sum::<i32>() + gaps(rows.len()) + 2 * BAR_PAD_X > max_dip {
        rows.retain(|row| row.0 != Role::Readout);
    }
    // 还是放不下就等比压窄；压到不足最小宽度的按钮宁可少画，也不让它盖住邻居。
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
    let frame_width = dip(bar_width_dip, dpi);
    let frame_height = dip(BAR_HEIGHT, dpi);
    let frame = clamp_frame(
        (
            (client_width - frame_width) / 2,
            client_height - dip(CARD_BOTTOM, dpi) - frame_height,
            frame_width,
            frame_height,
        ),
        (client_width, client_height),
    )?;
    let top = (BAR_HEIGHT - BUTTON_ROW) / 2;
    let mut x = BAR_PAD_X;
    // 显式标注集合类型：`collect()` 的目标在这里推不出来（Plan.controls 的字段类型不参与反向推断）。
    let controls: Vec<Placed> = kept
        .iter()
        .filter_map(|(role, id, text, width)| {
            let rect = contain(
                (
                    dip(x, dpi),
                    dip(top, dpi),
                    dip(*width, dpi),
                    dip(BUTTON_ROW, dpi),
                ),
                (frame.2, frame.3),
            )?;
            x += width + BAR_GAP;
            Some(Placed {
                id: *id,
                role: *role,
                rect,
                center: true,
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

/// 把卡片矩形钳进客户区：左上角不为负、右下角不出界。钳完非正返回 `None`。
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

/// 把控件矩形钳进卡片客户区。压到零宽零高返回 `None`，由调用方丢掉这一格。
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
// Win32：卡片窗口类、绘制状态与窗口过程
// ---------------------------------------------------------------------------

/// 播放条底色。定稿是 `#20282eea`；原生子窗口拿不到画布像素做 alpha 混合，于是按同一色相走
/// **不透明**深底，前景由 `readable_text_on` 现算，对比度不靠猜。
const BAR_BACK: Rgb = Rgb::hex("#20282E");
/// 播放条按钮按下时的底色（定稿 hover `#43515d`）。
const BAR_HOT: Rgb = Rgb::hex("#43515D");
/// 卡片窗口类名。整进程注册一次，重复注册按「已注册」处理，与主窗口的写法一致。
const LAYER_CLASS_NAME: &str = "PixstrideNoticeCard";

/// 建卡片时随 `lpCreateParams` 传进去的种子。外观只在创建那一刻用一次，之后换外观走重建。
struct CardSeed {
    kind: Kind,
    appearance: ResolvedAppearance,
}

/// 卡片窗口自持有的绘制状态。随卡片句柄生死：`WM_CREATE` 装进 `GWLP_USERDATA`，
/// `WM_NCDESTROY` 取回释放，因此不存在悬垂槽位。
struct CardState {
    kind: Kind,
    palette: Palette,
    high_contrast: bool,
    /// 卡片底色画刷，同时也是子控件的着色底色。
    fill: HBRUSH,
    /// 1px 描边画刷。原生没有圆角与阴影，用描边把卡片从画布里分出来。
    edge: HBRUSH,
    surface: surface::Surface,
}

impl CardState {
    fn new(kind: Kind, appearance: &ResolvedAppearance) -> Self {
        let palette = appearance.palette;
        let back = if kind == Kind::Playback {
            BAR_BACK
        } else {
            palette.window
        };
        let edge = if kind == Kind::Playback {
            palette.control_border
        } else {
            palette.divider
        };
        // SAFETY: 两个 COLORREF 由本模块从 `Palette` 打包而来。CreateSolidBrush 失败只会返回
        // NULL 画刷，后续 FillRect / FrameRect 退化成「不填」，不会越界写。
        let (fill, edge) = unsafe {
            (
                CreateSolidBrush(COLORREF(back.to_colorref())),
                CreateSolidBrush(COLORREF(edge.to_colorref())),
            )
        };
        Self {
            kind,
            palette,
            high_contrast: appearance.high_contrast,
            fill,
            edge,
            surface: surface::Surface::new(),
        }
    }

    /// 卡片底色：深底条固定，其余跟着 `palette.window`。
    fn background(&self) -> Rgb {
        if self.kind == Kind::Playback {
            BAR_BACK
        } else {
            self.palette.window
        }
    }

    /// 子控件文字色。播放条不随主题反转；次要行用 `hint`（高对比度下它等于 `text`）。
    fn foreground(&self, id: u32) -> Rgb {
        if self.kind == Kind::Playback {
            readable_text_on(BAR_BACK)
        } else if is_hint(id) {
            self.palette.hint
        } else {
            self.palette.text
        }
    }
}

impl Drop for CardState {
    fn drop(&mut self) {
        for brush in [self.fill, self.edge] {
            // SAFETY: 两个画刷都由本结构 `CreateSolidBrush` 产生；卡片窗口正在销毁，
            // 之后不会再有任何绘制用到它们。
            let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        }
    }
}

/// 取回 `WM_CREATE` 装上的绘制状态。返回的引用只在本条消息处理期内使用。
fn card_state(hwnd: HWND) -> Option<&'static mut CardState> {
    // SAFETY: 槽位只由本窗口的 WM_CREATE 写入（指向 `Box::into_raw` 出来的 CardState），
    // 并在 WM_NCDESTROY 里先清零再释放；除本模块外没有别的写入方。
    let stored = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if stored == 0 {
        return None;
    }
    // SAFETY: 见上。指针指向本模块持有、且在本条消息处理期间存活的 CardState。
    Some(unsafe { &mut *(stored as *mut CardState) })
}

/// 卡片窗口过程：自己画底色与描边、回答子控件的着色消息、自绘播放条按钮、
/// 并把子控件的 `WM_COMMAND` 原样转手给宿主窗口。
unsafe extern "system" fn card_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CREATE => {
            // SAFETY: WM_CREATE 期间系统交来的 CREATESTRUCTW 指向本次 CreateWindowExW 的栈帧；
            // lpCreateParams 是本模块 `create_card` 传入的种子指针，只在这条消息里读一次。
            let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            // SAFETY: 紧接上一行：种子指针来自本模块，指向本次调用期内有效的栈结构。
            let seed = unsafe { &*(create.lpCreateParams as *const CardSeed) };
            let state = Box::new(CardState::new(seed.kind, &seed.appearance));
            // SAFETY: 槽位由本窗口过程独占；所有权随 Box 移交窗口，WM_NCDESTROY 负责取回。
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: 读回 WM_CREATE 写入的槽位。先清零再释放，重复销毁只能读到 0。
            let stored = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if stored != 0 {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(stored as *mut CardState));
                }
            }
            // SAFETY: 剩余的非客户区销毁过程交回默认处理。
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_ERASEBKGND => {
            // 底色与描边统一在 WM_PAINT 里画，擦除阶段直接回答「已处理」，免得闪一下画布。
            LRESULT(1)
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            // SAFETY: BeginPaint / EndPaint 在拥有该窗口的 UI 线程上配对调用；中间只碰本模块
            // 创建的画刷与本条消息范围内的矩形。
            unsafe {
                // 0.62 的 BeginPaint 直接返回 HDC（失败返回 NULL），不是 Result。
                let dc = BeginPaint(hwnd, &mut paint);
                if dc.0.is_null() {
                    return LRESULT(0);
                }
                let mut bounds = RECT::default();
                let _ = GetClientRect(hwnd, &mut bounds);
                if let Some(state) = card_state(hwnd) {
                    let _ = FillRect(dc, &bounds, state.fill);
                    // 1px 描边；高对比度加粗到 2px，对应设计稿的焦点环宽度。
                    let _ = FrameRect(dc, &bounds, state.edge);
                    if surface::border_width(state.high_contrast) > 1 {
                        let mut inner = bounds;
                        inner.left += 1;
                        inner.top += 1;
                        inner.right -= 1;
                        inner.bottom -= 1;
                        let _ = FrameRect(dc, &inner, state.edge);
                    }
                }
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORDLG => {
            let Some(state) = card_state(hwnd) else {
                // SAFETY: 绘制状态还没装上，交回默认处理不会碰本层任何数据。
                return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            };
            let control = HWND(lparam.0 as *mut c_void);
            // SAFETY: control 是系统随本条消息交来的、本卡片的子控件句柄。
            let id = unsafe { GetDlgCtrlID(control) }.max(0) as u32;
            // 先让 Surface 按类别设色并交出底色画刷：六类着色消息共用同一条分发、同一份画刷缓存。
            let fallback = state
                .surface
                .paint_message(message, wparam, &state.palette)
                .unwrap_or(LRESULT(0));
            // SAFETY: wparam 是系统随本条消息交来的 DC，只在本条消息处理期间可用。
            let dc = HDC(wparam.0 as *mut _);
            // SAFETY: 两个 Set*Color 只改这个 DC 的绘制状态，不越过本条消息的生命周期。
            unsafe {
                let _ = SetTextColor(dc, COLORREF(state.foreground(id).to_colorref()));
                let _ = SetBkColor(dc, COLORREF(state.background().to_colorref()));
            }
            // 播放条的底色不等于 `palette.window`，此时必须交回卡片自己的画刷，
            // 否则子控件会把页面底色填到深底条上。
            if state.kind == Kind::Playback {
                LRESULT(state.fill.0 as isize)
            } else {
                fallback
            }
        }
        WM_DRAWITEM => {
            // SAFETY: lparam 指向系统持有的 DRAWITEMSTRUCT，只在本条消息处理期内有效。
            let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if let Some(state) = card_state(hwnd) {
                paint_glyph(item, state);
            }
            LRESULT(1)
        }
        WM_COMMAND => {
            // 子控件的通知先落在卡片上，而主消息循环只在宿主窗口解释 WM_COMMAND，
            // 所以这里原样转手：wparam 带着控件 ID，lparam 保留控件句柄（非 0，走控件分支）。
            // 用 PostMessage 而不是 SendMessage，免得在点击 / 绘制的调用栈里重入主控的消息处理。
            // SAFETY: GetParent 只读本窗口的父句柄；投递目标是本线程自己窗口的消息。
            let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
            if !parent.is_invalid() {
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

/// 自绘播放条按钮：深底、白字、按下变亮、焦点框交给 GDI。不跟 uxtheme 走，
/// 因为这条控制条按定稿不随主题反转。
fn paint_glyph(item: &DRAWITEMSTRUCT, state: &CardState) {
    let dc = item.hDC;
    if dc.0.is_null() {
        return;
    }
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let focus = item.itemState.0 & ODS_FOCUS.0 != 0;
    let back = if pressed { BAR_HOT } else { BAR_BACK };
    let light = readable_text_on(BAR_BACK);
    // 禁用态压暗字形，并且真的把颜色设进 DC：上一版算出了色值却没调 SetTextColor，
    // 于是"不可点的按钮"和可点的看起来一模一样——禁用提示等于没写。
    let glyph = if disabled {
        back.mixed_with(light, 0.45)
    } else {
        light
    };
    let rect = item.rcItem;
    let label = button_text(item.hwndItem);
    // DrawTextW 要的是不含结尾 0 的 UTF-16 切片：长度按字符数交进去，结尾 0 会被当成一个字。
    let mut units: Vec<u16> = label.encode_utf16().collect();
    // SAFETY: 画刷在本次绘制内创建并删除；DC 属于系统随 WM_DRAWITEM 交来的绘制上下文；
    // 选入的字体是按钮自己的 WM_GETFONT 结果（本层在创建时设过），不跨消息保留。
    unsafe {
        let brush = CreateSolidBrush(COLORREF(back.to_colorref()));
        let _ = FillRect(dc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        // WM_GETFONT 回的是 HFONT 的原始值（LRESULT 包 isize），转回句柄类型再用。
        let raw_font = SendMessageW(item.hwndItem, WM_GETFONT, None, None).0;
        if raw_font != 0 {
            let handle = HFONT(raw_font as *mut core::ffi::c_void);
            let _ = windows::Win32::Graphics::Gdi::SelectObject(dc, HGDIOBJ(handle.0));
        }
        let _ = SetBkMode(dc, TRANSPARENT);
        // 文字色必须显式设：不设就吃 DC 默认值，禁用态与常态将无法区分。
        let _ = SetTextColor(dc, COLORREF(glyph.to_colorref()));
        // 描边走卡片统一的边框色：播放条是深底浮层，边框不跟随主题反色（设计稿 §14 明确
        // 该条"不随主题反转"），但禁用/可用仍需一条可见边界把它与背景分开。
        let border = CreateSolidBrush(COLORREF(state.palette.control_border.to_colorref()));
        let _ = FrameRect(dc, &rect, border);
        let _ = DeleteObject(HGDIOBJ(border.0));
        if !units.is_empty() {
            let mut box_rect = rect;
            let _ = DrawTextW(
                dc,
                &mut units,
                &mut box_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        if focus {
            let _ = DrawFocusRect(dc, &rect);
        }
    }
}

/// 读回按钮当前显示的文本，供自绘使用。
fn button_text(hwnd: HWND) -> String {
    // SAFETY: GetWindowTextLengthW 只读长度；缓冲区是本函数的局部 Vec，多留一格放结尾 0。
    unsafe {
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        if length == 0 {
            return String::new();
        }
        let mut units = vec![0u16; length + 1];
        let written = GetWindowTextW(hwnd, &mut units).max(0) as usize;
        String::from_utf16_lossy(&units[..written.min(units.len())])
    }
}

/// 注册卡片窗口类。整进程一次；重复注册按成功处理（销毁窗口不会注销类）。
fn ensure_card_class() -> Result<()> {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    if REGISTERED.get().is_some() {
        return Ok(());
    }
    // SAFETY: 取当前进程模块句柄，只读，返回的 HMODULE 在进程期内有效。
    let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
    // SAFETY: None 表示加载 IDC_ARROW 标识的系统光标资源。
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.context("加载系统箭头光标失败")?;
    let name = wide(LAYER_CLASS_NAME);
    let class = WNDCLASSW {
        // 卡片会被 relayout 移动与缩放，这两个样式保证底色随之重画。
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(card_proc),
        // 本层不需要类私有额外空间，也不设图标：卡片的图标走任务栏那一份。
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: HINSTANCE(module.0),
        hIcon: windows::Win32::UI::WindowsAndMessaging::HICON::default(),
        hCursor: cursor,
        // 底色不钉在类上：颜色跟着外观走，由 WM_PAINT 自己填。
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(name.as_ptr()),
    };
    // SAFETY: 类描述中的字符串缓冲（name）活到本次调用结束，回调是本模块的静态函数。
    if unsafe { RegisterClassW(&raw const class) } == 0 {
        // SAFETY: 读紧随其后的线程最后一次失败码。
        if unsafe { windows::Win32::Foundation::GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            bail!("注册画布反馈层窗口类失败");
        }
    }
    let _ = REGISTERED.set(());
    Ok(())
}

/// 字符串转以 0 结尾的 UTF-16 缓冲。返回值必须活过那次 Win32 调用。
fn wide(text: &str) -> Vec<u16> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    units
}

// ---------------------------------------------------------------------------
// 层的四个入口
// ---------------------------------------------------------------------------

impl Notices {
    /// 把画布刷成 `want` 描述的样子。**幂等**：内容与外观都没变时不碰任何句柄；只有文本变了
    /// 就走原地改字与改进度值；只有结构（种类、DPI、客户区、外观）变了才重建。
    pub(crate) fn sync(
        &mut self,
        owner: HWND,
        appearance: &ResolvedAppearance,
        want: Option<&Notice>,
    ) -> Result<()> {
        if owner.is_invalid() {
            self.teardown();
            return Ok(());
        }
        if self.owner != owner {
            // 换了宿主：旧句柄属于旧窗口，整体作废重建（记账也一并清掉）。
            self.destroy();
        }
        self.owner = owner;
        self.appearance = *appearance;
        self.want = want.cloned();
        // 收起记账的复位：来了一条**不同号**的同类反馈，说明用户已经进入新的一轮。
        if let Some(key) = want.and_then(Notice::dismiss_key) {
            if self.dismissed.as_ref().is_some_and(|known| *known != key) {
                self.dismissed = None;
            }
        }
        // 不是失败卡时把展开状态收回去，免得下一张卡继承一个没人点过的展开。
        if !matches!(want, Some(Notice::Alert { .. })) {
            self.details_open = false;
        }
        self.reconcile();
        Ok(())
    }

    /// 宿主客户区尺寸或 DPI 变了。尺寸全部来自 `GetDpiForWindow(owner)`，所以必须重量一遍。
    pub(crate) fn relayout(&mut self, owner: HWND) {
        if self.owner != owner || owner.is_invalid() {
            return;
        }
        self.reconcile();
    }

    /// 把子控件的 `WM_COMMAND` 翻成既有动作。**只认自己创建的控件 ID**：号段外、以及当前
    /// 卡片上并没有这颗控件的通知，一律返回 `None`，与菜单 / 右键命令号互不解释对方。
    ///
    /// 「收起」在这里面记账（本轮同类不再弹卡）并立刻重排；「错误详情」是层内开关，
    /// 不产生任何动作意图。
    pub(crate) fn command(&mut self, wparam: WPARAM) -> Option<NoticeIntent> {
        let id = (wparam.0 & 0xFFFF) as u32;
        let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
        if code != NOTIFICATION_CLICKED || !in_segment(id) {
            return None;
        }
        if !self.items.iter().any(|(known, _, _)| *known == id) {
            return None;
        }
        if id == ID_ALERT_DETAILS {
            self.details_open = !self.details_open;
            self.reconcile();
            return None;
        }
        let intent = intent_of(id)?;
        if intent == NoticeIntent::Dismiss {
            // 主控对 Dismiss 不再产生动作，卡片由此处自己收下：记下这一轮，之后不再弹。
            self.dismissed = self.want.as_ref().and_then(Notice::dismiss_key);
            self.details_open = false;
            self.reconcile();
        }
        Some(intent)
    }

    /// 销毁本层创建的每个子窗口与卡片本身，并清空记录。可重复调用。
    pub(crate) fn destroy(&mut self) {
        self.teardown();
        // 字体必须在用到它的窗口都销毁之后再删：控件把它选进 DC 时删除只会让绘制退回系统字体，
        // 但句柄归属已经乱了，所以顺序固定在「先拆窗、再删字」。
        self.fonts.clear();
        self.want = None;
        self.kind = None;
        self.painted = None;
        self.dismissed = None;
        self.details_open = false;
        self.owner = HWND::default();
    }

    /// 按当前 `want` / 外观 / 客户区重算版面，尽量原地更新。
    fn reconcile(&mut self) {
        let owner = self.owner;
        if owner.is_invalid() {
            self.teardown();
            return;
        }
        // SAFETY: owner 是本层当前贴着的宿主窗口（由主控在消息处理里传入），只查询 DPI。
        let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
        let mut bounds = RECT::default();
        // SAFETY: bounds 是本函数的栈上可写结构，owner 属于当前 UI 线程。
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
        let kind = desired_kind(
            has_canvas_image(want.as_ref()),
            want.as_ref(),
            self.dismissed.as_ref(),
        );
        self.kind = kind;
        // 字体换了 DPI 要重建句柄（控件上挂的是 HFONT），而 `ensure` 之后这个信息就没了，先记下来。
        let fonts_stale = self.fonts.dpi != dpi.max(96);
        let plan = match (kind, want.as_ref()) {
            (Some(kind), Some(notice)) => {
                // 排版要实测字宽与实测行高，字体必须先于版面就位。
                self.fonts.ensure(dpi);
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
        let rebuilt_needed = self.card.is_invalid()
            || self.painted != Some(fingerprint)
            || fonts_stale
            || self.plan.as_ref().map(|old| old.kind) != Some(plan.kind)
            || self.plan.as_ref().map(old_geometry) != Some(new_geometry(&plan));
        if rebuilt_needed {
            if let Err(error) = self.rebuild(owner, &plan, dpi, fingerprint) {
                // 反馈层自己失败不能再盖住它本来要报的东西，只留 stderr（与 app 层同一取舍）。
                eprintln!("画布反馈层重建失败：{error:#}");
                self.teardown();
            }
        } else {
            self.refresh(&plan);
        }
    }

    /// 外观指纹：底色、描边、正文三色加高对比度位。任一项变了都要重建——画刷与子控件着色
    /// 都在这时候换。
    fn appearance_fingerprint(&self) -> (u32, u32, u32, bool) {
        let palette = self.appearance.palette;
        (
            palette.window.to_colorref(),
            palette.text.to_colorref(),
            palette.divider.to_colorref(),
            // `high_contrast` 在解析结果上，不在调色板里：配色是它的产物，不是它的来源。
            self.appearance.high_contrast,
        )
    }

    /// 拆掉当前卡片与它的全部子控件。不碰 `want` 与收起记账，那些是层自己的状态。
    fn teardown(&mut self) {
        for (_, child, _) in self.items.drain(..) {
            if !child.is_invalid() {
                // SAFETY: 这些句柄全部由本层 `CreateWindowExW` 创建，宿主窗口仍存活；
                // 销毁子窗口不会连带销毁宿主。
                let _ = unsafe { DestroyWindow(child) };
            }
        }
        if !self.card.is_invalid() {
            // SAFETY: 卡片同样由本层创建；子控件已逐个销毁，卡片自己的绘制状态会在
            // WM_NCDESTROY 里取回释放。
            let _ = unsafe { DestroyWindow(self.card) };
        }
        self.card = HWND::default();
        self.plan = None;
        self.painted = None;
    }

    /// 建卡片容器与它里面的控件。
    fn rebuild(
        &mut self,
        owner: HWND,
        plan: &Plan,
        dpi: u32,
        fingerprint: (u32, u32, u32, bool),
    ) -> Result<()> {
        self.teardown();
        ensure_card_class()?;
        self.fonts.ensure(dpi);
        // SAFETY: 取当前进程模块句柄，只读。
        let module = unsafe { GetModuleHandleW(None) }.context("获取模块句柄失败")?;
        let instance = HINSTANCE(module.0);
        let seed = CardSeed {
            kind: plan.kind,
            appearance: self.appearance,
        };
        let card = create_card(owner, plan, &seed, instance)?;
        let mut items = Vec::with_capacity(plan.controls.len());
        for placed in &plan.controls {
            match create_child(card, placed, &self.fonts, instance, &self.appearance) {
                Ok(hwnd) => items.push((placed.id, hwnd, placed.role)),
                Err(error) => {
                    // 建到一半失败就整体收摊：留半张卡比没有卡更糟。
                    eprintln!("画布反馈层控件创建失败：{error:#}");
                    for (_, hwnd, _) in &items {
                        // SAFETY: 这些句柄刚由本模块创建。
                        let _ = unsafe { DestroyWindow(*hwnd) };
                    }
                    // SAFETY: 卡片也是本模块刚创建的句柄。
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

    /// 结构没变时只改文本与进度值：这是每轮消息都会走到的快路径，重建句柄会闪。
    fn refresh(&mut self, plan: &Plan) {
        let (x, y, width, height) = plan.frame;
        if !self.card.is_invalid() {
            // SAFETY: 卡片由本层创建且仍存活；SWP_NOACTIVATE 保证显示位置变化不夺焦点。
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
        }
        for (id, hwnd, role) in &self.items {
            let Some(placed) = plan.controls.iter().find(|item| item.id == *id) else {
                continue;
            };
            // 只要控件还在，就按新版面重摆一次位置：卡片最多十来个子窗口，
            // 逐次 SetWindowPos 的代价可以忽略，比维护一份"上次的矩形"少一个会漂移的真相。
            if !hwnd.is_invalid() {
                let (x, y, width, height) = placed.rect;
                // SAFETY: 控件句柄由本层创建且仍存活；只改位置，不带激活。
                let _ = unsafe {
                    SetWindowPos(
                        *hwnd,
                        None,
                        x,
                        y,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
            if placed.text.is_empty() {
                continue;
            }
            if let Some(current) = self.plan.as_ref().and_then(|old| {
                old.controls
                    .iter()
                    .find(|item| item.id == *id)
                    .map(|item| item.text.clone())
            }) {
                if current == placed.text {
                    continue;
                }
            }
            let label = WideString::new(&placed.text);
            // SAFETY: label 缓冲活到本次调用结束；SetWindowTextW 会自己重画这一格。
            let _ = unsafe { SetWindowTextW(*hwnd, label.pcwstr()) };
            if *role == Role::Bar {
                apply_counts(*hwnd, placed);
            }
        }
        self.plan = Some(plan.clone());
    }
}

fn old_geometry(plan: &Plan) -> Vec<(u32, u8, Rect)> {
    plan.controls.iter().map(Placed::geometry).collect()
}

fn new_geometry(plan: &Plan) -> Vec<(u32, u8, Rect)> {
    plan.controls.iter().map(Placed::geometry).collect()
}

/// 创建卡片容器。先不带 `WS_VISIBLE`，子控件齐了再 `SW_SHOWNA`：既不让用户看到半张卡，
/// 也不给宿主窗口任何激活机会。
fn create_card(owner: HWND, plan: &Plan, seed: &CardSeed, instance: HINSTANCE) -> Result<HWND> {
    let name = wide(LAYER_CLASS_NAME);
    let (x, y, width, height) = plan.frame;
    // SAFETY: 类名缓冲与 seed 都活到本次同步调用返回；owner 属于当前 UI 线程且仍存活。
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
            Some(seed as *const CardSeed as *const c_void),
        )
    }
    .context("创建画布反馈层卡片窗口失败")?;
    apply_control_theme(card, seed.appearance.dark);
    // SAFETY: 子控件已全部建好；SW_SHOWNA 只显示不激活，键盘焦点留在原处。
    // ShowWindow 回的是「调用之前是否可见」，不是失败码；卡片刚创建成功、此前必然不可见，
    // 这里没有可上报的错误，因此显式丢掉返回值。
    let _ = unsafe { ShowWindow(card, SW_SHOWNA) };
    Ok(card)
}

/// `winuser.h` 的按钮类型位（`BS_TYPEMASK`）：按钮「是哪一类」全在这 4 位里。
/// 只给用例读——生产侧直接把样式交给 `CreateWindowExW`，不需要自己掩位。
#[cfg(test)]
const BS_TYPEMASK: u32 = 0x000F;

/// 角色 → 窗口类与样式。抽成纯函数的目的只有一个：让「主按钮必须带 `BS_DEFPUSHBUTTON`、
/// 且一张卡只有一颗」这条判据可以在不建窗口的单测里读到（`notice` 的版面用例约定不建窗口）。
fn control_style(role: Role, center: bool) -> (PCWSTR, WINDOW_STYLE) {
    match role {
        Role::Display | Role::Heading | Role::Line | Role::Readout => {
            let align = if center { SS_CENTER } else { 0 };
            (
                w!("STATIC"),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_GROUP.0 | align | SS_ENDELLIPSIS),
            )
        }
        // 进度条是系统类名，必须写全：`w!` 是编译期字面量宏，不做插值，写成 `w!("{PROGRESS}")`
        // 会把字面串当类名交给 CreateWindowExW，子窗口永远建不出来、整张进度卡静默缺失。
        Role::Bar => (
            w!("msctls_progress32"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | PBS_SMOOTH),
        ),
        Role::Button => (
            w!("BUTTON"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32),
        ),
        // 主按钮：`BS_DEFPUSHBUTTON` 让系统自己画默认按钮的重边框——颜色与主题都由 uxtheme 负责，
        // 本层不加任何自造色，也不因此调 `SetFocus`（不抢前台的约束见文件头）。
        Role::Primary => (
            w!("BUTTON"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32),
        ),
        Role::Glyph => (
            w!("BUTTON"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
        ),
    }
}

/// 建一个子控件：选类、给样式、挂到卡片上、设字体、贴子主题。
fn create_child(
    card: HWND,
    placed: &Placed,
    fonts: &Fonts,
    instance: HINSTANCE,
    appearance: &ResolvedAppearance,
) -> Result<HWND> {
    let (class, style) = control_style(placed.role, placed.center);
    let label = WideString::new(&placed.text);
    let (x, y, width, height) = placed.rect;
    // SAFETY: class 是静态字面量、label 缓冲活到本次调用结束；ID 落在本层自己的号段里，
    // 以 HMENU 形式交给系统当控件号。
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
        // SAFETY: font 由本层 `Fonts` 持有，寿命长于这张卡片（销毁顺序是先拆控件再删字体）。
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(windows::Win32::Foundation::LPARAM(1)),
            );
        }
    }
    // 原生控件要跟随深浅：静态文字由本层着色，按钮与进度条走 uxtheme 子主题。
    apply_control_theme(hwnd, appearance.dark);
    if placed.role == Role::Bar {
        let palette = appearance.palette;
        // SAFETY: 三个消息只改这条进度控件自己的取值与颜色，句柄刚由本模块创建。
        unsafe {
            let _ = SendMessageW(
                hwnd,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(windows::Win32::Foundation::LPARAM(1)),
            );
            let _ = SendMessageW(
                hwnd,
                PBM_SETBARCOLOR,
                Some(WPARAM(palette.selection.to_colorref() as usize)),
                None,
            );
            let _ = SendMessageW(
                hwnd,
                PBM_SETBKCOLOR,
                Some(WPARAM(palette.control.to_colorref() as usize)),
                None,
            );
        }
        apply_counts(hwnd, placed);
    }
    Ok(hwnd)
}

/// 写进度条的数值。忙碌态与计数态是两种画法：没有可靠总数时让条子走起来，
/// 比留一条永远空着的槽更诚实。
fn apply_counts(hwnd: HWND, placed: &Placed) {
    // SAFETY: hwnd 是本层创建的进度控件；三条消息只写它自己的范围与位置。
    unsafe {
        if placed.indeterminate {
            let _ = SendMessageW(
                hwnd,
                PBM_SETMARQUEE,
                Some(WPARAM(1)),
                Some(windows::Win32::Foundation::LPARAM(30)),
            );
            return;
        }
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
    }
}

/// 本层创建的三档字体，按窗口 DPI 建一次。DPI 变了先删旧再建新。
///
/// 面名一律来自 `window::font`（`SPI_GETNONCLIENTMETRICS.lfMessageFont`）——以前这里硬编码
/// `"Segoe UI"`，而卡片上的按钮、进度条是原生控件、吃系统消息字体，Windows 11 上两者**同屏不同形**，
/// 这就是「卡片上的字看着不像原生控件」的主因（§6.1）。
///
/// 顺带存好**实测行高**（DIP）：排版用它，不再用 16/20/23 那组常数相加（§6.6）。
#[derive(Default)]
struct Fonts {
    dpi: u32,
    /// 正文 + 空态标题两档（同一字号，常规 / 半粗）：直接用公共件，句柄成对创建与删除。
    message: Option<FontSet>,
    /// 进度 / 失败卡的阶段标题（14/12 倍字高，半粗）——见 [`heading_font`]。
    heading: HFONT,
    body_line: i32,
    display_line: i32,
    heading_line: i32,
}

impl Fonts {
    fn ensure(&mut self, dpi: u32) {
        let dpi = dpi.max(96);
        if self.dpi == dpi && self.message.is_some() && !self.heading.is_invalid() {
            return;
        }
        self.clear();
        self.message = Some(FontSet::new(dpi));
        self.heading = heading_font(dpi);
        let set = self.message.as_ref().expect("刚建好");
        self.body_line = measured_line_dip(set.regular(), Tier::Body, dpi);
        self.display_line = measured_line_dip(set.semibold(), Tier::Display, dpi);
        self.heading_line = measured_line_dip(self.heading, Tier::Heading, dpi);
        self.dpi = dpi;
    }

    fn font_for(&self, role: Role) -> HFONT {
        let Some(set) = self.message.as_ref() else {
            return HFONT::default();
        };
        match role {
            // 空态标题：与正文同一字号、字重 600（§5 的层级来源）。
            Role::Display => set.semibold(),
            Role::Heading => self.heading,
            _ => set.regular(),
        }
    }

    /// 该档字体的单行像素宽。句柄还没建好时回 0，由 `Measure` 实现走估算兜底。
    fn handle(&self, tier: Tier) -> HFONT {
        match tier {
            Tier::Heading => self.heading,
            Tier::Display => self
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
        if !self.heading.is_invalid() {
            // SAFETY: 句柄由本结构 `CreateFontIndirectW` 创建；`FontSet` 里那两档由它自己成对删除。
            // 调用方必须已经销毁用到它们的子窗口，否则控件手里还选着这个字体对象。
            let _ = unsafe { DeleteObject(HGDIOBJ(self.heading.0)) };
        }
        self.message = None;
        self.heading = HFONT::default();
        self.body_line = 0;
        self.display_line = 0;
        self.heading_line = 0;
        self.dpi = 0;
    }
}

/// 排版期间的**生产**量字口径：三档字体都由 `window::font` 按系统消息字体建出，
/// 宽度与行高一律 GDI 实测（§6.5 / §6.6）。
impl Measure for Fonts {
    fn width_dip(&self, text: &str, tier: Tier) -> i32 {
        let handle = self.handle(tier);
        if handle.is_invalid() {
            // 字体还没备好（宿主窗口无效、或本层刚清完）：退回估算，别把版面对数 0 宽。
            return text_dip(text, tier.nominal_dip());
        }
        let pixels = font::text_width(handle, text);
        if pixels <= 0 {
            return text_dip(text, tier.nominal_dip());
        }
        unpip_up(pixels, self.dpi)
    }

    fn line_dip(&self, tier: Tier) -> i32 {
        let measured = match tier {
            Tier::Heading => self.heading_line,
            Tier::Display => self.display_line,
            Tier::Body => self.body_line,
        };
        measured.max(1)
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 该档字体的实测行高（DIP，向上取整）。量不到时退回名义估算——行高变 0 会把那一行压没。
fn measured_line_dip(handle: HFONT, tier: Tier, dpi: u32) -> i32 {
    let pixels = font::line_height(handle);
    if pixels <= 0 {
        return estimated_line_dip(tier.nominal_dip());
    }
    unpip_up(pixels, dpi)
}

/// 进度 / 失败卡的阶段标题档：面名、字符集、字高基准全取系统消息字体，
/// 只把字高按 **14/12** 放大——改动前是 14 DIP 对 12 DIP，比例原样保留（§5 只动空态卡的层级）。
///
/// 这里**只有一次缩放**：`message_font(dpi)` 交回的 `lfHeight` 已经是该 DPI 下的像素值，
/// 本函数只做一次整数比例换算，绝不再乘 `dip()`（§6.2）。
fn heading_font(dpi: u32) -> HFONT {
    let mut descriptor = font::message_font(dpi);
    descriptor.lfWeight = WEIGHT_SEMIBOLD;
    let em = descriptor.lfHeight.abs().max(9);
    descriptor.lfHeight = -(em * 14 / 12).max(10);
    // SAFETY: descriptor 是本次调用期间有效的栈结构，CreateFontIndirectW 会把定义复制进新建的
    // 字体对象；返回的句柄由 `Fonts` 负责删除。
    unsafe { CreateFontIndirectW(&raw const descriptor) }
}

impl Drop for Notices {
    /// 兜底：正常路径靠宿主窗口的 `WM_DESTROY` 调 `destroy`，这条只挡住提前离开作用域的用法。
    fn drop(&mut self) {
        self.destroy();
    }
}

// ---------------------------------------------------------------------------
// 单测：纯逻辑，不建任何窗口
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 版面用例统一的量尺：估算档，不碰设备上下文，所以在任何机器上结果都一样。
    /// 生产路径用的是 `Fonts`（GDI 实测），由 `empty_card_width_is_measured_not_estimated`
    /// 与 `production_measure_reads_the_real_font` 分开钉住。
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
            paused: false,
            frame: 0,
            frames,
        }
    }

    fn alert(heading: PageKey) -> Notice {
        Notice::Alert {
            heading,
            summary: "01-valley.jpg · 图像数据无法读取".to_owned(),
            detail: Some("Could not read image data.".to_owned()),
        }
    }

    fn every_notice() -> Vec<Notice> {
        vec![
            Notice::Empty { folder: false },
            Notice::Empty { folder: true },
            progress("山脊全景.tif", PageKey::StatusScanning),
            Notice::Progress {
                heading: PageKey::StatusOpening,
                subject: String::new(),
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

    /// 版面必须整块待在被钳过的客户区里：卡片不越界，控件不越卡片。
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
            assert!(
                item.rect.0 >= 0 && item.rect.1 >= 0,
                "{:?} 控件原点为负：{:?}",
                item.role,
                item.rect
            );
            assert!(
                item.rect.2 > 0 && item.rect.3 > 0,
                "{:?} 控件宽高非正：{:?}",
                item.role,
                item.rect
            );
            assert!(
                item.rect.0 + item.rect.2 <= w && item.rect.1 + item.rect.3 <= h,
                "{:?} 控件「{}」越出卡片：item={:?} card={:?}",
                item.role,
                item.text,
                item.rect,
                plan.frame
            );
        }
    }

    #[test]
    fn layout_clamps_inside_client_area() {
        // 360px 宽（定稿 `compact` 边界）与 200% DPI 是两组最容易画到界外的取值。
        for dpi in [96u32, 144, 192] {
            for (width, height) in [(360, 240), (1280, 720), (200, 160), (360, 90), (64, 64)] {
                for notice in every_notice() {
                    let kind = notice.kind();
                    let sheet = Sheet::build(&notice, true);
                    let area = client(width, height);
                    let plan = layout(kind, &sheet, area, dpi, &ESTIMATE);
                    if let Some(plan) = plan {
                        assert_contained(&plan, area);
                    }
                }
            }
        }
        // 360px / 200% DPI：可用宽度只有 180 DIP，不足 260 DIP 的下限，必须走降级而不是溢出。
        let narrow = layout(
            Kind::Progress,
            &Sheet::build(&progress("山脊全景.tif", PageKey::StatusScanning), false),
            client(360, 240),
            192,
            &ESTIMATE,
        );
        let plan = narrow.expect("360px 宽 + 200% DPI 下应给出降级进度卡");
        assert!(plan.degraded, "窄客户区必须降级：{:?}", plan.frame);
        assert!(
            !plan.controls.iter().any(|item| item.id == ID_TEXT_SUBJECT),
            "降级卡还留着文件名行"
        );
        assert!(
            plan.controls.iter().any(|item| item.id == ID_PROGRESS_BAR),
            "降级卡丢了进度条"
        );
        assert!(
            plan.controls.iter().any(|item| item.id == ID_DISMISS),
            "降级卡没有收起入口"
        );
        assert_contained(&plan, client(360, 240));
    }

    #[test]
    fn empty_state_never_shows_with_image() {
        for folder in [false, true] {
            let empty = Notice::Empty { folder };
            // 有画面：不管主控给的理由是什么，空态都不许上屏。
            assert_eq!(
                desired_kind(true, Some(&empty), None),
                None,
                "folder={folder} 时有图仍弹空态"
            );
            // 没画面：空态照常，播放条不许出现。
            assert_eq!(desired_kind(false, Some(&empty), None), Some(Kind::Empty));
            let bar = playback(5);
            assert_eq!(desired_kind(false, Some(&bar), None), None);
            assert_eq!(desired_kind(true, Some(&bar), None), Some(Kind::Playback));
        }
        // 反馈清空时画布上不该留下一块。
        assert_eq!(desired_kind(true, None, None), None);
        // 进度与失败不受这条约束影响：加载途中的画面判定不该吞掉它们。
        assert_eq!(
            desired_kind(true, Some(&progress("a.tif", PageKey::StatusOpening)), None),
            Some(Kind::Progress)
        );
        assert_eq!(
            desired_kind(false, Some(&alert(PageKey::ErrorFolderHeading)), None),
            Some(Kind::Alert)
        );
        // 本层唯一的画面证据：只有 Empty / None 表示画布是空的。
        assert!(!has_canvas_image(Some(&Notice::Empty { folder: false })));
        assert!(!has_canvas_image(None));
        assert!(has_canvas_image(Some(&progress(
            "a.tif",
            PageKey::StatusOpening
        ))));
        assert!(has_canvas_image(Some(&playback(5))));
    }

    #[test]
    fn dismissed_progress_stays_dismissed() {
        let first = progress("山脊全景.tif", PageKey::StatusScanning);
        let dismissed = first.dismiss_key().expect("进度卡必须能记账");
        // 同一张图的下一阶段（换标题、不换文件名）算同一轮：不再弹卡。
        let later = progress("山脊全景.tif", PageKey::StatusVerifying);
        assert_eq!(
            desired_kind(true, Some(&later), Some(&dismissed)),
            None,
            "收起后同一轮的下一阶段又弹卡"
        );
        // 忙碌条形态（没有计数）也归同一轮。
        let syncing = Notice::Progress {
            heading: PageKey::StatusSyncing,
            subject: "山脊全景.tif".to_owned(),
            done: None,
            total: None,
            unit: PageKey::UnitImages,
        };
        assert_eq!(desired_kind(true, Some(&syncing), Some(&dismissed)), None);
        // 换文件就是新一轮，卡要回来。
        let other = progress("03-alpenglow.jpg", PageKey::StatusScanning);
        assert_eq!(
            desired_kind(true, Some(&other), Some(&dismissed)),
            Some(Kind::Progress)
        );
        // 失败卡按标题 + 摘要归轮，且键不会跨类生效。
        let image = alert(PageKey::ErrorImageHeading);
        let key = image.dismiss_key().expect("失败卡必须能记账");
        assert_eq!(desired_kind(true, Some(&image), Some(&key)), None);
        assert_ne!(
            key,
            alert(PageKey::ErrorFolderHeading).dismiss_key().unwrap(),
            "两条不同失败共用了同一个键"
        );
        assert_eq!(
            desired_kind(true, Some(&other), Some(&key)),
            Some(Kind::Progress),
            "失败卡的记账挡住了进度卡"
        );
        // 空态与播放条没有收起入口，不产生记账键。
        assert_eq!(Notice::Empty { folder: false }.dismiss_key(), None);
        assert_eq!(playback(5).dismiss_key(), None);
    }

    #[test]
    fn intent_ids_are_unique_and_total() {
        assert_eq!(INTENT_IDS.len(), ALL_INTENTS.len());
        let mut ids: Vec<u32> = INTENT_IDS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        for pair in ids.windows(2) {
            assert_ne!(pair[0], pair[1], "同一个控件号有两种解释：{}", pair[0]);
        }
        for intent in ALL_INTENTS {
            assert!(
                INTENT_IDS.iter().any(|(_, known)| *known == intent),
                "{intent:?} 在画布上没有对应的按钮"
            );
            let hits = INTENT_IDS
                .iter()
                .filter(|(_, known)| *known == intent)
                .count();
            assert_eq!(hits, 1, "{intent:?} 挂了 {hits} 个控件号，解释不唯一");
        }
        // 号段边界：本层只占 600..=699，与 OPEN=1 / 菜单条 20..319 / 右键 400..409 互不相干。
        for (id, _) in INTENT_IDS {
            assert!(in_segment(id), "控件号 {id} 不在本层号段内");
        }
        assert!(!in_segment(1));
        assert!(!in_segment(313));
        assert!(!in_segment(408));
        // 层内开关不映射意图；号段外的同号通知也不解释。
        assert!(intent_of(ID_ALERT_DETAILS).is_none());
        assert_eq!(intent_of(401), None);
        assert_eq!(intent_of(1), None);
        // 每张卡的控件号在同一版面里不重复（否则 `command` 与 `refresh` 都会认错人）。
        for notice in every_notice() {
            for details in [false, true] {
                let sheet = Sheet::build(&notice, details);
                let Some(plan) = layout(notice.kind(), &sheet, client(1280, 720), 96, &ESTIMATE)
                else {
                    continue;
                };
                let mut seen: Vec<u32> = Vec::with_capacity(plan.controls.len());
                for item in &plan.controls {
                    if item.role == Role::Bar {
                        assert_eq!(item.id, ID_PROGRESS_BAR);
                    }
                    if item.role == Role::Line
                        || item.role == Role::Readout
                        || item.role == Role::Heading
                        || item.role == Role::Display
                    {
                        assert!(in_segment(item.id), "文本控件号 {:#?} 越出号段", item.id);
                    }
                    assert!(
                        !seen.contains(&item.id),
                        "{:?} 卡上控件号 {:?} 重复（详情展开={details}）",
                        notice.kind(),
                        item.id
                    );
                    seen.push(item.id);
                }
            }
        }
    }

    /// 否证用例：`frames == 0` 时不能凭空造一个读数出来。
    ///
    /// 它抓住的是「反馈层偷偷变成第二个帧号真值」这一类错：主控交来的 `frame / frames` 是
    /// `0 / 0`，因为帧序号的唯一真值在 `image::animation` 的有界流水线里。实现只要把
    /// `Sheet::playback` 里 `(frames > 0)` 这个条件去掉、或者改成无条件画 `1 / 0 帧`，
    /// 本用例立刻变红——而真机上这个错误表现为控制条上多出一个永远不会动的假帧号，
    /// 步进与连播之间一定漂。
    #[test]
    fn zero_frame_count_draws_no_readout() {
        let sheet = Sheet::build(&playback(0), false);
        assert!(
            sheet.readout.is_none(),
            "frames == 0 却还是造出了读数：{:?}",
            sheet.readout
        );
        let plan =
            layout(Kind::Playback, &sheet, client(1280, 720), 96, &ESTIMATE).expect("播放条要画");
        assert!(
            !plan
                .controls
                .iter()
                .any(|item| item.role == Role::Readout || item.id == ID_TEXT_BAR_LABEL),
            "画布上多出一个没有依据的帧号读数"
        );
        // 三颗按钮一个都不能少：它们对应的动作在暂停态也有效。
        let ids: Vec<u32> = plan.controls.iter().map(|item| item.id).collect();
        for id in [ID_FRAME_BACK, ID_TOGGLE_PLAY, ID_FRAME_FORWARD] {
            assert!(ids.contains(&id), "播放条少了控件号 {id}");
        }
        // 有帧数时读数才回来，并且按 `{0} / {1} {2}` 成形。
        let counted = Sheet::build(&playback(5), false);
        let readout = counted.readout.as_ref().expect("有帧数就该有读数");
        assert!(
            readout.text.contains("5"),
            "读数没带上总帧数：{}",
            readout.text
        );
        assert!(
            layout(Kind::Playback, &counted, client(1280, 720), 96, &ESTIMATE)
                .expect("播放条要画")
                .controls
                .iter()
                .any(|item| item.id == ID_TEXT_BAR_LABEL),
            "有帧数时读数没上屏"
        );
    }

    /// 幂等的判据在纯函数这一侧：同一份内容算出的版面必须逐字节相同，
    /// 否则 `sync` 每轮消息都会重建句柄。
    #[test]
    fn same_content_lays_out_identically() {
        let notice = progress("山脊全景.tif", PageKey::StatusScanning);
        let sheet = Sheet::build(&notice, false);
        let area = client(1280, 720);
        let first = layout(Kind::Progress, &sheet, area, 144, &ESTIMATE).expect("正常宽度下要出卡");
        let second =
            layout(Kind::Progress, &sheet, area, 144, &ESTIMATE).expect("正常宽度下要出卡");
        assert_eq!(first, second, "同一份内容算出了两种版面");
        assert_eq!(new_geometry(&first), old_geometry(&second));
        // 计数变了会改读数文本，但不改结构：这是 `sync` 走原地更新的前提。
        let moved = progress("山脊全景.tif", PageKey::StatusScanning);
        let moved_sheet = Sheet::build(&moved, false);
        let third =
            layout(Kind::Progress, &moved_sheet, area, 144, &ESTIMATE).expect("正常宽度下要出卡");
        assert_eq!(old_geometry(&first), new_geometry(&third));
    }

    /// 故意失真的量尺：字宽按估算值的 `width_factor` 倍报，行高钉成 `line` DIP。
    /// 用它排出来的卡片尺寸只可能来自 `Measure`——版面一旦退回 `text_dip` 自算，宽度就不跟着
    /// `width_factor` 走；行高一旦退回常数，`line` 就白给。
    struct DistortedMeasurer {
        width_factor: i32,
        line: i32,
    }

    impl Measure for DistortedMeasurer {
        fn width_dip(&self, text: &str, tier: Tier) -> i32 {
            text_dip(text, tier.nominal_dip()) * self.width_factor
        }

        fn line_dip(&self, _tier: Tier) -> i32 {
            self.line
        }
    }

    /// §5 / §6.5：空态卡的宽度与行高来自**实测**，不是「表意字一格、其余半格」的粗估。
    #[test]
    fn empty_card_width_is_measured_not_estimated() {
        let area = client(1280, 720);
        let heading_line = |plan: &Plan| -> i32 {
            plan.controls
                .iter()
                .find(|item| item.role == Role::Display)
                .expect("标题要在")
                .rect
                .3
        };
        for folder in [false, true] {
            let sheet = Sheet::build(&Notice::Empty { folder }, false);
            let estimated = layout(Kind::Empty, &sheet, area, 96, &ESTIMATE).expect("空态卡要画");
            // 字宽 ×3、行高 ×2：内容自然宽必然顶到 420 DIP 上限，标题行必然变高。
            let big = layout(
                Kind::Empty,
                &sheet,
                area,
                96,
                &DistortedMeasurer {
                    width_factor: 3,
                    line: ESTIMATE.line_dip(Tier::Body) * 2,
                },
            )
            .expect("空态卡要画");
            // 字宽 ≈0：自然宽落到下限 240 DIP，卡片仍然画得出来。
            let tiny = layout(
                Kind::Empty,
                &sheet,
                area,
                96,
                &DistortedMeasurer {
                    width_factor: 0,
                    line: ESTIMATE.line_dip(Tier::Body),
                },
            )
            .expect("空态卡要画");
            let width = |plan: &Plan| unpip(plan.frame.2, 96);
            assert_eq!(
                width(&big),
                EMPTY_MAX_WIDTH,
                "folder={folder}：字宽放大三倍后应顶到上限 {EMPTY_MAX_WIDTH}，实得 {}",
                width(&big)
            );
            assert_eq!(
                width(&tiny),
                EMPTY_MIN_WIDTH,
                "folder={folder}：内容再窄也不该低于下限 {EMPTY_MIN_WIDTH}，实得 {}",
                width(&tiny)
            );
            assert!(
                width(&tiny) < width(&estimated) && width(&estimated) < width(&big),
                "folder={folder}：卡片宽度不随量尺变化（{} / {} / {}），说明宽度是估的、不是量的",
                width(&tiny),
                width(&estimated),
                width(&big)
            );
            assert!(
                heading_line(&big) > heading_line(&estimated),
                "标题行高不随实测行高变：{} vs {}",
                heading_line(&estimated),
                heading_line(&big)
            );
        }
    }

    /// §5：空态卡的动作排在**右下**，主按钮（`ID_EMPTY_OPEN`）有且只有一颗，且带
    /// `BS_DEFPUSHBUTTON`；次选在它左边。
    #[test]
    fn empty_card_has_one_primary_action_right_aligned() {
        for dpi in [96u32, 144, 192] {
            for folder in [false, true] {
                let sheet = Sheet::build(&Notice::Empty { folder }, false);
                let plan = layout(Kind::Empty, &sheet, client(1280, 720), dpi, &ESTIMATE)
                    .expect("空态卡要画");
                let primaries: Vec<&Placed> = plan
                    .controls
                    .iter()
                    .filter(|item| item.role == Role::Primary)
                    .collect();
                assert_eq!(
                    primaries.len(),
                    1,
                    "dpi={dpi} folder={folder}：主按钮应当正好一颗，实得 {:?}",
                    primaries.iter().map(|item| item.id).collect::<Vec<_>>()
                );
                let primary = primaries[0];
                assert_eq!(
                    primary.id, ID_EMPTY_OPEN,
                    "主按钮只能挂在已有的「打开/选择文件」动作上"
                );
                // 样式表：只有 Primary 这一档拿到默认按钮位，普通按钮仍是 BS_PUSHBUTTON。
                let kind_bits = |role: Role| (control_style(role, true).1).0 & BS_TYPEMASK;
                assert_eq!(
                    kind_bits(Role::Primary),
                    BS_DEFPUSHBUTTON as u32,
                    "主按钮没带 BS_DEFPUSHBUTTON"
                );
                assert_eq!(kind_bits(Role::Button), BS_PUSHBUTTON as u32);
                assert_eq!(kind_bits(Role::Glyph), BS_OWNERDRAW as u32);
                // 右下：主按钮的底边是全场最低，右缘贴内容右边界（±1px），且在次选按钮右边。
                let right = |item: &Placed| item.rect.0 + item.rect.2;
                let bottom = |item: &Placed| item.rect.1 + item.rect.3;
                let lowest = plan.controls.iter().map(bottom).max().expect("有控件");
                let rightmost = plan.controls.iter().map(right).max().expect("有控件");
                assert_eq!(
                    bottom(primary),
                    lowest,
                    "dpi={dpi} folder={folder}：主按钮不在最低一排：{:?}，最低 {lowest}",
                    primary.rect
                );
                assert!(
                    (rightmost - right(primary)).abs() <= 1,
                    "dpi={dpi} folder={folder}：主按钮右缘没贴内容右边界：{:?}，最右 {rightmost}",
                    primary.rect
                );
                let secondary = plan
                    .controls
                    .iter()
                    .find(|item| item.id == ID_RECENT_FOLDERS)
                    .expect("次选按钮要在卡上");
                assert!(
                    primary.rect.0 >= right(secondary),
                    "dpi={dpi} folder={folder}：主按钮应当排在次选右边，实得 primary={:?} secondary={:?}",
                    primary.rect,
                    secondary.rect
                );
                assert_eq!(
                    plan.controls
                        .iter()
                        .filter(|item| item.role == Role::Button || item.role == Role::Primary)
                        .count(),
                    sheet.buttons.len(),
                    "dpi={dpi} folder={folder}：空态卡的动作少画了"
                );
            }
        }
    }

    /// §5：高度上限来自**主窗口客户区**，超限时只压说明块——一颗按钮、一行标题都不许被裁。
    #[test]
    fn empty_card_shrinks_only_the_hint_when_the_canvas_is_short() {
        let body_line = ESTIMATE.line_dip(Tier::Body);
        let hint_lines = |plan: &Plan| -> i32 {
            plan.controls
                .iter()
                .find(|item| item.id == ID_TEXT_HINT)
                .map_or(0, |item| item.rect.3 / body_line)
        };
        let action_count = |plan: &Plan| -> usize {
            plan.controls
                .iter()
                .filter(|item| item.role == Role::Button || item.role == Role::Primary)
                .count()
        };
        let heading_height = |plan: &Plan| -> i32 {
            plan.controls
                .iter()
                .find(|item| item.role == Role::Display)
                .expect("标题要在")
                .rect
                .3
        };
        let mut sheet = Sheet::build(&Notice::Empty { folder: false }, false);
        sheet.lines[0].text = "也可以打开 ZIP 或 CBZ 漫画压缩包。".repeat(12);

        let tall = layout(Kind::Empty, &sheet, client(1280, 720), 96, &ESTIMATE)
            .expect("高客户区要画出空态卡");
        assert_eq!(
            hint_lines(&tall),
            EMPTY_HINT_MAX_LINES,
            "长说明先按行数上限给满，才有东西可压"
        );
        let short = layout(Kind::Empty, &sheet, client(1280, 190), 96, &ESTIMATE)
            .expect("矮客户区也要画出空态卡");
        assert!(
            hint_lines(&short) < hint_lines(&tall),
            "超上限时没压说明行：{} → {}",
            hint_lines(&tall),
            hint_lines(&short)
        );
        let room_h = unpip(190, 96) - 2 * CARD_BOTTOM;
        assert!(
            unpip(short.frame.3, 96) <= room_h,
            "卡片仍高出客户区可用高：{} DIP > {room_h} DIP",
            unpip(short.frame.3, 96)
        );
        assert_eq!(action_count(&short), 2, "压高度的时候把按钮压掉了");
        assert_eq!(action_count(&tall), 2);
        assert_eq!(
            heading_height(&short),
            heading_height(&tall),
            "标题行被压矮了"
        );
        assert_contained(&short, client(1280, 190));
        // 矮到连「标题 + 页脚」都塞不下：宁可不画，也不画一张点不到按钮的卡。
        assert!(
            layout(Kind::Empty, &sheet, client(1280, 70), 96, &ESTIMATE).is_none(),
            "客户区只有 70px 高时还硬画一张按钮被裁掉的卡"
        );
    }

    /// §6.1 / §6.5 / §6.6：生产量尺必须真的用 `window::font` 的字体与 GDI 实测。
    #[test]
    fn production_measure_reads_the_real_font() {
        let probe = "You can also open ZIP or CBZ comic archives.";
        let mut fonts = Fonts::default();
        fonts.ensure(96);
        assert_eq!(fonts.dpi, 96);
        let real = fonts.width_dip(probe, Tier::Body);
        let guess = text_dip(probe, Tier::Body.nominal_dip());
        assert!(real > 0, "生产量尺量不到字宽");
        assert!(
            (real - guess).abs() > 8,
            "这台机器上实测 {real} 与粗估 {guess} 差不到 8 DIP，这条判据失去意义"
        );
        assert_eq!(
            real,
            unpip_up(font::text_width(fonts.handle(Tier::Body), probe), 96),
            "生产量尺量的不是 window::font 那套字体"
        );
        // 三档字体的面名都必须是系统消息字体（§6.1：同屏不同形就是原来的病根）。
        let want = font::face_name(&font::message_font(96));
        for tier in [Tier::Body, Tier::Display, Tier::Heading] {
            let descriptor = font::font_descriptor(fonts.handle(tier)).expect("读到字体定义");
            assert_eq!(
                font::face_name(&descriptor),
                want,
                "{tier:?} 档的面名不是系统消息字体"
            );
        }
        // 空态标题与正文同字号、只差字重（§5 层级靠字重）；进度/失败标题仍是放大的一档。
        let body = font::font_descriptor(fonts.handle(Tier::Body)).expect("常规定义");
        let display = font::font_descriptor(fonts.handle(Tier::Display)).expect("半粗定义");
        let heading = font::font_descriptor(fonts.handle(Tier::Heading)).expect("标题定义");
        assert_eq!(body.lfHeight, display.lfHeight, "空态标题不该靠放大做层级");
        assert_eq!(display.lfWeight, WEIGHT_SEMIBOLD);
        assert_eq!(body.lfWeight, font::WEIGHT_REGULAR);
        assert!(
            heading.lfHeight.abs() > display.lfHeight.abs(),
            "进度/失败卡的标题档应当比正文大"
        );
        // 实测行高进了版面：卡片标题那一行 = Display 档的实测行高。
        let sheet = Sheet::build(&Notice::Empty { folder: false }, false);
        let plan = layout(Kind::Empty, &sheet, client(1280, 720), 96, &fonts).expect("空态卡要画");
        let heading_rect = plan
            .controls
            .iter()
            .find(|item| item.role == Role::Display)
            .expect("标题要在");
        assert_eq!(
            heading_rect.rect.3,
            dip(fonts.line_dip(Tier::Display), 96),
            "标题行高不是实测值"
        );
        // 换 DPI 要重建行高（字体档跟着窗口 DPI 走）。
        let mut hi = Fonts::default();
        hi.ensure(144);
        assert_eq!(hi.dpi, 144);
        assert!(hi.line_dip(Tier::Body) >= fonts.line_dip(Tier::Body));
    }

    /// 折行计数用的断行单位：表意字逐字可断，拉丁整词不拆——与 `STATIC` 的折行一致。
    #[test]
    fn break_units_keeps_latin_words_whole() {
        assert_eq!(break_units("打开图片"), vec!["打", "开", "图", "片"]);
        assert_eq!(break_units("open file"), vec!["open ", "file"]);
        assert_eq!(break_units("打开 ZIP"), vec!["打", "开", " ", "ZIP"]);
        assert_eq!(break_units(""), Vec::<&str>::new());
        assert_eq!(wrapped_lines(&ESTIMATE, Tier::Body, "open", 1), 1);
        assert_eq!(
            wrapped_lines(
                &ESTIMATE,
                Tier::Body,
                "open file",
                text_dip("open file", 12)
            ),
            1
        );
        assert_eq!(
            wrapped_lines(&ESTIMATE, Tier::Body, "open file", text_dip("open", 12)),
            2
        );
        assert_eq!(
            wrapped_lines(&ESTIMATE, Tier::Body, "打开图片", text_dip("打开", 12)),
            2
        );
        assert_eq!(wrapped_lines(&ESTIMATE, Tier::Body, "打开图片", 0), 0);
    }

    #[test]
    fn readout_groups_thousands_and_keeps_unit() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(13_760), "13,760");
        assert_eq!(group_thousands(32_768), "32,768");
        let sheet = Sheet::build(&progress("山脊全景.tif", PageKey::StatusScanning), false);
        let readout = sheet.readout.expect("有总数就该有读数");
        assert!(
            readout.text.contains("13,760") && readout.text.contains("32,768"),
            "读数没有千分位：{}",
            readout.text
        );
        assert!(sheet.bar && !sheet.indeterminate);
        // 没有总数时退化成忙碌条，且不编出读数。
        let busy = Sheet::build(
            &Notice::Progress {
                heading: PageKey::StatusOpening,
                subject: "a.jpg".to_owned(),
                done: None,
                total: None,
                unit: PageKey::UnitImages,
            },
            false,
        );
        assert!(busy.indeterminate);
        assert!(busy.readout.is_none());
        assert_eq!(busy.counts, (0, 0));
    }
}
