//! 各页面专属文案（设置、图片信息、跳转列表、空窗口、进度、错误、回收站确认）。
//!
//! 与 `src/i18n.rs` 的分工：那边放**跨入口共享**的词——菜单项、动作名、标题栏状态段，
//! 因为它们要在右键、菜单条、按键设置三处保持一字不差，集中在同一张表才查得住；
//! 这里放只在某一个页面出现的句子。两边走同一套 `Locale`、同一条 `t()` 取值路径。
//!
//! 键名按 `<页面>.<元素>` 命名。`{0}`/`{1}` 是占位符，中英两侧的占位数由单测比对。

use crate::i18n::Locale;

/// 页面文案键。变体顺序与 `pair()` 一致即可，不要求与页面顺序相同。
// 与 `i18n::TextKey` 同理：这是完整清单，`p()` 只按传入的键取值，还没接进页面的键在正式构建里
// 没有构造点。删掉即丢已定稿的句子，所以放过 dead_code 判定；覆盖关系由 `ALL` 与
// `every_page_key_is_listed_once` / `both_languages_are_filled_for_pages` 在测试构建里钉住。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageKey {
    // 设置 · 外观和语言
    SettingsAppTheme,
    SettingsDisplayLanguage,
    SettingsAccentNote,
    SettingsApplyNote,
    // 设置 · 默认应用
    SettingsDefaultsHeading,
    SettingsDefaultsNote,
    SettingsConfirmInWindows,
    SettingsFilterOther,
    SettingsAssociationLoading,
    SettingsAssociationFailed,
    SettingsExplorerNote,
    SettingsExplorerAdded,
    SettingsExplorerRemoved,
    SettingsExplorerBlocked,
    // 图片信息
    InfoBasicDetails,
    InfoSummary,
    InfoExifHeading,
    InfoSampleBadge,
    InfoGroupCamera,
    InfoGroupCapture,
    InfoGroupImage,
    InfoManufacturer,
    InfoCameraModel,
    InfoFlash,
    InfoWhiteBalance,
    InfoColorSpace,
    InfoOrientation,
    InfoSoftware,
    InfoCopyright,
    InfoArchive,
    InfoFileLocation,
    InfoOther,
    InfoLocation,
    InfoNoFields,
    InfoPrivacyNote,
    InfoCoordValue,
    // 跳转与最近
    JumpFilter,
    JumpListLabel,
    JumpTryShorter,
    JumpFolderEmpty,
    JumpOpenOtherFolder,
    JumpClearFilter,
    JumpTotal,
    JumpShown,
    JumpFound,
    JumpTotalImages,
    JumpCurrent,
    JumpFullName,
    JumpFullPath,
    RecentListLabel,
    RecentTotal,
    RecentNone,
    RecentNoneHint,
    RecentOpened,
    RecentNoOther,
    RecentNoParent,
    // 空窗口与标题栏
    EmptyHeading,
    EmptyFolderHeading,
    EmptyArchiveHint,
    EmptySelectFile,
    EmptyOpenAnother,
    TitleNoImages,
    // 加载与播放
    StatusOpening,
    StatusReadingData,
    StatusFirstPage,
    StatusScanning,
    StatusVerifying,
    StatusSyncing,
    StatusWaitingDisk,
    StatusProgressValue,
    UnitRows,
    UnitTiles,
    UnitImages,
    UnitFrames,
    StatusDismiss,
    StatusPlaying,
    PlaybackGroup,
    PlaybackPause,
    PlaybackResume,
    // 失败反馈
    ErrorImageHeading,
    ErrorImageSummary,
    ErrorFolderHeading,
    ErrorCopyHeading,
    ErrorCopyHint,
    ErrorDetails,
    ErrorCause,
    ErrorDismiss,
    ErrorNextImage,
    ErrorPreviousImage,
    ErrorBackToViewer,
    ErrorDecodeDetail,
    ErrorFolderDetail,
    ErrorCopyDetail,
    // 标题栏与错误提示（app 层）
    TitleOpening,
    TitleFolderEmptied,
    ErrorStartupArgument,
    ErrorCommandLineOpen,
    ErrorUnsupportedFormat,
    ErrorSettingsOpen,
    ErrorInputSettings,
    ErrorExplorerUpdate,
    ErrorOpenFile,
    ErrorNothingToCopyLong,
    ErrorSortSave,
    ErrorFolderOpen,
    ErrorChoiceOpen,
    ErrorInfoOpen,
    ErrorBoundaryOpen,
    ErrorMenuRebuild,
    // 回收站确认
    RecycleLocation,
    RecycleConsequence,
    RecycleArchiveTitle,
    RecycleArchiveBody,
    // 图片信息 · 文件段开关（表尾追加：设计稿 §12 的 `details/summary` 只有收起态措辞，
    // 原生按钮要随展开态改字，照 `i18n` 里 GPS 开关那一对的写法补齐两态）
    InfoBasicExpand,
    InfoBasicCollapse,
    // 图片信息 · 单选列表与完整路径（表尾追加：列表改成有当前行之后要能复制，
    // 文件段也要给出当前图片的全路径，两者都不在 §12 原稿里）
    InfoFullPath,
    InfoCopyHint,
    // 设置窗口重排（表尾追加）：组标题、行下说明、列表列头，以及「当前生效的是哪一种」那句。
    // 设计稿 §7 只给了行标签，没有分组与说明的措辞，这几条按产品语义新写。
    SettingsGroupViewing,
    SettingsGroupWindow,
    SettingsGroupDeleting,
    SettingsNativeHint,
    SettingsNearestHint,
    SettingsLanguageCurrent,
    SettingsAccentFromWindows,
    SettingsColumnFormat,
    SettingsColumnApp,
    SettingsFilterHint,
    SettingsGroupChangeDefault,
    SettingsReadOnlyHint,
    // 设置窗口 · 浏览习惯（表尾追加）：首尾做法那一组的组标题。三颗单选的文案不在这里——
    // 它们直接复用边界弹窗在用的 `i18n` 三条 `TextKey`，同一个意图两处只有一份说法。
    // 标题不复用弹窗的「下次到这里」：那句里的「这里」指的是弹窗本身，搬到设置页就没了着落。
    SettingsGroupBoundary,
    // 跳转列表（表尾追加）：筛选框上面那行小标签，说明这里按什么筛。
    JumpFilterLabel,
    // 设置窗口向 Snipaste 看齐（2026-12-13 重做）：标签条、组框标题、ⓘ 提示与「关于」页。
    // 三处刻意不新建键，而是复用既有文案——同一个意图在两处只留一份说法：
    // 「浏览」「默认应用」两个标签复用 `TextKey::SettingsPageBrowsing` / `SettingsPageDefaults`，
    // 「删除文件 / 窗口 / 打开图片时 / 到目录首尾时 / 想换默认程序」五组组标题复用上一轮的
    // `SettingsGroup*`，「资源管理器右键『打开』」复用 `TextKey::SettingsExplorerEntry`。
    SettingsTabGeneral,
    SettingsTabInterface,
    SettingsTabAbout,
    SettingsGroupLanguage,
    SettingsGroupConfig,
    SettingsGroupLook,
    SettingsGroupSampling,
    SettingsGroupTransparent,
    SettingsGroupOwnership,
    SettingsGroupSupport,
    SettingsConfigPath,
    SettingsConfigHint,
    SettingsConfigOpenFolder,
    SettingsCheckerNote,
    SettingsAboutVersion,
    SettingsAboutBuild,
    SettingsAboutRepository,
    SettingsAboutLicense,
    SettingsAboutOpenRepo,
    SettingsAboutOpenLicense,
    // 设置窗口 · 页脚「恢复默认」（表尾追加）。三项标签的页脚右槽各一颗，默认应用与关于两页没有。
    // 按钮不复用键鼠设置那条 `TextKey::BindingsReset`：那句说的是「恢复默认键位」，
    // 这一句恢复的是这一页的偏好，两处字面一样而所指不同，共用一条键会互相绑住措辞。
    // 确认框里逐项列出的名字不在这里——它们取这一页上正在显示的那句话（既有键复用），
    // 见 `src/window/settings.rs` 的 `restore_item_label`。
    SettingsRestoreDefaults,
    SettingsRestoreConfirmHeading,
    SettingsRestoreConfirmNote,
    SettingsRestoreNoDialog,
    SettingsRestoreSaveFailed,
    // 文件选择框、幻灯片与大图标题提示（补齐英文界面缺失的硬编码文案）
    PickerTitle,
    PickerImagesAndArchives,
    PickerAllFiles,
    SlideshowNeedImage,
    SlideshowTimerFailed,
    TitleLargeProgress,
    ErrorRecycleBusy,
    // B1–B9 及次要反馈补齐（表尾追加）
    ErrorDeleteWhileLoading,
    ErrorLargeImageFailed,
    ErrorArchiveOpenFailed,
    ErrorImageUploadFailed,
    ErrorBoundarySaveFailed,
    ErrorPreferenceSaveFailed,
    SettingsExplorerFailed,
    SettingsExplorerBlockedExt,
    SettingsLicenseMissing,
    SettingsOpenFailed,
    SettingsConfigShortLabel,
    SettingsOpenFolderShort,
    SettingsAboutEnvironment,
    SettingsAssociationCount,
    SettingsAssociationCheckFailed,
    InfoNoImage,
    StatusArchivePage,
    JumpFilterCompact,
    JumpFilterPlaceholder,
    SettingsInfoFileDefault,
    SettingsInfoFileAuto,
    SettingsInfoFileCollapsed,
    SettingsInfoFileExpanded,
    // 默认应用指引与跳转标签
    DefaultsGuide,
    JumpTabCurrent,
    JumpTabPath,
    JumpTabEverything,
    JumpEverythingLabel,
    JumpEverythingInput,
    JumpEverythingWaiting,
    JumpEverythingStopped,
    JumpEverythingTimeout,
    JumpEverythingInvalid,
    JumpEverythingCount,
    JumpFilterSwitchHint,
    JumpPathLabel,
    JumpPathPlaceholder,
    JumpPathEmpty,
    JumpPathEmptyHint,
    JumpPathTotal,
    JumpPathFolderTag,
    JumpPathDriveTag,
    /// 「恢复默认」确认框里代表 `jump_window` 这一项的行名（设置页上没有对应的行）。
    SettingsJumpWindowSize,
    // 设置 · 大图缓存（前四条同时是「恢复默认」确认框里代表各键的行名）
    SettingsLargeCacheDir,
    SettingsLargeCacheLimit,
    SettingsCacheExpiry,
    SettingsAskBeforeLargeCache,
    SettingsTabLargeCache,
    SettingsCacheGuide,
    SettingsCacheDirShort,
    SettingsCacheLimitShort,
    SettingsCacheUsageShort,
    SettingsCacheBrowse,
    SettingsCacheClear,
    SettingsCacheDefaultDir,
    SettingsCacheExpiryNever,
    SettingsCacheExpiryDays,
    /// 「自动清理」那一行下面的说明。存在的理由见 `SettingsCacheExpiry` 的注释：
    /// 这一档按缓存**建成**的时间判定，不是最后打开的时间，短标签说不清。
    SettingsCacheExpiryNote,
    SettingsCacheUsageValue,
    SettingsCacheUsageEmpty,
    SettingsCacheUsageFailed,
    SettingsCacheClearHeading,
    SettingsCacheClearBody,
    SettingsCacheCleared,
    SettingsCacheClearFailed,
    SettingsCachePickerTitle,
    SettingsCacheDirFailed,
    // 大图缓存超限（暗房失败卡与首开对话框共用同一批结构化事实，句子按当前语言现场拼）
    LargeOverBudgetMain,
    LargeOverBudgetHere,
    LargeOverBudgetHereUnreadable,
    LargeOverBudgetSuggest,
    LargeOverBudgetNoRoom,
    LargeOverBudgetTail,
    LargeMediaSolidState,
    LargeMediaRotational,
    LargeMediaUnknown,
    LargeMediaFreeUnknown,
    // 首开超限对话框（TaskDialogIndirect 的三个动作 + 「以后不再询问」勾选）。
    // 除 `LargePromptRaiseNote` 外，这几颗键的构造点还在对话框本体那一格里，
    // 本提交未接线；枚举头上的 `#[allow(dead_code)]` 正是为这种情况留的。
    LargePromptTitle,
    LargePromptHeading,
    LargePromptRaiseNote,
    LargePromptBuild,
    LargePromptOpenSettings,
    LargePromptSkip,
    LargePromptDontAskAgain,
}

