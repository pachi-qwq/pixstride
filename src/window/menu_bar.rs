//! 原生菜单条和设置子菜单，命令交还给主消息循环。
//!
//! 两条契约决定了这个文件的写法：
//! 1. **标签只走 `TextKey`**。菜单在构建时按当前语言取词，于是主菜单、画布右键、「键盘和鼠标」
//!    设置页的动作名同源，切换语言不会漏掉某一块界面。
//! 2. **命令号是身份，不是位置**。每个分区占一段固定区间（分段见表前的注释），插一项只在自己的
//!    段里取空号，别的分区的号、以及画布右键的 `CONTEXT_BASE..` 段都不会位移。刷新勾选按**动作**
//!    匹配（见 `update_checks`），因此加行不会让已有勾选项失效。

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, DestroyMenu, HMENU,
            MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SetMenu,
        },
    },
    core::PCWSTR,
};

use crate::{
    app::{
        WindowAction, WindowContext,
        reading::{ReadingMode, SpreadLayout},
    },
    i18n::{TextKey, WideString, formatted, t},
    image::navigation::{FolderDirection, SortKey},
    settings::{Preference, Preferences},
    view_transform::ViewMode,
};

// 命令号分配：20–39 文件 · 100–107 设置 · 200–219 浏览 · 250–279 查看 · 300–319 阅读。
// 改动前先核对另外两个入口：`window::OPEN_COMMAND`（1）与 `window::CONTEXT_BASE` 起的画布右键段，
// 撞号等于同一个 `WM_COMMAND` 有两种解释。号不必与显示顺序一致：位置由表里的行序决定，
// 号只是这条命令的名字，因此插一行不会让别的条目换号。
const OPEN: u32 = super::OPEN_COMMAND;

const ASSOCIATIONS: u32 = 100;
/// 「设置」弹窗的显式命令号：位于「设置」下拉菜单首项，键盘路径与取证脚本都通过该命令号打开设置窗口。
const OPEN_SETTINGS: u32 = 108;
const INPUT_SETTINGS: u32 = 105;
const ADD_EXPLORER_OPEN: u32 = 106;
const REMOVE_EXPLORER_OPEN: u32 = 107;

/// 一个菜单项：命令号、文案键、要交回主消息循环的**既有**动作（本文件不许新增动作变体）。
type MenuItem = (u32, TextKey, WindowAction);

