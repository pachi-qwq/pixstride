//! 界面文案：中英两套字符串按当前语言取用。
//!
//! 为什么用枚举而不是散落的字面量：菜单标签、标题栏状态、对话框正文、错误提示、无障碍名称
//! 必须同源，否则「同一个动作在右键菜单和主菜单里叫不同名字」这类问题无从检查（设计稿明确
//! 要求两处一致）。枚举键让「有没有翻译」变成编译期问题——新增一个 `TextKey` 而忘了填英文，
//! `text()` 里的 match 就不完整，构建直接失败。
//!
//! 不覆盖的内容：命令行输出、`diagnostics` 的指标名、以及写进注册表的值（ProgID 描述、
//! `MUIVerb`）。注册表值在语言切换时不会被重写，因为那属于系统级归属信息，见
//! `src/window/associations.rs`。
//!
//! 线程归属：`set_locale` 只在 UI 线程调用；`current_locale` 可能被工作线程读取（错误文案在
//! 解码线程里组装），所以状态用原子量，取值允许读到切换前的上一份，不会撕裂。

use std::sync::atomic::{AtomicU8, Ordering};

use windows::core::PCWSTR;

/// 界面语言选择。`System` 表示跟随系统首选语言，另两项为强制指定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LanguageChoice {
    System,
    ZhCn,
    En,
}

impl LanguageChoice {
    pub(crate) const VALUES: [(LanguageChoice, &'static str); 3] = [
        (LanguageChoice::System, "system"),
        (LanguageChoice::ZhCn, "zh-CN"),
        (LanguageChoice::En, "en"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(choice, _)| *choice == self)
            .map_or("system", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(choice, _)| *choice)
    }
}

/// 实际生效的语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Locale {
    ZhCn = 0,
    En = 1,
}

impl Locale {
    fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::En,
            _ => Self::ZhCn,
        }
    }
}

static CURRENT_LOCALE: AtomicU8 = AtomicU8::new(Locale::ZhCn as u8);

#[cfg(test)]
thread_local! {
    /// 单测期间的线程局部语言覆盖，使并发用例互不干扰全局语言状态。
    static TEST_LOCALE: std::cell::Cell<Option<Locale>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn current_locale() -> Locale {
    #[cfg(test)]
    if let Some(locale) = TEST_LOCALE.with(std::cell::Cell::get) {
        return locale;
    }
    Locale::from_raw(CURRENT_LOCALE.load(Ordering::Relaxed))
}

pub(crate) fn set_locale(locale: Locale) {
    CURRENT_LOCALE.store(locale as u8, Ordering::Relaxed);
}

/// 测试专用：在当前测试线程内临时切换语言，作用域结束（含 panic 展开）自动恢复，
/// 避免并发 `cargo test` 线程互相改写全局语言导致偶发失败。
#[cfg(test)]
pub(crate) fn with_locale<R>(locale: Locale, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<Locale>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LOCALE.with(|slot| slot.set(self.0));
        }
    }
    let previous = TEST_LOCALE.with(|slot| slot.replace(Some(locale)));
    let _guard = Restore(previous);
    body()
}