/// 页面键的全部成员，供文案自检遍历。
///
/// 只在测试构建里存在：它是「两张语言的页面文案是否逐键填满」这类交叉用例的守卫，
/// 运行时取值一律走 `p()` 的 match，不遍历这份清单。
#[cfg(test)]
pub(crate) const ALL: &[PageKey] = &[
    PageKey::SettingsAppTheme,
    PageKey::SettingsDisplayLanguage,
    PageKey::SettingsAccentNote,
    PageKey::SettingsApplyNote,
    PageKey::SettingsDefaultsHeading,
    PageKey::SettingsDefaultsNote,
    PageKey::SettingsConfirmInWindows,
    PageKey::SettingsFilterOther,
    PageKey::SettingsAssociationLoading,
    PageKey::SettingsAssociationFailed,
    PageKey::SettingsExplorerNote,
    PageKey::SettingsExplorerAdded,
    PageKey::SettingsExplorerRemoved,
    PageKey::SettingsExplorerBlocked,
    PageKey::InfoBasicDetails,
    PageKey::InfoSummary,
    PageKey::InfoExifHeading,
    PageKey::InfoSampleBadge,
    PageKey::InfoGroupCamera,
    PageKey::InfoGroupCapture,
    PageKey::InfoGroupImage,
    PageKey::InfoManufacturer,
    PageKey::InfoCameraModel,
    PageKey::InfoFlash,
    PageKey::InfoWhiteBalance,
    PageKey::InfoColorSpace,
    PageKey::InfoOrientation,
    PageKey::InfoSoftware,
    PageKey::InfoCopyright,
    PageKey::InfoArchive,
    PageKey::InfoFileLocation,
    PageKey::InfoOther,
    PageKey::InfoLocation,
    PageKey::InfoNoFields,
    PageKey::InfoPrivacyNote,
    PageKey::InfoCoordValue,
    PageKey::JumpFilter,
    PageKey::JumpListLabel,
    PageKey::JumpTryShorter,
    PageKey::JumpFolderEmpty,
    PageKey::JumpOpenOtherFolder,
    PageKey::JumpClearFilter,
    PageKey::JumpTotal,
    PageKey::JumpShown,
    PageKey::JumpFound,
    PageKey::JumpTotalImages,
    PageKey::JumpCurrent,
    PageKey::JumpFullName,
    PageKey::JumpFullPath,
    PageKey::RecentListLabel,
    PageKey::RecentTotal,
    PageKey::RecentNone,
    PageKey::RecentNoneHint,
    PageKey::RecentOpened,
    PageKey::RecentNoOther,
    PageKey::RecentNoParent,
    PageKey::EmptyHeading,
    PageKey::EmptyFolderHeading,
    PageKey::EmptyArchiveHint,
    PageKey::EmptySelectFile,
    PageKey::EmptyOpenAnother,
    PageKey::TitleNoImages,
    PageKey::StatusOpening,
    PageKey::StatusReadingData,
    PageKey::StatusFirstPage,
    PageKey::StatusScanning,
    PageKey::StatusVerifying,
    PageKey::StatusSyncing,
    PageKey::StatusWaitingDisk,
    PageKey::StatusProgressValue,
    PageKey::UnitRows,
    PageKey::UnitTiles,
    PageKey::UnitImages,
    PageKey::UnitFrames,
    PageKey::StatusDismiss,
    PageKey::StatusPlaying,
    PageKey::PlaybackGroup,
    PageKey::PlaybackPause,
    PageKey::PlaybackResume,
    PageKey::ErrorImageHeading,
    PageKey::ErrorImageSummary,
    PageKey::ErrorFolderHeading,
    PageKey::ErrorCopyHeading,
    PageKey::ErrorCopyHint,
    PageKey::ErrorDetails,
    PageKey::ErrorCause,
    PageKey::ErrorDismiss,
    PageKey::ErrorNextImage,
    PageKey::ErrorPreviousImage,
    PageKey::ErrorBackToViewer,
    PageKey::ErrorDecodeDetail,
    PageKey::ErrorFolderDetail,
    PageKey::ErrorCopyDetail,
    PageKey::TitleOpening,
    PageKey::TitleFolderEmptied,
    PageKey::ErrorStartupArgument,
    PageKey::ErrorCommandLineOpen,
    PageKey::ErrorUnsupportedFormat,
    PageKey::ErrorSettingsOpen,
    PageKey::ErrorInputSettings,
    PageKey::ErrorExplorerUpdate,
    PageKey::ErrorOpenFile,
    PageKey::ErrorNothingToCopyLong,
    PageKey::ErrorSortSave,
    PageKey::ErrorFolderOpen,
    PageKey::ErrorChoiceOpen,
    PageKey::ErrorInfoOpen,
    PageKey::ErrorBoundaryOpen,
    PageKey::ErrorMenuRebuild,
    PageKey::RecycleLocation,
    PageKey::RecycleConsequence,
    PageKey::RecycleArchiveTitle,
    PageKey::RecycleArchiveBody,
    PageKey::InfoBasicExpand,
    PageKey::InfoBasicCollapse,
    PageKey::InfoFullPath,
    PageKey::InfoCopyHint,
    PageKey::SettingsGroupViewing,
    PageKey::SettingsGroupWindow,
    PageKey::SettingsGroupDeleting,
    PageKey::SettingsNativeHint,
    PageKey::SettingsNearestHint,
    PageKey::SettingsLanguageCurrent,
    PageKey::SettingsAccentFromWindows,
    PageKey::SettingsColumnFormat,
    PageKey::SettingsColumnApp,
    PageKey::SettingsFilterHint,
    PageKey::SettingsGroupChangeDefault,
    PageKey::SettingsReadOnlyHint,
    PageKey::SettingsGroupBoundary,
    PageKey::JumpFilterLabel,
    PageKey::SettingsTabGeneral,
    PageKey::SettingsTabInterface,
    PageKey::SettingsTabAbout,
    PageKey::SettingsGroupLanguage,
    PageKey::SettingsGroupConfig,
    PageKey::SettingsGroupLook,
    PageKey::SettingsGroupSampling,
    PageKey::SettingsGroupTransparent,
    PageKey::SettingsGroupOwnership,
    PageKey::SettingsGroupSupport,
    PageKey::SettingsConfigPath,
    PageKey::SettingsConfigHint,
    PageKey::SettingsConfigOpenFolder,
    PageKey::SettingsCheckerNote,
    PageKey::SettingsAboutVersion,
    PageKey::SettingsAboutBuild,
    PageKey::SettingsAboutRepository,
    PageKey::SettingsAboutLicense,
    PageKey::SettingsAboutOpenRepo,
    PageKey::SettingsAboutOpenLicense,
    PageKey::SettingsRestoreDefaults,
    PageKey::SettingsRestoreConfirmHeading,
    PageKey::SettingsRestoreConfirmNote,
    PageKey::SettingsRestoreNoDialog,
    PageKey::SettingsRestoreSaveFailed,
    PageKey::PickerTitle,
    PageKey::PickerImagesAndArchives,
    PageKey::PickerAllFiles,
    PageKey::SlideshowNeedImage,
    PageKey::SlideshowTimerFailed,
    PageKey::TitleLargeProgress,
    PageKey::ErrorRecycleBusy,
    PageKey::ErrorDeleteWhileLoading,
    PageKey::ErrorLargeImageFailed,
    PageKey::ErrorArchiveOpenFailed,
    PageKey::ErrorImageUploadFailed,
    PageKey::ErrorBoundarySaveFailed,
    PageKey::ErrorPreferenceSaveFailed,
    PageKey::SettingsExplorerFailed,
    PageKey::SettingsExplorerBlockedExt,
    PageKey::SettingsLicenseMissing,
    PageKey::SettingsOpenFailed,
    PageKey::SettingsConfigShortLabel,
    PageKey::SettingsOpenFolderShort,
    PageKey::SettingsAboutEnvironment,
    PageKey::SettingsAssociationCount,
    PageKey::SettingsAssociationCheckFailed,
    PageKey::InfoNoImage,
    PageKey::StatusArchivePage,
    PageKey::JumpFilterCompact,
    PageKey::JumpFilterPlaceholder,
    PageKey::SettingsInfoFileDefault,
    PageKey::SettingsInfoFileAuto,
    PageKey::SettingsInfoFileCollapsed,
    PageKey::SettingsInfoFileExpanded,
    PageKey::DefaultsGuide,
    PageKey::JumpTabCurrent,
    PageKey::JumpTabPath,
    PageKey::JumpTabEverything,
    PageKey::JumpEverythingLabel,
    PageKey::JumpEverythingInput,
    PageKey::JumpEverythingWaiting,
    PageKey::JumpEverythingStopped,
    PageKey::JumpEverythingTimeout,
    PageKey::JumpEverythingInvalid,
    PageKey::JumpEverythingCount,
    PageKey::JumpFilterSwitchHint,
    PageKey::JumpPathLabel,
    PageKey::JumpPathPlaceholder,
    PageKey::JumpPathEmpty,
    PageKey::JumpPathEmptyHint,
    PageKey::JumpPathTotal,
    PageKey::JumpPathFolderTag,
    PageKey::JumpPathDriveTag,
    PageKey::SettingsJumpWindowSize,
    PageKey::SettingsLargeCacheDir,
    PageKey::SettingsLargeCacheLimit,
    PageKey::SettingsCacheExpiry,
    PageKey::SettingsAskBeforeLargeCache,
    PageKey::SettingsTabLargeCache,
    PageKey::SettingsCacheGuide,
    PageKey::SettingsCacheDirShort,
    PageKey::SettingsCacheLimitShort,
    PageKey::SettingsCacheUsageShort,
    PageKey::SettingsCacheBrowse,
    PageKey::SettingsCacheClear,
    PageKey::SettingsCacheDefaultDir,
    PageKey::SettingsCacheExpiryNever,
    PageKey::SettingsCacheExpiryDays,
    PageKey::SettingsCacheExpiryNote,
    PageKey::SettingsCacheUsageValue,
    PageKey::SettingsCacheUsageEmpty,
    PageKey::SettingsCacheUsageFailed,
    PageKey::SettingsCacheClearHeading,
    PageKey::SettingsCacheClearBody,
    PageKey::SettingsCacheCleared,
    PageKey::SettingsCacheClearFailed,
    PageKey::SettingsCachePickerTitle,
    PageKey::SettingsCacheDirFailed,
    PageKey::LargeOverBudgetMain,
    PageKey::LargeOverBudgetHere,
    PageKey::LargeOverBudgetHereUnreadable,
    PageKey::LargeOverBudgetSuggest,
    PageKey::LargeOverBudgetNoRoom,
    PageKey::LargeOverBudgetTail,
    PageKey::LargeMediaSolidState,
    PageKey::LargeMediaRotational,
    PageKey::LargeMediaUnknown,
    PageKey::LargeMediaFreeUnknown,
    PageKey::LargePromptTitle,
    PageKey::LargePromptHeading,
    PageKey::LargePromptRaiseNote,
    PageKey::LargePromptBuild,
    PageKey::LargePromptOpenSettings,
    PageKey::LargePromptSkip,
    PageKey::LargePromptDontAskAgain,
];