/// 文件菜单（20 段）。「打开」沿用 `window::OPEN_COMMAND`，把它也写进表里，这样
/// `action` / `covers` / `update_checks` 一张表看全，不再有单独的按号硬编码分支。
/// 破坏性的「移入回收站」单独一组，压在最后。
const FILE: &[&[MenuItem]] = &[
    &[(OPEN, TextKey::MenuOpenImage, WindowAction::Open)],
    &[(20, TextKey::MenuCopyImage, WindowAction::CopyImage)],
    &[(21, TextKey::MenuRecycle, WindowAction::DeleteImage)],
];
/// 浏览（200 段）：翻图 · 跳转 · 换目录 · 排序。
const BROWSE: &[&[MenuItem]] = &[
    &[
        (205, TextKey::ActionPrevious, WindowAction::Previous),
        (206, TextKey::ActionNext, WindowAction::Next),
        (207, TextKey::ActionFirst, WindowAction::First),
        (208, TextKey::ActionLast, WindowAction::Last),
    ],
    &[
        (200, TextKey::MenuJumpToImage, WindowAction::JumpToImage),
        (201, TextKey::MenuRecentFolders, WindowAction::RecentFolders),
    ],
    &[
        (
            202,
            TextKey::MenuPreviousFolder,
            WindowAction::Folder(FolderDirection::Previous),
        ),
        (
            203,
            TextKey::MenuNextFolder,
            WindowAction::Folder(FolderDirection::Next),
        ),
        (
            204,
            TextKey::MenuParentFolder,
            WindowAction::Folder(FolderDirection::Parent),
        ),
    ],
    &[
        (
            210,
            TextKey::MenuSortByName,
            WindowAction::SortBy(SortKey::Name),
        ),
        (
            211,
            TextKey::MenuSortByModified,
            WindowAction::SortBy(SortKey::Modified),
        ),
        (
            212,
            TextKey::MenuSortBySize,
            WindowAction::SortBy(SortKey::Size),
        ),
        (
            213,
            TextKey::MenuSortByExtension,
            WindowAction::SortBy(SortKey::Extension),
        ),
        (214, TextKey::MenuReverseSort, WindowAction::ReverseSort),
    ],
];
/// 查看（250 段）：视图模式 · 阶梯缩放 · 方向 · 取样与动图 · 图片信息。
const VIEW: &[&[MenuItem]] = &[
    &[
        (
            250,
            TextKey::MenuFitWindow,
            WindowAction::SetViewMode(ViewMode::Fit),
        ),
        (
            254,
            TextKey::MenuNativePixels,
            WindowAction::SetViewMode(ViewMode::NativePixels),
        ),
        (
            251,
            TextKey::MenuFitLargeOnly,
            WindowAction::SetViewMode(ViewMode::FitLargeOnly),
        ),
        (
            252,
            TextKey::MenuFitWidth,
            WindowAction::SetViewMode(ViewMode::FitWidth),
        ),
        (
            253,
            TextKey::MenuFitHeight,
            WindowAction::SetViewMode(ViewMode::FitHeight),
        ),
        (255, TextKey::MenuZoomLock, WindowAction::ToggleZoomLock),
    ],
    &[
        (257, TextKey::MenuZoomIn, WindowAction::ZoomIn),
        (258, TextKey::MenuZoomOut, WindowAction::ZoomOut),
        (259, TextKey::MenuResetView, WindowAction::ResetView),
    ],
    &[
        (260, TextKey::MenuMirror, WindowAction::FlipHorizontal),
        (261, TextKey::MenuRotateCw, WindowAction::RotateClockwise),
        (
            262,
            TextKey::MenuRotateCcw,
            WindowAction::RotateCounterClockwise,
        ),
    ],
    &[
        (
            263,
            TextKey::MenuSampleNearest,
            WindowAction::ToggleSampling,
        ),
        (264, TextKey::ActionAnimation, WindowAction::ToggleAnimation),
        (
            265,
            TextKey::ActionFramePrevious,
            WindowAction::FrameStepBackward,
        ),
        (
            266,
            TextKey::ActionFrameNext,
            WindowAction::FrameStepForward,
        ),
    ],
    &[(256, TextKey::MenuImageInfo, WindowAction::ImageInfo)],
];
/// 阅读（300 段）。方向、双页排版和幻灯片各自成组。
/// 幻灯片的秒数写在动作里，标签用 `{0}` 占位符从动作取，键与参数不会各写一遍而对不上。
const READING: &[&[MenuItem]] = &[
    &[
        (
            300,
            TextKey::MenuReadingOff,
            WindowAction::ReadingMode(ReadingMode::Off),
        ),
        (
            301,
            TextKey::MenuReadingLtr,
            WindowAction::ReadingMode(ReadingMode::LeftToRight),
        ),
        (
            302,
            TextKey::MenuReadingRtl,
            WindowAction::ReadingMode(ReadingMode::RightToLeft),
        ),
    ],
    &[
        (303, TextKey::MenuSpread, WindowAction::ToggleSpread),
        (
            304,
            TextKey::MenuSpreadOffset,
            WindowAction::ToggleSpreadOffset,
        ),
        (305, TextKey::MenuSpreadGap, WindowAction::ToggleSpreadGap),
    ],
    &[
        (
            310,
            TextKey::MenuSlideshowSeconds,
            WindowAction::Slideshow(Some(3)),
        ),
        (
            311,
            TextKey::MenuSlideshowSeconds,
            WindowAction::Slideshow(Some(5)),
        ),
        (
            312,
            TextKey::MenuSlideshowSeconds,
            WindowAction::Slideshow(Some(10)),
        ),
        (
            313,
            TextKey::MenuSlideshowStop,
            WindowAction::Slideshow(None),
        ),
    ],
];
/// 设置分区（100 段）。偏好开关与直接命令共用一个条目类型：前者的动作是
/// `TogglePreference`，`update_checks` 据此刷新勾选，不需要再知道 `Preference` 的存在。
const SETTINGS: &[&[MenuItem]] = &[
    // 「设置」窗口由下拉菜单首项打开；鼠标划过顶层「设置」项时按原生菜单正常展开，不中途弹窗。
    &[(
        OPEN_SETTINGS,
        TextKey::SettingsTitle,
        WindowAction::OpenSettings(crate::window::settings::Tab::General),
    )],
    &[(
        ASSOCIATIONS,
        TextKey::MenuDefaultApps,
        WindowAction::FileAssociations,
    )],
    &[
        (
            101,
            TextKey::SettingsRememberWindow,
            WindowAction::TogglePreference(Preference::RememberWindow),
        ),
        (
            102,
            TextKey::SettingsStartupNative,
            WindowAction::TogglePreference(Preference::NativePixels),
        ),
        (
            103,
            TextKey::SettingsDefaultNearest,
            WindowAction::TogglePreference(Preference::Nearest),
        ),
        (
            104,
            TextKey::SettingsConfirmRecycle,
            WindowAction::TogglePreference(Preference::ConfirmRecycle),
        ),
    ],
    &[(
        INPUT_SETTINGS,
        TextKey::SettingsInputButton,
        WindowAction::ConfigureInput,
    )],
    &[
        (
            ADD_EXPLORER_OPEN,
            TextKey::MenuExplorerAdd,
            WindowAction::SetExplorerOpenCommand(true),
        ),
        (
            REMOVE_EXPLORER_OPEN,
            TextKey::MenuExplorerRemove,
            WindowAction::SetExplorerOpenCommand(false),
        ),
    ],
];