/// 所有面向用户的文案键。命名规则：`<界面>.<元素>`，同一动作在不同入口共用一个键，
/// 这样「右键菜单和主菜单叫法不一致」在结构上就写不出来。
// 这张表是**完整清单**，不是「当前用得到的键」：`t()` 只按传进来的键查文案，所以还没接进
// 界面的键在正式构建里没有构造点。删掉它们等于把已定稿的词条丢掉，接界面时又要重写，
// 因此这里放过 dead_code 判定；键的覆盖由 `ALL_KEYS` 与 `every_variant_is_registered_in_all_keys`
// 在测试构建里钉住，未接线的键清单已随本轮回执交出。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextKey {
    // 通用
    AppName,
    DialogOpen,
    DialogCancel,
    DialogClose,
    DialogYes,
    DialogNo,
    DialogOk,
    // 主菜单
    MenuFile,
    MenuSettings,
    MenuBrowse,
    MenuView,
    MenuReading,
    MenuOpenImage,
    MenuJumpToImage,
    MenuRecentFolders,
    MenuPreviousFolder,
    MenuNextFolder,
    MenuParentFolder,
    MenuSortByName,
    MenuSortByModified,
    MenuSortBySize,
    MenuSortByExtension,
    MenuReverseSort,
    MenuFitWindow,
    MenuFitLargeOnly,
    MenuFitWidth,
    MenuFitHeight,
    MenuNativePixels,
    MenuZoomIn,
    MenuZoomOut,
    MenuResetView,
    MenuSampleNearest,
    MenuMirror,
    MenuRotateCw,
    MenuRotateCcw,
    MenuImageInfo,
    MenuCopyImage,
    MenuRecycle,
    MenuSlideshow,
    MenuSlideshowSeconds,
    MenuSlideshowStop,
    MenuReadingMode,
    MenuReadingOff,
    MenuReadingLtr,
    MenuReadingRtl,
    MenuSpread,
    MenuSpreadOffset,
    MenuSpreadGap,
    MenuZoomLock,
    // 设置分区在菜单条上的标签。资源管理器入口那两项与设置页里的「添加入口 / 移除入口」
    // 分开：设置页有分组标题兜着，菜单条上必须自己说清是什么入口。
    MenuDefaultApps,
    MenuExplorerAdd,
    MenuExplorerRemove,
    // 设置窗口
    SettingsTitle,
    SettingsPageAppearance,
    SettingsPageBrowsing,
    SettingsPageDefaults,
    SettingsTheme,
    SettingsThemeSystem,
    SettingsThemeLight,
    SettingsThemeDark,
    SettingsThemeContrast,
    SettingsAccent,
    SettingsAccentHint,
    SettingsLanguage,
    SettingsLanguageSystem,
    SettingsLanguageZh,
    SettingsLanguageEn,
    SettingsRememberWindow,
    SettingsStartupNative,
    SettingsDefaultNearest,
    SettingsConfirmRecycle,
    SettingsInputButton,
    SettingsAssociationsIntro,
    SettingsAssociationFilter,
    SettingsAssociationUnknown,
    SettingsAssociationOther,
    SettingsAssociationUs,
    SettingsAssociationOpenWindows,
    SettingsAssociationRefresh,
    SettingsExplorerEntry,
    SettingsExplorerAdd,
    SettingsExplorerRemove,
    // 画布右键
    ContextPrevious,
    ContextNext,
    ContextJump,
    ContextFit,
    ContextNative,
    ContextRotate,
    ContextCopy,
    ContextInfo,
    ContextRecycle,
    // 空窗口与状态
    EmptyTitle,
    EmptyHint,
    EmptyOpenAction,
    StatusLoading,
    StatusOpeningArchive,
    StatusScanningFolder,
    StatusPaused,
    StatusNearest,
    StatusLargeCache,
    // 边界选项
    BoundaryLastTitle,
    BoundaryFirstTitle,
    BoundaryWrapForward,
    BoundaryWrapBackward,
    BoundaryNextFolder,
    BoundaryPreviousFolder,
    BoundaryStay,
    // 跳转与最近
    JumpTitle,
    JumpArchiveTitle,
    JumpSearchHint,
    JumpNoMatch,
    JumpCount,
    RecentTitle,
    RecentEmpty,
    // 图片信息
    InfoTitle,
    InfoFileSection,
    InfoCaptureSection,
    InfoName,
    InfoFolder,
    InfoArchiveMember,
    InfoFormat,
    InfoFileSize,
    InfoPixelSize,
    InfoZoom,
    InfoCaptureTime,
    InfoCamera,
    InfoLens,
    InfoFocalLength,
    InfoAperture,
    InfoShutter,
    InfoIso,
    InfoExposureBias,
    InfoGps,
    InfoGpsExpand,
    InfoGpsCollapse,
    InfoReading,
    InfoNoCapture,
    InfoBrokenCapture,
    InfoPartialCapture,
    // 错误与提示
    ErrorTitle,
    ErrorOpenSettings,
    ErrorOpenPicker,
    ErrorDecode,
    ErrorFolderScan,
    ErrorNoImage,
    ErrorNothingToCopy,
    ErrorClipboard,
    ErrorRecycleFailed,
    ErrorArchiveReadOnly,
    ErrorEmptyChoice,
    ErrorChoiceOverflow,
    ErrorBoundaryDialog,
    ErrorNoFolder,
    // 回收站确认
    RecycleTitle,
    RecycleBody,
    // 键鼠设置：动作名。与右键菜单/主菜单里的同一命令必须同字，否则用户按菜单里的名字
    // 去设置页找不到那一项（有单测交叉比对）。
    ActionOpen,
    ActionPrevious,
    ActionNext,
    ActionFirst,
    ActionLast,
    ActionPagePrevious,
    ActionPageNext,
    ActionFit,
    ActionNative,
    ActionZoomIn,
    ActionZoomOut,
    ActionResetView,
    ActionMirror,
    ActionRotateCw,
    ActionRotateCcw,
    ActionCopy,
    ActionAnimation,
    ActionFramePrevious,
    ActionFrameNext,
    ActionSample,
    BindingsFixedKey,
    BindingsTitle,
    BindingsActionColumn,
    BindingsKeyColumn,
    BindingsWheel,
    BindingsDoubleClick,
    BindingsPan,
    BindingsReset,
    BindingsConflict,
    BindingsDefaultHint,
    /// 动作下拉里的「{动作}（默认 {键}）」模板。
    BindingsActionDefault,
    BindingsUnassign,
    BindingsWheelZoom,
    BindingsWheelScroll,
    BindingsOff,
    BindingsDoubleClickFit,
    BindingsDoubleClickMaximize,
    BindingsPanLeft,
    BindingsPanMiddle,
    // 边界弹窗重做后新增的键（表尾追加，已有键的字面量与语义都不动）
    BoundaryBodyForward,
    BoundaryBodyBackward,
    BoundaryPolicyLabel,
    BoundaryAskRadio,
    BoundaryWrapRadio,
    BoundaryStayRadio,
}

