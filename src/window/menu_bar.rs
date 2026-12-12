//! 原生菜单条和设置子菜单，命令交还给主消息循环。

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, DestroyMenu, HMENU,
            MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SetMenu,
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    app::{WindowAction, WindowContext, reading::ReadingMode},
    image::navigation::{FolderDirection, SortKey},
    settings::{Preference, Preferences},
    view_transform::ViewMode,
};

const ASSOCIATIONS: u32 = 100;
const INPUT_SETTINGS: u32 = 105;
const ADD_EXPLORER_OPEN: u32 = 106;
const REMOVE_EXPLORER_OPEN: u32 = 107;
type MenuItem = (u32, PCWSTR, WindowAction);
const BROWSE: &[MenuItem] = &[
    (200, w!("跳转到图片…"), WindowAction::JumpToImage),
    (201, w!("最近文件夹…"), WindowAction::RecentFolders),
    (
        202,
        w!("上一个文件夹"),
        WindowAction::Folder(FolderDirection::Previous),
    ),
    (
        203,
        w!("下一个文件夹"),
        WindowAction::Folder(FolderDirection::Next),
    ),
    (
        204,
        w!("上级文件夹"),
        WindowAction::Folder(FolderDirection::Parent),
    ),
    (210, w!("按文件名排序"), WindowAction::SortBy(SortKey::Name)),
    (
        211,
        w!("按修改日期排序"),
        WindowAction::SortBy(SortKey::Modified),
    ),
    (
        212,
        w!("按文件大小排序"),
        WindowAction::SortBy(SortKey::Size),
    ),
    (
        213,
        w!("按扩展名排序"),
        WindowAction::SortBy(SortKey::Extension),
    ),
    (214, w!("倒序"), WindowAction::ReverseSort),
];
const VIEW: &[MenuItem] = &[
    (
        250,
        w!("适应窗口"),
        WindowAction::SetViewMode(ViewMode::Fit),
    ),
    (
        251,
        w!("只缩小大图"),
        WindowAction::SetViewMode(ViewMode::FitLargeOnly),
    ),
    (
        252,
        w!("适应宽度"),
        WindowAction::SetViewMode(ViewMode::FitWidth),
    ),
    (
        253,
        w!("适应高度"),
        WindowAction::SetViewMode(ViewMode::FitHeight),
    ),
    (
        254,
        w!("原始像素 1:1"),
        WindowAction::SetViewMode(ViewMode::NativePixels),
    ),
    (255, w!("锁定缩放比例"), WindowAction::ToggleZoomLock),
    (256, w!("图片信息…"), WindowAction::ImageInfo),
];
const READING: &[MenuItem] = &[
    (
        300,
        w!("普通浏览"),
        WindowAction::ReadingMode(ReadingMode::Off),
    ),
    (
        301,
        w!("漫画阅读 · 从左向右"),
        WindowAction::ReadingMode(ReadingMode::LeftToRight),
    ),
    (
        302,
        w!("漫画阅读 · 从右向左"),
        WindowAction::ReadingMode(ReadingMode::RightToLeft),
    ),
    (310, w!("幻灯片 · 3 秒"), WindowAction::Slideshow(Some(3))),
    (311, w!("幻灯片 · 5 秒"), WindowAction::Slideshow(Some(5))),
    (312, w!("幻灯片 · 10 秒"), WindowAction::Slideshow(Some(10))),
    (313, w!("停止幻灯片"), WindowAction::Slideshow(None)),
];
const SECTIONS: &[(PCWSTR, &[MenuItem])] = &[
    (w!("浏览(&B)"), BROWSE),
    (w!("查看(&V)"), VIEW),
    (w!("阅读(&R)"), READING),
];

#[derive(Clone, Copy)]
pub(super) struct MenuState {
    preferences: Preferences,
    view: ViewMode,
    lock_zoom: bool,
    reading: ReadingMode,
    slide_interval: Option<u32>,
}

impl From<&WindowContext> for MenuState {
    fn from(context: &WindowContext) -> Self {
        Self {
            preferences: context.preferences,
            view: context.shared.current_snapshot().view_mode,
            lock_zoom: context.shared.zoom_locked(),
            reading: context.reader.mode,
            slide_interval: context.reader.interval,
        }
    }
}

const SETTINGS: &[(u32, PCWSTR, Preference)] = &[
    (101, w!("记住窗口位置和大小"), Preference::RememberWindow),
    (102, w!("默认用原始像素 1:1"), Preference::NativePixels),
    (103, w!("默认用最近邻取样"), Preference::Nearest),
    (104, w!("移入回收站前确认"), Preference::ConfirmRecycle),
];

pub(super) fn action(id: u32) -> Option<WindowAction> {
    if id == ASSOCIATIONS {
        return Some(WindowAction::FileAssociations);
    }
    if id == INPUT_SETTINGS {
        return Some(WindowAction::ConfigureInput);
    }
    if id == ADD_EXPLORER_OPEN || id == REMOVE_EXPLORER_OPEN {
        return Some(WindowAction::SetExplorerOpenCommand(
            id == ADD_EXPLORER_OPEN,
        ));
    }
    if let Some((_, _, action)) = SECTIONS
        .iter()
        .flat_map(|(_, items)| items.iter())
        .find(|(command, _, _)| *command == id)
    {
        return Some(action.clone());
    }
    SETTINGS
        .iter()
        .find(|(command, _, _)| *command == id)
        .map(|(_, _, preference)| WindowAction::TogglePreference(*preference))
}

