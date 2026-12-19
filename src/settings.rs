//! 当前用户的查看器偏好，与窗口几何各自保存。

use std::{
    fs::{self, File, OpenOptions},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx, UnlockFileEx},
    System::IO::OVERLAPPED,
};

use crate::{
    i18n::LanguageChoice,
    image::navigation::{SortKey, SortOrder},
    view_transform::ViewMode,
};

/// 只有 `Clone`、没有 `Copy`：`large_cache_dir` 是 `Option<PathBuf>`，
/// 拥有堆上的路径字节，语言层面就不可能是 `Copy`。原先按值传 `Preferences` 的地方
/// 一律改成 `clone()` 或借用，别为了留住 `Copy` 把路径塞进定长数组——
/// 那会把「用户选了个长路径」变成一个静默截断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(crate) remember_window: bool,
    pub(crate) startup_view: ViewMode,
    pub(crate) nearest: bool,
    pub(crate) confirm_recycle: bool,
    pub(crate) sort: SortOrder,
    /// 界面语言。默认跟随系统首选语言。
    pub(crate) language: LanguageChoice,
    /// 翻到目录首尾时怎么做。默认每次都问，见 `src/window/boundary.rs`。
    pub(crate) boundary: BoundaryMode,
    /// 图片信息窗口「文件信息」分段默认展开方式，落盘键 `info_file_default`。
    pub(crate) info_file_default: InfoFileDefault,
    /// 跳转对话框上一次用完时的尺寸（DIP），落盘键 `jump_window`。
    /// `None` = 没记住过（或存的是坏值），跳转框按默认尺寸打开。
    pub(crate) jump_window: Option<JumpWindow>,
    /// 大图缓存根目录，落盘键 `large_cache_dir`。`None` = 用户没显式选过（或存的是坏值），
    /// 走默认目录 `%LOCALAPPDATA%\Pixstride\tiles-v1`。坏值判定见 [`parse_large_cache_dir`]。
    pub(crate) large_cache_dir: Option<PathBuf>,
    /// 大图缓存磁盘上限（GiB），落盘键 `large_cache_gib`，范围 [`LARGE_CACHE_GIB_RANGE`]。
    /// 默认 [`LARGE_CACHE_GIB_DEFAULT`]，与 `CacheBudget::default()` 同一条线。
    pub(crate) large_cache_gib: u64,
    /// 大图缓存的自动清理档位，落盘键 `cache_expiry`。默认 90 天。
    pub(crate) cache_expiry: CacheExpiry,
    /// 首次打开超限大图时是否先问一次，落盘键 `ask_before_large_cache`。默认问。
    /// **只有用户在决策对话框里勾了「以后不再询问」才会被写成 `false`**；
    /// 任何一次「按推荐建立」都只对本次生效，不顺手把这个开关关掉。
    pub(crate) ask_before_large_cache: bool,
}

/// 跳转对话框的记住尺寸，单位是 DIP（96 DPI 设计像素），不是物理像素：
/// 换了显示器或改了系统缩放，同一份值仍然开出同样大小的窗口。
///
/// 落盘成 `jump_window=宽x高`（例：`jump_window=560x434`）。键名与格式一旦发布只能新增不能改，
/// 坏值（缺字段、非数字、非正数、超过 [`JUMP_WINDOW_LIMIT`]）一律当「没记住」处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JumpWindow {
    pub(crate) width: i32,
    pub(crate) height: i32,
}

/// 记住尺寸的合法上限（DIP）。超过它就认定这一行是坏值 —— 既挡住手抖多打一位数，
/// 也挡住被写坏的配置文件把窗口撑到显示器外面去。
pub(crate) const JUMP_WINDOW_LIMIT: i32 = 8192;

impl JumpWindow {
    /// 写进 `settings.ini` 的那一段文本（`宽x高`）。
    pub(crate) fn value(self) -> String {
        format!("{}x{}", self.width, self.height)
    }

    /// 解析 `settings.ini` 里的值。任何读不懂、越界、非正数的写法都回 `None`，
    /// 由调用方退回默认尺寸；这里不许 panic（`str::parse` 本身也不 panic）。
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let (head, tail) = value.split_once('x')?;
        // 第二段之后不许再有 `x`：`560x434x2` 属于坏值，不能只取前两段就当合法。
        if tail.contains('x') {
            return None;
        }
        let width = head.trim().parse::<i32>().ok()?;
        let height = tail.trim().parse::<i32>().ok()?;
        if width <= 0 || height <= 0 || width > JUMP_WINDOW_LIMIT || height > JUMP_WINDOW_LIMIT {
            return None;
        }
        Some(Self { width, height })
    }
}

/// 图片信息窗口「文件信息」分段的默认展开策略，落盘键 `info_file_default`。
///
/// 键名与枚举值写进 `settings.ini`，只能新增不能重命名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InfoFileDefault {
    /// 自动：拍摄信息为空或较少时默认展开文件信息，拍摄信息较长时默认收起。
    Auto,
    /// 始终默认收起文件信息。
    Collapsed,
    /// 始终默认展开文件信息。
    Expanded,
}

impl InfoFileDefault {
    pub(crate) const VALUES: [(InfoFileDefault, &'static str); 3] = [
        (InfoFileDefault::Auto, "auto"),
        (InfoFileDefault::Collapsed, "collapsed"),
        (InfoFileDefault::Expanded, "expanded"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(mode, _)| *mode == self)
            .map_or("auto", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(mode, _)| *mode)
    }
}

/// 大图缓存的自动清理策略，落盘键 `cache_expiry`。
///
/// 判定口径是**缓存目录自身的最后使用时间**（见 `src/large/cache.rs` 的 `purge_expired`），
/// 不是源图的修改时间：用户半年没看过这张图，缓存就该让位给还在看的那些。
///
/// 键名会写进用户的 settings.ini，只能新增不能重命名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheExpiry {
    /// 从不清理。缓存只受磁盘预算淘汰（`clean_for_build`），不因时间过期。
    Never,
    /// 超过给定天数未使用就清掉。
    Days(u32),
}

