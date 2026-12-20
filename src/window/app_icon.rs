//! 主窗口和顶层对话框使用程序图标。窗口类提供默认图标，窗口实例按所在屏幕的 DPI 选尺寸。

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetSystemMetricsForDpi,
            WindowsAndMessaging::{
                HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadIconW, LoadImageW,
                SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, WM_CREATE,
                WM_DPICHANGED, WM_INITDIALOG, WM_SETICON,
            },
        },
    },
    core::PCWSTR,
};

use super::{icons, window_dpi};

// MAKEINTRESOURCEW 把 16 位资源号放在指针低位，User32 不会把它当作字符串解引用。
const APP_ICON: PCWSTR = PCWSTR(icons::APP as *const u16);

pub(super) fn class_icon(instance: HINSTANCE) -> HICON {
    // SAFETY: instance 是当前 exe 的模块句柄，LoadIconW 返回的共享图标随模块存活。
    unsafe { LoadIconW(Some(instance), APP_ICON) }.unwrap_or_default()
}

pub(super) fn on_message(hwnd: HWND, message: u32, wparam: WPARAM) {
    let dpi = match message {
        WM_CREATE | WM_INITDIALOG => window_dpi(hwnd),
        WM_DPICHANGED => u32::from(wparam.0 as u16),
        _ => return,
    };
    // SAFETY: 查询当前 exe，借用的模块句柄在所有窗口销毁后才失效。
    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    for (slot, cx, cy) in [
        (ICON_BIG, SM_CXICON, SM_CYICON),
        (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
    ] {
        // SAFETY: 两项指标均为系统图标尺寸，DPI 来自当前窗口或其缩放消息。
        let (width, height) = unsafe {
            (
                GetSystemMetricsForDpi(cx, dpi),
                GetSystemMetricsForDpi(cy, dpi),
            )
        };
        if width <= 0 || height <= 0 {
            continue;
        }
        // SAFETY: APP_ICON 指向当前 exe 的图标组编号。LR_SHARED 让 User32 管理句柄，
        // 替换图标或销毁窗口时不能调用 DestroyIcon，其他窗口可能还在使用同一句柄。
        let icon = unsafe {
            LoadImageW(
                Some(HINSTANCE(module.0)),
                APP_ICON,
                IMAGE_ICON,
                width,
                height,
                LR_SHARED,
            )
        };
        // 某个尺寸加载失败时保留原图标或窗口类的默认图标。
        if let Ok(icon) = icon {
            // SAFETY: hwnd 属于当前 UI 线程，消息同步发送，共享图标在返回后仍然有效。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(slot as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}

#[cfg(all(test, target_env = "msvc"))]
pub(super) fn assert_window_icons(hwnd: HWND, dpi: u32) {
    use windows::Win32::{
        Graphics::Gdi::DeleteObject,
        UI::WindowsAndMessaging::{GetIconInfoExW, ICONINFOEXW, WM_GETICON},
    };

    for (slot, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        // SAFETY: 测试线程持有隐藏窗口，读取的图标在本次检查期间仍由窗口引用。
        let handle = unsafe { SendMessageW(hwnd, WM_GETICON, Some(WPARAM(slot as usize)), None) };
        assert_ne!(handle.0, 0);
        let mut info = ICONINFOEXW {
            cbSize: size_of::<ICONINFOEXW>() as u32,
            ..Default::default()
        };
        // SAFETY: handle 来自 WM_GETICON，info 是已填写长度的可写结构。
        assert!(unsafe { GetIconInfoExW(HICON(handle.0 as _), &mut info) }.as_bool());
        for bitmap in [info.hbmMask, info.hbmColor] {
            if !bitmap.is_invalid() {
                // SAFETY: GetIconInfoExW 创建的位图副本归调用方，未选入任何设备上下文。
                let _ = unsafe { DeleteObject(bitmap.into()) };
            }
        }
        assert_eq!(info.wResID, icons::APP);
        // SAFETY: 测试只查询指定 DPI 的系统尺寸。图标热点在中心，奇数边长向下取整。
        let width = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        assert_eq!(info.xHotspot, width as u32 / 2);
    }
}

#[cfg(all(test, target_env = "msvc"))]
#[test]
fn all_icon_groups_load_from_executable() {
    // SAFETY: 当前测试 exe 与产品通过同一构建脚本链接图标资源。
    let module = unsafe { GetModuleHandleW(None) }.unwrap();
    for id in 101u16..=109 {
        // SAFETY: id 是 16 位整数资源号，LoadIconW 返回共享图标，无需销毁。
        unsafe { LoadIconW(Some(HINSTANCE(module.0)), PCWSTR(id as *const u16)) }
            .unwrap_or_else(|error| panic!("无法加载图标组 {id}：{error}"));
    }
}