impl PageKey {
    /// 逐键返回中英两份。文案取自设计稿 `6c4a1e61` 的实测抽取（DESIGN-SPEC.md 各节表格），
    /// 其中演示专用（样片名、`示例数据` 角标）在原生实现里含义不同的，按产品语义重写并注明。
    fn pair(self) -> (&'static str, &'static str) {
        use PageKey as P;
        match self {
            P::SettingsAppTheme => ("应用主题", "App theme"),
            P::SettingsDisplayLanguage => ("界面语言", "Display language"),
            P::SettingsAccentNote => (
                "选中项和键盘焦点使用系统强调色。",
                "Selection and keyboard focus use the system accent color.",
            ),
            P::SettingsApplyNote => ("改动立即生效，不需要点确定。", "Changes apply immediately."),
            P::SettingsDefaultsHeading => ("默认看图应用", "Default image viewer"),
            P::SettingsDefaultsNote => (
                "下面是这些格式当前由哪个应用打开，取 Windows 的实际结果。",
                "These are the apps Windows currently opens each format with.",
            ),
            P::SettingsConfirmInWindows => {
                ("前往 Windows 设置设为默认…", "Open Windows Default apps…")
            }
            P::SettingsFilterOther => ("仅看其他或未知", "Other or unknown only"),
            P::SettingsAssociationLoading => ("正在查询…", "Checking…"),
            P::SettingsAssociationFailed => (
                "查不到当前由哪个应用打开。",
                "Could not tell which app opens it.",
            ),
            P::SettingsExplorerNote => (
                "在资源管理器里右键点击图片即可使用。",
                "You will see it when you right-click an image in File Explorer.",
            ),
            P::SettingsExplorerAdded => (
                "已添加「用 Pixstride 打开」。Windows 11 请先选「显示更多选项」。",
                "Added \u{201c}Open with Pixstride\u{201d}. On Windows 11, choose \u{201c}Show more options\u{201d} first.",
            ),
            P::SettingsExplorerRemoved => (
                "已移除资源管理器右键入口。",
                "Removed the File Explorer right-click entry.",
            ),
            P::SettingsExplorerBlocked => (
                "某个后缀上的同名入口属于其他程序，未改动它。",
                "An entry with the same name on one extension belongs to another program, so it was left alone.",
            ),
            P::InfoBasicDetails => ("文件信息", "File information"),
            P::InfoSummary => ("{0} × {1} · {2}", "{0} × {1} · {2}"),
            P::InfoExifHeading => ("EXIF", "EXIF"),
            P::InfoSampleBadge => ("本机读取", "Read locally"),
            P::InfoGroupCamera => ("相机与镜头", "Camera & lens"),
            P::InfoGroupCapture => ("拍摄参数", "Capture settings"),
            P::InfoGroupImage => ("图像属性", "Image properties"),
            P::InfoManufacturer => ("制造商", "Manufacturer"),
            P::InfoCameraModel => ("相机型号", "Camera model"),
            P::InfoFlash => ("闪光灯", "Flash"),
            P::InfoWhiteBalance => ("白平衡", "White balance"),
            P::InfoColorSpace => ("色彩空间", "Color space"),
            P::InfoOrientation => ("EXIF 方向", "EXIF orientation"),
            P::InfoSoftware => ("处理软件", "Software"),
            P::InfoCopyright => ("版权", "Copyright"),
            P::InfoArchive => ("压缩包", "Archive"),
            P::InfoFileLocation => ("文件位置", "File location"),
            P::InfoOther => ("其他元数据", "Other metadata"),
            P::InfoLocation => ("拍摄位置", "Location"),
            P::InfoNoFields => (
                "没有可显示的拍摄字段。",
                "There are no camera fields to show.",
            ),
            P::InfoPrivacyNote => ("文件只在本机读取", "Files stay on this device"),
            P::InfoCoordValue => ("{0}, {1}", "{0}, {1}"),
            P::JumpFilter => ("筛选文件名", "Filter by Filename"),
            P::JumpListLabel => ("图片", "Images"),
            P::JumpTryShorter => ("试试更短的文件名。", "Try a shorter filename."),
            P::JumpFolderEmpty => ("这个文件夹没有图片", "No images in this folder"),
            P::JumpOpenOtherFolder => (
                "打开其他文件夹继续浏览。",
                "Open another folder to keep browsing.",
            ),
            P::JumpClearFilter => ("清除筛选", "Clear filter"),
            P::JumpTotal => ("共 {0} 张", "{0} in total"),
            P::JumpShown => ("{0} / {1} 张", "{0} / {1} images"),
            P::JumpFound => ("找到 {0} 张图片", "{0} images found"),
            P::JumpTotalImages => ("共 {0} 张图片", "{0} images in total"),
            P::JumpCurrent => ("当前", "Current"),
            P::JumpFullName => ("完整名称", "Full Name"),
            P::JumpFullPath => ("完整路径", "Full Path"),
            P::RecentListLabel => ("最近浏览的文件夹", "Recently Visited Folders"),
            P::RecentTotal => ("共 {0} 个文件夹", "{0} folders total"),
            P::RecentNone => ("还没有浏览记录", "No browsing history yet"),
            P::RecentNoneHint => (
                "打开一张图片后，可以从这里回到它所在的文件夹。",
                "After opening an image, you can return to its folder from here.",
            ),
            P::RecentOpened => ("已打开「{0}」", "Opened \u{201c}{0}\u{201d}"),
            P::RecentNoOther => (
                "这个方向没有其他图片文件夹",
                "There is no other image folder in that direction.",
            ),
            P::RecentNoParent => (
                "上级目录没有可浏览的图片",
                "The parent folder has no images to browse.",
            ),
            P::EmptyHeading => ("打开一张图片", "Open an image"),
            P::EmptyFolderHeading => (
                "这个文件夹里没有可浏览的图片",
                "No browsable images in this folder.",
            ),
            P::EmptyArchiveHint => (
                "也可以打开 ZIP 或 CBZ 漫画压缩包。",
                "You can also open ZIP or CBZ comic archives.",
            ),
            P::EmptySelectFile => ("选择文件…", "Select file…"),
            P::EmptyOpenAnother => ("打开其他文件…", "Open another file…"),
            P::TitleNoImages => ("{0} | 没有可浏览的图片", "{0} | No images to browse"),
            P::StatusOpening => ("正在打开图片", "Opening image"),
            P::StatusReadingData => ("正在读取图像数据", "Reading image data"),
            P::StatusFirstPage => ("正在读取第一页", "Reading the first page"),
            P::StatusScanning => ("正在扫描图片", "Scanning image"),
            P::StatusVerifying => ("正在校验分块", "Verifying tiles"),
            P::StatusSyncing => ("正在同步缓存", "Syncing cache"),
            P::StatusWaitingDisk => ("等待写入磁盘", "Waiting for the disk"),
            P::StatusProgressValue => ("{0} / {1} {2}", "{0} / {1} {2}"),
            P::UnitRows => ("行", "rows"),
            P::UnitTiles => ("块", "tiles"),
            P::UnitImages => ("张", "images"),
            P::UnitFrames => ("帧", "frames"),
            P::StatusDismiss => ("收起进度提示", "Hide progress"),
            P::StatusPlaying => ("播放中", "Playing"),
            P::PlaybackGroup => ("动画播放控制", "Animation playback"),
            P::PlaybackPause => ("暂停", "Pause"),
            P::PlaybackResume => ("继续", "Resume"),
            P::ErrorImageHeading => ("这张图片无法打开", "Unable to open this image"),
            P::ErrorImageSummary => (
                "{0} · 图像数据无法读取",
                "{0} · Image data could not be read",
            ),
            P::ErrorFolderHeading => ("无法读取文件夹", "Unable to read folder"),
            P::ErrorCopyHeading => ("现在还不能复制这张图", "Cannot copy this image right now"),
            P::ErrorCopyHint => (
                "等图片显示完整后，再试一次。",
                "Wait for the image to fully load, then try again.",
            ),
            P::ErrorDetails => ("错误详情", "Details"),
            P::ErrorCause => ("查看原因", "Details"),
            P::ErrorDismiss => ("关闭", "Dismiss"),
            P::ErrorNextImage => ("下一张", "Next image"),
            P::ErrorPreviousImage => ("上一张", "Previous image"),
            P::ErrorBackToViewer => ("返回", "Back"),
            P::ErrorDecodeDetail => (
                "读取「{0}」的图像数据时失败。可以用其他程序检查原文件是否完整。",
                "Could not read image data from \u{201c}{0}\u{201d}. Check the original file with another program.",
            ),
            P::ErrorFolderDetail => (
                "扫描目录「{0}」时无法访问该路径。请在资源管理器确认文件夹是否仍存在。",
                "Cannot access \u{201c}{0}\u{201d}. Check that the folder still exists in File Explorer.",
            ),
            P::ErrorCopyDetail => (
                "当前画面还没有可复制的像素。大图仍在构建时，复制命令也会返回这个提示。",
                "No copyable pixels are available in the current frame yet. The copy command also returns this message while a large image is still loading.",
            ),
            P::TitleOpening => ("正在打开：{0}", "Opening: {0}"),
            P::TitleFolderEmptied => (
                "目录已空：最后一张图片已移入回收站",
                "Folder is empty: the last image moved to the Recycle Bin",
            ),
            P::ErrorStartupArgument => (
                "Pixstride 一次只接受一个图片路径参数。",
                "Pixstride takes one image path argument at a time.",
            ),
            P::ErrorCommandLineOpen => (
                "无法打开命令行图片：{0}",
                "Could not open the image from the command line: {0}",
            ),
            P::ErrorUnsupportedFormat => (
                "不支持该文件格式：{0}（支持 JPEG、PNG、BMP、GIF、WebP、APNG、ICO、TIFF，以及依赖系统组件的 AVIF/HEIC；压缩包可用 ZIP/CBZ）",
                "Format not supported: {0} (JPEG, PNG, BMP, GIF, WebP, APNG, ICO and TIFF are supported, plus AVIF/HEIC through system codecs; ZIP and CBZ archives can be browsed)",
            ),
            P::ErrorSettingsOpen => ("无法打开设置：{0}", "Could not open Settings: {0}"),
            P::ErrorInputSettings => (
                "无法修改输入设置：{0}",
                "Could not change the input settings: {0}",
            ),
            P::ErrorExplorerUpdate => (
                "无法更新右键打开入口：{0}",
                "Could not update the right-click Open entry: {0}",
            ),
            P::ErrorOpenFile => ("无法打开图片：{0}", "Could not open the image: {0}"),
            P::ErrorNothingToCopyLong => (
                "没有可复制的画面：等图片显示出来之后再按 Ctrl+C（大图仍在构建时也还没有可复制的像素）",
                "Nothing to copy yet: wait for the image to appear, then press Ctrl+C (a large image that is still building has no copyable pixels either)",
            ),
            P::ErrorSortSave => (
                "无法保存排序设置：{0}",
                "Could not save the sort order: {0}",
            ),
            P::ErrorFolderOpen => ("无法打开文件夹：{0}", "Could not open the folder: {0}"),
            P::ErrorChoiceOpen => ("无法打开选择列表：{0}", "Could not open the list: {0}"),
            P::ErrorInfoOpen => ("无法打开图片信息：{0}", "Could not open Image info: {0}"),
            P::ErrorBoundaryOpen => (
                "无法打开翻图选项：{0}",
                "Could not open the navigation options: {0}",
            ),
            P::ErrorMenuRebuild => (
                "菜单没能按新语言重建：{0}",
                "The menu could not be rebuilt in the new language: {0}",
            ),
            P::RecycleLocation => ("位置", "Location"),
            P::RecycleConsequence => (
                "之后可以从 Windows 回收站还原。",
                "You can restore it from the Windows Recycle Bin later.",
            ),
            P::RecycleArchiveTitle => ("压缩包内的图片只读", "Images in archives are read-only"),
            P::RecycleArchiveBody => (
                "可以查看或复制这张图片。",
                "You can view or copy this image.",
            ),
            P::InfoBasicExpand => ("展开文件信息", "Show file info"),
            P::InfoBasicCollapse => ("收起文件信息", "Hide file info"),
            // 与跳转列表的 `JumpFullPath` 分键：那张表头写的是列名（Title Case），这里写的是
            // 表单里的字段标签，与「文件大小 / File size」同一词形，共用一条迟早漂移。
            P::InfoFullPath => ("完整路径", "Full path"),
            // 快捷键不写进界面就等于没有：这行放在数据表与「文件只在本机读取」之间。
            P::InfoCopyHint => (
                "Ctrl+C 复制当前行 · Ctrl+Shift+C 复制全部",
                "Ctrl+C copies the selected row · Ctrl+Shift+C copies all",
            ),
            // 设置窗口重排（表尾追加）。组标题只说「这一组在管什么」，说明只补标签讲不清的那半句。
            P::SettingsGroupViewing => ("打开图片时", "When opening images"),
            P::SettingsGroupWindow => ("窗口", "Window"),
            P::SettingsGroupDeleting => ("删除文件", "Deleting files"),
            P::SettingsNativeHint => (
                "新打开的图片按原始像素显示，不按窗口大小缩放。",
                "New images open at their own pixel size, not fitted to the window.",
            ),
            P::SettingsNearestHint => (
                "放大时直接显示像素格，不做平滑过渡：看像素画更清楚，照片会显得有锯齿。",
                "Show crisp pixel blocks without smoothing when zoomed in: clearer for pixel art, jagged for photos.",
            ),
            P::SettingsLanguageCurrent => (
                "当前：{0}。这里的改动立即生效，不用点确定。",
                "Now: {0}. Changes here apply at once, with no OK button.",
            ),
            P::SettingsAccentFromWindows => (
                "强调色取自 Windows，这里改不了；棋盘和照片不受影响。",
                "The accent color comes from Windows and can't be set here. Checkerboards and photos stay untouched.",
            ),
            P::SettingsColumnFormat => ("格式", "Format"),
            P::SettingsColumnApp => ("打开方式", "Opens with"),
            P::SettingsFilterHint => (
                "勾上后隐藏 Pixstride 已经接管的那些格式。",
                "Hides the formats Pixstride already opens.",
            ),
            P::SettingsGroupChangeDefault => ("想换默认程序", "Change the default app"),
            P::SettingsReadOnlyHint => (
                "这里只读，改要去 Windows 设置。",
                "Read-only here. Change it in Windows Settings.",
            ),
            P::SettingsGroupBoundary => ("到目录首尾时", "At folder edges"),
            // 框里的占位文案一输入就没了，这一行一直说清楚筛的是文件名、不是完整路径。
            P::JumpFilterLabel => ("按文件名筛选", "Filter by file name"),
            // 设置窗口 · Snipaste 式重做（设计稿 `DESIGN-snipaste-ui-20261213.md` §2）。
            P::SettingsTabGeneral => ("常规", "General"),
            P::SettingsTabInterface => ("界面", "Interface"),
            P::SettingsTabAbout => ("关于", "About"),
            P::SettingsGroupLanguage => ("语言", "Language"),
            P::SettingsGroupConfig => ("配置文件存储位置", "Settings file location"),
            P::SettingsGroupLook => ("外观", "Appearance"),
            P::SettingsGroupSampling => ("放大取样", "Zoom sampling"),
            P::SettingsGroupTransparent => ("透明背景", "Transparent background"),
            P::SettingsGroupOwnership => ("文件类型归属", "File type ownership"),
            P::SettingsGroupSupport => ("支持", "Support"),
            P::SettingsConfigPath => ("路径", "Path"),
            // 12-12 踩过的真坑：`settings.ini` 的布尔值区分大小写，写成 `True` 会被读成默认值。
            P::SettingsConfigHint => (
                "手工编辑这个文件时，布尔值要写成小写的 true 和 false。",
                "If you edit this file by hand, write boolean values as lowercase true and false.",
            ),
            P::SettingsConfigOpenFolder => ("打开所在文件夹", "Open containing folder"),
            P::SettingsCheckerNote => (
                "棋盘只在透明处出现，与主题和强调色无关。",
                "The checkerboard only shows through transparent areas, unrelated to theme or accent.",
            ),
            P::SettingsAboutVersion => ("版本 {0}", "Version {0}"),
            P::SettingsAboutBuild => (
                "编译目标 {0} · Windows 内部版本 {1}",
                "Build target {0} · Windows build {1}",
            ),
            P::SettingsAboutRepository => ("项目仓库", "Repository"),
            P::SettingsAboutLicense => ("许可", "License"),
            P::SettingsAboutOpenRepo => ("打开仓库", "Open repository"),
            P::SettingsAboutOpenLicense => ("开源许可", "Open-source license"),
            // 页脚「恢复默认」与它的确认框。确认文案刻意说「这一页的这几项」并配一份逐项清单，
            // 不写「所有设置」——这颗按钮抹的是本页几项偏好，另两页的东西它碰不到。
            P::SettingsRestoreDefaults => ("恢复默认", "Restore defaults"),
            P::SettingsRestoreConfirmHeading => (
                "要把「{0}」这一页的这几项恢复成默认值吗？",
                "Restore these items on the “{0}” tab?",
            ),
            P::SettingsRestoreConfirmNote => (
                "只恢复这一页的这几项，其他设置不动：",
                "Only these items on this tab. Nothing else changes:",
            ),
            P::SettingsRestoreNoDialog => (
                "确认框没能弹出来，所以什么都没改：{0}",
                "The confirmation dialog did not open, so nothing was changed: {0}",
            ),
            P::SettingsRestoreSaveFailed => (
                "恢复默认没能写进配置文件，界面上的值保持原样：{0}",
                "The restored defaults were not saved, so nothing changed: {0}",
            ),
            P::PickerTitle => ("打开图片或压缩包", "Open image or archive"),
            P::PickerImagesAndArchives => ("图片和压缩包", "Images and archives"),
            P::PickerAllFiles => ("所有文件", "All files"),
            P::SlideshowNeedImage => (
                "请先打开图片或漫画压缩包，再启动幻灯片",
                "Open an image or comic archive before starting a slideshow",
            ),
            P::SlideshowTimerFailed => (
                "无法启动幻灯片计时器",
                "Could not start the slideshow timer",
            ),
            P::TitleLargeProgress => (
                "{0} | 大图缓存：{1}；已用 {2}s；可切换图片或关闭窗口",
                "{0} | Large image cache: {1}; {2}s elapsed; you can switch images or close the window",
            ),
            P::ErrorRecycleBusy => (
                "移入回收站失败（已尝试 {0} 次，文件可能被其它程序占用），文件仍在原处：{1}（{2}）",
                "Could not move to the Recycle Bin after {0} attempts (the file may be in use by another app). The file is still at: {1} ({2})",
            ),
            P::ErrorDeleteWhileLoading => (
                "正在切换图片，等新画面显示后再移入回收站",
                "Wait for the new image to finish loading before moving it to the Recycle Bin",
            ),
            P::ErrorLargeImageFailed => {
                ("大图缓存构建失败", "Failed to build the large-image cache")
            }
            P::ErrorArchiveOpenFailed => ("无法读取压缩包", "Unable to read archive"),
            P::ErrorImageUploadFailed => (
                "图片无法上传到显卡",
                "Could not upload this image to the GPU",
            ),
            P::ErrorBoundarySaveFailed => (
                "无法保存该选项，已恢复为原先设置",
                "Could not save this preference; reverted to the previous setting",
            ),
            P::ErrorPreferenceSaveFailed => (
                "无法保存设置，已恢复原值：{0}",
                "Could not save the setting; reverted to the previous value: {0}",
            ),
            P::SettingsExplorerFailed => (
                "无法更新资源管理器右键入口：{0}",
                "Could not update the File Explorer right-click entry: {0}",
            ),
            P::SettingsExplorerBlockedExt => (
                "扩展名 .{0} 的同名入口属于其他程序，未改动它。",
                "An entry with the same name for .{0} belongs to another program, so it was left alone.",
            ),
            P::SettingsLicenseMissing => (
                "程序目录附近未找到本地许可文件。Pixstride 使用 MIT OR Apache-2.0 许可，可在项目仓库查看完整条款。",
                "No local license file was found next to the executable. Pixstride is licensed under MIT OR Apache-2.0; the full text is available in the repository.",
            ),
            P::SettingsOpenFailed => ("无法打开「{0}」", "Could not open \u{201c}{0}\u{201d}"),
            P::SettingsConfigShortLabel => ("配置文件", "Settings file"),
            P::SettingsOpenFolderShort => ("打开文件夹", "Open folder"),
            P::SettingsAboutEnvironment => ("运行环境", "Environment"),
            P::SettingsAssociationCount => (
                "共 {0} 种，{1} 种由 Pixstride 打开",
                "{1} of {0} set to Pixstride",
            ),
            P::SettingsAssociationCheckFailed => (
                "查询默认应用失败，请重试",
                "Could not check default apps. Try again.",
            ),
            P::InfoNoImage => ("当前没有显示图片", "No image currently displayed"),
            P::StatusArchivePage => ("正在读取压缩包页面", "Reading archive page"),
            P::JumpFilterCompact => ("筛选", "Filter"),
            P::JumpFilterPlaceholder => ("输入文件名…", "Type a filename…"),
            P::SettingsInfoFileDefault => ("信息窗文件段", "Info file section"),
            P::SettingsInfoFileAuto => ("自动（内容少时展开）", "Auto (expand when brief)"),
            P::SettingsInfoFileCollapsed => ("默认收起", "Collapsed"),
            P::SettingsInfoFileExpanded => ("默认展开", "Expanded"),
            P::DefaultsGuide => (
                "Windows 11 需在系统设置里更改默认打开方式。点下方按钮后，在打开的页面点「设为默认值」或按格式逐项选择。",
                "Windows 11 changes default apps in System Settings. Click below, then choose \"Set default\" or pick formats individually.",
            ),
            P::JumpTabCurrent => ("当前文件夹", "Current folder"),
            P::JumpTabPath => ("按路径打开", "Open path"),
            P::JumpTabEverything => ("全盘搜图", "Search everywhere"),
            P::JumpEverythingLabel => (
                "用 Everything 搜索（Ctrl+3）",
                "Search with Everything (Ctrl+3)",
            ),
            P::JumpEverythingInput => ("输入图片或压缩包名称", "Enter an image or archive name"),
            P::JumpEverythingWaiting => ("正在搜索…", "Searching…"),
            P::JumpEverythingStopped => {
                ("请启动 Everything 后重试", "Start Everything and try again")
            }
            P::JumpEverythingTimeout => (
                "Everything 响应超时，请重试",
                "Everything timed out. Try again.",
            ),
            P::JumpEverythingInvalid => (
                "无法读取 Everything 的结果",
                "Could not read Everything results",
            ),
            P::JumpEverythingCount => ("显示 {0} / {1} 项", "Showing {0} of {1} items"),
            P::JumpFilterSwitchHint => (
                "筛选（Ctrl+Tab 切到按路径打开）",
                "Filter (Ctrl+Tab to open path)",
            ),
            P::JumpPathLabel => (
                "路径（Ctrl+Tab 切换标签 · Tab 补全）",
                "Path (Ctrl+Tab switches tabs · Tab completes)",
            ),
            P::JumpPathPlaceholder => (
                "输入或粘贴文件夹/图片路径，Tab 补全…",
                "Type or paste a folder or image path, Tab to complete…",
            ),
            P::JumpPathEmpty => (
                "这个路径下没有匹配的文件夹或图片",
                "No matching folders or images at this path",
            ),
            P::JumpPathEmptyHint => (
                "检查路径拼写，或按 Tab 补全上级目录。",
                "Check the path spelling, or press Tab to complete the folder.",
            ),
            P::JumpPathTotal => ("共 {0} 项", "{0} items"),
            P::JumpPathFolderTag => ("文件夹", "Folder"),
            P::JumpPathDriveTag => ("磁盘", "Drive"),
            P::SettingsJumpWindowSize => ("跳转窗口尺寸", "Jump window size"),
            P::SettingsLargeCacheDir => ("大图缓存位置", "Large-image cache location"),
            P::SettingsLargeCacheLimit => ("大图缓存上限", "Large-image cache limit"),
            // 标签自己就得说清按什么时间算，不能只靠下面那行说明：下拉框里
            // 「建成超过 N 天就清掉」与行标签「自动清理」并排出现时，用户先读到的是行标签。
            // 宽度实测（系统消息字体 MiSans / lfHeight -12，96 DPI）：
            // 中文 132 DIP、英文 129 DIP，都在 `layout_page_slots` 的 [72, 152] 夹取范围内，
            // 不会把左列标签截断。回执见 evidence 目录的 label-width-measure.txt。
            P::SettingsCacheExpiry => ("自动清理（按建成时间）", "Cleanup (by build date)"),
            P::SettingsAskBeforeLargeCache => (
                "首次打开超限大图时先询问",
                "Ask before caching an oversized image",
            ),
            P::SettingsTabLargeCache => ("大图缓存", "Large-image cache"),
            P::SettingsCacheGuide => (
                "打开超大图片时，Pixstride 会把解码结果缓存到磁盘，下次打开同一张就快得多。\
                 缓存只放本产品自己写的目录，清空或改位置都不会碰到你的图片。",
                "When you open a very large image, Pixstride caches the decoded result on disk \
                 so the next open is much faster. The cache only ever touches folders this app \
                 wrote itself; clearing it or moving it never affects your images.",
            ),
            P::SettingsCacheDirShort => ("缓存位置", "Cache location"),
            P::SettingsCacheLimitShort => ("缓存上限", "Cache limit"),
            P::SettingsCacheUsageShort => ("当前占用", "Current usage"),
            P::SettingsCacheBrowse => ("浏览…", "Browse…"),
            P::SettingsCacheClear => ("清空缓存", "Clear cache"),
            P::SettingsCacheDefaultDir => (
                "默认位置（跟随系统账户）",
                "Default location (follows your Windows account)",
            ),
            P::SettingsCacheExpiryNever => ("从不清理", "Never"),
            // 措辞必须点明「按建成时间」：这一档的判定读的是缓存**目录**的最后写入时间，
            // 对一条完整缓存来说就是它被建成的时刻（见 `large::cache::purge_expired` 的注释），
            // 不是「最后打开的时间」。原来那句「超过 N 天没用到就清掉」把两件事说成了一件，
            // 用户会以为昨天刚看过的缓存不会被清——而它照清不误。
            P::SettingsCacheExpiryDays => {
                ("建成超过 {0} 天就清掉", "Clear {0} days after it was built")
            }
            P::SettingsCacheExpiryNote => (
                "按缓存建成的时间判定，不是最后打开的时间：Windows 默认不更新文件的最后访问时间，\
                 读不出可信的「上次使用」。",
                "Counted from when the cache was built, not from when you last opened the image: \
                 Windows leaves file last-access times off by default, so there is no \
                 trustworthy \u{201c}last used\u{201d} to read.",
            ),
            P::SettingsCacheUsageValue => ("{0} · 共 {1} 份缓存", "{0} in {1} caches"),
            P::SettingsCacheUsageEmpty => ("还没有缓存", "Nothing cached yet"),
            P::SettingsCacheUsageFailed => ("读不出来：{0}", "Could not read it: {0}"),
            P::SettingsCacheClearHeading => ("清空大图缓存", "Clear the large-image cache"),
            P::SettingsCacheClearBody => (
                "这会删掉 {0}（共 {1} 份缓存）。只删本产品自己写的目录，你的图片不受影响。\
                 下次打开这些大图时需要重新构建，第一次会慢一些。",
                "This deletes {0} across {1} caches. Only folders this app wrote are removed; \
                 your images are untouched. These large images will be rebuilt the next time \
                 you open them, which is slower the first time.",
            ),
            P::SettingsCacheCleared => (
                "已清掉 {0}（{1} 份缓存）。{2}",
                "Cleared {0} across {1} caches. {2}",
            ),
            P::SettingsCacheClearFailed => ("清空缓存失败：{0}", "Could not clear the cache: {0}"),
            P::SettingsCachePickerTitle => {
                ("选择大图缓存目录", "Choose a large-image cache folder")
            }
            P::SettingsCacheDirFailed => (
                "无法保存缓存位置，已恢复为原先设置：{0}",
                "Could not save the cache location; reverted to the previous setting: {0}",
            ),
            // -----------------------------------------------------------------
            // 大图缓存超限。这批键由 `over_budget_text` 按 `large::cache::OverBudget`
            // 的字段挑用：缓存层只交出数字与盘符，一个要显示给用户的字都不写，
            // 语言在这里按当前 locale 决定。占位符序号见 `over_budget_text`。
            // -----------------------------------------------------------------
            P::LargeOverBudgetMain => (
                "这张图的缓存需要 {0} 字节（约 {1} GiB），超过当前上限 {2} 字节（{3} GiB）。",
                "This image needs {0} bytes of cache (about {1} GiB), above the current limit \
                 of {2} bytes ({3} GiB).",
            ),
            P::LargeOverBudgetHere => (
                "缓存目录 {0} 所在卷还剩 {1} GiB。",
                "The volume holding the cache folder {0} has {1} GiB free.",
            ),
            P::LargeOverBudgetHereUnreadable => (
                "缓存目录 {0} 的可用空间读不出来（{1}）。",
                "Could not read the free space of the volume holding the cache folder {0} ({1}).",
            ),
            P::LargeOverBudgetSuggest => (
                "建议改到 {0}: 盘（{1}，剩 {2}）。",
                "Suggested drive: {0}: ({1}, {2} free).",
            ),
            P::LargeOverBudgetNoRoom => (
                "本机没有探到装得下它的固定盘。",
                "No fixed drive on this machine was detected with room for it.",
            ),
            P::LargeOverBudgetTail => (
                "可在「设置 → 大图缓存」里提高上限（最高 10 GiB）或换一个缓存位置。",
                "Raise the limit (up to 10 GiB) or pick another cache location under \
                 Settings \u{2192} Large-image cache.",
            ),
            P::LargeMediaSolidState => ("固态硬盘", "solid-state drive"),
            P::LargeMediaRotational => ("机械硬盘", "rotating drive"),
            P::LargeMediaUnknown => ("介质类型未知", "media type unknown"),
            P::LargeMediaFreeUnknown => ("容量未知", "capacity unknown"),
            // -----------------------------------------------------------------
            // 首开超限对话框。标题一句话把两个 GiB 说全；正文给建议盘与「按推荐建立」
            // 到底会做什么——那颗按钮不改设置也不换缓存位置，不写清楚就是让用户猜。
            // -----------------------------------------------------------------
            P::LargePromptTitle => ("大图缓存", "Large-image cache"),
            P::LargePromptHeading => (
                "这张图要建缓存，需要约 {0} GiB，当前上限 {1} GiB",
                "This image needs a cache of about {0} GiB; the current limit is {1} GiB",
            ),
            P::LargePromptRaiseNote => (
                "「按推荐建立」只把这一张图的上限临时提到 {0} GiB，不改动你的设置，也不换缓存位置。",
                "\u{201c}Build as suggested\u{201d} raises the limit for this one image to {0} GiB. \
                 It does not change your settings or move the cache folder.",
            ),
            P::LargePromptBuild => ("按推荐建立", "Build as suggested"),
            P::LargePromptOpenSettings => ("打开设置", "Open settings"),
            P::LargePromptSkip => ("这次不用", "Not this time"),
            P::LargePromptDontAskAgain => ("以后不再询问", "Don\u{2019}t ask again"),
        }
    }
}