struct OwnedMenu(HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        // SAFETY: 菜单仍由当前对象持有，尚未转交给窗口或上级菜单。
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

impl OwnedMenu {
    fn append_popup(parent: HMENU, label: PCWSTR, child: Self) -> Result<()> {
        // SAFETY: 两个菜单句柄由当前线程独占，label 由调用方传入静态宽字符串。
        unsafe { AppendMenuW(parent, MF_POPUP, child.0.0 as usize, label) }?;
        // Windows 在销毁上级菜单时同时销毁子菜单。
        std::mem::forget(child);
        Ok(())
    }
}

fn settings_popup(state: MenuState) -> Result<OwnedMenu> {
    // SAFETY: 创建独立的菜单句柄，当前线程负责销毁或转交。
    let menu = OwnedMenu(unsafe { CreatePopupMenu() }?);
    // SAFETY: 句柄由 menu 持有，菜单标签为静态宽字符串。
    unsafe {
        AppendMenuW(
            menu.0,
            MF_STRING,
            ASSOCIATIONS as usize,
            w!("Windows 默认应用…"),
        )?;
        AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
        for &(id, label, _) in SETTINGS {
            AppendMenuW(menu.0, MF_STRING, id as usize, label)?;
        }
        AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
        AppendMenuW(
            menu.0,
            MF_STRING,
            INPUT_SETTINGS as usize,
            w!("键盘和鼠标…"),
        )?;
        AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
        AppendMenuW(
            menu.0,
            MF_STRING,
            ADD_EXPLORER_OPEN as usize,
            w!("添加右键打开入口"),
        )?;
        AppendMenuW(
            menu.0,
            MF_STRING,
            REMOVE_EXPLORER_OPEN as usize,
            w!("移除右键打开入口"),
        )?;
    }
    update_checks(menu.0, state);
    Ok(menu)
}

pub(super) fn update_checks(menu: HMENU, state: MenuState) {
    for &(id, _, preference) in SETTINGS {
        update_check(menu, id, state.preferences.enabled(preference));
    }
    for &(id, _, ref command) in SECTIONS.iter().flat_map(|(_, items)| items.iter()) {
        let checked = match *command {
            WindowAction::SortBy(key) => state.preferences.sort.key == key,
            WindowAction::ReverseSort => state.preferences.sort.reverse,
            WindowAction::SetViewMode(mode) => state.view == mode,
            WindowAction::ToggleZoomLock => state.lock_zoom,
            WindowAction::ReadingMode(mode) => state.reading == mode,
            WindowAction::Slideshow(Some(seconds)) => state.slide_interval == Some(seconds),
            _ => continue,
        };
        update_check(menu, id, checked);
    }
}

fn update_check(menu: HMENU, id: u32, enabled: bool) {
    let check = if enabled { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: 句柄属于当前 UI 线程；未包含该命令的菜单会忽略请求。
    unsafe { CheckMenuItem(menu, id, (MF_BYCOMMAND | check).0) };
}

pub(super) fn append_sections(menu: HMENU, state: MenuState) -> Result<()> {
    OwnedMenu::append_popup(menu, w!("设置(&S)"), settings_popup(state)?)?;
    for &(name, commands) in SECTIONS {
        // SAFETY: 新建子菜单，当前线程持有，直到转交给调用方的菜单。
        let submenu = OwnedMenu(unsafe { CreatePopupMenu() }?);
        for &(id, title, _) in commands {
            // SAFETY: submenu 属于当前线程，title 指向静态字符串。
            unsafe { AppendMenuW(submenu.0, MF_STRING, id as usize, title) }?;
        }
        update_checks(submenu.0, state);
        OwnedMenu::append_popup(menu, name, submenu)?;
    }
    Ok(())
}

pub(super) fn install(hwnd: HWND, state: MenuState) -> Result<()> {
    // SAFETY: 这些新建菜单在转交前由当前线程持有。
    let bar = OwnedMenu(unsafe { CreateMenu() }?);
    // SAFETY: 新建子菜单，调用方负责转交或销毁。
    let file = OwnedMenu(unsafe { CreatePopupMenu() }?);
    // SAFETY: 句柄由 file 持有，标签为静态宽字符串。
    unsafe {
        AppendMenuW(
            file.0,
            MF_STRING,
            super::OPEN_COMMAND as usize,
            w!("打开图片或压缩包…"),
        )
    }?;
    OwnedMenu::append_popup(bar.0, w!("文件(&F)"), file)?;
    append_sections(bar.0, state)?;
    // SAFETY: hwnd 属于当前 UI 线程，SetMenu 成功后由窗口持有菜单。
    unsafe { SetMenu(hwnd, Some(bar.0)) }.context("无法安装主窗口菜单")?;
    std::mem::forget(bar);
    Ok(())
}