/// 菜单条上的分区：标题键 + 条目组，组与组之间画一条分隔线，行序即显示顺序。
/// 文件菜单由 `install` 先装上（保持「文件、设置、浏览、查看、阅读」这条既有顺序），
/// 设置分区由 `settings_popup` 装配。
const SECTIONS: &[(TextKey, &[&[MenuItem]])] = &[
    (TextKey::MenuBrowse, BROWSE),
    (TextKey::MenuView, VIEW),
    (TextKey::MenuReading, READING),
];

/// 全部条目行。再加一张表只改这里：`action`、`covers`、`update_checks` 都从这里取条目，
/// 漏算一条就会让「这个动作在菜单条上没有入口」被判成「有」。
fn groups() -> impl Iterator<Item = &'static [MenuItem]> {
    FILE.iter()
        .copied()
        .chain(
            SECTIONS
                .iter()
                .flat_map(|(_, groups)| groups.iter().copied()),
        )
        .chain(SETTINGS.iter().copied())
}

fn items() -> impl Iterator<Item = &'static MenuItem> {
    groups().flatten()
}

/// 建菜单与刷勾选时的状态快照。
///
/// 只有 `Clone`、没有 `Copy`：`Preferences` 里的 `large_cache_dir` 是 `Option<PathBuf>`，
/// 拥有堆字节。因此本结构一律**按引用**传进 `install` / `append_sections` / `update_checks`
/// ——`append_sections` 要在循环里多次用到同一份状态，按值传就得反复 clone 一个路径，
/// 而刷勾选是 `WM_INITMENUPOPUP` 上的高频路径，不值得为省一个 `&` 付这个代价。
#[derive(Clone)]
pub(super) struct MenuState {
    preferences: Preferences,
    view: ViewMode,
    lock_zoom: bool,
    pub(crate) nearest: bool,
    reading: ReadingMode,
    spread: SpreadLayout,
    gap: bool,
    slide_interval: Option<u32>,
}