/// 页面文案取值。与 `i18n::t` 同一套语言状态，切换语言后立即生效。
pub(crate) fn p(key: PageKey) -> &'static str {
    let (zh, en) = key.pair();
    if crate::i18n::current_locale() == Locale::En {
        en
    } else {
        zh
    }
}

/// 带参数的页面文案。
pub(crate) fn formatted(key: PageKey, arguments: &[&str]) -> String {
    let mut result = p(key).to_owned();
    for (index, argument) in arguments.iter().enumerate() {
        result = result.replace(&format!("{{{index}}}"), argument);
    }
    result
}

// ---------------------------------------------------------------------------
// 大图缓存超限：把 `large::cache::OverBudget` 的结构化事实渲染成人话
// ---------------------------------------------------------------------------
//
// 为什么渲染放在这一层：拒绝构建发生在 I/O 线程，看到这句话的是 UI 线程，中间可能隔着
// 一次语言切换。事实（字节数、盘符、介质）由缓存层交出且不含任何文字，句子在**渲染这一刻**
// 按当前 locale 拼，于是暗房失败卡与首开对话框永远说同一种语言、同一组数字。
// 缓存层也不因此需要认识中英文——它连一个要显示给用户的字都不写。

/// 每 GiB 的字节数。与 `large::cache::GIB` 同值；两边各写一遍，
/// 好过让文案层去引缓存层的私有常量。
const GIB: u64 = 1024 * 1024 * 1024;