impl CacheExpiry {
    /// 产品提供的四档。`Days` 的档位数字同时就是落盘值，加档位只往这张表里加一行。
    pub(crate) const VALUES: [(CacheExpiry, &'static str); 4] = [
        (CacheExpiry::Never, "never"),
        (CacheExpiry::Days(30), "30d"),
        (CacheExpiry::Days(90), "90d"),
        (CacheExpiry::Days(180), "180d"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(expiry, _)| *expiry == self)
            // 不在表里的档位（例如将来某个只读来源给的 45 天）按默认的 90 天落盘，
            // 不写一个读不回来的值。
            .map_or("90d", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(expiry, _)| *expiry)
    }

    /// 折算成 `cache::purge_expired` 要的 `max_age`。`Never` → `None`，
    /// 那一档连缓存目录都不读，一次也不必要的 I/O 都不做。
    pub(crate) fn max_age(self) -> Option<std::time::Duration> {
        match self {
            CacheExpiry::Never => None,
            CacheExpiry::Days(days) => Some(std::time::Duration::from_secs(
                u64::from(days) * 24 * 60 * 60,
            )),
        }
    }
}

/// 大图缓存目录的合法上限档（GiB）。与 `PIXSTRIDE_TILE_CACHE_GIB` 的既有校验语义一致：
/// 1..=10，超过 2 GiB 的部分原本要负责人批准，现在由用户在设置页显式选择。
pub(crate) const LARGE_CACHE_GIB_RANGE: std::ops::RangeInclusive<u64> = 1..=10;

/// 大图缓存目录的默认上限（GiB）。保持与 `CacheBudget::default()` 的 2 GiB 一致：
/// 这一档不是新政策，只是把原来藏在代码里的默认值搬到用户看得见的地方。
pub(crate) const LARGE_CACHE_GIB_DEFAULT: u64 = 2;

/// 解析落盘键 `large_cache_dir` 的值。**坏值一律当「没设」**，回 `None`，
/// 由调用方退回默认目录（`%LOCALAPPDATA%\Pixstride\tiles-v1`）。
///
/// `settings.ini` 的既有读写规矩是「按第一个 `=` 切、两侧 `trim()`、反斜杠不转义」
/// （见 `decode`/`encode`），所以这里不另发明一套转义：Windows 路径里的 `\` 原样进出，
/// 含 `=` 的路径也不会被切坏（`split_once` 只切第一个）。
///
/// 认定为坏值的四种，每一种都有具体理由：
/// - 空串：等于没写。
/// - 含控制字符或 Windows 路径非法字符（`" < > | * ?`）：这种路径建不出目录，
///   留着只会在每次开大图时失败一次。
/// - 不是绝对路径：相对的缓存根会跟着进程的当前目录漂，同一份配置在不同启动方式下
///   指向不同地方，等于把缓存写到用户没同意的盘上。
/// - 带前后空白：`decode` 的 `trim()` 已经吃掉了两侧空白，能走到这里还带空白的
///   只可能是路径**内部**的怪写法；不过这一条其实由 `trim()` 保证不会发生，
///   真正的风险是「写出去带尾随空格、读回来被 trim 掉」——那种路径会被判成
///   另一个目录，所以这里显式拒绝含前后空白的原值，宁可当没设。
pub(crate) fn parse_large_cache_dir(value: &str) -> Option<PathBuf> {
    if value.is_empty() || value != value.trim() {
        return None;
    }
    // Windows 路径非法字符集：`" < > | * ?` 加上全部控制字符（含 NUL）。
    // `:` 与 `/` `\` 都合法，不能一并拒掉，否则「盘符 + 反斜杠 + 目录名」这种正常路径进不来。
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*' | '?'))
    {
        return None;
    }
    let path = PathBuf::from(value);
    // 必须能认出盘符或 UNC 前缀，也就是 `Path::is_absolute` 在 Windows 上的含义。
    path.is_absolute().then_some(path)
}

/// 到目录首尾时的做法，落盘键 `boundary`。三档都是"以后怎么办"，不改变这一次的按键契约：
/// 弹窗出现时 `F` 仍是回绕、`D` 仍是换夹、`Esc` 仍是留下。
///
/// 键名会写进用户的 settings.ini，改名等于丢配置，只能新增不能重命名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundaryMode {
    /// 每次都弹对话框问（默认）。
    Ask,
    /// 不再问，直接循环到另一端。
    Wrap,
    /// 不再问，停在首尾这张不动。
    Stay,
}

impl BoundaryMode {
    pub(crate) const VALUES: [(BoundaryMode, &'static str); 3] = [
        (BoundaryMode::Ask, "ask"),
        (BoundaryMode::Wrap, "wrap"),
        (BoundaryMode::Stay, "stay"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(mode, _)| *mode == self)
            .map_or("ask", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(mode, _)| *mode)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preference {
    RememberWindow,
    NativePixels,
    Nearest,
    ConfirmRecycle,
}

/// `Preferences` 的一个字段。设置窗口页脚那颗「恢复默认」按这一张表决定自己动哪些值。
///
/// 变体与结构体字段**一一对应**，`name()` 给的就是源码里那个字段名——用例
/// `every_preference_field_belongs_to_exactly_one_restore_scope` 拿源码里的
/// `struct Preferences` 定义当唯一真值比对这一列（写法照 `src/i18n.rs` 的
/// `every_variant_is_registered_in_all_keys`）。以后谁加了新字段而忘了登记进恢复范围，
/// 那条用例当场红，不会像「静默漏一项」那样等到用户发现恢复完还剩个改不掉的值。
///
/// 这里记的是**字段名**，不是 `settings.ini` 的键名：`nearest` 落盘成 `nearest_sampling`、
/// `startup_view` 落盘成 `startup_native_pixels`。键名一个字不改（见本文件顶部注释：
/// 键名会写进用户的 settings.ini，改名等于丢配置）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrefField {
    Language,
    RememberWindow,
    Nearest,
    StartupView,
    ConfirmRecycle,
    Boundary,
    InfoFileDefault,
    /// 跳转框记住的尺寸（落盘键 `jump_window`）。它没有设置界面行，但「恢复默认」必须把它
    /// 一起清掉——否则用户把窗口拖到屏幕外之后，恢复默认也救不回来。
    JumpWindow,
    /// 大图缓存根目录（落盘键 `large_cache_dir`）。
    LargeCacheDir,
    /// 大图缓存磁盘上限（落盘键 `large_cache_gib`）。
    LargeCacheGib,
    /// 大图缓存自动清理档位（落盘键 `cache_expiry`）。
    CacheExpiry,
    /// 首次打开超限大图是否先问（落盘键 `ask_before_large_cache`）。恢复它等于把
    /// 「以后不再询问」撤销回「再问一次」——用户当初勾掉它往往是因为不懂，
    /// 留一条能反悔的路比让他去手改配置文件好。
    AskBeforeLargeCache,
    /// 没有恢复范围的字段：`sort` 不在设置窗口上（改它走菜单与键位），恢复它等于趁用户不看
    /// 时改掉他正在用的浏览顺序。保留变体让「字段表」与「范围表」的差集可由单测穷举断言。
    #[allow(dead_code)]
    Sort,
}

impl PrefField {
    /// 源码里的字段名。顺序与 `struct Preferences` 的声明顺序一致（`ALL` 也按它排）。
    #[cfg(test)]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            PrefField::RememberWindow => "remember_window",
            PrefField::StartupView => "startup_view",
            PrefField::Nearest => "nearest",
            PrefField::ConfirmRecycle => "confirm_recycle",
            PrefField::Sort => "sort",
            PrefField::Language => "language",
            PrefField::Boundary => "boundary",
            PrefField::InfoFileDefault => "info_file_default",
            PrefField::JumpWindow => "jump_window",
            PrefField::LargeCacheDir => "large_cache_dir",
            PrefField::LargeCacheGib => "large_cache_gib",
            PrefField::CacheExpiry => "cache_expiry",
            PrefField::AskBeforeLargeCache => "ask_before_large_cache",
        }
    }

    /// 把 `from` 里的这一个字段抄进 `target`。
    fn copy(self, target: &mut Preferences, from: &Preferences) {
        match self {
            PrefField::RememberWindow => target.remember_window = from.remember_window,
            PrefField::StartupView => target.startup_view = from.startup_view,
            PrefField::Nearest => target.nearest = from.nearest,
            PrefField::ConfirmRecycle => target.confirm_recycle = from.confirm_recycle,
            PrefField::Sort => target.sort = from.sort,
            PrefField::Language => target.language = from.language,
            PrefField::Boundary => target.boundary = from.boundary,
            PrefField::InfoFileDefault => target.info_file_default = from.info_file_default,
            PrefField::JumpWindow => target.jump_window = from.jump_window,
            // 路径拥有堆字节，只能 clone；`Preferences` 不再是 `Copy` 也是这个原因。
            PrefField::LargeCacheDir => target.large_cache_dir = from.large_cache_dir.clone(),
            PrefField::LargeCacheGib => target.large_cache_gib = from.large_cache_gib,
            PrefField::CacheExpiry => target.cache_expiry = from.cache_expiry,
            PrefField::AskBeforeLargeCache => {
                target.ask_before_large_cache = from.ask_before_large_cache
            }
        }
    }

    /// 这一个字段在两份偏好里是否同值。
    #[cfg(test)]
    fn same_as(self, left: &Preferences, right: &Preferences) -> bool {
        match self {
            PrefField::RememberWindow => left.remember_window == right.remember_window,
            PrefField::StartupView => left.startup_view == right.startup_view,
            PrefField::Nearest => left.nearest == right.nearest,
            PrefField::ConfirmRecycle => left.confirm_recycle == right.confirm_recycle,
            PrefField::Sort => left.sort == right.sort,
            PrefField::Language => left.language == right.language,
            PrefField::Boundary => left.boundary == right.boundary,
            PrefField::InfoFileDefault => left.info_file_default == right.info_file_default,
            PrefField::JumpWindow => left.jump_window == right.jump_window,
            PrefField::LargeCacheDir => left.large_cache_dir == right.large_cache_dir,
            PrefField::LargeCacheGib => left.large_cache_gib == right.large_cache_gib,
            PrefField::CacheExpiry => left.cache_expiry == right.cache_expiry,
            PrefField::AskBeforeLargeCache => {
                left.ask_before_large_cache == right.ask_before_large_cache
            }
        }
    }

