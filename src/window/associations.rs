//! 按需登记默认应用候选和资源管理器右键命令，并提供**只读**的当前归属查询。
//!
//! 两条路径互不干涉：写入侧（`register`、`add_explorer_verb`）只在用户明确点按钮时跑；
//! 查询侧（`probe_all`）绝不创建、写入或删除任何注册表键，也不调用 `register`。设置页要在
//! 用户取消 Windows 确认后仍显示真实归属，靠的就是这条边界。

use std::{ffi::OsStr, fs, os::windows::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
            ERROR_UNSUPPORTED_TYPE, HWND,
        },
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE,
            REG_CREATE_KEY_DISPOSITION, REG_CREATED_NEW_KEY, REG_NONE, REG_OPTION_NON_VOLATILE,
            REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
            RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryValueExW,
            RegSetValueExW,
        },
        UI::{
            Shell::{
                ASSOCF, ASSOCSTR, ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_PROGID, AssocCreate,
                AssocQueryStringW, IQueryAssociations, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
                SHChangeNotify, ShellExecuteW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{GUID, PCWSTR, PWSTR, w},
};

const APP_NAME: &str = "Pixstride";
/// 保留旧版通用 ProgID，已有的默认选择仍可使用它打开文件。
pub(crate) const PROG_ID: &str = "Pixstride.Image";
const CAPABILITIES: &str = r"Software\Pixstride\Capabilities";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
const CLASSES: &str = r"Software\Classes";
const WINDOWS_11_BUILD: u32 = 22000;
const EXPLORER_VERB: &str = "Pixstride.OpenImage";
const EXPLORER_OWNER: &str = "PixstrideOwner";

/// 按格式登记的一组扩展名共用一个专属 ProgID 与一个图标资源号，资源号取自
/// `icons` 模块（与 `assets/icons` 的统一约定一致）。后缀集合必须是
/// `ASSOCIATION_EXTENSIONS` 的子集（契约测试钉死）；jpg/jpeg 与 tif/tiff 同组；
/// ico/cur 的 `icon` 为 `None`，图标位置写 `%1`，让系统显示文件自身内容的图标，
/// 避免用程序图标覆盖 .ico 本体。
struct IconGroup {
    prog_id: &'static str,
    friendly: &'static str,
    extensions: &'static [&'static str],
    icon: Option<u16>,
}

const ICON_GROUPS: &[IconGroup] = &[
    IconGroup {
        prog_id: "Pixstride.Jpeg",
        friendly: "Pixstride JPEG 图片",
        extensions: &["jpg", "jpeg"],
        icon: Some(super::icons::JPEG),
    },
    IconGroup {
        prog_id: "Pixstride.Png",
        friendly: "Pixstride PNG 图片",
        extensions: &["png"],
        icon: Some(super::icons::PNG),
    },
    IconGroup {
        prog_id: "Pixstride.Gif",
        friendly: "Pixstride GIF 图片",
        extensions: &["gif"],
        icon: Some(super::icons::GIF),
    },
    IconGroup {
        prog_id: "Pixstride.Webp",
        friendly: "Pixstride WebP 图片",
        extensions: &["webp"],
        icon: Some(super::icons::WEBP),
    },
    IconGroup {
        prog_id: "Pixstride.Bmp",
        friendly: "Pixstride BMP 图片",
        extensions: &["bmp"],
        icon: Some(super::icons::BMP),
    },
    IconGroup {
        prog_id: "Pixstride.Tiff",
        friendly: "Pixstride TIFF 图片",
        extensions: &["tif", "tiff"],
        icon: Some(super::icons::TIFF),
    },
    IconGroup {
        prog_id: "Pixstride.Apng",
        friendly: "Pixstride APNG 图片",
        extensions: &["apng"],
        icon: Some(super::icons::APNG),
    },
    IconGroup {
        prog_id: "Pixstride.Ico",
        friendly: "Pixstride ICO 文件",
        extensions: &["ico", "cur"],
        icon: None,
    },
];

/// 扩展名所属的格式组。未入组的后缀（含旧版本登记的后缀）回落通用 `Pixstride.Image`。
fn icon_group(extension: &str) -> Option<&'static IconGroup> {
    ICON_GROUPS
        .iter()
        .find(|group| group.extensions.contains(&extension))
}