impl From<&WindowContext> for MenuState {
    fn from(context: &WindowContext) -> Self {
        let snapshot = context.shared.current_snapshot();
        Self {
            preferences: context.preferences.clone(),
            view: snapshot.view_mode,
            lock_zoom: context.shared.zoom_locked(),
            nearest: snapshot.nearest,
            reading: context.reader.mode,
            spread: if context.reader.mode == ReadingMode::Off {
                SpreadLayout::Single
            } else {
                context.reader.layout
            },
            gap: context.reader.gap_px > 0.0,
            slide_interval: context.reader.interval,
        }
    }
}

/// 某个动作是否已经出现在菜单条上。画布右键只有一层九项，其余命令要靠菜单条到达；
/// 这条查询让「右键里的动作在菜单条上没有入口」变成可断言的事，而不是靠人肉比对两张表。
///
/// 只给交叉用例用（本模块 `rotated_and_playback_commands_now_have_menu_entries`、`window.rs`
/// 的 `menu_and_keyboard_agree_on_the_same_actions`），不参与建菜单或分发命令，
/// 因此正式构建里不必存在。
#[cfg(test)]
pub(super) fn covers(wanted: &WindowAction) -> bool {
    items().any(|(id, _, _)| action(*id).as_ref() == Some(wanted))
}

pub(super) fn action(id: u32) -> Option<WindowAction> {
    items()
        .find(|(command, _, _)| *command == id)
        .map(|(_, _, known)| known.clone())
}

/// 按当前语言渲染一行的标签。
fn item_label(item: &MenuItem) -> String {
    match item {
        (_, key, WindowAction::Slideshow(Some(seconds))) => {
            formatted(*key, &[&seconds.to_string()])
        }
        (_, key, _) => t(*key).to_owned(),
    }
}

/// 把一组条目装进弹出菜单，组与组之间插分隔线。
///
/// 标签在装填时才按当前语言取词，再转成 UTF-16：`PCWSTR` 只是借出去的指针，而文案是运行期
/// 取出来的 `String`，缓冲一旦先被 drop，菜单就读到悬垂指针。所以下面每次调用都先把自己那条
/// 缓冲绑在局部变量上，用完才释放，绝不把临时值的指针交出去。
fn append_items(menu: HMENU, groups: &[&[MenuItem]]) -> Result<()> {
    let mut labels = groups
        .iter()
        .flat_map(|group| group.iter())
        .map(|item| WideString::new(&item_label(item)));
    // SAFETY: menu 由调用方在本线程创建。`title` 是本次迭代持有的 UTF-16 缓冲，活到本轮
    // AppendMenuW 返回之后才释放；取词顺序与表的行序一致，故命令号与标签始终配对。
    unsafe {
        for (index, group) in groups.iter().enumerate() {
            if index > 0 {
                AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            }
            for item in *group {
                let title = labels
                    .next()
                    .expect("标签条数与菜单条目条数不一致，改动 labels 时要同步这里");
                AppendMenuW(menu, MF_STRING, item.0 as usize, title.pcwstr())?;
            }
        }
    }
    Ok(())
}