    /// 全部字段。加了变体没加到这里，源码比对那条用例立刻红。
    #[cfg(test)]
    pub(crate) const ALL: [PrefField; 13] = [
        PrefField::RememberWindow,
        PrefField::StartupView,
        PrefField::Nearest,
        PrefField::ConfirmRecycle,
        PrefField::Sort,
        PrefField::Language,
        PrefField::Boundary,
        PrefField::InfoFileDefault,
        PrefField::JumpWindow,
        PrefField::LargeCacheDir,
        PrefField::LargeCacheGib,
        PrefField::CacheExpiry,
        PrefField::AskBeforeLargeCache,
    ];
}

/// 页脚「恢复默认」的恢复范围，一页一个：按的是哪一页的按钮，就只恢复哪一页的键。
/// 「默认应用」与「关于」两页没有可恢复的持久偏好键，因此不设恢复范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreScope {
    General,
    /// 「大图缓存」页：四个键全在这一页上显示，恢复按钮也在这一页的页脚。
    /// 不并进 `General`——那样「常规」页的确认框会列出四个该页根本看不见的项，
    /// 用户点下去等于在没看见的情况下改掉了另一页的配置。
    LargeCache,
}

const GENERAL_FIELDS: [PrefField; 8] = [
    PrefField::Language,
    PrefField::RememberWindow,
    PrefField::StartupView,
    PrefField::Nearest,
    PrefField::ConfirmRecycle,
    PrefField::Boundary,
    PrefField::InfoFileDefault,
    PrefField::JumpWindow,
];

const LARGE_CACHE_FIELDS: [PrefField; 4] = [
    PrefField::LargeCacheDir,
    PrefField::LargeCacheGib,
    PrefField::CacheExpiry,
    PrefField::AskBeforeLargeCache,
];

impl RestoreScope {
    pub(crate) fn fields(self) -> &'static [PrefField] {
        match self {
            RestoreScope::General => &GENERAL_FIELDS,
            RestoreScope::LargeCache => &LARGE_CACHE_FIELDS,
        }
    }

    fn apply(self, target: &mut Preferences, from: &Preferences) {
        for field in self.fields() {
            field.copy(target, from);
        }
    }

    #[cfg(test)]
    pub(crate) const ALL: [RestoreScope; 2] = [RestoreScope::General, RestoreScope::LargeCache];
}

/// 不属于任何恢复范围的字段。**加字段时要往这里或某个范围里登记一条**，
/// 否则 `every_preference_field_belongs_to_exactly_one_restore_scope` 红。
///
/// `sort` 是唯一的例外：它是文件列表的排序状态，不在设置窗口的任何一页上（改它走菜单与键位），
/// 恢复它等于趁用户不看的时候改掉他正在用的浏览顺序，而且 `SettingsOutcome` 也没有通知
/// 列表重排的那条通路。落盘键仍在，只是不由「恢复默认」这颗按钮负责。
#[cfg(test)]
const NOT_RESTORED: [PrefField; 1] = [PrefField::Sort];

impl Default for Preferences {
    fn default() -> Self {
        Self {
            remember_window: true,
            startup_view: ViewMode::Fit,
            nearest: false,
            confirm_recycle: false,
            sort: SortOrder::default(),
            language: LanguageChoice::System,
            boundary: BoundaryMode::Ask,
            info_file_default: InfoFileDefault::Auto,
            jump_window: None,
            large_cache_dir: None,
            large_cache_gib: LARGE_CACHE_GIB_DEFAULT,
            cache_expiry: CacheExpiry::Days(90),
            ask_before_large_cache: true,
        }
    }
}

pub(crate) fn user_state_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Pixstride"))
}

/// `settings.ini` 的完整路径，字符串形式。设置窗口「常规 → 配置文件存储位置」那一格显示它，
/// 并按「打开所在文件夹」跳到它的父目录。取不到目录就回 `None`——界面上宁可空着也不编一个路径。
pub(crate) fn settings_path() -> Option<String> {
    user_state_dir().map(|dir| dir.join("settings.ini").display().to_string())
}

impl Preferences {
    pub(crate) fn load() -> Self {
        user_state_dir()
            .and_then(|dir| fs::read_to_string(dir.join("settings.ini")).ok())
            .map_or_else(Self::default, |text| Self::decode(&text))
    }

    pub(crate) fn toggle(&mut self, preference: Preference) -> Result<()> {
        let Some(dir) = user_state_dir() else {
            if cfg!(test) {
                self.set(preference, !self.enabled(preference));
                return Ok(());
            }
            anyhow::bail!(
                "{}",
                localized(
                    "无法定位当前用户的 Pixstride 设置目录",
                    "Could not locate the Pixstride settings folder for the current user"
                )
            );
        };
        let enabled = !self.enabled(preference);
        Self::save_change(&dir, |next| next.set(preference, enabled))?;
        self.set(preference, enabled);
        Ok(())
    }

    pub(crate) fn set_sort(&mut self, sort: SortOrder) -> Result<()> {
        if let Some(dir) = user_state_dir() {
            Self::save_change(&dir, |next| next.sort = sort)?;
        }
        self.sort = sort;
        Ok(())
    }

    /// 语言改动立即写盘，不等关闭设置窗口。
    pub(crate) fn set_language(&mut self, language: LanguageChoice) -> Result<()> {
        if language != self.language {
            if let Some(dir) = user_state_dir() {
                Self::save_change(&dir, |next| next.language = language)?;
            }
            self.language = language;
        }
        Ok(())
    }

    /// 首尾做法在边界对话框里改单选组就立即落盘，不等对话框关闭：用户在弹窗上点完就关掉程序，
    /// 这一档也该留下。写盘走 `save_change` 的读—改—写，不会把别的代理刚写的键冲掉。
    pub(crate) fn set_boundary_mode(&mut self, mode: BoundaryMode) -> Result<()> {
        if mode != self.boundary {
            if let Some(dir) = user_state_dir() {
                Self::save_change(&dir, |next| next.boundary = mode)?;
            }
            self.boundary = mode;
        }
        Ok(())
    }

    /// 图片信息「文件信息」分段默认展开逻辑立即落盘。
    pub(crate) fn set_info_file_default(&mut self, mode: InfoFileDefault) -> Result<()> {
        if mode != self.info_file_default {
            if let Some(dir) = user_state_dir() {
                Self::save_change(&dir, |next| next.info_file_default = mode)?;
            }
            self.info_file_default = mode;
        }
        Ok(())
    }

    /// 只把 `jump_window` 这一个键写进 `settings.ini`（读—改—写），不需要调用方手上有 `Preferences`。
    ///
    /// 跳转对话框在**拖拽结束**那一刻（`WM_EXITSIZEMOVE`）用它落盘：消息处理里拿不到应用状态，
    /// 而尺寸要在这一次拖动结束时就留下，不能等对话框关掉。内存里那份由 `choose_jump` 在
    /// 对话框返回后同步（见 `window::choice::State::saved_size`），两条路都只在值真的变了时才写，
    /// 避免每挪一像素就刷一遍配置文件。写失败把错误交回调用方，不静默吞掉。
    pub(crate) fn store_jump_window(size: JumpWindow) -> Result<()> {
        if let Some(dir) = user_state_dir() {
            Self::save_change(&dir, |next| next.jump_window = Some(size))?;
        }
        Ok(())
    }

    /// 大图缓存根目录立即落盘。`None` 表示「回到默认目录」，此时整行从 settings.ini 消失，
    /// 默认目录继续跟着 `%LOCALAPPDATA%` 走，不会被钉死在某个旧路径上。
    pub(crate) fn set_large_cache_dir(&mut self, dir: Option<PathBuf>) -> Result<()> {
        if self.large_cache_dir != dir {
            if let Some(state) = user_state_dir() {
                Self::save_change(&state, |next| next.large_cache_dir = dir.clone())?;
            }
            self.large_cache_dir = dir;
        }
        Ok(())
    }