/// ProgID 归属判定：旧别名 `Pixstride.Image` 与各格式组都算 Pixstride 的。
/// 设置页的 `classify` 与此共用一份名单，避免两处各写一遍。
pub(crate) fn owns_prog_id(value: &str) -> bool {
    let value = value.trim();
    value.eq_ignore_ascii_case(PROG_ID)
        || ICON_GROUPS
            .iter()
            .any(|group| value.eq_ignore_ascii_case(group.prog_id))
}

/// 图标位置串：`<exe 路径>,-<资源号>`，负号表示按资源 ID 取图标。路径不加引号——
/// Explorer 按最后一个逗号切分图标位置，引号会进入路径本体。`icon` 为 `None` 时
/// 返回 `%1`，即「用文件自身的图标」。
fn icon_location(executable: &Path, icon: Option<u16>) -> String {
    match icon {
        Some(resource) => format!("{},-{}", executable.display(), resource),
        None => "%1".to_owned(),
    }
}

/// 同名右键命令归属其他程序时的结构化错误，供设置页将其与权限/注册表错误区分呈现。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExplorerVerbConflict {
    pub(crate) extension: &'static str,
}

impl std::fmt::Display for ExplorerVerbConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, ".{} 的同名右键命令属于其他程序", self.extension)
    }
}

impl std::error::Error for ExplorerVerbConflict {}

use crate::settings::{SettingsLock, user_state_dir};

fn localized(zh: &'static str, en: &'static str) -> &'static str {
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        en
    } else {
        zh
    }
}

pub(super) fn open_settings(owner: HWND) -> Result<()> {
    let executable = std::env::current_exe().with_context(|| {
        localized(
            "无法取得 Pixstride 的程序路径",
            "Could not locate the Pixstride executable",
        )
    })?;
    register(HKEY_CURRENT_USER, &executable).with_context(|| {
        localized(
            "登记 Pixstride 文件类型失败",
            "Could not register Pixstride file associations",
        )
    })?;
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
        if crate::i18n::current_locale() == crate::i18n::Locale::En {
            bail!("Could not open Windows Default apps settings (ShellExecuteW returned {status})");
        }
        bail!("无法打开 Windows 的默认应用设置（ShellExecuteW 返回 {status}）");
    }
    Ok(())
}