/// 全部键。用于文案自检与审计脚本遍历；是否漏登记由单测
/// `every_variant_is_registered_in_all_keys` 直接比对源码里的枚举定义。
///
/// 只在测试构建里存在：它是「表是否覆盖全」这条交叉用例的守卫（逐键查中英、查重复、查占位数），
/// 运行时取值一律走 `t()` 的 match，不需要遍历这份清单。
#[cfg(test)]
pub(crate) const ALL_KEYS: &[TextKey] = &[
    TextKey::AppName,
    TextKey::DialogOpen,
    TextKey::DialogCancel,
    TextKey::DialogClose,
    TextKey::DialogYes,
    TextKey::DialogNo,
    TextKey::DialogOk,
    TextKey::MenuFile,
    TextKey::MenuSettings,
    TextKey::MenuBrowse,
    TextKey::MenuView,
    TextKey::MenuReading,
    TextKey::MenuOpenImage,
    TextKey::MenuJumpToImage,
    TextKey::MenuRecentFolders,
    TextKey::MenuPreviousFolder,
    TextKey::MenuNextFolder,
    TextKey::MenuParentFolder,
    TextKey::MenuSortByName,
    TextKey::MenuSortByModified,
    TextKey::MenuSortBySize,
    TextKey::MenuSortByExtension,
    TextKey::MenuReverseSort,
    TextKey::MenuFitWindow,
    TextKey::MenuFitLargeOnly,
    TextKey::MenuFitWidth,
    TextKey::MenuFitHeight,
    TextKey::MenuNativePixels,
    TextKey::MenuZoomIn,
    TextKey::MenuZoomOut,
    TextKey::MenuResetView,
    TextKey::MenuSampleNearest,
    TextKey::MenuMirror,
    TextKey::MenuRotateCw,
    TextKey::MenuRotateCcw,
    TextKey::MenuImageInfo,
    TextKey::MenuCopyImage,
    TextKey::MenuRecycle,
    TextKey::MenuSlideshow,
    TextKey::MenuSlideshowSeconds,
    TextKey::MenuSlideshowStop,
    TextKey::MenuReadingMode,
    TextKey::MenuReadingOff,
    TextKey::MenuReadingLtr,
    TextKey::MenuReadingRtl,
    TextKey::MenuSpread,
    TextKey::MenuSpreadOffset,
    TextKey::MenuSpreadGap,
    TextKey::MenuZoomLock,
    TextKey::MenuDefaultApps,
    TextKey::MenuExplorerAdd,
    TextKey::MenuExplorerRemove,
    TextKey::SettingsTitle,
    TextKey::SettingsPageAppearance,
    TextKey::SettingsPageBrowsing,
    TextKey::SettingsPageDefaults,
    TextKey::SettingsTheme,
    TextKey::SettingsThemeSystem,
    TextKey::SettingsThemeLight,
    TextKey::SettingsThemeDark,
    TextKey::SettingsThemeContrast,
    TextKey::SettingsAccent,
    TextKey::SettingsAccentHint,
    TextKey::SettingsLanguage,
    TextKey::SettingsLanguageSystem,
    TextKey::SettingsLanguageZh,
    TextKey::SettingsLanguageEn,
    TextKey::SettingsRememberWindow,
    TextKey::SettingsStartupNative,
    TextKey::SettingsDefaultNearest,
    TextKey::SettingsConfirmRecycle,
    TextKey::SettingsInputButton,
    TextKey::SettingsAssociationsIntro,
    TextKey::SettingsAssociationFilter,
    TextKey::SettingsAssociationUnknown,
    TextKey::SettingsAssociationOther,
    TextKey::SettingsAssociationUs,
    TextKey::SettingsAssociationOpenWindows,
    TextKey::SettingsAssociationRefresh,
    TextKey::SettingsExplorerEntry,
    TextKey::SettingsExplorerAdd,
    TextKey::SettingsExplorerRemove,
    TextKey::ContextPrevious,
    TextKey::ContextNext,
    TextKey::ContextJump,
    TextKey::ContextFit,
    TextKey::ContextNative,
    TextKey::ContextRotate,
    TextKey::ContextCopy,
    TextKey::ContextInfo,
    TextKey::ContextRecycle,
    TextKey::EmptyTitle,
    TextKey::EmptyHint,
    TextKey::EmptyOpenAction,
    TextKey::StatusLoading,
    TextKey::StatusOpeningArchive,
    TextKey::StatusScanningFolder,
    TextKey::StatusPaused,
    TextKey::StatusNearest,
    TextKey::StatusLargeCache,
    TextKey::BoundaryLastTitle,
    TextKey::BoundaryFirstTitle,
    TextKey::BoundaryWrapForward,
    TextKey::BoundaryWrapBackward,
    TextKey::BoundaryNextFolder,
    TextKey::BoundaryPreviousFolder,
    TextKey::BoundaryStay,
    TextKey::JumpTitle,
    TextKey::JumpArchiveTitle,
    TextKey::JumpSearchHint,
    TextKey::JumpNoMatch,
    TextKey::JumpCount,
    TextKey::RecentTitle,
    TextKey::RecentEmpty,
    TextKey::InfoTitle,
    TextKey::InfoFileSection,
    TextKey::InfoCaptureSection,
    TextKey::InfoName,
    TextKey::InfoFolder,
    TextKey::InfoArchiveMember,
    TextKey::InfoFormat,
    TextKey::InfoFileSize,
    TextKey::InfoPixelSize,
    TextKey::InfoZoom,
    TextKey::InfoCaptureTime,
    TextKey::InfoCamera,
    TextKey::InfoLens,
    TextKey::InfoFocalLength,
    TextKey::InfoAperture,
    TextKey::InfoShutter,
    TextKey::InfoIso,
    TextKey::InfoExposureBias,
    TextKey::InfoGps,
    TextKey::InfoGpsExpand,
    TextKey::InfoGpsCollapse,
    TextKey::InfoReading,
    TextKey::InfoNoCapture,
    TextKey::InfoBrokenCapture,
    TextKey::InfoPartialCapture,
    TextKey::ErrorTitle,
    TextKey::ErrorOpenSettings,
    TextKey::ErrorOpenPicker,
    TextKey::ErrorDecode,
    TextKey::ErrorFolderScan,
    TextKey::ErrorNoImage,
    TextKey::ErrorNothingToCopy,
    TextKey::ErrorClipboard,
    TextKey::ErrorRecycleFailed,
    TextKey::ErrorArchiveReadOnly,
    TextKey::ErrorEmptyChoice,
    TextKey::ErrorChoiceOverflow,
    TextKey::ErrorBoundaryDialog,
    TextKey::ErrorNoFolder,
    TextKey::RecycleTitle,
    TextKey::RecycleBody,
    TextKey::ActionOpen,
    TextKey::ActionPrevious,
    TextKey::ActionNext,
    TextKey::ActionFirst,
    TextKey::ActionLast,
    TextKey::ActionPagePrevious,
    TextKey::ActionPageNext,
    TextKey::ActionFit,
    TextKey::ActionNative,
    TextKey::ActionZoomIn,
    TextKey::ActionZoomOut,
    TextKey::ActionResetView,
    TextKey::ActionMirror,
    TextKey::ActionRotateCw,
    TextKey::ActionRotateCcw,
    TextKey::ActionCopy,
    TextKey::ActionAnimation,
    TextKey::ActionFramePrevious,
    TextKey::ActionFrameNext,
    TextKey::ActionSample,
    TextKey::BindingsFixedKey,
    TextKey::BindingsTitle,
    TextKey::BindingsActionColumn,
    TextKey::BindingsKeyColumn,
    TextKey::BindingsWheel,
    TextKey::BindingsDoubleClick,
    TextKey::BindingsPan,
    TextKey::BindingsReset,
    TextKey::BindingsConflict,
    TextKey::BindingsDefaultHint,
    TextKey::BindingsActionDefault,
    TextKey::BindingsUnassign,
    TextKey::BindingsWheelZoom,
    TextKey::BindingsWheelScroll,
    TextKey::BindingsOff,
    TextKey::BindingsDoubleClickFit,
    TextKey::BindingsDoubleClickMaximize,
    TextKey::BindingsPanLeft,
    TextKey::BindingsPanMiddle,
    TextKey::BoundaryBodyForward,
    TextKey::BoundaryBodyBackward,
    TextKey::BoundaryPolicyLabel,
    TextKey::BoundaryAskRadio,
    TextKey::BoundaryWrapRadio,
    TextKey::BoundaryStayRadio,
];