    /// 大图缓存磁盘上限（GiB）立即落盘。**越界值直接拒绝并报错**，不静默夹到边界：
    /// 界面上的下拉只给 2/4/8/10 四档，能走到越界的只有代码写错或配置被改坏，
    /// 夹一下就把这个 bug 藏起来了。
    pub(crate) fn set_large_cache_gib(&mut self, gib: u64) -> Result<()> {
        anyhow::ensure!(
            LARGE_CACHE_GIB_RANGE.contains(&gib),
            "{}",
            localized(
                "大图缓存上限必须在 1–10 GiB 之间",
                "The large-image cache limit must be between 1 and 10 GiB"
            )
        );
        if self.large_cache_gib != gib {
            if let Some(state) = user_state_dir() {
                Self::save_change(&state, |next| next.large_cache_gib = gib)?;
            }
            self.large_cache_gib = gib;
        }
        Ok(())
    }

    /// 自动清理档位立即落盘。
    pub(crate) fn set_cache_expiry(&mut self, expiry: CacheExpiry) -> Result<()> {
        if self.cache_expiry != expiry {
            if let Some(state) = user_state_dir() {
                Self::save_change(&state, |next| next.cache_expiry = expiry)?;
            }
            self.cache_expiry = expiry;
        }
        Ok(())
    }

    /// 「首次打开超限大图先问一次」的开关立即落盘。
    ///
    /// 把它设成 `false` 的唯一生产路径是决策对话框里那颗「以后不再询问」勾选框
    /// （`src/app.rs` 的 `ask_about_over_budget`）；「按推荐建立」只抬本次任务的预算，
    /// 不顺手关掉这个开关。反悔的路在设置窗「大图缓存」页的同名复选行。
    pub(crate) fn set_ask_before_large_cache(&mut self, ask: bool) -> Result<()> {
        if self.ask_before_large_cache != ask {
            if let Some(state) = user_state_dir() {
                Self::save_change(&state, |next| next.ask_before_large_cache = ask)?;
            }
            self.ask_before_large_cache = ask;
        }
        Ok(())
    }

    /// 恢复某一页负责的几项到默认值：走既有的 `save_change` 读—改—写，**一次落盘**
    /// （不是逐字段各写一遍——三次写之间任何一次失败都会留下半套值），落盘成功后才改内存。
    /// 写盘失败时内存值保持不变并把错误交回调用侧：界面按内存值回读，用户看到的仍是旧值，
    /// 不会出现「看着已经恢复了、盘上还是老配置」。
    ///
    /// 改的只有本范围名单里那些字段的**值**：`encode`/`decode` 的键名一个字不动
    /// （键名会写进用户的 settings.ini，改名等于丢配置）。范围外的键由读—改—写里的
    /// 「读」原样带回，因此恢复这一页不会把另一页冲掉。
    pub(crate) fn restore(&mut self, scope: RestoreScope) -> Result<()> {
        let defaults = Self::default();
        if let Some(dir) = user_state_dir() {
            Self::save_change(&dir, |stored| scope.apply(stored, &defaults))?;
        }
        scope.apply(self, &defaults);
        Ok(())
    }

    fn save_change(dir: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        fs::create_dir_all(dir).with_context(|| {
            localized(
                "无法创建 Pixstride 设置目录",
                "Could not create the Pixstride settings folder",
            )
        })?;
        // 文件锁串行化同一目录的读改写；锁本身不随设置文件的原子替换而变化。
        let _lock = SettingsLock::acquire(dir)?;
        let path = dir.join("settings.ini");
        let mut next = match fs::read_to_string(&path) {
            Ok(text) => Self::decode(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                return Err(error).with_context(|| {
                    localized(
                        "无法读取 Pixstride 设置",
                        "Could not read Pixstride settings",
                    )
                });
            }
        };
        change(&mut next);
        let temporary = dir.join("settings.tmp");
        let saved =
            fs::write(&temporary, next.encode()).and_then(|()| fs::rename(&temporary, &path));
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved.with_context(|| {
            localized(
                "无法保存 Pixstride 设置",
                "Could not save Pixstride settings",
            )
        })?;
        Ok(())
    }

    pub(crate) fn enabled(&self, preference: Preference) -> bool {
        match preference {
            Preference::RememberWindow => self.remember_window,
            Preference::NativePixels => self.startup_view == ViewMode::NativePixels,
            Preference::Nearest => self.nearest,
            Preference::ConfirmRecycle => self.confirm_recycle,
        }
    }

    fn set(&mut self, preference: Preference, enabled: bool) {
        match preference {
            Preference::RememberWindow => self.remember_window = enabled,
            Preference::NativePixels => {
                self.startup_view = if enabled {
                    ViewMode::NativePixels
                } else {
                    ViewMode::Fit
                };
            }
            Preference::Nearest => self.nearest = enabled,
            Preference::ConfirmRecycle => self.confirm_recycle = enabled,
        }
    }

    fn decode(text: &str) -> Self {
        let mut preferences = Self::default();
        // 只剥掉文本开头的**一个** U+FEFF。记事本另存 UTF-8、Windows PowerShell 5.1 的
        // `Set-Content -Encoding UTF8` 都会在文件首写入 BOM，而 `str::trim` 不把 U+FEFF 算作
        // 空白（Unicode 已把它从 White_Space 里移除），于是第一行的键名会变成 `"\u{FEFF}sort"`，
        // 匹配不上任何已知键——用户的配置看起来「莫名少了一行」。
        // 第二个及之后的 FEFF 一律不动：那是用户数据（例如路径值里出现的字符），不是编码标记。
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            match (key, value) {
                ("sort", "name") => preferences.sort.key = SortKey::Name,
                ("sort", "modified") => preferences.sort.key = SortKey::Modified,
                ("sort", "size") => preferences.sort.key = SortKey::Size,
                ("sort", "extension") => preferences.sort.key = SortKey::Extension,
                ("sort_reverse", "true") => preferences.sort.reverse = true,
                ("sort_reverse", "false") => preferences.sort.reverse = false,
                // 历史配置文件中的 theme 键已退役，静默忽略且不影响其余配置项。
                ("language", value) => {
                    preferences.language =
                        LanguageChoice::from_key(value).unwrap_or(LanguageChoice::System);
                }
                ("boundary", value) => {
                    preferences.boundary =
                        BoundaryMode::from_key(value).unwrap_or(BoundaryMode::Ask);
                }
                ("info_file_default", value) => {
                    preferences.info_file_default =
                        InfoFileDefault::from_key(value).unwrap_or(InfoFileDefault::Auto);
                }
                // 读不懂的 jump_window（缺字段、非数字、负数、越界）当「没记住」，回默认尺寸。
                ("jump_window", value) => preferences.jump_window = JumpWindow::parse(value),
                // 坏路径一律当「没设」，退回默认目录。判定理由见 parse_large_cache_dir：
                // 一条建不出目录的相对路径留着，只会在每次开大图时失败一次。
                ("large_cache_dir", value) => {
                    preferences.large_cache_dir = parse_large_cache_dir(value)
                }
                // 非数字或超出 1..=10 都保持默认 2 GiB。上限语义与 PIXSTRIDE_TILE_CACHE_GIB 一致：
                // 手改配置文件写个 9999 不该让缓存把盘吃满。
                ("large_cache_gib", value) => {
                    if let Ok(gib) = value.parse::<u64>()
                        && LARGE_CACHE_GIB_RANGE.contains(&gib)
                    {
                        preferences.large_cache_gib = gib;
                    }
                }
                ("cache_expiry", value) => {
                    preferences.cache_expiry =
                        CacheExpiry::from_key(value).unwrap_or(CacheExpiry::Days(90));
                }
                ("ask_before_large_cache", "true") => preferences.ask_before_large_cache = true,
                ("ask_before_large_cache", "false") => preferences.ask_before_large_cache = false,
                _ => {}
            }
            let Some((preference, _)) = KEYS.iter().find(|(_, name)| *name == key.trim()) else {
                continue;
            };
            match value.trim() {
                "true" => preferences.set(*preference, true),
                "false" => preferences.set(*preference, false),
                _ => {}
            }
        }
        preferences
    }

    /// 键名与顺序都是用户的既有配置格式，**不许改名**（见本文件顶部注释）。
    /// `pub(crate)` 只为一件事：让设置窗口的用例能直接比对「将要写进 settings.ini 的那份字节」，
    /// 从而断言「答否时一份都没变」。生产调用点仍然只有 `save_change`。
    pub(crate) fn encode(&self) -> String {
        let sort = match self.sort.key {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Size => "size",
            SortKey::Extension => "extension",
        };
        let mut output = format!(
            "sort={sort}\nsort_reverse={}\nlanguage={}\nboundary={}\ninfo_file_default={}\n\
             large_cache_gib={}\ncache_expiry={}\nask_before_large_cache={}\n",
            self.sort.reverse,
            self.language.key(),
            self.boundary.key(),
            self.info_file_default.key(),
            self.large_cache_gib,
            self.cache_expiry.key(),
            self.ask_before_large_cache
        );
        // 没记住尺寸时整行不写（老配置文件本来就没有这一行），记住了才写 `宽x高`。
        if let Some(size) = self.jump_window {
            use std::fmt::Write;
            let _ = writeln!(output, "jump_window={}", size.value());
        }
        // 缓存目录同理：用户没显式选过就不写这一行，让默认目录随 `%LOCALAPPDATA%` 走。
        // 路径按 settings.ini 的既有规矩原样写出，反斜杠不转义（`decode` 也只按第一个 `=` 切）。
        if let Some(dir) = &self.large_cache_dir {
            use std::fmt::Write;
            let _ = writeln!(output, "large_cache_dir={}", dir.display());
        }
        for (preference, key) in KEYS {
            use std::fmt::Write;
            let _ = writeln!(output, "{key}={}", self.enabled(*preference));
        }
        output
    }
}

