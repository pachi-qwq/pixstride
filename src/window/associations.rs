//! 按需在当前用户下登记 Pixstride，并打开 Windows 的默认应用设置。

use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::HWND,
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_NONE,
            REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
            RegGetValueW, RegSetValueExW,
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

pub(super) fn open_settings(owner: HWND) -> Result<()> {
    let executable = std::env::current_exe().context("无法取得 Pixstride 的程序路径")?;
    register(&executable).context("登记 Pixstride 文件类型失败")?;
    // SAFETY: SHCNE_ASSOCCHANGED 要求 SHCNF_IDLIST，且两个项目指针必须为空。
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };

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

fn open_command(executable: &Path) -> Vec<u16> {
    "\"".encode_utf16()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" \"%1\"\0".encode_utf16())
        .collect()
}

fn set_string(key: &str, name: &str, value: &OsStr) -> Result<()> {
    let value: Vec<u16> = value.encode_wide().chain([0]).collect();
    set_value(key, name, Some(&value))
}

fn set_value(key: &str, name: &str, value: Option<&[u16]>) -> Result<()> {
    let path: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let bytes = value.map(|wide| {
        wide.iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect::<Vec<_>>()
    });
    let value_type = if bytes.is_some() { REG_SZ } else { REG_NONE };
    let mut registry_key = HKEY::default();
    // SAFETY: path 为在同步调用期间有效的 NUL 结尾 UTF-16，registry_key 是可写的句柄输出。
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut registry_key,
            None,
        )
    }
    .ok()
    .with_context(|| format!("打开当前用户注册表项 {key} 失败"))?;

    // SAFETY: registry_key 由上述成功调用返回，name 以 NUL 结尾。REG_SZ 含完整 UTF-16 值与终止符，REG_NONE 无数据。
    // 无论写入是否成功，均在本次调用返回前关闭本函数拥有的句柄。
    let status = unsafe {
        let status = RegSetValueExW(
            registry_key,
            PCWSTR(name.as_ptr()),
            None,
            value_type,
            bytes.as_deref(),
        );
        let _ = RegCloseKey(registry_key);
        status
    };
    status
        .ok()
        .with_context(|| format!("写入当前用户注册表项 {key} 失败"))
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
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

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
}