// 测试传入独占临时根键，走相同的登记路径，不改用户关联，也不通知 Shell。
fn register(root: HKEY, executable: &Path) -> Result<()> {
    let set_value = |key: &str, name: &str, value: Option<&[u16]>| {
        let (registry_key, _) = create_key(root, key, KEY_SET_VALUE)?;
        write_value(registry_key.0, name, value)
            .with_context(|| format!("写入当前用户注册表项 {key} 失败"))
    };
    let set_string =
        |key: &str, name: &str, value: &OsStr| set_value(key, name, Some(&wide(value)));
    let prog_id_key = format!(r"{CLASSES}\{PROG_ID}");
    set_string(&prog_id_key, "", OsStr::new("Pixstride 图片"))?;
    set_value(&prog_id_key, "AllowSilentDefaultTakeOver", None)?;
    // 旧别名保持可直接打开：命令不变，另配通用图标。老用户已有的 UserChoice 指向它，
    // 升级后再点一次登记就会拿到图标；没点也仍能正常打开。
    set_string(
        &format!(r"{prog_id_key}\DefaultIcon"),
        "",
        OsStr::new(&icon_location(executable, Some(super::icons::IMAGE))),
    )?;
    let command = open_command(executable);
    set_value(
        &format!(r"{prog_id_key}\shell\open\command"),
        "",
        Some(&command),
    )?;
    // 每个格式组一个专属 ProgID，指向同一个 exe 的不同图标资源。
    for group in ICON_GROUPS {
        let key = format!(r"{CLASSES}\{}", group.prog_id);
        set_string(&key, "", OsStr::new(group.friendly))?;
        // 和旧别名一样，Windows 推断公共类型的默认程序时跳过此项，用户仍可在打开方式中选择。
        set_value(&key, "AllowSilentDefaultTakeOver", None)?;
        set_string(
            &format!(r"{key}\DefaultIcon"),
            "",
            OsStr::new(&icon_location(executable, group.icon)),
        )?;
        set_value(&format!(r"{key}\shell\open\command"), "", Some(&command))?;
    }
    set_string(CAPABILITIES, "ApplicationName", OsStr::new(APP_NAME))?;
    set_string(
        CAPABILITIES,
        "ApplicationDescription",
        OsStr::new("使用 Pixstride 浏览图片。"),
    )?;
    // 程序图标（资源号 101）供默认应用界面与"应用"条目取图。
    set_string(
        CAPABILITIES,
        "ApplicationIcon",
        OsStr::new(&icon_location(executable, Some(super::icons::APP))),
    )?;
    let associations = format!(r"{CAPABILITIES}\FileAssociations");
    for extension in crate::image::ASSOCIATION_EXTENSIONS {
        // 默认应用按类型选择时落在格式组 ProgID 上；未入组的后缀仍登记通用别名。
        let advertised = icon_group(extension).map_or(PROG_ID, |group| group.prog_id);
        let dotted = format!(".{extension}");
        set_string(&associations, &dotted, OsStr::new(advertised))?;
        let path = format!(r"{CLASSES}\{dotted}\OpenWithProgids");
        let (key, _) = create_key(root, &path, KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        write_value(key.0, advertised, None)?;
        // 先写新候选，再移除旧版本在本后缀下写的零字节 REG_NONE。保留别名本身和其他值。
        if advertised != PROG_ID && value_info(key.0, PROG_ID)? == Some((REG_NONE, 0)) {
            let old = wide(OsStr::new(PROG_ID));
            // SAFETY: key 是上面查询过且持有写权限的同一键，old 在调用结束前有效并以 NUL 结尾。
            let status = unsafe { RegDeleteValueW(key.0, PCWSTR(old.as_ptr())) };
            if status != ERROR_FILE_NOT_FOUND {
                status
                    .ok()
                    .with_context(|| format!("无法移除 {path} 下的旧候选"))?;
            }
        }
    }
    // 只有所有候选类型已经就位，才向默认应用设置公布 Capabilities。
    set_string(REGISTERED_APPS, APP_NAME, OsStr::new(CAPABILITIES))
}

pub(super) fn add_explorer_verb() -> Result<()> {
    let executable = std::env::current_exe().with_context(|| {
        localized(
            "无法取得 Pixstride 的程序路径",
            "Could not locate the Pixstride executable",
        )
    })?;
    update_explorer_verb(|root| register_explorer_verb(root, &executable))
}

pub(super) fn remove_explorer_verb() -> Result<()> {
    update_explorer_verb(unregister_explorer_verb)
}

fn update_explorer_verb(update: impl FnOnce(HKEY) -> Result<()>) -> Result<()> {
    let directory = user_state_dir().with_context(|| {
        localized(
            "无法定位用户设置目录",
            "Could not locate the user settings folder",
        )
    })?;
    fs::create_dir_all(&directory).with_context(|| {
        localized(
            "无法创建用户设置目录",
            "Could not create the user settings folder",
        )
    })?;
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
        if let Some(key) = open_for_query(root, &path)?
            && !owns_explorer_verb(key.0, PCWSTR::null())?
        {
            return Err(ExplorerVerbConflict { extension }.into());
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
        } else if !owns_explorer_verb(key.0, PCWSTR::null())? {
            return Err(ExplorerVerbConflict { extension }.into());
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

fn open_for_query(root: HKEY, path: &str) -> Result<Option<RegistryKey>> {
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
    status.ok().context("无法打开注册表项进行查询")?;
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

fn value_info(key: HKEY, name: &str) -> Result<Option<(REG_VALUE_TYPE, u32)>> {
    let name = wide(OsStr::new(name));
    let mut kind = REG_VALUE_TYPE::default();
    let mut size = 0;
    // SAFETY: 调用方在查询期间持有可读键，名称以 NUL 结尾，只向栈变量写入类型和字节数。
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok().context("无法查询关联候选的类型和长度")?;
    Ok(Some((kind, size)))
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

/// 当前系统的内部版本号（`CurrentBuildNumber`）。读不到回 `None`——调用方不许拿猜的号做判断。
/// 设置窗口「关于」页那一行也用同一个出处，免得两处各读一次注册表、各写一份兜底。
pub(super) fn windows_build() -> Option<u32> {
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

/// `HKCU\Software\Classes\.{后缀}\UserChoice` 这个 shell 关联处理器的 CLSID。
/// 只在内存里用于 `AssocCreate`，不涉及任何写入。
const ASSOC_HANDLER_CLSID: GUID = GUID {
    data1: 0x4720_83B0,
    data2: 0xC522,
    data3: 0x11CF,
    data4: [0x87, 0x63, 0x00, 0x60, 0x8C, 0xC0, 0x2F, 0x24],
};

/// 查询结果里可读出的最大字符数。友好应用名和 ProgID 都远小于它；超出即视为读不到，
/// 由调用方落到「未知」，不做截断猜测。
const PROBE_BUFFER: usize = 1024;

/// 单个后缀的原始归属事实。三态判定不在这里做——那是 `src/window/settings.rs` 的纯函数职责，
/// 这里只负责「Windows 说了什么」，包括「Windows 没说清」（`read_failed`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssociationProbe {
    /// 不带点的小写后缀，与 `crate::image::ASSOCIATION_EXTENSIONS` 同序同值。
    pub(crate) extension: &'static str,
    /// 生效的 ProgID。优先取用户显式选择的 `UserChoice\ProgID`，取不到再取 shell 解析结果。
    pub(crate) prog_id: Option<String>,
    /// 系统给出的友好应用名，例如「照片」或 `Photos`。可能为空（应用没登记友好名）。
    pub(crate) friendly_app: Option<String>,
    /// 读取过程出错（权限被拒、值类型不对、缓冲区不足、shell 查询失败）。为真时界面必须显示未知。
    pub(crate) read_failed: bool,
}

/// 只读查询全部候选后缀的当前归属。注册表与 shell 查询可能慢，调用方应放到后台线程，
/// 见 `src/window/settings.rs` 的 `start_probe`。
pub(crate) fn probe_all() -> Vec<AssociationProbe> {
    let _apartment = Apartment::initialize();
    crate::image::ASSOCIATION_EXTENSIONS
        .iter()
        .map(|extension| probe(extension))
        .collect()
}

/// `UserChoice` 读不到（键或值不存在）时走 shell 兜底，因此该后缀的最终状态。
fn probe(extension: &'static str) -> AssociationProbe {
    let user_choice = match read_user_choice_prog_id(extension) {
        Ok(value) => value,
        // `UserChoice` 存在但读坏（拒绝访问、类型不对、超长）时不能拿兜底结果冒充归属：
        // 那正是最容易把「别的程序」显示成「Pixstride」的场合，直接判未知。
        Err(_) => {
            return AssociationProbe {
                extension,
                prog_id: None,
                friendly_app: None,
                read_failed: true,
            };
        }
    };
    if let Some(prog_id) = user_choice {
        // 用户显式选过默认程序：ProgID 是权威值，友好名只是给界面用的补充，取不到也不算失败。
        return AssociationProbe {
            extension,
            prog_id: Some(prog_id),
            friendly_app: friendly_app_name(extension),
            read_failed: false,
        };
    }
    // 没有 UserChoice：可能系统装了默认关联，也可能这个后缀根本没人接管。
    let friendly = friendly_app_name(extension);
    let resolved = assoc_string(ASSOCSTR_PROGID, extension);
    let read_failed = friendly.is_none() && resolved.is_none();
    AssociationProbe {
        extension,
        prog_id: resolved,
        friendly_app: friendly,
        read_failed,
    }
}

/// 读 `HKCU\Software\Classes\.{后缀}\UserChoice` 的 `ProgID`。
/// `Ok(None)` 表示键或值不存在（正常情况），`Err` 表示读取出错（必须显示未知）。
fn read_user_choice_prog_id(extension: &str) -> Result<Option<String>> {
    let path = wide(OsStr::new(&format!(r"{CLASSES}\.{extension}\UserChoice")));
    let mut handle = HKEY::default();
    // SAFETY: path 以 NUL 结尾；handle 由系统在调用期间写入。
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut handle,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    status.ok().context("无法打开 UserChoice 项")?;
    let key = RegistryKey(handle);
    let mut buffer = [0u16; PROBE_BUFFER];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: key 是本函数刚打开的句柄；name 以 NUL 结尾；buffer 与 bytes 在本次调用期间可写，
    // bytes 初值是缓冲区字节数，系统会回写实际所需大小。
    let status = unsafe {
        RegGetValueW(
            key.0,
            PCWSTR::null(),
            w!("ProgID"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    if status == ERROR_MORE_DATA {
        bail!("UserChoice 的 ProgID 超出查询缓冲区");
    }
    status.ok().context("无法读取 UserChoice 的 ProgID")?;
    let chars = (bytes as usize).saturating_sub(1).min(PROBE_BUFFER);
    let value =
        String::from_utf16(&buffer[..chars]).context("UserChoice 的 ProgID 不是合法 UTF-16")?;
    Ok(Some(value).filter(|text| !text.trim().is_empty()))
}

/// 友好应用名：先问 `IQueryAssociations`（它会带资源串与本地化），失败再问 `AssocQueryStringW`。
fn friendly_app_name(extension: &str) -> Option<String> {
    query_friendly_name(extension).or_else(|| assoc_string(ASSOCSTR_FRIENDLYAPPNAME, extension))
}

fn query_friendly_name(extension: &str) -> Option<String> {
    let associations: IQueryAssociations = unsafe { AssocCreate(ASSOC_HANDLER_CLSID) }.ok()?;
    let dotted = wide(OsStr::new(&format!(".{extension}")));
    // SAFETY: dotted 以 NUL 结尾且在调用期间存活；后两个参数是显式的空句柄，表示「按后缀解析」。
    unsafe { associations.Init(ASSOCF::default(), PCWSTR(dotted.as_ptr()), None, None) }.ok()?;
    let mut buffer = [0u16; PROBE_BUFFER];
    let mut chars = PROBE_BUFFER as u32;
    // SAFETY: buffer 与 chars 在本次调用期间可写，chars 初值是缓冲区字符数；
    // pszextra 传空表示使用 Init 里的后缀，verb 由友好名查询自身决定。
    let status = unsafe {
        associations.GetString(
            ASSOCF::default(),
            ASSOCSTR_FRIENDLYAPPNAME,
            PCWSTR::null(),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut chars,
        )
    };
    if status.is_err() {
        return None;
    }
    let end = (chars as usize).saturating_sub(1).min(PROBE_BUFFER);
    let name = String::from_utf16(&buffer[..end]).ok()?;
    Some(name).filter(|text| !text.trim().is_empty())
}

/// `AssocQueryStringW` 的单次读取。返回 `None` 表示系统给不出答案（无关联或缓冲区不足）。
fn assoc_string(kind: ASSOCSTR, extension: &str) -> Option<String> {
    let dotted = wide(OsStr::new(&format!(".{extension}")));
    let mut buffer = [0u16; PROBE_BUFFER];
    let mut chars = PROBE_BUFFER as u32;
    // SAFETY: dotted 以 NUL 结尾且调用期间有效；buffer/chars 是本次调用的可写缓冲区，
    // chars 初值为字符容量。pszextra 传空表示默认动词 open。
    let status = unsafe {
        AssocQueryStringW(
            ASSOCF::default(),
            kind,
            PCWSTR(dotted.as_ptr()),
            PCWSTR::null(),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut chars,
        )
    };
    if status.is_err() {
        return None;
    }
    let end = (chars as usize).saturating_sub(1).min(PROBE_BUFFER);
    let text = String::from_utf16(&buffer[..end]).ok()?;
    Some(text).filter(|value| !value.trim().is_empty())
}

/// COM 套间守卫。`AssocCreate` 是 OLE 对象工厂，未初始化套间时创建直接失败，
/// 于是友好名整条兜底链都会落到「未知」——那是假阴性，必须先把套间初始化好。
///
/// `pub(super)`：设置窗口的文件夹选择器（`IFileOpenDialog`）同样需要套间，
/// 两边共用一个守卫，免得同一件事在 `window` 下写两遍、哪天只改了一边。
pub(super) struct Apartment;

impl Apartment {
    pub(super) fn initialize() -> Option<Self> {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        // SAFETY: 本函数只在工作线程入口调用一次；pvreserved 必须为 None。
        let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // S_FALSE 表示该线程早已初始化过套间，此时与本结构配对的 CoUninitialize 仍是安全收敛。
        // 套间状态由线程自己持有，结构体不需要记住 HRESULT。
        status.is_ok().then_some(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        use windows::Win32::System::Com::CoUninitialize;
        // SAFETY: 只有 initialize 判定套间归本线程所有（返回 S_OK/S_FALSE）才会构造本结构。
        unsafe { CoUninitialize() };
    }
}

/// 1.0 验收补充用例：只读侧的关联契约（候选类型可打开、注册表标识稳定、版本探测可用）。
#[cfg(test)]
#[path = "associations_contract_tests.rs"]
mod contract_tests;

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, time::SystemTime};

    use windows::Win32::System::Registry::{KEY_ALL_ACCESS, RegQueryInfoKeyW};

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
    fn open_with_matches_capabilities_and_requires_explicit_choice() -> Result<()> {
        let scratch = ScratchRegistry::new()?;
        let root = scratch.key.0;
        let exe = Path::new(concat!("C:", r"\图片 工具\pixstride.exe"));
        register(root, exe)?;
        // 空临时树上登记后不应出现 Explorer 保存用户默认选择的分支。
        let choices = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts";
        assert!(open_for_query(root, choices)?.is_none());
        let marker = Some((REG_NONE, 0));
        for ext in crate::image::ASSOCIATION_EXTENSIONS {
            let id = icon_group(ext).unwrap().prog_id;
            let path = format!(r"{CLASSES}\.{ext}\OpenWithProgids");
            assert_eq!(
                query_string(
                    root,
                    &format!(r"{CAPABILITIES}\FileAssociations"),
                    &format!(".{ext}")
                )?
                .as_deref(),
                Some(id)
            );
            let key = open_for_query(root, &path)?.unwrap();
            assert_eq!(value_info(key.0, id)?, marker, "{ext}");
            let mut count = 0;
            // SAFETY: key 持有可查询的临时键，count 在调用期间可写，未请求其他输出。
            unsafe {
                RegQueryInfoKeyW(
                    key.0,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(&mut count),
                    None,
                    None,
                    None,
                    None,
                )
            }
            .ok()?;
            assert_eq!(count, 1, "{ext}");
        }
        for id in ICON_GROUPS
            .iter()
            .map(|group| group.prog_id)
            .chain([PROG_ID])
        {
            let key = open_for_query(root, &format!(r"{CLASSES}\{id}"))?.unwrap();
            assert_eq!(value_info(key.0, "AllowSilentDefaultTakeOver")?, marker);
        }
        assert_eq!(
            query_string(root, &format!(r"{CLASSES}\Pixstride.Ico\DefaultIcon"), "")?.as_deref(),
            Some("%1")
        );
        Ok(())
    }

    #[test]
    fn open_with_upgrade_removes_only_the_old_empty_marker() -> Result<()> {
        let scratch = ScratchRegistry::new()?;
        let root = scratch.key.0;
        let path = |ext: &str| format!(r"{CLASSES}\.{ext}\OpenWithProgids");
        let (png, _) = create_key(root, &path("png"), KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        write_value(png.0, PROG_ID, None)?;
        write_value(png.0, "Another.Image", None)?;
        let (jpg, _) = create_key(root, &path("jpg"), KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        write_value(jpg.0, PROG_ID, Some(&[0]))?;
        let (gif, _) = create_key(root, &path("gif"), KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        // SAFETY: gif 只指向临时树，值名是静态宽字符串，单字节数据在调用期间有效。
        unsafe { RegSetValueExW(gif.0, w!("Pixstride.Image"), None, REG_NONE, Some(&[42])) }
            .ok()?;
        let exe = Path::new(concat!("C:", r"\移动 后\pixstride.exe"));
        for _ in 0..2 {
            register(root, exe)?;
            assert_eq!(value_info(png.0, PROG_ID)?, None);
            assert_eq!(value_info(png.0, "Pixstride.Png")?, Some((REG_NONE, 0)));
            assert_eq!(value_info(png.0, "Another.Image")?, Some((REG_NONE, 0)));
            assert_eq!(value_info(jpg.0, PROG_ID)?, Some((REG_SZ, 2)));
            assert_eq!(value_info(gif.0, PROG_ID)?, Some((REG_NONE, 1)));
            let alias = format!(r"{CLASSES}\{PROG_ID}");
            assert_eq!(
                query_string(root, &format!(r"{alias}\shell\open\command"), "")?,
                Some(format!("\"{}\" \"%1\"", exe.display()))
            );
            assert_eq!(
                query_string(root, &format!(r"{alias}\DefaultIcon"), "")?,
                Some(format!("{},-102", exe.display()))
            );
        }
        Ok(())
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
            anyhow::ensure!(created, "测试注册表项已存在");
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