fn localized(zh: &'static str, en: &'static str) -> &'static str {
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        en
    } else {
        zh
    }
}

/// 锁定单独文件的首字节，直到设置保存结束。
pub(crate) struct SettingsLock(File);

impl SettingsLock {
    pub(crate) fn acquire(dir: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("settings.lock"))
            .with_context(|| {
                localized(
                    "无法打开 Pixstride 设置锁",
                    "Could not open the Pixstride settings lock",
                )
            })?;
        let mut offset = OVERLAPPED::default();
        // SAFETY: file 保持同步句柄有效；offset 指向调用期间可写的结构，范围为 [0, 1)。
        unsafe {
            LockFileEx(
                HANDLE(file.as_raw_handle()),
                LOCKFILE_EXCLUSIVE_LOCK,
                None,
                1,
                0,
                &mut offset,
            )
        }
        .with_context(|| {
            localized(
                "无法锁定 Pixstride 设置",
                "Could not lock Pixstride settings",
            )
        })?;
        Ok(Self(file))
    }
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        let mut offset = OVERLAPPED::default();
        // SAFETY: self.0 仍持有同一文件句柄，只解锁 acquire 锁定的字节。
        let _ = unsafe { UnlockFileEx(HANDLE(self.0.as_raw_handle()), None, 1, 0, &mut offset) };
    }
}

const KEYS: &[(Preference, &str)] = &[
    (Preference::RememberWindow, "remember_window"),
    (Preference::NativePixels, "startup_native_pixels"),
    (Preference::Nearest, "nearest_sampling"),
    (Preference::ConfirmRecycle, "confirm_recycle"),
];

