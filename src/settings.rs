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
    image::navigation::{SortKey, SortOrder},
    theme::{LanguageChoice, ThemeMode},
    view_transform::ViewMode,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(crate) remember_window: bool,
    pub(crate) startup_view: ViewMode,
    pub(crate) nearest: bool,
    pub(crate) confirm_recycle: bool,
    pub(crate) sort: SortOrder,
    /// 外观模式。默认跟随系统，绝不拿自造配色盖掉用户的 Windows 选择。
    pub(crate) theme: ThemeMode,
    /// 界面语言。默认跟随系统首选语言。
    pub(crate) language: LanguageChoice,
    /// 翻到目录首尾时怎么做。默认每次都问，见 `src/window/boundary.rs`。
    pub(crate) boundary: BoundaryMode,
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
/// [`every_preference_field_belongs_to_exactly_one_restore_scope`] 拿源码里的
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
    Theme,
    Nearest,
    StartupView,
    ConfirmRecycle,
    Boundary,
    /// 没有恢复范围的字段：`sort` 不在任何一页上（改它走菜单与键位），恢复它等于趁用户不看
    /// 时改掉他正在用的浏览顺序。这一支只在用例与 `copy`/`same_as` 的穷尽匹配里出现，
    /// 生产路径永不构造它——留着它的唯一作用是让「字段表」与「范围表」的差集变成可断言的东西。
    /// 与 `page_text::PageKey` 同一处理：这类「记录型」成员放过 dead_code，不要删掉判据。
    /// （它出现在 `copy` / `same_as` / 界面侧「这一项没有页面文案」的匹配里，只是从不被构造。）
    #[allow(dead_code)]
    Sort,
}

impl PrefField {
    /// 源码里的字段名。顺序与 `struct Preferences` 的声明顺序一致（`ALL` 也按它排）。
    /// 只有「拿源码当唯一真值比对」的那条用例读它，生产路径不拼字段名。
    #[cfg(test)]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            PrefField::RememberWindow => "remember_window",
            PrefField::StartupView => "startup_view",
            PrefField::Nearest => "nearest",
            PrefField::ConfirmRecycle => "confirm_recycle",
            PrefField::Sort => "sort",
            PrefField::Theme => "theme",
            PrefField::Language => "language",
            PrefField::Boundary => "boundary",
        }
    }

    /// 把 `from` 里的这一个字段抄进 `target`。恢复动作**只有这一处**落地：范围表里列了它，
    /// 恢复就真的会改到它，两边不可能走偏（分成「一张名单」+「三处赋值」是漏项的温床）。
    fn copy(self, target: &mut Preferences, from: &Preferences) {
        match self {
            PrefField::RememberWindow => target.remember_window = from.remember_window,
            PrefField::StartupView => target.startup_view = from.startup_view,
            PrefField::Nearest => target.nearest = from.nearest,
            PrefField::ConfirmRecycle => target.confirm_recycle = from.confirm_recycle,
            PrefField::Sort => target.sort = from.sort,
            PrefField::Theme => target.theme = from.theme,
            PrefField::Language => target.language = from.language,
            PrefField::Boundary => target.boundary = from.boundary,
        }
    }

    /// 这一个字段在两份偏好里是否同值。用例按字段逐条断言，不写八份 `match`。
    #[cfg(test)]
    fn same_as(self, left: &Preferences, right: &Preferences) -> bool {
        match self {
            PrefField::RememberWindow => left.remember_window == right.remember_window,
            PrefField::StartupView => left.startup_view == right.startup_view,
            PrefField::Nearest => left.nearest == right.nearest,
            PrefField::ConfirmRecycle => left.confirm_recycle == right.confirm_recycle,
            PrefField::Sort => left.sort == right.sort,
            PrefField::Theme => left.theme == right.theme,
            PrefField::Language => left.language == right.language,
            PrefField::Boundary => left.boundary == right.boundary,
        }
    }

    /// 全部字段。加了变体没加到这里，源码比对那条用例立刻红。
    #[cfg(test)]
    pub(crate) const ALL: [PrefField; 8] = [
        PrefField::RememberWindow,
        PrefField::StartupView,
        PrefField::Nearest,
        PrefField::ConfirmRecycle,
        PrefField::Sort,
        PrefField::Theme,
        PrefField::Language,
        PrefField::Boundary,
    ];
}