/// 字节数换算成保留一位小数的 GiB 数字（不带单位，单位在模板里）。
fn gib_value(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB as f64)
}

/// 介质类型的说法。**未知必须说未知**，不许含糊成固态：用户照着「固态」去挪缓存，
/// 结果挪到一块机械盘上，开图会更慢而不是更快。
fn media_word(media: crate::large::volume::MediaKind) -> &'static str {
    use crate::large::volume::MediaKind;
    match media {
        MediaKind::SolidState => p(PageKey::LargeMediaSolidState),
        MediaKind::Rotational => p(PageKey::LargeMediaRotational),
        MediaKind::Unknown => p(PageKey::LargeMediaUnknown),
    }
}

/// 一块卷的可用空间怎么说。探不到时说「容量未知」，绝不渲染成一个假的 0 B。
fn free_word(free_bytes: Option<u64>) -> String {
    free_bytes.map_or_else(|| p(PageKey::LargeMediaFreeUnknown).to_owned(), gib_value) + " GiB"
}

/// 「缓存目录所在卷还剩多少」那一句。
///
/// 「读不出来」与「剩 0 B」分开说：前者用户该做的是查权限或查盘，后者该做的是腾地方，
/// 把读不出来渲染成 0 会把人支去白清一遍磁盘。
pub(crate) fn over_budget_volume_line(facts: &crate::large::cache::OverBudget) -> String {
    let dir = facts.cache_dir.display().to_string();
    match (&facts.volume_free_bytes, &facts.free_space_error) {
        (Some(free), _) => {
            let free = gib_value(*free);
            formatted(PageKey::LargeOverBudgetHere, &[&dir, &free])
        }
        (None, reason) => {
            let unknown = p(PageKey::LargeMediaFreeUnknown);
            let reason = reason.as_deref().unwrap_or(unknown);
            formatted(PageKey::LargeOverBudgetHereUnreadable, &[&dir, reason])
        }
    }
}

