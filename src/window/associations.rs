//! 按需登记默认应用候选和资源管理器右键命令。

use std::{ffi::OsStr, fs, os::windows::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result, bail, ensure};
use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
            ERROR_UNSUPPORTED_TYPE, HWND,
        },
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE,
            REG_CREATE_KEY_DISPOSITION, REG_CREATED_NEW_KEY, REG_NONE, REG_OPTION_NON_VOLATILE,
            REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
            RegGetValueW, RegOpenKeyExW, RegSetValueExW,
        },
        UI::{
            Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{PCWSTR, w},
};

const APP_NAME: &str = "Pixstride";
const PROG_ID: &str = "Pixstride.Image";
const CAPABILITIES: &str = r"Software\Pixstride\Capabilities";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
const CLASSES: &str = r"Software\Classes";
const WINDOWS_11_BUILD: u32 = 22000;
const EXPLORER_VERB: &str = "Pixstride.OpenImage";
const EXPLORER_OWNER: &str = "PixstrideOwner";

use crate::settings::{SettingsLock, user_state_dir};

pub(super) fn open_settings(owner: HWND) -> Result<()> {
    let executable = std::env::current_exe().context("无法取得 Pixstride 的程序路径")?;
    register(&executable).context("登记 Pixstride 文件类型失败")?;
    notify_association_change();

    if windows_build().is_some_and(|build| build >= WINDOWS_11_BUILD)
        && launch(
            owner,
            w!("ms-settings:defaultapps?registeredAppUser=Pixstride"),
        ) > 32
    {
        return Ok(());
    }
    let status = launch(owner, w!("ms-settings:defaultapps"));
    if status <= 32 {
        bail!("无法打开 Windows 的默认应用设置（ShellExecuteW 返回 {status}）");
    }
    Ok(())
}

fn register(executable: &Path) -> Result<()> {
    let prog_id_key = format!(r"{CLASSES}\{PROG_ID}");
    set_string(&prog_id_key, "", OsStr::new("Pixstride 图片"))?;
    set_value(&prog_id_key, "AllowSilentDefaultTakeOver", None)?;
    let command = open_command(executable);
    set_value(
        &format!(r"{prog_id_key}\shell\open\command"),
        "",
        Some(&command),
    )?;
    set_string(CAPABILITIES, "ApplicationName", OsStr::new(APP_NAME))?;
    set_string(
        CAPABILITIES,
        "ApplicationDescription",
        OsStr::new("使用 Pixstride 浏览图片。"),
    )?;
    let associations = format!(r"{CAPABILITIES}\FileAssociations");
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        let extension = format!(".{extension}");
        set_string(&associations, &extension, OsStr::new(PROG_ID))?;
        set_value(
            &format!(r"{CLASSES}\{extension}\OpenWithProgids"),
            PROG_ID,
            None,
        )?;
    }
    // 只有所有候选类型已经就位，才向默认应用设置公布 Capabilities。
    set_string(REGISTERED_APPS, APP_NAME, OsStr::new(CAPABILITIES))
}

pub(super) fn add_explorer_verb() -> Result<()> {
    let executable = std::env::current_exe().context("无法取得 Pixstride 的程序路径")?;
    update_explorer_verb(|root| register_explorer_verb(root, &executable))
}

pub(super) fn remove_explorer_verb() -> Result<()> {
    update_explorer_verb(unregister_explorer_verb)
}

fn update_explorer_verb(update: impl FnOnce(HKEY) -> Result<()>) -> Result<()> {
    let directory = user_state_dir().context("无法定位用户设置目录")?;
    fs::create_dir_all(&directory).context("无法创建用户设置目录")?;
    let _lock = SettingsLock::acquire(&directory)?;
    let result = update(HKEY_CURRENT_USER);
    notify_association_change();
    result
}

