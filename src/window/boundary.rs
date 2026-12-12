//! 在目录首尾提供继续浏览的选项。
//!
//! 定稿形态是"紧凑选项"：每行一个目的地并写明按键，`F` 回到另一端、`D` 换相邻文件夹、
//! `Esc` 留在当前这张。`Esc` 由对话框管理器天然支持（`IDCANCEL`），`F` 与 `D` 在这里自己接管
//! 裸按键——按钮助记符要按住 Alt 才生效，而用户看到的提示就是一个字母，提示与行为不能分叉。

use anyhow::Result;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{VK_D, VK_F},
        WindowsAndMessaging::{
            BS_DEFPUSHBUTTON, EndDialog, IDCANCEL, IDNO, IDYES, WM_COMMAND, WS_TABSTOP,
        },
    },
};

use super::dialog_template::{BUTTON, DialogTemplate};
use crate::i18n::{TextKey, formatted, t};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Wrap,
    Folder,
}

/// 边界选项里的固定按键提示。它们只在对话框内生效，不参与用户的键位定制：
/// 允许换绑就会出现"提示写着 D 但按 D 没反应"，比不能改更糟。
const WRAP_KEY: char = 'F';
const FOLDER_KEY: char = 'D';
const STAY_KEY: &str = "Esc";

pub(crate) fn ask(hwnd: HWND, forward: bool, wrap: bool, folder: bool) -> Result<Option<Choice>> {
    let title = if forward {
        t(TextKey::BoundaryLastTitle)
    } else {
        t(TextKey::BoundaryFirstTitle)
    };
    // 目的地与按键同一行：扫一眼就知道按下去会到哪。
    let wrap_label = formatted(
        if forward {
            TextKey::BoundaryWrapForward
        } else {
            TextKey::BoundaryWrapBackward
        },
        &[&WRAP_KEY.to_string()],
    );
    let folder_label = formatted(
        if forward {
            TextKey::BoundaryNextFolder
        } else {
            TextKey::BoundaryPreviousFolder
        },
        &[&FOLDER_KEY.to_string()],
    );
    let stay_label = formatted(TextKey::BoundaryStay, &[STAY_KEY]);

    let rows = 1 + u16::from(wrap) + u16::from(folder);
    let mut template = DialogTemplate::new(title, 208, rows * 23 + 15);
    let mut y: u16 = 8;
    if wrap {
        template.add(
            BUTTON,
            IDYES.0 as u16,
            &wrap_label,
            [8, y, 192, 17],
            WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
        );
        y += 23;
    }
    if folder {
        let style = if wrap {
            WS_TABSTOP.0
        } else {
            WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32
        };
        template.add(BUTTON, IDNO.0 as u16, &folder_label, [8, y, 192, 17], style);
        y += 23;
    }
    template.add(
        BUTTON,
        IDCANCEL.0 as u16,
        &stay_label,
        [8, y, 192, 17],
        WS_TABSTOP.0,
    );
    // SAFETY: hwnd 属于当前 UI 线程；模板里的标签已由 DialogTemplate 拷成 UTF-16，
    // 三个 String 在 run 返回前一直在栈上存活。
    let value = unsafe { template.run(hwnd, Some(dialog_proc), LPARAM(0)) }?;
    Ok(match value as i32 {
        id if id == IDYES.0 && wrap => Some(Choice::Wrap),
        id if id == IDNO.0 && folder => Some(Choice::Folder),
        _ => None,
    })
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    _: LPARAM,
) -> isize {
    // 裸按键直接选定项。`VK_F`/`VK_D` 与提示里那两个字母来自同一组常量，不会各说各话。
    if message == windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN {
        let code = wparam.0 as u32;
        let chosen = if code == VK_F.0 as u32 {
            IDYES.0
        } else if code == VK_D.0 as u32 {
            IDNO.0
        } else {
            return 0;
        };
        // SAFETY: 本线程创建的模态对话框，EndDialog 只结束它自己的循环。
        let _ = unsafe { EndDialog(hwnd, chosen as isize) };
        return 1;
    }
    if message != WM_COMMAND {
        return 0;
    }
    let id = wparam.0 as u16;
    if [IDYES.0, IDNO.0, IDCANCEL.0].contains(&i32::from(id)) {
        // SAFETY: 当前线程创建了模态对话框，id 是选择的按钮 ID。
        let _ = unsafe { EndDialog(hwnd, id as isize) };
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Locale, with_locale};

    /// 每行都得把按键写出来，且模板占位符不能空转（漏替换就是把 `{0}` 丢给用户看）。
    #[test]
    fn every_row_names_its_destination_and_key() {
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                for forward in [true, false] {
                    let title = if forward {
                        t(TextKey::BoundaryLastTitle)
                    } else {
                        t(TextKey::BoundaryFirstTitle)
                    };
                    assert!(!title.trim().is_empty());
                    let wrap_text = formatted(
                        if forward {
                            TextKey::BoundaryWrapForward
                        } else {
                            TextKey::BoundaryWrapBackward
                        },
                        &[&WRAP_KEY.to_string()],
                    );
                    assert!(
                        wrap_text.contains('F') && !wrap_text.contains('{'),
                        "回另一端那行没带上按键：{wrap_text}"
                    );
                    let folder_text = formatted(
                        if forward {
                            TextKey::BoundaryNextFolder
                        } else {
                            TextKey::BoundaryPreviousFolder
                        },
                        &[&FOLDER_KEY.to_string()],
                    );
                    assert!(
                        folder_text.contains('D') && !folder_text.contains('{'),
                        "换文件夹那行没带上按键：{folder_text}"
                    );
                    let stay = formatted(TextKey::BoundaryStay, &[STAY_KEY]);
                    assert!(
                        stay.contains("Esc") && !stay.contains('{'),
                        "停留那行没带上 Esc：{stay}"
                    );
                }
            });
        }
    }

    /// 提示里的字母必须就是处理的那个虚拟键。写错常量时界面会显示 F 而按下去没反应，
    /// 这条用例就是为了让那种错在编译期之外第一时间变红。
    #[test]
    fn hint_keys_match_the_virtual_keys_being_handled() {
        assert_eq!(u32::from(VK_F.0), u32::from(WRAP_KEY as u16));
        assert_eq!(u32::from(VK_D.0), u32::from(FOLDER_KEY as u16));
    }

    /// 两个方向给的目的地不能写反：到最后一张时提示"回到第一张"，反之亦然。
    #[test]
    fn wording_points_to_the_opposite_end() {
        with_locale(Locale::ZhCn, || {
            assert!(
                t(TextKey::BoundaryLastTitle).contains('后'),
                "到末张的标题应说明已经到了最后"
            );
            assert!(
                t(TextKey::BoundaryFirstTitle).contains('第'),
                "到首张的标题应说明已经到了第一张"
            );
            let forward = formatted(TextKey::BoundaryWrapForward, &["F"]);
            let backward = formatted(TextKey::BoundaryWrapBackward, &["F"]);
            assert_ne!(forward, backward, "两个方向的回绕文案一模一样");
        });
    }
}
