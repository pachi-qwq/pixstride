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

/// 用户偏好的一份快照。
///
/// 原先它是 `Copy`。加了 `ui_font`（字体族名，长度不定）之后只能按值移动或借用——
/// 与其为保住 `Copy` 再造一个定长字符缓冲类型，不如让调用侧显式 `clone()`：
/// 谁在复制整份偏好，代码里就该看得见。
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
    /// 界面字体族名，落盘键 `ui_font`。`SYSTEM_FACE`（默认）表示跟随系统消息字体；
    /// 其余值是用户在设置里挑的字体族名，取自 `EnumFontFamiliesExW` 报出的 `lfFaceName`。
    /// 该字体后来被卸载时运行时静默回落系统字体，不报错（见 `window::font::ui_face_for`）。
    pub(crate) ui_font: String,
}

/// `ui_font` 的默认值：跟随系统消息字体。这个值会写进用户的 settings.ini，只能新增不能改名。
pub(crate) const SYSTEM_FACE: &str = "system";

/// `LOGFONTW.lfFaceName` 能装下的最长面名（含结尾 NUL 之外的部分）。面名超过它就没法交回
/// `CreateFontIndirectW`，因此落盘与读盘都按这个上限裁。
pub(crate) const MAX_FACE_CHARS: usize = 31;

/// 把盘上或界面传来的面名收成可用形状：去掉控制字符与首尾空白，再按 `lfFaceName` 的
/// **UTF-16 码元**上限裁断。上限按码元而不是字符数算，因为 `lfFaceName` 是 `[u16; 32]`——
/// 一个增补平面字符占两个码元，按字符数裁会把面名切成半个代理对。
/// 空串一律收成 `SYSTEM_FACE`，让「没填」和「填了个空」落到同一档。
pub(crate) fn sanitize_face(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    let units: Vec<u16> = trimmed.encode_utf16().take(MAX_FACE_CHARS).collect();
    // 裁断处若正好落在代理对中间，丢掉这个高位代理（`0xD800..=0xDBFF`），
    // 否则 `from_utf16_lossy` 会替我们塞一个 U+FFFD 进面名。
    let mut end = units.len();
    if end > 0 && (units[end - 1] & 0xFC00) == 0xD800 {
        end -= 1;
    }
    let face = String::from_utf16_lossy(&units[..end]);
    if face.is_empty() {
        SYSTEM_FACE.to_string()
    } else {
        face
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
    UiFont,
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
            PrefField::UiFont => "ui_font",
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
            PrefField::UiFont => target.ui_font = from.ui_font.clone(),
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
            PrefField::UiFont => left.ui_font == right.ui_font,
        }
    }

    /// 全部字段。加了变体没加到这里，源码比对那条用例立刻红。
    #[cfg(test)]
    pub(crate) const ALL: [PrefField; 9] = [
        PrefField::RememberWindow,
        PrefField::StartupView,
        PrefField::Nearest,
        PrefField::ConfirmRecycle,
        PrefField::Sort,
        PrefField::Language,
        PrefField::Boundary,
        PrefField::InfoFileDefault,
        PrefField::UiFont,
    ];
}

/// 页脚「恢复默认」的恢复范围，对应设置窗口「常规」页。
/// 「默认应用」与「关于」两页没有可恢复的持久偏好键，因此不设恢复范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreScope {
    General,
}

const GENERAL_FIELDS: [PrefField; 8] = [
    PrefField::Language,
    PrefField::RememberWindow,
    PrefField::StartupView,
    PrefField::Nearest,
    PrefField::ConfirmRecycle,
    PrefField::Boundary,
    PrefField::InfoFileDefault,
    PrefField::UiFont,
];

impl RestoreScope {
    pub(crate) fn fields(self) -> &'static [PrefField] {
        match self {
            RestoreScope::General => &GENERAL_FIELDS,
        }
    }

    fn apply(self, target: &mut Preferences, from: &Preferences) {
        for field in self.fields() {
            field.copy(target, from);
        }
    }

    #[cfg(test)]
    pub(crate) const ALL: [RestoreScope; 1] = [RestoreScope::General];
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
            ui_font: SYSTEM_FACE.to_string(),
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

    /// 界面字体立即落盘（与语言、首尾做法同一档：改完就写，不等窗口关闭）。
    /// 传入的面名先过 `sanitize_face`，因此「设置里选了个已被卸载的字体」这条不会写进来一个
    /// 畸形值——它写的是合法面名，能不能用由运行期回落处理。
    pub(crate) fn set_ui_font(&mut self, face: &str) -> Result<()> {
        let face = sanitize_face(face);
        if face != self.ui_font {
            if let Some(dir) = user_state_dir() {
                let next = face.clone();
                Self::save_change(&dir, move |prefs| prefs.ui_font = next)?;
            }
            self.ui_font = face;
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
                // 面名不做「不认识就报错」：这里只收成合法形状，**是否真装着这个字体**由
                // `window::font::ui_face_for` 在运行期对着系统枚举表判，判不过就回落系统字体。
                ("ui_font", value) => preferences.ui_font = sanitize_face(value),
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
            "sort={sort}\nsort_reverse={}\nlanguage={}\nboundary={}\ninfo_file_default={}\nui_font={}\n",
            self.sort.reverse,
            self.language.key(),
            self.boundary.key(),
            self.info_file_default.key(),
            self.ui_font
        );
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

    /// 面名必须能原样往返。字体族名几乎都含空格与大小写混排（`LXGW WenKai Screen`），
    /// 读盘时不能把空格吃掉、不能改大小写；控制字符（有人手改 settings.ini）要清掉，
    /// 否则一条值能把后面的键吞进同一个面名里。
    #[test]
    fn ui_font_round_trips_and_is_clamped_to_the_field_capacity() {
        assert_eq!(Preferences::default().ui_font, SYSTEM_FACE);
        for face in ["LXGW WenKai Screen", "霞鹜文楷 GB 屏幕阅读版", "Segoe UI"] {
            let preferences = Preferences {
                ui_font: face.to_string(),
                ..Preferences::default()
            };
            assert_eq!(
                Preferences::decode(&preferences.encode()).ui_font,
                face,
                "面名没有原样往返：{face:?}"
            );
        }
        // 超过 lfFaceName 容量的值按 UTF-16 码元裁到 31，且不切开代理对。
        let too_long = "面".repeat(40);
        let clamped = sanitize_face(&too_long);
        assert_eq!(clamped.encode_utf16().count(), 31);
        // 空值与纯空白都收成 `system`，让「没填」和「填了个空」落到同一档。
        for raw in ["", "   ", "\u{1}\u{2}", "system"] {
            assert_eq!(sanitize_face(raw), SYSTEM_FACE, "值 {raw:?} 没落到跟随系统");
        }
        // 未知面名不在 decode 阶段判：那里只收成合法形状，可用与否由运行期对着枚举表判。
        assert_eq!(
            Preferences::decode("ui_font=NoSuchFace Anyone\n").ui_font,
            "NoSuchFace Anyone"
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
            // 带内部空格是故意的：面名几乎都含空格，落盘与读盘必须原样带回。
            // 用假面名而不是本机真装着的字体，这条用例不该依赖宿主装了什么。
            ui_font: "Test Face Dirty".to_string(),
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
            // 这里必须显式 clone：`Preferences` 带了面名字符串后不再是 `Copy`，
            // 而在循环里按值取一份会把 `dirtied` 用掉，下一轮再读它就是借用已移动的值。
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
}