fn notify_association_change() {
    // SAFETY: SHCNE_ASSOCCHANGED 要求 SHCNF_IDLIST，且两个项目指针必须为空。
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn explorer_verb_key(extension: &str) -> String {
    format!(r"{CLASSES}\SystemFileAssociations\.{extension}\shell\{EXPLORER_VERB}")
}

fn register_explorer_verb(root: HKEY, executable: &Path) -> Result<()> {
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        let path = explorer_verb_key(extension);
        if let Some(key) = open_verb(root, &path)? {
            ensure!(
                owns_explorer_verb(key.0, PCWSTR::null())?,
                ".{extension} 的同名右键命令属于其他程序"
            );
        }
    }
    let owner = wide(OsStr::new(EXPLORER_VERB));
    let label = wide(OsStr::new("用 Pixstride 打开"));
    let selection = wide(OsStr::new("Single"));
    let command = open_command(executable);
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        let path = explorer_verb_key(extension);
        let (key, created) = create_key(root, &path, KEY_SET_VALUE | KEY_QUERY_VALUE)?;
        if created {
            write_value(key.0, EXPLORER_OWNER, Some(&owner))?;
        } else {
            ensure!(
                owns_explorer_verb(key.0, PCWSTR::null())?,
                ".{extension} 的同名右键命令属于其他程序"
            );
        }

        // Explorer 只在选中一张图片时显示此命令。NeverDefault 防止它成为双击动作。
        write_value(key.0, "MultiSelectModel", Some(&selection))?;
        write_value(key.0, "NeverDefault", Some(&[0]))?;
        let (command_key, _) = create_key(key.0, "command", KEY_SET_VALUE)?;
        write_value(command_key.0, "", Some(&command))?;
        write_value(key.0, "MUIVerb", Some(&label))?;
    }
    Ok(())
}

fn unregister_explorer_verb(root: HKEY) -> Result<()> {
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        let path = explorer_verb_key(extension);
        let subkey = wide(OsStr::new(&path));
        let subkey = PCWSTR(subkey.as_ptr());
        if owns_explorer_verb(root, subkey)? {
            // SAFETY: 路径以 NUL 结尾，且只指向带 Pixstride 标记的右键命令。
            let status = unsafe { RegDeleteTreeW(root, subkey) };
            if !matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
                status
                    .ok()
                    .with_context(|| format!("无法移除 .{extension} 的 Pixstride 右键命令"))?;
            }
        }
    }
    Ok(())
}

