//! 在目录首尾提供继续浏览的选项。

use anyhow::Result;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        BS_DEFPUSHBUTTON, EndDialog, IDCANCEL, IDNO, IDYES, WM_COMMAND, WS_TABSTOP,
    },
};

use super::dialog_template::{BUTTON, DialogTemplate};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Wrap,
    Folder,
}

pub(crate) fn ask(hwnd: HWND, forward: bool, wrap: bool, folder: bool) -> Result<Option<Choice>> {
    let (title, wrap_label, folder_label) = if forward {
        ("已到最后一张", "回到第一张(&F)", "下一个文件夹(&D)")
    } else {
        ("已到第一张", "回到最后一张(&F)", "上一个文件夹(&D)")
    };
    let count = 1 + u16::from(wrap) + u16::from(folder);
    let mut template = DialogTemplate::new(title, 160, count * 23 + 15);
    let mut y = 8;
    if wrap {
        template.add(
            BUTTON,
            IDYES.0 as u16,
            wrap_label,
            [8, y, 144, 17],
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
        template.add(BUTTON, IDNO.0 as u16, folder_label, [8, y, 144, 17], style);
        y += 23;
    }
    template.add(
        BUTTON,
        IDCANCEL.0 as u16,
        "停在这张(&C)",
        [8, y, 144, 17],
        WS_TABSTOP.0,
    );
    // SAFETY: hwnd 由当前 UI 线程持有，回调只接收并返回命令 ID。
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