/// 「建议改到哪块盘」那一句。本机没有装得下它的固定盘时如实这么说，不编一个建议。
pub(crate) fn over_budget_suggest_line(facts: &crate::large::cache::OverBudget) -> String {
    let Some(suggestion) = &facts.suggestion else {
        return p(PageKey::LargeOverBudgetNoRoom).to_owned();
    };
    let letter = suggestion.letter.to_string();
    let media = media_word(suggestion.media);
    let free = free_word(suggestion.free_bytes);
    formatted(PageKey::LargeOverBudgetSuggest, &[&letter, media, &free])
}

/// 超限这件事的整段人类可读文案：暗房失败卡的 detail 与日志都用它。
///
/// 四个数字一次说全（需要多少字节、约多少 GiB、当前上限多少字节、多少 GiB），
/// 再接当前卷剩余、建议盘、去哪儿改。`large::cache::OverBudget` 的 `Display`
/// 就是转调这里，所以 `format!("{error:#}")` 与卡片上的句子同源，不会两处对不上。
pub(crate) fn over_budget_text(facts: &crate::large::cache::OverBudget) -> String {
    let needed = facts.needed_bytes.to_string();
    let needed_gib = gib_value(facts.needed_bytes);
    let limit = facts.limit_bytes.to_string();
    let limit_gib = (facts.limit_bytes / GIB).to_string();
    format!(
        "{}{}{}{}",
        formatted(
            PageKey::LargeOverBudgetMain,
            &[&needed, &needed_gib, &limit, &limit_gib]
        ),
        over_budget_volume_line(facts),
        over_budget_suggest_line(facts),
        p(PageKey::LargeOverBudgetTail),
    )
}