fn open_verb(root: HKEY, path: &str) -> Result<Option<RegistryKey>> {
    let path = wide(OsStr::new(path));
    let mut handle = HKEY::default();
    // SAFETY: path 以 NUL 结尾，handle 供系统填入。
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(path.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut handle,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    status.ok().context("无法查询右键命令")?;
    Ok(Some(RegistryKey(handle)))
}

fn owns_explorer_verb(root: HKEY, subkey: PCWSTR) -> Result<bool> {
    let name = wide(OsStr::new(EXPLORER_OWNER));
    let mut owner = [0u16; 32];
    let mut byte_count = size_of_val(&owner) as u32;
    // SAFETY: subkey 来自有效路径或为空。名称以 NUL 结尾，owner 与 byte_count 是本次调用的可写缓冲区。
    let status = unsafe {
        RegGetValueW(
            root,
            subkey,
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(owner.as_mut_ptr().cast()),
            Some(&mut byte_count),
        )
    };
    match status {
        ERROR_SUCCESS => {
            let expected = wide(OsStr::new(EXPLORER_VERB));
            Ok(byte_count as usize == size_of_val(expected.as_slice())
                && owner.starts_with(expected.as_slice()))
        }
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => {
            Ok(false)
        }
        _ => Err(status.ok().unwrap_err()).context("无法读取右键命令的登记信息"),
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

fn open_command(executable: &Path) -> Vec<u16> {
    "\"".encode_utf16()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" \"%1\"\0".encode_utf16())
        .collect()
}

fn set_string(key: &str, name: &str, value: &OsStr) -> Result<()> {
    set_value(key, name, Some(&wide(value)))
}

fn set_value(key: &str, name: &str, value: Option<&[u16]>) -> Result<()> {
    let (registry_key, _) = create_key(HKEY_CURRENT_USER, key, KEY_SET_VALUE)?;
    write_value(registry_key.0, name, value)
        .with_context(|| format!("写入当前用户注册表项 {key} 失败"))
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: 句柄由成功的 RegCreateKeyExW 调用返回，且只由本对象关闭一次。
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn create_key(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Result<(RegistryKey, bool)> {
    let key = wide(OsStr::new(path));
    let mut handle = HKEY::default();
    let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
    // SAFETY: key 以 NUL 结尾。handle 与 disposition 由系统填入，调用结束前均可写。
    unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(key.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            access,
            None,
            &mut handle,
            Some(&mut disposition),
        )
    }
    .ok()
    .with_context(|| format!("无法打开注册表项 {path}"))?;
    Ok((RegistryKey(handle), disposition == REG_CREATED_NEW_KEY))
}

fn write_value(key: HKEY, name: &str, value: Option<&[u16]>) -> Result<()> {
    let wide_name = wide(OsStr::new(name));
    let bytes = value.map(|wide| {
        wide.iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect::<Vec<_>>()
    });
    let value_type = if bytes.is_some() { REG_SZ } else { REG_NONE };

    // SAFETY: key 为可写句柄，wide_name 以 NUL 结尾。REG_SZ 包含完整 UTF-16 值与终止符。
    unsafe {
        RegSetValueExW(
            key,
            PCWSTR(wide_name.as_ptr()),
            None,
            value_type,
            bytes.as_deref(),
        )
    }
    .ok()
    .with_context(|| format!("无法写入注册表值 {name}"))
}

fn windows_build() -> Option<u32> {
    let mut buffer = [0u16; 16];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: RegGetValueW 仅同步向 buffer/bytes 写值；bytes 初值为缓冲区长度，单位是字节。
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    let end = buffer.iter().position(|&unit| unit == 0)?;
    String::from_utf16(&buffer[..end]).ok()?.parse().ok()
}

fn launch(owner: HWND, uri: PCWSTR) -> isize {
    // SAFETY: owner 是调用方的活动主窗口；uri 由调用方的静态宽字符串提供，保持到同步调用结束。
    unsafe {
        ShellExecuteW(
            Some(owner),
            w!("open"),
            uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    }
    .0 as isize
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, time::SystemTime};

    use windows::Win32::System::Registry::KEY_ALL_ACCESS;

    use super::*;

    #[test]
    fn association_command_quotes_both_arguments_and_preserves_windows_paths() {
        let mut executable: Vec<u16> = ["C:", r"\图片 工具\"].concat().encode_utf16().collect();
        executable.push(0xd800);
        executable.extend(r"\pixstride.exe".encode_utf16());
        let path = PathBuf::from(OsString::from_wide(&executable));
        let command = open_command(&path);
        assert_eq!(command[0], u16::from(b'"'));
        assert_eq!(&command[1..1 + executable.len()], executable);
        assert_eq!(
            &command[1 + executable.len()..],
            &[
                b'"' as u16,
                b' ' as u16,
                b'"' as u16,
                b'%' as u16,
                b'1' as u16,
                b'"' as u16,
                0
            ]
        );
    }
    #[test]
    fn explorer_action_touches_only_its_own_picture_verbs() -> Result<()> {
        let scratch = ScratchRegistry::new()?;
        let root = scratch.key.0;
        let png = explorer_verb_key("png");
        let pictures = format!(r"{CLASSES}\.png");
        let sibling = format!(r"{CLASSES}\SystemFileAssociations\.png\shell\AnotherProgram");
        let (pictures_key, _) = create_key(root, &pictures, KEY_SET_VALUE)?;
        write_value(
            pictures_key.0,
            "",
            Some(&wide(OsStr::new("Other.PhotoViewer"))),
        )?;
        let (sibling_key, _) = create_key(root, &sibling, KEY_SET_VALUE)?;
        write_value(
            sibling_key.0,
            "MUIVerb",
            Some(&wide(OsStr::new("Other command"))),
        )?;

        let original = ["C:", r"\旧版 便携\pixstride.exe"].concat();
        let installed = ["C:", r"\新版 便携\pixstride.exe"].concat();
        let original = Path::new(&original);
        let installed = Path::new(&installed);
        register_explorer_verb(root, original)?;
        register_explorer_verb(root, installed)?;

        for extension in crate::image::ASSOCIATION_EXTENSIONS {
            let path = explorer_verb_key(extension);
            assert_eq!(
                query_string(root, &path, "MUIVerb")?.as_deref(),
                Some("用 Pixstride 打开")
            );
            assert_eq!(
                query_string(root, &path, "NeverDefault")?.as_deref(),
                Some("")
            );
            assert_eq!(
                query_string(root, &path, "MultiSelectModel")?.as_deref(),
                Some("Single")
            );
            let command = query_string(root, &format!(r"{path}\command"), "")?;
            let expected = format!(r#""{}" "%1""#, installed.display());
            assert_eq!(command.as_deref(), Some(expected.as_str()));
        }
        assert!(query_string(root, &explorer_verb_key("zip"), "MUIVerb")?.is_none());
        assert_eq!(
            query_string(root, &pictures, "")?.as_deref(),
            Some("Other.PhotoViewer")
        );

        unregister_explorer_verb(root)?;
        unregister_explorer_verb(root)?;
        assert!(query_string(root, &png, "MUIVerb")?.is_none());
        assert_eq!(
            query_string(root, &sibling, "MUIVerb")?.as_deref(),
            Some("Other command")
        );
        assert_eq!(
            query_string(root, &pictures, "")?.as_deref(),
            Some("Other.PhotoViewer")
        );

        let (foreign, _) = create_key(root, &png, KEY_SET_VALUE)?;
        write_value(
            foreign.0,
            "MUIVerb",
            Some(&wide(OsStr::new("Existing command"))),
        )?;
        unregister_explorer_verb(root)?;
        assert_eq!(
            query_string(root, &png, "MUIVerb")?.as_deref(),
            Some("Existing command")
        );
        assert!(register_explorer_verb(root, installed).is_err());
        assert!(query_string(root, &explorer_verb_key("jpg"), "MUIVerb")?.is_none());
        assert_eq!(
            query_string(root, &png, "MUIVerb")?.as_deref(),
            Some("Existing command")
        );
        Ok(())
    }

    struct ScratchRegistry {
        key: RegistryKey,
        path: Vec<u16>,
    }

    impl ScratchRegistry {
        fn new() -> Result<Self> {
            let age = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
            let path = format!(
                r"Software\PixstrideExplorerVerbTest-{}-{}",
                std::process::id(),
                age.as_nanos()
            );
            let (key, created) = create_key(HKEY_CURRENT_USER, &path, KEY_ALL_ACCESS)?;
            ensure!(created, "测试注册表项已存在");
            Ok(Self {
                key,
                path: wide(OsStr::new(&path)),
            })
        }
    }

    impl Drop for ScratchRegistry {
        fn drop(&mut self) {
            // SAFETY: 路径以 NUL 结尾，且只指向本测试新建的独立树。
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(self.path.as_ptr())) };
        }
    }

    fn query_string(root: HKEY, path: &str, name: &str) -> Result<Option<String>> {
        let path = wide(OsStr::new(path));
        let name = wide(OsStr::new(name));
        let mut buffer = [0u16; 512];
        let mut bytes = size_of_val(&buffer) as u32;
        // SAFETY: path 与 name 以 NUL 结尾。buffer 与 bytes 在调用期间可写。
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(path.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(None);
        }
        status.ok()?;
        let len = bytes as usize / 2;
        let value = buffer
            .get(..len)
            .and_then(|value| value.strip_suffix(&[0]))
            .context("测试注册表值没有 NUL 结尾")?;
        Ok(Some(String::from_utf16(value)?))
    }
}
