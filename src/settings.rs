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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preference {
    RememberWindow,
    NativePixels,
    Nearest,
    ConfirmRecycle,
}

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
        }
    }
}

pub(crate) fn user_state_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Pixstride"))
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

    fn encode(self) -> String {
        let sort = match self.sort.key {
            SortKey::Name => "name",
            SortKey::Modified => "modified",
            SortKey::Size => "size",
            SortKey::Extension => "extension",
        };
        let mut output = format!(
            "sort={sort}\nsort_reverse={}\ntheme={}\nlanguage={}\n",
            self.sort.reverse,
            self.theme.key(),
            self.language.key()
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