/// 逐键返回中英两份文案。缺任何一支都是编译错误，这是「切换语言不会漏界面」的结构保证。
///
/// `{0}`、`{1}` 是占位符，只在 [`formatted`] 里替换；直接用 [`t`] 取会原样带出花括号。
fn text(key: TextKey) -> (&'static str, &'static str) {
    use TextKey as K;
    match key {
        K::AppName => ("Pixstride", "Pixstride"),
        K::DialogOpen => ("打开", "Open"),
        K::DialogCancel => ("取消", "Cancel"),
        K::DialogClose => ("关闭", "Close"),
        K::DialogYes => ("是", "Yes"),
        K::DialogNo => ("否", "No"),
        K::DialogOk => ("确定", "OK"),
        K::MenuFile => ("文件(&F)", "File(&F)"),
        K::MenuSettings => ("设置(&S)", "Settings(&S)"),
        K::MenuBrowse => ("浏览(&B)", "Browse(&B)"),
        K::MenuView => ("查看(&V)", "View(&V)"),
        K::MenuReading => ("阅读(&R)", "Reading(&R)"),
        K::MenuOpenImage => ("打开图片或压缩包…", "Open image or archive…"),
        K::MenuJumpToImage => ("跳转到图片…", "Jump to Image…"),
        K::MenuRecentFolders => ("最近文件夹…", "Recent folders…"),
        K::MenuPreviousFolder => ("上一个文件夹", "Previous folder"),
        K::MenuNextFolder => ("下一个文件夹", "Next folder"),
        K::MenuParentFolder => ("上级文件夹", "Parent folder"),
        K::MenuSortByName => ("按文件名排序", "Sort by name"),
        K::MenuSortByModified => ("按修改日期排序", "Sort by date modified"),
        K::MenuSortBySize => ("按文件大小排序", "Sort by size"),
        K::MenuSortByExtension => ("按扩展名排序", "Sort by extension"),
        K::MenuReverseSort => ("倒序", "Reverse order"),
        // 与画布右键同项的英文必须一字不差（设计稿 §6.5「右键菜单和主菜单中的同一项使用一致的名称」）。
        K::MenuFitWindow => ("适应窗口", "Fit to Window"),
        K::MenuFitLargeOnly => ("只缩小大图", "Fit large images only"),
        K::MenuFitWidth => ("适应宽度", "Fit to width"),
        K::MenuFitHeight => ("适应高度", "Fit to height"),
        K::MenuNativePixels => ("原始像素 1:1", "Actual Pixels 1:1"),
        K::MenuZoomIn => ("放大", "Zoom In"),
        K::MenuZoomOut => ("缩小", "Zoom Out"),
        K::MenuResetView => ("重置视图", "Reset View"),
        // 与「键盘和鼠标」设置页里的动作名同字，否则用户按菜单名去设置里找不到那一项。
        K::MenuSampleNearest => ("像素格显示（不平滑）", "Crisp pixels (no smoothing)"),
        K::MenuMirror => ("水平镜像", "Flip Horizontal"),
        K::MenuRotateCw => ("顺时针旋转 90°", "Rotate right 90°"),
        K::MenuRotateCcw => ("逆时针旋转 90°", "Rotate left 90°"),
        // 菜单项带省略号表示"后面还有窗口"，与画布右键那一项同字（见交叉用例）。
        K::MenuImageInfo => ("图片信息…", "Image information…"),
        K::MenuCopyImage => ("复制图片", "Copy Image"),
        K::MenuRecycle => ("移入回收站", "Move to Recycle Bin"),
        K::MenuSlideshow => ("幻灯片", "Slideshow"),
        K::MenuSlideshowSeconds => ("幻灯片 · {0} 秒", "Slideshow: {0} seconds"),
        K::MenuSlideshowStop => ("停止幻灯片", "Stop slideshow"),
        K::MenuReadingMode => ("阅读模式", "Reading mode"),
        K::MenuReadingOff => ("普通浏览", "Normal browsing"),
        K::MenuReadingLtr => ("漫画阅读 · 从左向右", "Comic reading (left to right)"),
        K::MenuReadingRtl => ("漫画阅读 · 从右向左", "Comic reading (right to left)"),
        K::MenuSpread => ("双页阅读", "Double-page view"),
        K::MenuSpreadOffset => ("双页偏移 1 页", "Offset spread by 1 page"),
        K::MenuSpreadGap => ("显示中缝（4 像素）", "Show page gap (4 px)"),
        K::MenuZoomLock => ("锁定缩放比例", "Lock zoom"),
        K::MenuDefaultApps => ("Windows 默认应用…", "Windows default apps…"),
        K::MenuExplorerAdd => ("添加右键打开入口", "Add Explorer “Open” entry"),
        K::MenuExplorerRemove => ("移除右键打开入口", "Remove Explorer “Open” entry"),
        K::SettingsTitle => ("设置", "Settings"),
        K::SettingsPageAppearance => ("外观和语言", "Appearance and language"),
        K::SettingsPageBrowsing => ("浏览习惯", "Browsing"),
        K::SettingsPageDefaults => ("默认应用", "Default apps"),
        K::SettingsTheme => ("主题", "Theme"),
        K::SettingsThemeSystem => ("跟随系统", "Use system setting"),
        K::SettingsThemeLight => ("浅色", "Light"),
        K::SettingsThemeDark => ("深色", "Dark"),
        K::SettingsThemeContrast => ("高对比度", "High contrast"),
        K::SettingsAccent => ("强调色", "Accent color"),
        K::SettingsAccentHint => (
            "使用 Windows 的强调色，改后立即生效。棋盘和照片不受影响。",
            "Uses the Windows accent color and applies immediately. The checkerboard and photos stay untouched.",
        ),
        K::SettingsLanguage => ("语言", "Language"),
        K::SettingsLanguageSystem => ("跟随系统", "Use system language"),
        K::SettingsLanguageZh => ("简体中文", "简体中文"),
        K::SettingsLanguageEn => ("English", "English"),
        K::SettingsRememberWindow => ("记住窗口位置和大小", "Remember window position and size"),
        K::SettingsStartupNative => ("默认用原始像素 1:1", "Start at actual pixels 1:1"),
        K::SettingsDefaultNearest => ("放大时不平滑（保留像素格）", "Crisp pixels when zoomed in"),
        K::SettingsConfirmRecycle => ("移入回收站前确认", "Ask before moving to Recycle Bin"),
        K::SettingsInputButton => ("键盘和鼠标…", "Keyboard and mouse…"),
        K::SettingsAssociationsIntro => (
            "下面是这些格式当前由哪个应用打开。想换就用下面的按钮，由 Windows 确认。",
            "These are the apps that currently open each format. To change one, use the button below and confirm in Windows.",
        ),
        K::SettingsAssociationFilter => {
            ("只看由其他应用打开或查不到的", "Show only other or unknown")
        }
        K::SettingsAssociationUnknown => ("未知", "Unknown"),
        K::SettingsAssociationOther => ("其他应用", "Another app"),
        K::SettingsAssociationUs => ("Pixstride", "Pixstride"),
        K::SettingsAssociationOpenWindows => {
            ("前往 Windows 设置设为默认…", "Open Windows Default apps…")
        }
        K::SettingsAssociationRefresh => ("刷新状态", "Refresh"),
        K::SettingsExplorerEntry => ("资源管理器右键「打开」", "Explorer right-click Open entry"),
        K::SettingsExplorerAdd => ("添加入口", "Add entry"),
        K::SettingsExplorerRemove => ("移除入口", "Remove entry"),
        // 英文一律取设计稿 §3.1 与 §6 的原文（Title Case、"Rotate right 90°" 这种 Windows 惯用写法），
        // 不做逐字直译。省略号统一用 "…"，与同表其余条目一致。
        K::ContextPrevious => ("上一张", "Previous"),
        K::ContextNext => ("下一张", "Next"),
        K::ContextJump => ("跳转到图片…", "Jump to Image…"),
        K::ContextFit => ("适应窗口", "Fit to Window"),
        K::ContextNative => ("原始像素 1:1", "Actual Pixels 1:1"),
        K::ContextRotate => ("顺时针旋转 90°", "Rotate right 90°"),
        K::ContextCopy => ("复制图片", "Copy Image"),
        K::ContextInfo => ("图片信息…", "Image information…"),
        K::ContextRecycle => ("移入回收站", "Move to Recycle Bin"),
        K::EmptyTitle => ("还没有打开图片", "No image open yet"),
        K::EmptyHint => (
            "从文件、拖放或下面的按钮开始。",
            "Start from the File menu, by dropping a folder, or with the button below.",
        ),
        K::EmptyOpenAction => ("打开图片或压缩包", "Open image or archive"),
        K::StatusLoading => ("正在加载：{0} | {1}", "Loading: {0} | {1}"),
        K::StatusOpeningArchive => ("正在读取压缩包", "Reading archive"),
        K::StatusScanningFolder => ("正在读取文件夹", "Reading folder"),
        K::StatusPaused => ("已暂停", "Paused"),
        K::StatusNearest => ("像素格", "Crisp pixels"),
        K::StatusLargeCache => (
            "大图缓存：{0}；已用 {1}s；可切换图片或关闭窗口",
            "Large-image cache: {0}; {1}s elapsed; you can still switch images or close the window",
        ),
        K::BoundaryLastTitle => ("已到最后一张", "This is the last image"),
        K::BoundaryFirstTitle => ("已到第一张", "This is the first image"),
        K::BoundaryWrapForward => ("回到第一张（{0}）", "Back to the first image ({0})"),
        K::BoundaryWrapBackward => ("回到最后一张（{0}）", "Back to the last image ({0})"),
        K::BoundaryNextFolder => ("下一个文件夹（{0}）", "Next folder ({0})"),
        K::BoundaryPreviousFolder => ("上一个文件夹（{0}）", "Previous folder ({0})"),
        K::BoundaryStay => ("停在这张（{0}）", "Stay on this image ({0})"),
        K::JumpTitle => ("跳转到图片", "Jump to Image"),
        K::JumpArchiveTitle => ("跳转到包内图片", "Jump to image in archive"),
        K::JumpSearchHint => ("输入名称筛选", "Type a name to filter"),
        K::JumpNoMatch => ("没有匹配的图片", "No matching images"),
        K::JumpCount => ("{0} / {1} 张", "{0} of {1} images"),
        K::RecentTitle => ("最近文件夹", "Recent folders"),
        K::RecentEmpty => ("还没有打开过文件夹", "No folders opened yet"),
        K::InfoTitle => ("图片信息", "Image information"),
        K::InfoFileSection => ("文件", "File"),
        K::InfoCaptureSection => ("拍摄信息", "Camera"),
        K::InfoName => ("名称", "Name"),
        K::InfoFolder => ("位置", "Location"),
        K::InfoArchiveMember => ("包内路径", "Path in archive"),
        K::InfoFormat => ("格式", "Format"),
        K::InfoFileSize => ("文件大小", "File size"),
        K::InfoPixelSize => ("像素尺寸", "Pixel size"),
        K::InfoZoom => ("显示比例", "Zoom"),
        K::InfoCaptureTime => ("拍摄时间", "Date and time"),
        K::InfoCamera => ("机身", "Camera"),
        K::InfoLens => ("镜头", "Lens"),
        K::InfoFocalLength => ("焦距", "Focal length"),
        K::InfoAperture => ("光圈", "Aperture"),
        K::InfoShutter => ("曝光时间", "Shutter speed"),
        K::InfoIso => ("感光度", "ISO"),
        K::InfoExposureBias => ("曝光补偿", "Exposure bias"),
        K::InfoGps => ("位置（GPS）", "Location (GPS)"),
        K::InfoGpsExpand => ("展开位置信息", "Show location"),
        K::InfoGpsCollapse => ("收起位置信息", "Hide location"),
        K::InfoReading => ("正在读取拍摄信息…", "Reading camera info…"),
        K::InfoNoCapture => ("这个文件没有记录拍摄信息", "This file has no camera info"),
        K::InfoBrokenCapture => (
            "拍摄信息读不出来，文件信息仍然可用",
            "Camera info could not be read; file info is still available",
        ),
        K::InfoPartialCapture => (
            "只记录到部分拍摄信息",
            "Only part of the camera info was recorded",
        ),
        K::ErrorTitle => ("Pixstride", "Pixstride"),
        K::ErrorOpenSettings => (
            "无法打开文件关联设置：{0}",
            "Could not open the file association settings: {0}",
        ),
        K::ErrorOpenPicker => (
            "无法打开文件选择对话框（{0}）",
            "Could not open the file picker ({0})",
        ),
        K::ErrorDecode => ("这张图片读不出来：{0}", "This image could not be read: {0}"),
        K::ErrorFolderScan => (
            "这个文件夹读不出来：{0}",
            "This folder could not be read: {0}",
        ),
        K::ErrorNoImage => ("请先打开图片或文件夹", "Open an image or folder first"),
        K::ErrorNothingToCopy => ("现在没有可复制的画面", "There is nothing on screen to copy"),
        K::ErrorClipboard => (
            "写入剪贴板失败：{0}",
            "Could not write to the clipboard: {0}",
        ),
        K::ErrorRecycleFailed => (
            "无法移入回收站：{0}",
            "Could not move it to the Recycle Bin: {0}",
        ),
        K::ErrorArchiveReadOnly => (
            "压缩包内的图片可查看和复制，不能移入回收站",
            "Images inside an archive can be viewed and copied, not moved to the Recycle Bin",
        ),
        K::ErrorEmptyChoice => ("当前没有可选的项目", "Nothing to choose from right now"),
        K::ErrorChoiceOverflow => (
            "选择列表无法容纳全部项目",
            "The list could not hold every item",
        ),
        K::ErrorBoundaryDialog => (
            "无法打开翻图选项：{0}",
            "Could not open the navigation options ({0})",
        ),
        K::ErrorNoFolder => (
            "没有正在浏览的目录：先打开一张图片或一个文件夹，再按 Delete",
            "No folder is being browsed: open an image or a folder first, then press Delete",
        ),
        K::RecycleTitle => ("移入回收站", "Move to Recycle Bin"),
        K::RecycleBody => (
            "将这张图片移入回收站？\n\n{0}",
            "Move this image to the Recycle Bin?\n\n{0}",
        ),
        K::ActionOpen => ("打开图片", "Open image"),
        K::ActionPrevious => ("上一张", "Previous"),
        K::ActionNext => ("下一张", "Next"),
        K::ActionFirst => ("第一张", "First image"),
        K::ActionLast => ("最后一张", "Last image"),
        K::ActionPagePrevious => ("向前跳十张", "Back 10 images"),
        K::ActionPageNext => ("向后跳十张", "Forward 10 images"),
        K::ActionFit => ("适应窗口", "Fit to Window"),
        K::ActionNative => ("原始像素 1:1", "Actual Pixels 1:1"),
        K::ActionZoomIn => ("放大", "Zoom in"),
        K::ActionZoomOut => ("缩小", "Zoom out"),
        K::ActionResetView => ("重置视图", "Reset view"),
        K::ActionMirror => ("水平镜像", "Flip Horizontal"),
        K::ActionRotateCw => ("顺时针旋转 90°", "Rotate right 90°"),
        K::ActionRotateCcw => ("逆时针旋转 90°", "Rotate left 90°"),
        K::ActionCopy => ("复制图片", "Copy Image"),
        K::ActionAnimation => ("暂停 / 继续播放", "Pause / resume playback"),
        K::ActionFramePrevious => ("上一帧", "Previous frame"),
        K::ActionFrameNext => ("下一帧", "Next frame"),
        K::ActionSample => ("像素格显示（不平滑）", "Crisp pixels (no smoothing)"),
        K::BindingsFixedKey => ("固定快捷键", "a fixed shortcut"),
        K::BindingsTitle => ("快捷键与鼠标", "Keyboard shortcuts and mouse"),
        K::BindingsActionColumn => ("快捷键命令", "Action"),
        K::BindingsKeyColumn => ("按键", "Key"),
        K::BindingsWheel => ("滚轮", "Wheel"),
        K::BindingsDoubleClick => ("双击左键", "Double-click"),
        K::BindingsPan => ("拖动画面", "Drag to pan"),
        K::BindingsReset => ("恢复默认", "Restore defaults"),
        K::BindingsConflict => (
            "「{0}」与「{1}」使用了同一组合键。",
            "\u{201c}{0}\u{201d} and \u{201c}{1}\u{201d} use the same key combination.",
        ),
        K::BindingsDefaultHint => ("使用默认快捷键", "Use the default key"),
        K::BindingsActionDefault => ("{0}（默认 {1}）", "{0} (default: {1})"),
        K::BindingsUnassign => ("取消绑定", "Unassign"),
        K::BindingsWheelZoom => ("以鼠标为中心缩放", "Zoom around the pointer"),
        K::BindingsWheelScroll => ("垂直滚动", "Scroll vertically"),
        // 「关闭」在这里是"关掉这项鼠标行为"，不是关闭窗口，所以英文用 Off。
        K::BindingsOff => ("关闭", "Off"),
        K::BindingsDoubleClickFit => ("切换适应窗口 / 原始像素", "Toggle fit / actual pixels"),
        K::BindingsDoubleClickMaximize => ("最大化 / 还原窗口", "Maximize or restore"),
        K::BindingsPanLeft => ("按住左键", "Hold left button"),
        K::BindingsPanMiddle => ("按住中键", "Hold middle button"),
        // 边界弹窗：标题说清到了哪一头，正文说清后果，单选组说清以后怎么办，按钮说清这次怎么走。
        K::BoundaryBodyForward => (
            "这个文件夹的最后一张已经打开，后面没有下一张了。",
            "You are on the last image in this folder. Nothing comes after it.",
        ),
        K::BoundaryBodyBackward => (
            "这个文件夹的第一张已经打开，前面没有上一张了。",
            "You are on the first image in this folder. Nothing comes before it.",
        ),
        K::BoundaryPolicyLabel => ("下次到这里", "Next time you get here"),
        K::BoundaryAskRadio => ("还问我", "Ask me every time"),
        K::BoundaryWrapRadio => ("直接循环到另一端", "Loop back to the other end"),
        K::BoundaryStayRadio => ("停在这张不动", "Stay on this image"),
    }
}