/// 页脚那颗「恢复默认」的恢复范围，与设置窗口的三个标签一一对应。
///
/// **只有这三档**：「默认应用」页改的是注册表里的归属、不是 `Preferences` 的任何键，
/// 「关于」页全是编译期事实，两页都没有可恢复的持久键，所以不给它们造一颗恢复按钮
/// （宁缺不假——一颗点了什么都不恢复的按钮比没有更坏）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreScope {
    General,
    Interface,
    Browsing,
}

/// 每个范围负责的字段名单。名单即行为：[`RestoreScope::apply`] 遍历它，
/// 界面上的确认框也遍历它（逐项列出「只恢复这几项」），没有第二份需要同步的清单。
const GENERAL_FIELDS: [PrefField; 2] = [PrefField::Language, PrefField::RememberWindow];
const INTERFACE_FIELDS: [PrefField; 2] = [PrefField::Theme, PrefField::Nearest];
const BROWSING_FIELDS: [PrefField; 3] = [
    PrefField::StartupView,
    PrefField::ConfirmRecycle,
    PrefField::Boundary,
];

impl RestoreScope {
    pub(crate) fn fields(self) -> &'static [PrefField] {
        match self {
            RestoreScope::General => &GENERAL_FIELDS,
            RestoreScope::Interface => &INTERFACE_FIELDS,
            RestoreScope::Browsing => &BROWSING_FIELDS,
        }
    }

    /// 把这一个范围负责的字段全部换成 `from` 里的值（调用侧一律传 `Preferences::default()`）。
    /// 范围**外**的字段一个都不碰——这正是「恢复这一页」与「重置整个程序」的差别。
    fn apply(self, target: &mut Preferences, from: &Preferences) {
        for field in self.fields() {
            field.copy(target, from);
        }
    }

    #[cfg(test)]
    pub(crate) const ALL: [RestoreScope; 3] = [
        RestoreScope::General,
        RestoreScope::Interface,
        RestoreScope::Browsing,
    ];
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
            theme: ThemeMode::System,
            language: LanguageChoice::System,
            boundary: BoundaryMode::Ask,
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
            anyhow::bail!("无法定位当前用户的 Pixstride 设置目录");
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

    /// 外观与语言各自独立落盘：设置窗口改一项就立即生效，不能等到关闭时统一提交，
    /// 否则窗口被系统回收（比如进程异常退出）时这一项就丢了。
    pub(crate) fn set_theme(&mut self, theme: ThemeMode) -> Result<()> {
        if theme != self.theme {
            if let Some(dir) = user_state_dir() {
                Self::save_change(&dir, |next| next.theme = theme)?;
            }
            self.theme = theme;
        }
        Ok(())
    }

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
        fs::create_dir_all(dir).context("无法创建 Pixstride 设置目录")?;
        // 文件锁串行化同一目录的读改写；锁本身不随设置文件的原子替换而变化。
        let _lock = SettingsLock::acquire(dir)?;
        let path = dir.join("settings.ini");
        let mut next = match fs::read_to_string(&path) {
            Ok(text) => Self::decode(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error).context("无法读取 Pixstride 设置"),
        };
        change(&mut next);
        let temporary = dir.join("settings.tmp");
        let saved =
            fs::write(&temporary, next.encode()).and_then(|()| fs::rename(&temporary, &path));
        if saved.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        saved.context("无法保存 Pixstride 设置")?;
        Ok(())
    }

    pub(crate) fn enabled(self, preference: Preference) -> bool {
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
                // 值不认识时回到默认而不是保留上一次的字面量：写坏的值多半来自手工编辑。
                ("theme", value) => {
                    preferences.theme = ThemeMode::from_key(value).unwrap_or(ThemeMode::System);
                }
                ("language", value) => {
                    preferences.language =
                        LanguageChoice::from_key(value).unwrap_or(LanguageChoice::System);
                }
                // 与 theme/language 同一口径：值不认识就回默认，不保留手工写坏的字面量。
                ("boundary", value) => {
                    preferences.boundary =
                        BoundaryMode::from_key(value).unwrap_or(BoundaryMode::Ask);
                }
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
    pub(crate) fn encode(self) -> String {
        let sort = match self.sort.key {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Size => "size",
            SortKey::Extension => "extension",
        };
        let mut output = format!(
            "sort={sort}\nsort_reverse={}\ntheme={}\nlanguage={}\nboundary={}\n",
            self.sort.reverse,
            self.theme.key(),
            self.language.key(),
            self.boundary.key()
        );
        for (preference, key) in KEYS {
            use std::fmt::Write;
            let _ = writeln!(output, "{key}={}", self.enabled(*preference));
        }
        output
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
            .context("无法打开 Pixstride 设置锁")?;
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
        .context("无法锁定 Pixstride 设置")?;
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
    fn appearance_and_language_round_trip_through_the_file() {
        for mode in [
            ThemeMode::System,
            ThemeMode::Light,
            ThemeMode::Dark,
            ThemeMode::HighContrast,
        ] {
            let preferences = Preferences {
                theme: mode,
                ..Preferences::default()
            };
            assert_eq!(
                Preferences::decode(&preferences.encode()).theme,
                mode,
                "{mode:?} 落盘后再读回来变了，键名可能不一致"
            );
        }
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

    /// 「保留旧配置」的字面判据：本分支之前那份 settings.ini 里没有 theme 与 language，
    /// 老文件必须照原样读出来，新键落到跟随系统。
    #[test]
    fn settings_written_before_appearance_keys_existed_still_load() {
        let legacy = "sort=modified\nsort_reverse=true\nremember_window=false\n\
                      startup_native_pixels=true\nnearest_sampling=true\nconfirm_recycle=true\n";
        let preferences = Preferences::decode(legacy);
        assert_eq!(preferences.sort.key, SortKey::Modified);
        assert!(preferences.sort.reverse);
        assert!(!preferences.remember_window);
        assert_eq!(preferences.startup_view, ViewMode::NativePixels);
        assert!(preferences.nearest);
        assert!(preferences.confirm_recycle);
        assert_eq!(preferences.theme, ThemeMode::System);
        assert_eq!(preferences.language, LanguageChoice::System);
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
        // 写坏的值与手工改过的大小写都不算有效值：写入端只发小写规范形式。
        let broken = Preferences::decode("boundary=loop\n");
        assert_eq!(broken.boundary, BoundaryMode::Ask);
        assert_eq!(Preferences::decode("boundary=").boundary, BoundaryMode::Ask);
        assert_eq!(BoundaryMode::from_key("WRAP"), None);
    }

    /// 老文件没有 boundary 这一行，必须照原样读出来并回落到「每次都问」。
    #[test]
    fn settings_written_before_boundary_key_existed_still_load() {
        let legacy = "sort=name\nsort_reverse=false\ntheme=dark\nlanguage=en\n\
                      remember_window=true\nstartup_native_pixels=false\n\
                      nearest_sampling=true\nconfirm_recycle=false\n";
        let preferences = Preferences::decode(legacy);
        assert_eq!(preferences.boundary, BoundaryMode::Ask);
        assert_eq!(preferences.theme, ThemeMode::Dark);
        assert_eq!(preferences.language, LanguageChoice::En);
        assert!(preferences.nearest);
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
            theme: ThemeMode::Dark,
            language: LanguageChoice::ZhCn,
            boundary: BoundaryMode::Wrap,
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
            let mut live = dirtied;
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
    fn unreadable_appearance_values_fall_back_to_following_the_system() {
        let preferences = Preferences::decode("theme=neon\nlanguage=fr\n");
        assert_eq!(preferences.theme, ThemeMode::System);
        assert_eq!(preferences.language, LanguageChoice::System);
        // 空值与大小写不同都不算有效值：写入端只发小写规范形式。
        let blank = Preferences::decode("theme=\nlanguage=EN\n");
        assert_eq!(blank.theme, ThemeMode::System);
        assert_eq!(blank.language, LanguageChoice::System);
    }
}