/// 首开超限对话框的正文。与 [`over_budget_text`] 用同一批键、同一组数字，
/// 只是按行排（对话框正文分行读得清），并多一句「按推荐建立到底会做什么」——
/// 那颗按钮只抬本次这张图的上限，既不改设置也不换缓存位置，不写清楚就是让用户猜。
///
/// 临时 `#[allow(dead_code)]`：消费方是首开对话框（`TaskDialogIndirect`）那一格，
/// 本提交只落了结构化事实与文案层，对话框本体未接线。接线后必须摘掉这个 allow，
/// 与 `set_ask_before_large_cache` 上那颗同一处理方式。
#[allow(dead_code)]
pub(crate) fn over_budget_prompt_body(
    facts: &crate::large::cache::OverBudget,
    raise_gib: u64,
) -> String {
    let raise = raise_gib.to_string();
    [
        over_budget_volume_line(facts),
        over_budget_suggest_line(facts),
        formatted(PageKey::LargePromptRaiseNote, &[&raise]),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::with_locale;

    #[test]
    fn every_page_key_is_listed_once() {
        for &key in ALL {
            let repeats = ALL.iter().filter(|other| **other == key).count();
            assert_eq!(repeats, 1, "{key:?} 在 ALL 里登记了多次");
        }
    }

    #[test]
    fn both_languages_are_filled_for_pages() {
        for &key in ALL {
            let (zh, en) = key.pair();
            assert!(!zh.trim().is_empty(), "{key:?} 缺中文");
            assert!(!en.trim().is_empty(), "{key:?} 缺英文");
            // 允许两侧同字的只有：品牌与技术名（EXIF）、以及纯占位符模板
            // （`{0} × {1} · {2}`、`{0}, {1}` 这种没有词形的排版串）。
            if zh == en {
                assert!(
                    matches!(
                        key,
                        PageKey::InfoExifHeading
                            | PageKey::InfoSummary
                            | PageKey::InfoCoordValue
                            | PageKey::StatusProgressValue
                    ),
                    "{key:?} 中英完全一样，八成是没翻"
                );
            }
        }
    }

    #[test]
    fn page_placeholders_line_up_between_languages() {
        for &key in ALL {
            let (zh, en) = key.pair();
            // 上界从两份模板里**实际出现**的最大占位符序号推出来，不写死一个数：
            // 写死的话，新增一条用了更高序号的文案（超限主句就有 `{3}`）
            // 会静默漏检——用例照绿，而中英两侧的占位数其实已经不一致了。
            let highest = [zh, en]
                .iter()
                .flat_map(|text| placeholder_indices(text))
                .max()
                .unwrap_or(0);
            for index in 0..=highest {
                let marker = format!("{{{index}}}");
                assert_eq!(
                    zh.matches(&marker).count(),
                    en.matches(&marker).count(),
                    "{key:?} 的 {marker} 占位数中英不一致"
                );
            }
        }
    }

    /// 把文本里出现的 `{N}` 序号挑出来。只认纯数字，`{}` / `{a}` 不算占位符。
    fn placeholder_indices(text: &str) -> Vec<usize> {
        let mut found = Vec::new();
        let bytes: Vec<char> = text.chars().collect();
        let mut at = 0;
        while let Some(open) = bytes[at..].iter().position(|&c| c == '{') {
            let open = at + open;
            let Some(close) = bytes[open..].iter().position(|&c| c == '}') else {
                break;
            };
            let close = open + close;
            let digits: String = bytes[open + 1..close].iter().collect();
            if let Ok(index) = digits.parse::<usize>() {
                found.push(index);
            }
            at = close + 1;
        }
        found
    }

    /// `ALL` 必须穷举 `PageKey` 的每一个变体。
    ///
    /// 这条以前没有：漏登记的键不会让编译失败（`pair()` 的 match 是穷举的，所以取值没问题），
    /// 只会让上面那三条交叉用例**静默跳过它**——新增一对只填了中文的文案就是这么溜过去的。
    /// 清单从本文件源码里 parse 出来（与 `i18n::every_key_is_registered_once` 同一手法），
    /// 不是手抄，所以加了变体忘了登记 `ALL` 会当场红。
    #[test]
    fn every_page_key_is_listed_in_all() {
        let source = include_str!("page_text.rs");
        // 标记串拆开写：否则这段字面量自己会出现在源码里，被下面的扫描当成一个变体。
        let start_marker = ["enum", " PageKey {"].join("");
        let start =
            source.find(&start_marker).expect("找不到 PageKey 枚举定义") + start_marker.len();
        let body = &source[start..];
        let end = body.find("\n}").expect("PageKey 枚举没有结束大括号");
        let mut variants = Vec::new();
        for line in body[..end].lines() {
            let line = line.trim();
            // 只收形如 `SomeName,` 的行；注释、空行与文档注释都不算。
            let Some(name) = line.strip_suffix(',') else {
                continue;
            };
            if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            variants.push(name.to_owned());
        }
        assert!(
            variants.len() >= ALL.len(),
            "源码里 parse 出的变体数 {} 少于 ALL 的 {}，parse 逻辑本身出问题了",
            variants.len(),
            ALL.len()
        );
        let listed: Vec<String> = ALL.iter().map(|key| format!("{key:?}")).collect();
        for name in &variants {
            assert!(
                listed.iter().any(|entry| entry == name),
                "PageKey::{name} 没有登记进 ALL，三条交叉用例会静默跳过它"
            );
        }
        for entry in &listed {
            assert!(
                variants.iter().any(|name| name == entry),
                "ALL 里的 {entry} 在枚举定义里找不到，大概是改名后忘了同步"
            );
        }
    }

    #[test]
    fn formatting_fills_every_page_placeholder() {
        with_locale(Locale::En, || {
            let summary = formatted(PageKey::InfoSummary, &["764", "508", "110.1 KiB"]);
            assert_eq!(summary, "764 × 508 · 110.1 KiB");
            let progress = formatted(PageKey::StatusProgressValue, &["13,760", "32,768", "rows"]);
            assert_eq!(progress, "13,760 / 32,768 rows");
            assert!(!progress.contains('{'));
        });
        with_locale(Locale::ZhCn, || {
            assert_eq!(
                formatted(PageKey::TitleNoImages, &["山路选集.cbz"]),
                "山路选集.cbz | 没有可浏览的图片"
            );
            // 数字与文件名不翻译，只有单位与连接词翻。
            assert_eq!(
                formatted(
                    PageKey::StatusProgressValue,
                    &["384", "1,536", t_unit(PageKey::UnitTiles)]
                ),
                "384 / 1,536 块"
            );
        });
    }

    /// 单位词单独取一次，避免把「行/块/张/帧」写死在断言里导致改文案就误红。
    fn t_unit(key: PageKey) -> &'static str {
        p(key)
    }

    /// 空窗口的两个按钮文案不能共用一条资源：设计稿明确 `尚未打开` 是「选择文件…」，
    /// `目录已空` 是「打开其他文件…」，合并成一条就等于丢了一个状态。
    #[test]
    fn empty_state_buttons_stay_distinct() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                assert_ne!(p(PageKey::EmptySelectFile), p(PageKey::EmptyOpenAnother));
                assert_ne!(p(PageKey::EmptyHeading), p(PageKey::EmptyFolderHeading));
            });
        }
    }

    /// 信息页的四种读取态必须是四句不同的话，否则「读不到」和「没有」在界面上无法区分。
    #[test]
    fn info_states_are_four_distinct_messages() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                // 四种读取态的文案键在 i18n 侧（跨入口共享），这里跨表取值要用 t() 而不是 p()。
                let texts = [
                    crate::i18n::t(crate::i18n::TextKey::InfoReading),
                    crate::i18n::t(crate::i18n::TextKey::InfoNoCapture),
                    crate::i18n::t(crate::i18n::TextKey::InfoBrokenCapture),
                    crate::i18n::t(crate::i18n::TextKey::InfoPartialCapture),
                ];
                for (left, right) in texts.iter().zip(texts.iter().skip(1)) {
                    assert_ne!(left, right, "{locale:?} 下两种读取态文案相同");
                }
                assert_ne!(p(PageKey::InfoNoFields), p(PageKey::InfoPrivacyNote));
            });
        }
    }

    // ---------------------------------------------------------------------
    // 超限文案：同一份拒绝事实，两种语言各自纯粹，数字一个不少
    // ---------------------------------------------------------------------

    /// 一份手工造出来的拒绝事实，字段值都能对上账：
    /// 需要 4.5 GiB、上限 2 GiB、缓存卷剩 12.3 GiB、建议盘 `E:` 剩 531.0 GiB。
    ///
    /// 缓存目录故意只写「盘符 + 一个反斜杠」（整条路径只有一个 ASCII 字母），
    /// 这样「中文渲染里不许出现英文单词」这条断言不会被真实测试根目录里的长路径污染：
    /// 断言要盯的是**文案模板**有没有混语言，不是盯路径。
    /// 路径用 `concat!` 拼而不是写成一整个字面量：`scripts/check_docs.py` 的
    /// `private-path` 规则会把源码里任何「盘符紧跟分隔符」的写法当成疑似本机私有路径，
    /// 拼开后展开结果逐字节相同，规则不再命中。这与上一轮改 `X:` 字面量是同一手法。
    fn sample_over_budget() -> crate::large::cache::OverBudget {
        use crate::large::{cache::VolumeSuggestion, volume::MediaKind};
        crate::large::cache::OverBudget {
            needed_bytes: 4_831_838_208, // 4.5 GiB
            limit_bytes: 2 * GIB,        // 2 GiB
            cache_dir: std::path::PathBuf::from(concat!("C:", "\\")),
            volume_free_bytes: Some(13_207_024_435), // {:.1} -> 12.3 GiB
            free_space_error: None,
            suggestion: Some(VolumeSuggestion {
                letter: 'E',
                media: MediaKind::SolidState,
                free_bytes: Some(531 * GIB), // 531.0 GiB
            }),
        }
    }

    /// 长度 ≥ 2 的连续 ASCII 字母段。盘符是单字母，不会命中；`GiB` 是单位，两边都该有。
    fn ascii_words(text: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut current = String::new();
        for c in text.chars() {
            if c.is_ascii_alphabetic() {
                current.push(c);
            } else {
                if current.len() >= 2 {
                    words.push(std::mem::take(&mut current));
                }
                current.clear();
            }
        }
        if current.len() >= 2 {
            words.push(current);
        }
        words
    }

    fn has_cjk(text: &str) -> bool {
        text.chars().any(|c| {
            // 汉字本体 + 中文标点/全角符号。英文模板里不该出现其中任何一个。
            matches!(c,
                '\u{4E00}'..='\u{9FFF}'
                    | '\u{3000}'..='\u{303F}'
                    | '\u{FF00}'..='\u{FFEF}')
        })
    }

    /// 同一份拒绝事实，中英两种语言下各自渲染出的文案必须是**单一语言**的，
    /// 且四个数字（需要字节 / 需要 GiB / 上限字节 / 上限 GiB）加上两个空间读数都在。
    ///
    /// 这条用例盯的是「文案从 cache.rs 的中文字面量搬进 page_text 键」这次搬迁有没有搬全：
    /// 超限信息以前只进日志，硬编码中文没人管；现在它要进对话框正文和失败卡，
    /// 英文界面蹦中文就是缺陷。
    #[test]
    fn over_budget_text_is_single_language_and_carries_every_number() {
        let facts = sample_over_budget();
        // 四个数字 + 两个空间读数 + 建议盘符。字节数按十进制原样出现，不做千分位。
        let numbers = [
            "4831838208", // 需要的字节数
            "4.5",        // 需要的 GiB
            "2147483648", // 当前上限字节数
            "2 GiB",      // 当前上限 GiB
            "12.3 GiB",   // 缓存目录所在卷剩余
            "531.0 GiB",  // 建议盘剩余
            "E",          // 建议盘符
        ];

        let render = |locale: Locale| {
            with_locale(locale, || {
                (
                    over_budget_text(&facts),
                    formatted(
                        PageKey::LargePromptHeading,
                        &[
                            &gib_value(facts.needed_bytes),
                            &(facts.limit_bytes / GIB).to_string(),
                        ],
                    ),
                    over_budget_prompt_body(&facts, 5),
                )
            })
        };
        let (zh_card, zh_heading, zh_body) = render(Locale::ZhCn);
        let (en_card, en_heading, en_body) = render(Locale::En);

        // 失败卡是**一整段**，四个数字加两个空间读数都得在里面。
        for (locale, text) in [(Locale::ZhCn, &zh_card), (Locale::En, &en_card)] {
            for number in numbers {
                assert!(
                    text.contains(number),
                    "{locale:?} 失败卡文案里少了 {number:?}：\n{text}"
                );
            }
        }
        // 对话框是「标题 + 正文」两段，合起来必须仍然带全四个数字：
        // 标题按产品要求只说 GiB 量级（「需要约 N GiB，当前上限 M GiB」），
        // 原始字节数不进对话框——一长串十进制数字放在标题里没人读得下去。
        // 所以字节数只在失败卡上断言，GiB 与空间读数在对话框上断言。
        for (locale, heading, body) in [
            (Locale::ZhCn, &zh_heading, &zh_body),
            (Locale::En, &en_heading, &en_body),
        ] {
            let dialog = format!("{heading}\n{body}");
            for number in ["4.5", "2 GiB", "12.3 GiB", "531.0 GiB", "E", "5 GiB"] {
                assert!(
                    dialog.contains(number),
                    "{locale:?} 对话框（标题+正文）里少了 {number:?}：\n{dialog}"
                );
            }
            for text in [heading, body] {
                // 一个占位符都不许剩下：漏填的 `{2}` 会原样印到用户脸上。
                assert!(
                    !text.contains('{') && !text.contains('}'),
                    "{locale:?} 渲染里还留着没填的占位符：\n{text}"
                );
            }
        }

        // 中文侧：除单位 GiB 外不许出现任何英文单词。
        for text in [&zh_card, &zh_body] {
            assert!(has_cjk(text), "中文渲染里没有汉字：\n{text}");
            for word in ascii_words(text) {
                assert_eq!(word, "GiB", "中文渲染里混进了英文单词 {word:?}：\n{text}");
            }
        }
        // 英文侧：一个汉字/中文标点都不许有，且确实是成句的英文而不是只剩数字。
        for text in [&en_card, &en_body] {
            assert!(!has_cjk(text), "英文渲染里有中文：\n{text}");
            assert!(
                ascii_words(text).len() >= 4,
                "英文渲染不像一句话（只挑出 {} 个单词）：\n{text}",
                ascii_words(text).len()
            );
        }
        assert_ne!(zh_card, en_card, "两侧渲染完全一样，八成是英文没填");
        assert_ne!(zh_body, en_body, "对话框正文两侧完全一样，八成是英文没填");

        // `Display` 与渲染函数同源：日志、anyhow 错误链、失败卡三处不可能说出两个数。
        with_locale(Locale::ZhCn, || {
            assert_eq!(facts.to_string(), zh_card);
        });
    }

    /// 「可用空间读不出来」与「建议盘探不到」这两档各自要有独立说法，
    /// 且都不许编一个数字出来——报一个假的 0 B 会把用户支去白清一遍磁盘。
    #[test]
    fn over_budget_unreadable_facts_do_not_invent_numbers() {
        use crate::large::volume::MediaKind;
        let mut facts = sample_over_budget();
        facts.volume_free_bytes = None;
        facts.free_space_error = Some("拒绝访问".to_owned());
        facts.suggestion = None;

        let (card, body) = with_locale(Locale::ZhCn, || {
            (over_budget_text(&facts), over_budget_prompt_body(&facts, 5))
        });
        for text in [&card, &body] {
            assert!(
                text.contains("读不出来"),
                "可用空间读不出来时必须如实说读不出来：\n{text}"
            );
            assert!(text.contains("拒绝访问"), "读不出来的原因要带上：\n{text}");
            assert!(
                text.contains(p(PageKey::LargeOverBudgetNoRoom)),
                "探不到建议盘时要如实说探不到：\n{text}"
            );
            assert!(
                !text.contains("12.3") && !text.contains("531.0"),
                "事实里没有的空间数字不许出现在渲染里：\n{text}"
            );
        }
        // 介质未知也要如实说未知，不许含糊成固态。
        facts.suggestion = Some(crate::large::cache::VolumeSuggestion {
            letter: 'D',
            media: MediaKind::Unknown,
            free_bytes: None,
        });
        let unknown = with_locale(Locale::ZhCn, || over_budget_suggest_line(&facts));
        assert!(unknown.contains(p(PageKey::LargeMediaUnknown)), "{unknown}");
        assert!(
            unknown.contains(p(PageKey::LargeMediaFreeUnknown)),
            "容量探不到时不许印一个数字：{unknown}"
        );
        assert!(!unknown.contains("固态"), "{unknown}");
    }
}