/// 当前语言下的文案。
pub(crate) fn t(key: TextKey) -> &'static str {
    let (zh, en) = text(key);
    if current_locale() == Locale::En {
        en
    } else {
        zh
    }
}

/// 带参数的文案。占位符只有 `{0}` 和 `{1}`，够用且不需要格式化 crate。
pub(crate) fn formatted(key: TextKey, arguments: &[&str]) -> String {
    let mut result = t(key).to_owned();
    for (index, argument) in arguments.iter().enumerate() {
        result = result.replace(&format!("{{{index}}}"), argument);
    }
    result
}

/// 一个以 NUL 结尾的 UTF-16 缓冲。Win32 的字符串入参要 `PCWSTR`，而文案在运行期才知道，
/// 所以缓冲区必须活到那次调用结束——用它把生命周期钉在栈上。
pub(crate) struct WideString(Vec<u16>);

impl WideString {
    pub(crate) fn new(text: &str) -> Self {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.push(0);
        Self(units)
    }

    pub(crate) fn pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// 从系统首选语言推断界面语言。只认中文，其余一律英文：项目主要面向中文环境，但拿不到
/// 匹配语言时英文是更通用的兜底。
pub(crate) fn system_locale() -> Locale {
    use windows::Win32::Globalization::GetUserDefaultUILanguage;
    // SAFETY: 该调用无入参，只读当前用户的 UI 语言标识。
    let lang_id = u32::from(unsafe { GetUserDefaultUILanguage() });
    // PRIMARYLANGID 的定义是取低 10 位（winnt.h）；中文子语言全部共享主语言 0x04，
    // 英文为 0x09（MS-LCID）。这里内联数值，避免为一对常量再拉一个 feature。
    if lang_id & 0x3FF == 0x04 {
        Locale::ZhCn
    } else {
        Locale::En
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_registered_once() {
        for &key in ALL_KEYS {
            let duplicates = ALL_KEYS.iter().filter(|other| **other == key).count();
            assert_eq!(duplicates, 1, "{key:?} 重复登记");
        }
    }

    /// 漏登记不会报错，只会让「遍历全部键」的审计脚本静默少查几项，所以这里拿源码里的枚举
    /// 定义当唯一真值来比对：变体列表与 `ALL_KEYS` 必须一模一样。
    #[test]
    fn every_variant_is_registered_in_all_keys() {
        let source = include_str!("i18n.rs");
        // 标记串用 concat! 拆开写：否则这段字面量会出现在本文件里，include_str! 读回来的
        // 第一处匹配就成了测试自己，比对到的是测试代码而不是定义。
        let declared = parse_names(
            source_section(source, concat!("pub(crate) enum Text", "Key {"))
                .expect("找不到 enum TextKey 的定义，改动声明写法后请同步这里"),
            false,
        );
        let registered = parse_names(
            source_section(
                source,
                concat!("pub(crate) const ALL_", "KEYS: &[TextKey] = &["),
            )
            .expect("找不到 ALL_KEYS 的定义，改动声明写法后请同步这里"),
            true,
        );
        let registered: std::collections::BTreeSet<String> = registered
            .into_iter()
            .map(|name| name.replace("TextKey::", String::new().as_str()))
            .collect();
        let declared: std::collections::BTreeSet<String> = declared.into_iter().collect();
        let missing: Vec<&String> = declared.difference(&registered).collect();
        let extra: Vec<&String> = registered.difference(&declared).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "ALL_KEYS 与枚举不一致：漏登记 {missing:?}，多余登记 {extra:?}"
        );
        assert_eq!(declared.len(), ALL_KEYS.len());
    }

    /// 取一段 `{` 之后到第一个独占一行的 `}` 之前的文本。
    fn source_section<'a>(source: &'a str, marker: &str) -> Option<&'a str> {
        let (_, rest) = source.split_once(marker)?;
        let (body, _) = rest.split_once("\n}")?;
        Some(body)
    }

    /// 从一段源码文本里挑出成员名。`qualified` 表示这些名字带 `TextKey::` 前缀（表里），
    /// 不带前缀的是枚举定义本身。
    fn parse_names(body: &str, qualified: bool) -> Vec<String> {
        body.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//"))
            .filter_map(|line| line.strip_suffix(','))
            .filter(|name| name.starts_with("TextKey::") == qualified)
            .filter(|name| {
                let bare = name.strip_prefix("TextKey::").unwrap_or(name);
                let mut chars = bare.chars();
                chars.next().is_some_and(|first| first.is_ascii_uppercase())
                    && chars.all(|ch| ch.is_ascii_alphanumeric())
            })
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn both_languages_are_filled() {
        for &key in ALL_KEYS {
            let (zh, en) = text(key);
            assert!(!zh.trim().is_empty(), "{key:?} 缺中文");
            assert!(!en.trim().is_empty(), "{key:?} 缺英文");
            // 只有品牌名允许两边一样。
            let same = zh == en;
            let allowed_same = matches!(
                key,
                TextKey::AppName
                    | TextKey::SettingsLanguageZh
                    | TextKey::SettingsLanguageEn
                    | TextKey::SettingsAssociationUs
                    | TextKey::ErrorTitle
            );
            assert!(
                !same || allowed_same,
                "{key:?} 两份文案完全一样，八成是没翻"
            );
        }
    }

    #[test]
    fn placeholders_survive_switching_language() {
        for &key in ALL_KEYS {
            let (zh, en) = text(key);
            for index in 0..3 {
                let marker = format!("{{{index}}}");
                assert_eq!(
                    zh.matches(&marker).count(),
                    en.matches(&marker).count(),
                    "{key:?} 的 {marker} 占位数在中英不一致"
                );
            }
        }
    }

    #[test]
    fn formatting_replaces_every_placeholder() {
        let loading = with_locale(Locale::ZhCn, || {
            formatted(TextKey::StatusLoading, &["a.png", "3 / 42"])
        });
        assert_eq!(loading, "正在加载：a.png | 3 / 42");
        let english = with_locale(Locale::En, || {
            formatted(TextKey::StatusLoading, &["a.png", "3 / 42"])
        });
        assert_eq!(english, "Loading: a.png | 3 / 42");
        // 少传参数时占位符必须原样留在界面上，而不是被静默吃掉：漏参是调用点的 bug，
        // 让它显眼比让它隐身好查。
        let no_argument = with_locale(Locale::En, || formatted(TextKey::StatusLoading, &[]));
        // 少传参数时占位符必须原样留在界面上，而不是被静默吃掉：漏参是调用点的 bug，
        // 让它显眼比让它隐身好查。
        assert_eq!(no_argument, "Loading: {0} | {1}");
        let conflict = with_locale(Locale::En, || {
            formatted(TextKey::BindingsConflict, &["Previous image", "Next image"])
        });
        assert_eq!(
            conflict,
            "\u{201c}Previous image\u{201d} and \u{201c}Next image\u{201d} use the same key combination."
        );
        assert!(!conflict.contains('{'));
    }

    /// 设计稿硬要求：右键菜单与主菜单里的同一项用一致的名称。两个语言各查一遍，
    /// 因为两套表是分开的，只在中文下一致等于没查。
    #[test]
    fn menu_labels_match_between_entries() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                assert_eq!(t(TextKey::ContextFit), t(TextKey::MenuFitWindow));
                assert_eq!(t(TextKey::ContextNative), t(TextKey::MenuNativePixels));
                assert_eq!(t(TextKey::ContextRotate), t(TextKey::MenuRotateCw));
                assert_eq!(t(TextKey::ContextCopy), t(TextKey::MenuCopyImage));
                assert_eq!(t(TextKey::ContextRecycle), t(TextKey::MenuRecycle));
                assert_eq!(t(TextKey::ContextPrevious), t(TextKey::ActionPrevious));
                assert_eq!(t(TextKey::ContextNext), t(TextKey::ActionNext));
                assert_eq!(t(TextKey::ContextFit), t(TextKey::ActionFit));
                assert_eq!(t(TextKey::ContextNative), t(TextKey::ActionNative));
                assert_eq!(t(TextKey::ContextRotate), t(TextKey::ActionRotateCw));
                assert_eq!(t(TextKey::ContextCopy), t(TextKey::ActionCopy));
                // 菜单项带省略号（"点下去还有窗口"），窗口标题不带。设计稿 §3.1 与 §10/§12
                // 就是这个差别，所以这里断言的是"去掉省略号后同源"，不是字面相等。
                assert_eq!(
                    t(TextKey::ContextJump).trim_end_matches('…'),
                    t(TextKey::JumpTitle)
                );
                assert_eq!(
                    t(TextKey::ContextInfo).trim_end_matches('…'),
                    t(TextKey::InfoTitle)
                );
                assert_eq!(t(TextKey::ContextJump), t(TextKey::MenuJumpToImage));
                assert_eq!(t(TextKey::ContextInfo), t(TextKey::MenuImageInfo));
            });
        }
    }

    /// 设计稿硬要求：同一项命令在画布右键与主菜单里必须一字不差。这里比对的是**主菜单表实际
    /// 取用的键**（`src/window/menu_bar.rs` 的行）与右键九项的键，两种语言各查一遍——两套表
    /// 分开存放，只在中文下一致等于没查。键名不同但文案同源是允许的（主菜单用自己的 `Menu*` /
    /// `Action*` 键），前提是这里钉住；漏一项就会漂移。
    #[test]
    fn menu_bar_labels_reuse_the_context_menu_wording() {
        // (给用户看的名字, 主菜单用的键, 右键用的键)
        let shared = [
            ("适应窗口", TextKey::MenuFitWindow, TextKey::ContextFit),
            (
                "原始像素 1:1",
                TextKey::MenuNativePixels,
                TextKey::ContextNative,
            ),
            (
                "顺时针旋转 90°",
                TextKey::MenuRotateCw,
                TextKey::ContextRotate,
            ),
            ("复制图片", TextKey::MenuCopyImage, TextKey::ContextCopy),
            ("图片信息", TextKey::MenuImageInfo, TextKey::ContextInfo),
            ("移入回收站", TextKey::MenuRecycle, TextKey::ContextRecycle),
            ("上一张", TextKey::ActionPrevious, TextKey::ContextPrevious),
            ("下一张", TextKey::ActionNext, TextKey::ContextNext),
        ];
        for (what, menu_key, context_key) in shared {
            for locale in [Locale::ZhCn, Locale::En] {
                with_locale(locale, || {
                    assert_eq!(
                        t(menu_key),
                        t(context_key),
                        "「{what}」在 {locale:?} 下主菜单与右键叫法不一致"
                    );
                });
            }
        }
    }

    #[test]
    fn mnemonic_ampersands_stay_in_the_same_place() {
        // 助记符位置不一致会让 Alt 键在不同菜单里指向不同项。
        for key in [
            (TextKey::MenuFile, "F"),
            (TextKey::MenuSettings, "S"),
            (TextKey::MenuBrowse, "B"),
            (TextKey::MenuView, "V"),
            (TextKey::MenuReading, "R"),
        ] {
            let (zh, en) = text(key.0);
            assert!(
                zh.contains(&format!("(&{})", key.1)),
                "{:?} 中文缺助记符",
                key.0
            );
            assert!(
                en.contains(&format!("(&{})", key.1)),
                "{:?} 英文缺助记符",
                key.0
            );
        }
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        let wide = WideString::new("图片信息");
        let units = &wide.0;
        assert_eq!(units.last(), Some(&0));
        assert_eq!(units.len(), "图片信息".encode_utf16().count() + 1);
        // 代理对（emoji 之外的增补平面字符）必须按 UTF-16 展开，而不是按字节截断。
        let astral = WideString::new("\u{1F5BC}");
        assert_eq!(astral.0.len(), 3);
    }

    #[test]
    fn locale_round_trips_through_atomic_state() {
        set_locale(Locale::En);
        assert_eq!(current_locale(), Locale::En);
        assert_eq!(
            t(TextKey::SettingsPageAppearance),
            "Appearance and language"
        );
        set_locale(Locale::ZhCn);
        assert_eq!(t(TextKey::SettingsPageAppearance), "外观和语言");
    }

    #[test]
    fn system_locale_query_does_not_panic() {
        // 只验证链路：结果取决于测试机的 UI 语言，不断言具体值。
        let _ = system_locale();
    }
}