/// 1.0 验收补充用例：外部编辑器写过的 settings.ini（升级与损坏输入）。
#[cfg(test)]
#[path = "settings_upgrade_tests.rs"]
mod upgrade_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_saved_preferences_round_trip() {
        let mut preferences = Preferences::default();
        assert!(preferences.remember_window);
        assert_eq!(preferences.startup_view, ViewMode::Fit);
        assert!(!preferences.nearest);
        assert!(!preferences.confirm_recycle);
        for (preference, _) in KEYS {
            preferences.set(*preference, !preferences.enabled(*preference));
        }
        assert_eq!(Preferences::decode(&preferences.encode()), preferences);
        assert_eq!(
            Preferences::decode("nearest_sampling=broken\nremember_window=false\nunknown=true"),
            Preferences {
                remember_window: false,
                ..Preferences::default()
            },
        );
    }

    #[test]
    fn language_round_trips_through_the_file() {
        for choice in [
            LanguageChoice::System,
            LanguageChoice::ZhCn,
            LanguageChoice::En,
        ] {
            let preferences = Preferences {
                language: choice,
                ..Preferences::default()
            };
            assert_eq!(Preferences::decode(&preferences.encode()).language, choice);
        }
    }

    /// 历史 settings.ini 不含 language/boundary，或带有已退役的 theme=dark 时，仍须无损读取其余键。
    #[test]
    fn legacy_settings_files_load_without_losing_preferences() {
        let legacy = "sort=modified\nsort_reverse=true\nremember_window=false\n\
                      startup_native_pixels=true\nnearest_sampling=true\nconfirm_recycle=true\n";
        let preferences = Preferences::decode(legacy);
        assert_eq!(preferences.sort.key, SortKey::Modified);
        assert!(preferences.sort.reverse);
        assert!(!preferences.remember_window);
        assert_eq!(preferences.startup_view, ViewMode::NativePixels);
        assert!(preferences.nearest);
        assert!(preferences.confirm_recycle);
        assert_eq!(preferences.language, LanguageChoice::System);
        assert_eq!(preferences.boundary, BoundaryMode::Ask);
    }

    /// 首尾做法三档都要能落盘再读回来，且默认是「每次都问」。
    #[test]
    fn boundary_modes_round_trip_and_default_to_asking() {
        assert_eq!(Preferences::default().boundary, BoundaryMode::Ask);
        for (mode, key) in BoundaryMode::VALUES {
            let preferences = Preferences {
                boundary: mode,
                ..Preferences::default()
            };
            assert_eq!(
                Preferences::decode(&preferences.encode()).boundary,
                mode,
                "{mode:?} 落盘后再读回来变了，键名可能不一致"
            );
            assert_eq!(BoundaryMode::from_key(key), Some(mode));
        }
        let broken = Preferences::decode("boundary=loop\n");
        assert_eq!(broken.boundary, BoundaryMode::Ask);
        assert_eq!(Preferences::decode("boundary=").boundary, BoundaryMode::Ask);
        assert_eq!(BoundaryMode::from_key("WRAP"), None);
    }

    /// 带旧 theme=dark 且缺少 boundary 的老配置必须静默跳过 theme，保留其余键并让 boundary 回默认。
    #[test]
    fn settings_with_retired_theme_key_still_load() {
        let legacy = "sort=name\nsort_reverse=false\ntheme=dark\nlanguage=en\n\
                      remember_window=true\nstartup_native_pixels=false\n\
                      nearest_sampling=true\nconfirm_recycle=false\n";
        let preferences = Preferences::decode(legacy);
        assert_eq!(preferences.boundary, BoundaryMode::Ask);
        assert_eq!(preferences.language, LanguageChoice::En);
        assert!(preferences.nearest);
        assert!(!preferences.encode().contains("theme="));
    }

    /// 取一段 `{` 之后到第一个独占一行的 `}` 之前的文本（同 `src/i18n.rs` 的那条助手）。
    fn source_section<'a>(source: &'a str, marker: &str) -> Option<&'a str> {
        let (_, rest) = source.split_once(marker)?;
        let (body, _) = rest.split_once("\n}")?;
        Some(body)
    }

    /// 从源码里读出 `struct Preferences` 的字段名——恢复范围表的唯一真值。
    /// 标记串用 `concat!` 拆开写：否则这段字面量会出现在本文件里，`include_str!` 读回来的
    /// 第一处匹配就成了测试自己，比对到的是测试代码而不是定义（同 `i18n.rs` 的处理）。
    fn preference_fields_from_source() -> Vec<String> {
        let source = include_str!("settings.rs");
        let body = source_section(source, concat!("pub(crate) struct Preference", "s {"))
            .expect("找不到 struct Preferences 的定义，改动声明写法后请同步这里");
        body.lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//"))
            .filter_map(|line| line.split_once(':'))
            .filter(|(_, tail)| tail.ends_with(','))
            .map(|(head, _)| {
                head.trim()
                    .rsplit(char::is_whitespace)
                    .next()
                    .unwrap_or("")
                    .to_owned()
            })
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// 闸：`Preferences` 的每一个字段要么被恰好一个恢复范围认领，要么写进 `NOT_RESTORED`
    /// 并说明理由。字段清单不是手抄的——它从 `src/settings.rs` 源码里读出来比对
    /// （照 `i18n.rs::every_variant_is_registered_in_all_keys` 的写法），所以
    /// 「以后加了新字段忘了登记进恢复范围」这条路会直接红，而不是悄悄恢复不干净。
    #[test]
    fn every_preference_field_belongs_to_exactly_one_restore_scope() {
        let from_source = preference_fields_from_source();
        let catalogued: Vec<&str> = PrefField::ALL.iter().map(|field| field.name()).collect();
        let mut declared: Vec<&str> = from_source.iter().map(String::as_str).collect();
        declared.sort_unstable();
        let mut listed = catalogued;
        listed.sort_unstable();
        assert_eq!(
            listed, declared,
            "恢复范围登记的字段清单与源码里的 `struct Preferences` 不一致：\
             源码 {from_source:?}，名单 {listed:?}——加了字段就同步加 PrefField 变体与 name()"
        );

        // 三个范围两两不重叠，且并集 == 名单 − 不恢复清单（正好覆盖）。
        let mut covered: Vec<&str> = Vec::new();
        for scope in RestoreScope::ALL {
            for field in scope.fields() {
                assert!(
                    !covered.contains(&field.name()),
                    "{} 同时被登记进两个恢复范围：一颗按钮不该和另一页抢同一个字段",
                    field.name()
                );
                assert!(
                    !NOT_RESTORED.contains(field),
                    "{} 既在不恢复清单里，又被 {:?} 认领",
                    field.name(),
                    scope
                );
                covered.push(field.name());
            }
            assert!(
                !scope.fields().is_empty(),
                "{scope:?} 一个字段都不负责，那一页的恢复按钮就是颗假按钮"
            );
        }
        let expected: Vec<&str> = PrefField::ALL
            .iter()
            .map(|field| (field, field.name()))
            .filter(|(field, _)| !NOT_RESTORED.contains(field))
            .map(|(_, name)| name)
            .collect();
        let mut got = covered;
        let mut want = expected;
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(
            got, want,
            "三个恢复范围的并集不等于「可恢复字段表」——漏掉的字段恢复不到，多出来的字段没人负责"
        );
    }

    /// 三个范围各自先改脏再恢复：落盘再读回来等于默认值，**且别的范围的键没被冲掉**。
    /// 后半句是这条用例的主要牙齿——`save_change` 的读—改—写只要漏了「读」（有人图省事
    /// 写成一整份 `Preferences::default()` 盖回去），另一页的配置就没了，而只看本范围的
    /// 断言完全发现不了。
    ///
    /// 「落盘」走 `encode`/`decode` 这一对：单测里 `user_state_dir()` 恒为 `None`
    /// （`settings.rs` 里那条刻意如此，免得用例写进真用户的 settings.ini），
    /// 所以这里喂给 `scope.apply` 的是 `save_change` 在「改」这一步手上拿着的那同一份东西——
    /// 从盘上文本 decode 出来的 `Preferences`——而不是另算一遍。
    #[test]
    fn restore_scope_round_trips_through_the_file() {
        let defaults = Preferences::default();
        let dirtied = Preferences {
            remember_window: false,
            startup_view: ViewMode::NativePixels,
            nearest: true,
            confirm_recycle: true,
            sort: SortOrder {
                key: SortKey::Modified,
                reverse: true,
            },
            language: LanguageChoice::ZhCn,
            boundary: BoundaryMode::Wrap,
            info_file_default: InfoFileDefault::Expanded,
            jump_window: Some(JumpWindow {
                width: 604,
                height: 458,
            }),
            large_cache_dir: Some(PathBuf::from(concat!("E:", r"\pixstride-tiles"))),
            large_cache_gib: 8,
            cache_expiry: CacheExpiry::Days(30),
            ask_before_large_cache: false,
        };
        // 替身值必须每一项都真的与默认不同，否则下面的断言是空过。
        for field in PrefField::ALL {
            assert!(
                !field.same_as(&dirtied, &defaults),
                "{} 的「脏值」等于默认值，这条用例在它身上没有牙",
                field.name()
            );
        }
        for scope in RestoreScope::ALL {
            let mut stored = Preferences::decode(&dirtied.encode());
            scope.apply(&mut stored, &defaults);
            let on_disk = Preferences::decode(&stored.encode());
            for field in scope.fields() {
                assert!(
                    field.same_as(&on_disk, &defaults),
                    "{scope:?} 恢复之后 {} 没回到默认值",
                    field.name()
                );
            }
            for field in PrefField::ALL {
                if scope.fields().contains(&field) {
                    continue;
                }
                assert!(
                    field.same_as(&on_disk, &dirtied),
                    "{scope:?} 的恢复把不归它管的 {} 一起冲掉了（读—改—写漏了「读」）",
                    field.name()
                );
            }

            // 生产入口 `restore()`：没有可写目录时只动内存，动的也只有本范围。
            // clone 而不是 move：`Preferences` 不再是 `Copy`，而下一轮循环还要用同一份脏值。
            let mut live = dirtied.clone();
            live.restore(scope).expect("恢复默认不该失败");
            for field in scope.fields() {
                assert!(
                    field.same_as(&live, &defaults),
                    "{scope:?}：restore() 之后内存里的 {} 没回到默认值",
                    field.name()
                );
            }
            for field in PrefField::ALL {
                if !scope.fields().contains(&field) {
                    assert!(
                        field.same_as(&live, &dirtied),
                        "{scope:?}：restore() 把不归它管的 {} 一起改了",
                        field.name()
                    );
                }
            }
        }
    }

    /// 大图缓存的四个键都要能落盘再读回来，一个字不差；默认值也必须是指定的那四个。
    #[test]
    fn large_cache_preferences_round_trip_through_the_file() {
        let defaults = Preferences::default();
        assert_eq!(defaults.large_cache_dir, None);
        assert_eq!(defaults.large_cache_gib, LARGE_CACHE_GIB_DEFAULT);
        assert_eq!(defaults.large_cache_gib, 2);
        assert_eq!(defaults.cache_expiry, CacheExpiry::Days(90));
        assert!(defaults.ask_before_large_cache);

        for gib in LARGE_CACHE_GIB_RANGE {
            for (expiry, key) in CacheExpiry::VALUES {
                for dir in [
                    None,
                    Some(PathBuf::from(concat!("E:", r"\pixstride-tiles"))),
                    // 含空格、含反斜杠、含尾随反斜杠、UNC：都是 Windows 上的合法路径。
                    Some(PathBuf::from(concat!("D:", r"\My Cache\tiles-v1"))),
                    Some(PathBuf::from(concat!("C:", r"\cache\"))),
                    Some(PathBuf::from(r"\\nas\pixstride\tiles")),
                    // 含 `=` 的路径：settings.ini 只按**第一个** `=` 切，值里的 `=` 不该被切坏。
                    Some(PathBuf::from(concat!("E:", r"\cache=fast\tiles"))),
                ] {
                    let preferences = Preferences {
                        large_cache_dir: dir.clone(),
                        large_cache_gib: gib,
                        cache_expiry: expiry,
                        ask_before_large_cache: false,
                        ..Preferences::default()
                    };
                    let encoded = preferences.encode();
                    let decoded = Preferences::decode(&encoded);
                    assert_eq!(
                        decoded.large_cache_dir, dir,
                        "gib={gib} expiry={key} 路径没读回来：{encoded}"
                    );
                    assert_eq!(decoded.large_cache_gib, gib, "上限没读回来：{encoded}");
                    assert_eq!(decoded.cache_expiry, expiry, "清理档位没读回来：{encoded}");
                    assert!(
                        !decoded.ask_before_large_cache,
                        "询问开关没读回来：{encoded}"
                    );
                    assert_eq!(CacheExpiry::from_key(key), Some(expiry));
                }
            }
        }
    }

    /// 没显式选过缓存目录时整行不写，默认目录才能继续跟着 `%LOCALAPPDATA%` 走；
    /// 一旦写死，用户换了 Windows 账户或挪了 LOCALAPPDATA，缓存就指向一个不存在的地方。
    #[test]
    fn large_cache_dir_writes_no_line_until_the_user_chooses_one() {
        assert!(
            !Preferences::default().encode().contains("large_cache_dir"),
            "默认状态不该往 settings.ini 写这一行：{:?}",
            Preferences::default().encode()
        );
        // 其余三个键有具体默认值，必须写出来，用户才看得见当前生效的是什么。
        let encoded = Preferences::default().encode();
        assert!(encoded.contains("large_cache_gib=2\n"), "{encoded}");
        assert!(encoded.contains("cache_expiry=90d\n"), "{encoded}");
        assert!(
            encoded.contains("ask_before_large_cache=true\n"),
            "{encoded}"
        );
    }

    /// 坏路径一律当「没设」。每一条都要退回默认目录，而且不能把别的键一起带崩。
    #[test]
    fn broken_large_cache_dir_values_fall_back_to_unset() {
        for broken in [
            "",                                   // 空值
            "   ",                                // 只有空白（decode 已 trim 成空）
            "relative\\cache",                    // 相对路径：会跟着进程当前目录漂
            "cache/tiles",                        // 同上，正斜杠写法
            concat!("E:", r#"\cache"name"#),      // Windows 路径非法字符
            "E:<cache>",                          // 同上
            "E:|cache|",                          // 同上
            concat!("E:", "\\cache\\*"),          // 同上
            concat!("E:", "\\cache\\?"),          // 同上
            concat!("E:", "\\cache\u{0}\\tiles"), // NUL
            concat!("E:", "\\cache\u{1}tiles"),   // 其它控制字符
        ] {
            let preferences = Preferences::decode(&format!(
                "sort=size\nlarge_cache_dir={broken}\nboundary=wrap\n"
            ));
            assert_eq!(
                preferences.large_cache_dir, None,
                "坏值 {broken:?} 没退回默认目录，而是读成了 {:?}",
                preferences.large_cache_dir
            );
            // 坏值不能把别的键一起带崩。
            assert_eq!(preferences.sort.key, SortKey::Size);
            assert_eq!(preferences.boundary, BoundaryMode::Wrap);
        }
        // parse 层单独钉一遍前后空白：写出去带尾随空格、读回来被 trim 掉，
        // 那会指向**另一个**目录，所以原值带前后空白时宁可当没设。
        assert_eq!(parse_large_cache_dir(concat!(" E:", "\\cache")), None);
        assert_eq!(parse_large_cache_dir(concat!("E:", "\\cache ")), None);
        assert_eq!(
            parse_large_cache_dir(concat!("E:", r"\cache")),
            Some(PathBuf::from(concat!("E:", r"\cache")))
        );
    }

    /// 上限的坏值与越界值都退回默认 2 GiB。上限语义与 `PIXSTRIDE_TILE_CACHE_GIB` 一致：
    /// 手改配置写个 9999 不该让缓存把盘吃满。
    #[test]
    fn broken_large_cache_gib_values_fall_back_to_the_default() {
        for broken in [
            "0",
            "11",
            "9999",
            "-2",
            "abc",
            "2.5",
            "",
            "2 GiB",
            "99999999999999999999999",
        ] {
            let preferences =
                Preferences::decode(&format!("large_cache_gib={broken}\nboundary=stay\n"));
            assert_eq!(
                preferences.large_cache_gib, LARGE_CACHE_GIB_DEFAULT,
                "坏值 {broken:?} 没退回默认上限"
            );
            assert_eq!(preferences.boundary, BoundaryMode::Stay);
        }
        // 边界的两侧都要钉：1 与 10 合法，0 与 11 不合法。
        assert_eq!(
            Preferences::decode("large_cache_gib=1\n").large_cache_gib,
            1
        );
        assert_eq!(
            Preferences::decode("large_cache_gib=10\n").large_cache_gib,
            10
        );
        assert_eq!(
            Preferences::decode("large_cache_gib=11\n").large_cache_gib,
            2
        );
    }

    /// 清理档位的坏值退回 90 天；`key()` 对表外档位也退回 90 天，不写一个读不回来的值。
    #[test]
    fn broken_cache_expiry_values_fall_back_to_ninety_days() {
        for broken in [
            "",
            "0",
            "45d",
            "NEVER",
            "90",
            "days",
            "90days",
            "never-ever",
        ] {
            let preferences = Preferences::decode(&format!("cache_expiry={broken}\n"));
            assert_eq!(
                preferences.cache_expiry,
                CacheExpiry::Days(90),
                "坏值 {broken:?} 没退回 90 天"
            );
        }
        // 大小写敏感是刻意的：`from_key` 与既有的 `BoundaryMode`/`InfoFileDefault` 同一口径，
        // 键名写进用户的 settings.ini，只认发布过的那几个字面值。
        assert_eq!(CacheExpiry::from_key("NEVER"), None);
        // 两侧空白由 `decode` 的 trim 吃掉，这是 settings.ini 的既有规矩，不是坏值。
        assert_eq!(
            Preferences::decode("cache_expiry=  never  \n").cache_expiry,
            CacheExpiry::Never
        );
        // 表外档位落盘时收敛到 90 天：写出去的键必须能读回来。
        assert_eq!(CacheExpiry::Days(45).key(), "90d");
        assert_eq!(
            Preferences::decode(
                &Preferences {
                    cache_expiry: CacheExpiry::Days(45),
                    ..Preferences::default()
                }
                .encode()
            )
            .cache_expiry,
            CacheExpiry::Days(90)
        );
        // 表内四档的键互不相同，且都能反查回来。
        let keys: Vec<&str> = CacheExpiry::VALUES.iter().map(|(_, key)| *key).collect();
        assert_eq!(keys, vec!["never", "30d", "90d", "180d"]);
        for (expiry, key) in CacheExpiry::VALUES {
            assert_eq!(CacheExpiry::from_key(key), Some(expiry));
            assert_eq!(expiry.key(), key);
        }
    }

    /// 询问开关只认 `true`/`false` 两个字面值，其余写法保持默认「问」。
    /// 默认必须是问：静默改成不问，等于替用户批准了一次他不知道的磁盘写入。
    #[test]
    fn ask_before_large_cache_only_accepts_the_two_literals() {
        assert!(Preferences::default().ask_before_large_cache);
        assert!(!Preferences::decode("ask_before_large_cache=false\n").ask_before_large_cache);
        assert!(Preferences::decode("ask_before_large_cache=true\n").ask_before_large_cache);
        for broken in ["", "0", "1", "yes", "no", "TRUE", "False"] {
            assert!(
                Preferences::decode(&format!("ask_before_large_cache={broken}\n"))
                    .ask_before_large_cache,
                "坏值 {broken:?} 不该把默认改成不问"
            );
        }
    }

    /// 老配置文件里一个缓存键都没有：四个值全部回默认，其余键照常读出。
    #[test]
    fn legacy_settings_without_cache_keys_use_the_defaults() {
        let legacy = "sort=name\nsort_reverse=false\nremember_window=true\n\
                      startup_native_pixels=false\nnearest_sampling=false\nconfirm_recycle=false\n";
        let preferences = Preferences::decode(legacy);
        assert_eq!(preferences.large_cache_dir, None);
        assert_eq!(preferences.large_cache_gib, LARGE_CACHE_GIB_DEFAULT);
        assert_eq!(preferences.cache_expiry, CacheExpiry::Days(90));
        assert!(preferences.ask_before_large_cache);
        assert_eq!(preferences.sort.key, SortKey::Name);
    }

    /// 「大图缓存」页的恢复范围只管那四个键：恢复它不许碰常规页的任何一项，反之亦然。
    /// 这条是 `restore_scope_round_trips_through_the_file` 的定向补充——那条遍历所有范围，
    /// 但两页之间的边界值得单独钉一次，因为它们是这次新加的那条缝。
    #[test]
    fn large_cache_restore_scope_does_not_touch_general_fields() {
        let defaults = Preferences::default();
        let dirtied = Preferences {
            remember_window: false,
            language: LanguageChoice::En,
            boundary: BoundaryMode::Wrap,
            large_cache_dir: Some(PathBuf::from(concat!("E:", r"\pixstride-tiles"))),
            large_cache_gib: 10,
            cache_expiry: CacheExpiry::Never,
            ask_before_large_cache: false,
            ..Preferences::default()
        };

        let mut restored = dirtied.clone();
        RestoreScope::LargeCache.apply(&mut restored, &defaults);
        // 本范围的四个键回到默认。
        assert_eq!(restored.large_cache_dir, None);
        assert_eq!(restored.large_cache_gib, LARGE_CACHE_GIB_DEFAULT);
        assert_eq!(restored.cache_expiry, CacheExpiry::Days(90));
        assert!(restored.ask_before_large_cache);
        // 常规页的键一个都不许动。
        assert!(!restored.remember_window);
        assert_eq!(restored.language, LanguageChoice::En);
        assert_eq!(restored.boundary, BoundaryMode::Wrap);

        let mut restored = dirtied.clone();
        RestoreScope::General.apply(&mut restored, &defaults);
        // 反过来：常规页恢复不许动缓存那四项。
        assert!(restored.remember_window);
        assert_eq!(restored.language, LanguageChoice::System);
        assert_eq!(restored.boundary, BoundaryMode::Ask);
        assert_eq!(
            restored.large_cache_dir,
            Some(PathBuf::from(concat!("E:", r"\pixstride-tiles")))
        );
        assert_eq!(restored.large_cache_gib, 10);
        assert_eq!(restored.cache_expiry, CacheExpiry::Never);
        assert!(!restored.ask_before_large_cache);
    }

    /// 四个 setter 在无可写目录时（单测里 `user_state_dir()` 恒为 `None`）只改内存，
    /// 且值没变时不写盘——这条钉的是「每挪一像素就刷一遍配置文件」那类回归。
    #[test]
    fn large_cache_setters_update_memory_and_reject_out_of_range_limits() {
        let mut preferences = Preferences::default();
        preferences
            .set_large_cache_dir(Some(PathBuf::from(concat!("E:", r"\pixstride-tiles"))))
            .expect("没有可写目录时不该失败");
        assert_eq!(
            preferences.large_cache_dir,
            Some(PathBuf::from(concat!("E:", r"\pixstride-tiles")))
        );
        preferences.set_large_cache_dir(None).unwrap();
        assert_eq!(preferences.large_cache_dir, None);

        preferences.set_large_cache_gib(8).unwrap();
        assert_eq!(preferences.large_cache_gib, 8);
        // 越界直接拒绝，不静默夹到 10：界面上只有 2/4/8/10 四档，
        // 能走到越界的只有代码写错，夹一下就把 bug 藏起来了。
        for gib in [0u64, 11, u64::MAX] {
            let error = preferences
                .set_large_cache_gib(gib)
                .expect_err("越界上限必须被拒绝");
            assert_eq!(
                preferences.large_cache_gib, 8,
                "被拒绝的写入不该改内存值（{gib}：{error}）"
            );
        }
        // 1..=10 的边界两侧都合法。
        preferences.set_large_cache_gib(1).unwrap();
        preferences.set_large_cache_gib(10).unwrap();

        preferences.set_cache_expiry(CacheExpiry::Days(30)).unwrap();
        assert_eq!(preferences.cache_expiry, CacheExpiry::Days(30));
        preferences.set_cache_expiry(CacheExpiry::Never).unwrap();
        assert_eq!(preferences.cache_expiry, CacheExpiry::Never);

        preferences.set_ask_before_large_cache(false).unwrap();
        assert!(!preferences.ask_before_large_cache);
        preferences.set_ask_before_large_cache(true).unwrap();
        assert!(preferences.ask_before_large_cache);
    }

    #[test]
    fn unreadable_language_values_fall_back_to_following_the_system() {
        let preferences = Preferences::decode("theme=neon\nlanguage=fr\n");
        assert_eq!(preferences.language, LanguageChoice::System);
        let blank = Preferences::decode("theme=\nlanguage=EN\n");
        assert_eq!(blank.language, LanguageChoice::System);
    }

    #[test]
    fn info_file_default_modes_round_trip_and_default_to_auto() {
        assert_eq!(
            Preferences::default().info_file_default,
            InfoFileDefault::Auto
        );
        for (mode, key) in InfoFileDefault::VALUES {
            let preferences = Preferences {
                info_file_default: mode,
                ..Preferences::default()
            };
            assert_eq!(
                Preferences::decode(&preferences.encode()).info_file_default,
                mode
            );
            assert_eq!(InfoFileDefault::from_key(key), Some(mode));
        }
        assert_eq!(
            Preferences::decode("info_file_default=unknown\n").info_file_default,
            InfoFileDefault::Auto
        );
        assert_eq!(InfoFileDefault::from_key("EXPANDED"), None);
    }

    /// `jump_window` 的默认是「没记住」：默认值不写这一行，旧配置文件读回来也是 `None`。
    #[test]
    fn jump_window_defaults_to_nothing_and_writes_no_line() {
        assert_eq!(Preferences::default().jump_window, None);
        assert!(
            !Preferences::default().encode().contains("jump_window"),
            "没记住尺寸就不该往 settings.ini 写这一行：{:?}",
            Preferences::default().encode()
        );
        assert_eq!(
            Preferences::decode("sort=name\nremember_window=true\n").jump_window,
            None
        );
    }

    /// 记住的尺寸要能落盘再读回来，一个字都不差（单位是 DIP）。
    #[test]
    fn jump_window_round_trips_through_the_file() {
        for size in [
            JumpWindow {
                width: 560,
                height: 434,
            },
            JumpWindow {
                width: 1920,
                height: 1080,
            },
            JumpWindow {
                width: 1,
                height: 1,
            },
            JumpWindow {
                width: JUMP_WINDOW_LIMIT,
                height: JUMP_WINDOW_LIMIT,
            },
        ] {
            let preferences = Preferences {
                jump_window: Some(size),
                ..Preferences::default()
            };
            let encoded = preferences.encode();
            assert!(
                encoded.contains(&format!("jump_window={}x{}\n", size.width, size.height)),
                "落盘文本不是 `宽x高`：{encoded}"
            );
            assert_eq!(
                Preferences::decode(&encoded).jump_window,
                Some(size),
                "读回来变了，键名或格式跟写出去的不是一套"
            );
        }
    }

    /// 坏值一律退回「没记住」，不许 panic：缺字段、非数字、负数、零、超过 8192、多余段。
    #[test]
    fn broken_jump_window_values_fall_back_to_the_default() {
        for broken in [
            "",
            "560",
            "x434",
            "560x",
            "abcxdef",
            "560x434x2",
            "-560x434",
            "560x-434",
            "0x0",
            "560x0",
            "561x8193",
            "8193x434",
            "999999999999999999999x434",
            "560 x 434.",
        ] {
            let preferences = Preferences::decode(&format!("sort=name\njump_window={broken}\n"));
            assert_eq!(
                preferences.jump_window, None,
                "坏值 {broken:?} 没退回默认，而是读成了 {:?}",
                preferences.jump_window
            );
            // 坏值不能把别的键一起带崩。
            assert_eq!(preferences.sort.key, SortKey::Name);
        }
        // 边界：正好等于上限算合法，超过一个像素就不合法。
        assert!(JumpWindow::parse(&format!("{JUMP_WINDOW_LIMIT}x{JUMP_WINDOW_LIMIT}")).is_some());
        assert_eq!(
            JumpWindow::parse(&format!("{}x434", JUMP_WINDOW_LIMIT + 1)),
            None
        );
        // 其余键不受坏值影响，仍然照常读出来。
        let mixed =
            Preferences::decode("jump_window=NaNxNaN\nboundary=wrap\nconfirm_recycle=true\n");
        assert_eq!(mixed.boundary, BoundaryMode::Wrap);
        assert!(mixed.confirm_recycle);
    }
}