struct OwnedMenu(HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        // SAFETY: 菜单仍由当前对象持有，尚未转交给窗口或上级菜单。
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

impl OwnedMenu {
    fn append_popup(parent: HMENU, label: &str, child: Self) -> Result<()> {
        let title = WideString::new(label);
        // SAFETY: 两个菜单句柄由当前线程独占；title 的缓冲活到本次 AppendMenuW 返回。
        unsafe { AppendMenuW(parent, MF_POPUP, child.0.0 as usize, title.pcwstr()) }?;
        // Windows 在销毁上级菜单时同时销毁子菜单。
        std::mem::forget(child);
        Ok(())
    }
}

fn settings_popup(state: &MenuState) -> Result<OwnedMenu> {
    // SAFETY: 创建独立的菜单句柄，当前线程负责销毁或转交。
    let menu = OwnedMenu(unsafe { CreatePopupMenu() }?);
    append_items(menu.0, SETTINGS)?;
    update_checks(menu.0, state);
    Ok(menu)
}

/// 刷新勾选项。按**动作**判定状态，不按命令号硬编码：表里插一行、换一个空号都不影响已有判定。
/// 传入的是某个子菜单句柄时，不在这份子菜单里的号会被系统忽略，所以整表扫一遍是安全的。
pub(super) fn update_checks(menu: HMENU, state: &MenuState) {
    for (id, _, command) in items() {
        let checked = match *command {
            WindowAction::TogglePreference(preference) => state.preferences.enabled(preference),
            WindowAction::SortBy(key) => state.preferences.sort.key == key,
            WindowAction::ReverseSort => state.preferences.sort.reverse,
            WindowAction::SetViewMode(mode) => state.view == mode,
            WindowAction::ToggleZoomLock => state.lock_zoom,
            WindowAction::ToggleSampling => state.nearest,
            WindowAction::ReadingMode(mode) => state.reading == mode,
            WindowAction::ToggleSpread => state.spread != SpreadLayout::Single,
            WindowAction::ToggleSpreadOffset => {
                matches!(state.spread, SpreadLayout::Double { offset: true, .. })
            }
            WindowAction::ToggleSpreadGap => state.spread != SpreadLayout::Single && state.gap,
            WindowAction::Slideshow(Some(seconds)) => state.slide_interval == Some(seconds),
            _ => continue,
        };
        update_check(menu, *id, checked);
    }
}

fn update_check(menu: HMENU, id: u32, enabled: bool) {
    let check = if enabled { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: 句柄属于当前 UI 线程；未包含该命令的菜单会忽略请求。
    unsafe { CheckMenuItem(menu, id, (MF_BYCOMMAND | check).0) };
}

pub(super) fn append_sections(menu: HMENU, state: &MenuState) -> Result<()> {
    OwnedMenu::append_popup(menu, t(TextKey::MenuSettings), settings_popup(state)?)?;
    for (title, groups) in SECTIONS {
        // SAFETY: 新建子菜单，当前线程持有，直到转交给调用方的菜单。
        let submenu = OwnedMenu(unsafe { CreatePopupMenu() }?);
        append_items(submenu.0, groups)?;
        update_checks(submenu.0, state);
        OwnedMenu::append_popup(menu, t(*title), submenu)?;
    }
    Ok(())
}

pub(super) fn install(hwnd: HWND, state: &MenuState) -> Result<()> {
    // SAFETY: 这些新建菜单在转交前由当前线程持有。
    let bar = OwnedMenu(unsafe { CreateMenu() }?);
    // SAFETY: 新建子菜单，调用方负责转交或销毁。
    let file = OwnedMenu(unsafe { CreatePopupMenu() }?);
    append_items(file.0, FILE)?;
    OwnedMenu::append_popup(bar.0, t(TextKey::MenuFile), file)?;
    append_sections(bar.0, state)?;
    // SAFETY: hwnd 属于当前 UI 线程，SetMenu 成功后由窗口持有菜单。
    unsafe { SetMenu(hwnd, Some(bar.0)) }.context("无法安装主窗口菜单")?;
    std::mem::forget(bar);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Locale, with_locale};

    /// 命令号是这张表的身份：重复号让两个菜单项共用一次点击结果，越进画布右键那段则让同一个
    /// `WM_COMMAND` 有两种解释。`window.rs` 的自检只盯右键那侧，这里补上菜单条这侧。
    #[test]
    fn command_ids_are_unique_and_clear_of_other_entry_points() {
        let ids: Vec<u32> = items().map(|(id, _, _)| *id).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        let before = sorted.len();
        sorted.dedup();
        assert_eq!(sorted.len(), before, "菜单条里有重复的命令号");

        let clash: Vec<u32> = super::super::menu_commands()
            .iter()
            .map(|(id, _, _)| *id)
            .filter(|id| ids.contains(id))
            .collect();
        assert!(clash.is_empty(), "菜单条占用了画布右键的命令号 {clash:?}");
        assert!(
            ids.contains(&OPEN),
            "「打开」要在表里，action 与 covers 才认得它"
        );
    }

    /// 顶层菜单顺序和「设置」下拉首项：「设置」走正常 Windows 下拉菜单，不再在
    /// `WM_INITMENUPOPUP` 截胡开弹窗（避免从「文件」划向「浏览」时路过「设置」误弹设置窗），
    /// 第一项固定为打开设置对话框。
    #[test]
    fn settings_menu_keeps_top_level_order_and_opens_settings_first() {
        let order: Vec<TextKey> = [TextKey::MenuFile, TextKey::MenuSettings]
            .into_iter()
            .chain(SECTIONS.iter().map(|(title, _)| *title))
            .collect();
        assert_eq!(
            order,
            vec![
                TextKey::MenuFile,
                TextKey::MenuSettings,
                TextKey::MenuBrowse,
                TextKey::MenuView,
                TextKey::MenuReading,
            ],
            "顶层顺序必须是 文件、设置、浏览、查看、阅读"
        );
        let first = SETTINGS
            .first()
            .and_then(|group| group.first())
            .expect("设置菜单不能为空");
        assert_eq!(first.0, OPEN_SETTINGS);
        assert_eq!(
            first.2,
            WindowAction::OpenSettings(crate::window::settings::Tab::General)
        );
    }

    /// 每条标签在中英两种语言下都取得到词，且同一分区内不重名——重名等于把菜单变成谜面。
    #[test]
    fn labels_are_filled_and_unique_within_a_section() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                for (title, groups) in SECTIONS {
                    let mut names: Vec<String> = Vec::new();
                    for item in groups.iter().copied().flatten() {
                        let text = item_label(item);
                        assert!(!text.trim().is_empty(), "{title:?} 分区有条目缺文案");
                        names.push(text);
                    }
                    names.sort_unstable();
                    let before = names.len();
                    names.dedup();
                    assert_eq!(names.len(), before, "{title:?} 分区里有同名条目");
                }
                for item in FILE.iter().chain(SETTINGS.iter()).copied().flatten() {
                    assert!(!item_label(item).trim().is_empty(), "有条目缺文案");
                }
            });
        }
    }

    /// 号段改成表驱动后，设置分区那几条命令的解释必须原样保留：它们不再由 `action` 里的 `if`
    /// 分支兜底，表里写错号或写错动作，`window` 侧只会安静地把这次点击丢掉。
    #[test]
    fn settings_commands_keep_their_actions() {
        assert_eq!(action(ASSOCIATIONS), Some(WindowAction::FileAssociations));
        assert_eq!(action(INPUT_SETTINGS), Some(WindowAction::ConfigureInput));
        assert_eq!(
            action(ADD_EXPLORER_OPEN),
            Some(WindowAction::SetExplorerOpenCommand(true))
        );
        assert_eq!(
            action(REMOVE_EXPLORER_OPEN),
            Some(WindowAction::SetExplorerOpenCommand(false))
        );
        assert_eq!(
            action(101),
            Some(WindowAction::TogglePreference(Preference::RememberWindow))
        );
        assert_eq!(action(OPEN), Some(WindowAction::Open));
        assert_eq!(
            action(super::super::CONTEXT_BASE),
            None,
            "右键段的命令号不该由菜单条解释"
        );
    }

    /// 本轮补进来的命令：右键没有、此前菜单条也没有的那些动作，现在必须能在菜单条上点到。
    /// 用 `covers` 判定而不是比对条目名，两张表不会各写一份叫法。
    #[test]
    fn rotated_and_playback_commands_now_have_menu_entries() {
        for action in [
            WindowAction::RotateCounterClockwise,
            WindowAction::FlipHorizontal,
            WindowAction::ZoomIn,
            WindowAction::ZoomOut,
            WindowAction::ResetView,
            WindowAction::ToggleSampling,
            WindowAction::ToggleSpread,
            WindowAction::ToggleSpreadOffset,
            WindowAction::ToggleSpreadGap,
            WindowAction::ToggleAnimation,
            WindowAction::FrameStepBackward,
            WindowAction::FrameStepForward,
            WindowAction::Previous,
            WindowAction::Next,
            WindowAction::First,
            WindowAction::Last,
            WindowAction::CopyImage,
            WindowAction::DeleteImage,
        ] {
            assert!(covers(&action), "{action:?} 在菜单条上没有入口");
        }
    }

    #[test]
    fn reading_menu_checks_follow_layout_offset_and_gap_independently() {
        use windows::Win32::UI::WindowsAndMessaging::GetMenuState;

        // SAFETY: 本线程创建未挂到窗口的菜单，OwnedMenu 持有句柄直到所有查询结束。
        let menu = OwnedMenu(unsafe { CreatePopupMenu() }.expect("创建阅读子菜单失败"));
        append_items(menu.0, READING).expect("装填阅读子菜单失败");
        let check = |spread, gap, expected| {
            update_checks(
                menu.0,
                &MenuState {
                    preferences: Preferences::default(),
                    view: ViewMode::FitWidth,
                    lock_zoom: false,
                    nearest: false,
                    reading: ReadingMode::RightToLeft,
                    spread,
                    gap,
                    slide_interval: None,
                },
            );
            let actual = [
                WindowAction::ToggleSpread,
                WindowAction::ToggleSpreadOffset,
                WindowAction::ToggleSpreadGap,
            ]
            .map(|action| {
                let id = items()
                    .find(|(_, _, cmd)| *cmd == action)
                    .expect("缺少阅读菜单项")
                    .0;
                // SAFETY: menu.0 在闭包执行期间由本线程持有，查询只读取指定命令的状态。
                let flags = unsafe { GetMenuState(menu.0, id, MF_BYCOMMAND) };
                assert_ne!(flags, u32::MAX, "阅读子菜单没有 {action:?}");
                flags & MF_CHECKED.0 != 0
            });
            assert_eq!(actual, expected);
        };
        let double = |offset| SpreadLayout::Double {
            cover_single: true,
            offset,
        };
        check(double(false), true, [true, false, true]);
        check(double(true), false, [true, true, false]);
        check(SpreadLayout::Single, true, [false, false, false]);
    }

    /// 查看菜单里的「像素格显示（不平滑）」必须按 `MenuState.nearest` 显示和取消原生勾选。
    #[test]
    fn view_menu_checks_crisp_pixels_when_nearest_active() {
        use windows::Win32::UI::WindowsAndMessaging::GetMenuState;

        let (sample_id, sample_key) = items()
            .find(|(_, _, cmd)| *cmd == WindowAction::ToggleSampling)
            .map(|(id, key, _)| (*id, *key))
            .expect("查看菜单里必须有像素格显示命令");
        assert_eq!(sample_key, TextKey::MenuSampleNearest);
        // SAFETY: 创建临时独立子菜单，OwnedMenu 在作用域结束时负责销毁。
        let menu = OwnedMenu(unsafe { CreatePopupMenu() }.expect("创建查看子菜单失败"));
        append_items(menu.0, VIEW).expect("装填查看子菜单失败");
        let mut state = MenuState {
            preferences: Preferences::default(),
            view: ViewMode::Fit,
            lock_zoom: false,
            nearest: false,
            reading: ReadingMode::Off,
            spread: SpreadLayout::Single,
            gap: false,
            slide_interval: None,
        };
        update_checks(menu.0, &state);
        // SAFETY: menu.0 归本测试持有，GetMenuState 只读取勾选位。
        assert_eq!(
            unsafe { GetMenuState(menu.0, sample_id, MF_BYCOMMAND) } & MF_CHECKED.0,
            0,
            "默认平滑模式下不应勾选像素格显示"
        );
        state.nearest = true;
        update_checks(menu.0, &state);
        // SAFETY: 同上。
        assert_eq!(
            unsafe { GetMenuState(menu.0, sample_id, MF_BYCOMMAND) } & MF_CHECKED.0,
            MF_CHECKED.0,
            "开启像素格模式后查看菜单必须勾选对应项"
        );
    }
}
