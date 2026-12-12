//! 文件和目录跳转共用的 Win32 单选列表。

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            BS_DEFPUSHBUTTON, EndDialog, GetDlgItem, IDCANCEL, IDOK, LB_ADDSTRING, LB_GETCURSEL,
            LB_INITSTORAGE, LB_SETCURSEL, LB_SETHORIZONTALEXTENT, LBN_DBLCLK, LBS_NOINTEGRALHEIGHT,
            LBS_NOTIFY, SendMessageW, WM_COMMAND, WM_INITDIALOG, WS_BORDER, WS_HSCROLL, WS_TABSTOP,
            WS_VSCROLL,
        },
    },
};

use super::dialog_template::{BUTTON, DialogTemplate, LISTBOX};

const CHOICES: u16 = 100;

struct InitialList<'a> {
    entries: &'a [String],
    selected: usize,
    error: Option<anyhow::Error>,
}

/// 返回选中项的下标。列表顺序由调用方决定，Esc 或关闭对话框返回 None。
pub(crate) fn choose(
    owner: HWND,
    title: &str,
    entries: &[String],
    initial: usize,
) -> Result<Option<usize>> {
    if entries.is_empty() {
        return Ok(None);
    }
    let mut template = DialogTemplate::new(title, 342, 228);
    template.add(
        LISTBOX,
        CHOICES,
        "",
        [8, 8, 326, 192],
        WS_TABSTOP.0
            | WS_BORDER.0
            | WS_VSCROLL.0
            | WS_HSCROLL.0
            | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
    );
    template.add(
        BUTTON,
        IDOK.0 as u16,
        "打开",
        [226, 207, 50, 14],
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    template.add(
        BUTTON,
        IDCANCEL.0 as u16,
        "取消",
        [284, 207, 50, 14],
        WS_TABSTOP.0,
    );
    let mut state = InitialList {
        entries,
        selected: initial.min(entries.len() - 1),
        error: None,
    };
    // SAFETY: owner 由当前消息循环持有。同步模态窗口结束前 state、entries 均有效。
    let choice = unsafe {
        template.run(
            owner,
            Some(dialog_proc),
            LPARAM((&mut state as *mut InitialList<'_>) as isize),
        )
    }?;
    if let Some(error) = state.error {
        return Err(error);
    }
    Ok(usize::try_from(choice)
        .ok()
        .and_then(|value| value.checked_sub(1))
        .filter(|&index| index < entries.len()))
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // SAFETY: DialogTemplate::run 在 WM_INITDIALOG 中交还有效的 InitialList 指针；
            // populate 不保存它，后续窗口消息不访问此栈变量。
            let state = unsafe { &mut *(lparam.0 as *mut InitialList<'_>) };
            if let Err(error) = populate(dialog, state) {
                state.error = Some(error);
                // SAFETY: modal dialog 尚未返回，由当前 UI 线程负责结束。
                let _ = unsafe { EndDialog(dialog, 0) };
            }
            1
        }
        WM_COMMAND => {
            let command = wparam.0 as u16;
            let notification = (wparam.0 >> 16) as u16;
            let result = if command == IDCANCEL.0 as u16 {
                0
            } else if command == IDOK.0 as u16
                || (command == CHOICES && notification == LBN_DBLCLK as u16)
            {
                // SAFETY: 对话框模板拥有该控件，LB_GETCURSEL 不访问调用方缓冲区。
                let selected = unsafe {
                    GetDlgItem(Some(dialog), i32::from(CHOICES))
                        .map(|list| SendMessageW(list, LB_GETCURSEL, None, None).0)
                };
                let Ok(selected @ 0..) = selected else {
                    return 1;
                };
                selected + 1
            } else {
                return 0;
            };
            // SAFETY: 对话框处于当前 UI 线程上的模态调用中，结果值是下标加一或取消值。
            let _ = unsafe { EndDialog(dialog, result) };
            1
        }
        _ => 0,
    }
}

fn populate(dialog: HWND, state: &InitialList<'_>) -> Result<()> {
    // SAFETY: 当前回调运行于该对话框的所属线程，模板保证存在 list box 控件。
    let list =
        unsafe { GetDlgItem(Some(dialog), i32::from(CHOICES)) }.context("无法打开选择列表")?;
    let storage = state
        .entries
        .iter()
        .map(|entry| entry.len() + 1)
        .sum::<usize>()
        .saturating_mul(2);
    // SAFETY: LB_INITSTORAGE 只读取项数和字节容量两个值；这段初始化不转交任何调用方指针。
    unsafe {
        SendMessageW(
            list,
            LB_INITSTORAGE,
            Some(WPARAM(state.entries.len())),
            Some(LPARAM(storage as isize)),
        );
    }
    let mut wide = Vec::new();
    let mut widest = 0;
    for entry in state.entries {
        wide.clear();
        wide.extend(entry.encode_utf16().chain([0]));
        widest = widest.max(wide.len());
        // SAFETY: 普通 list box 同步复制以 NUL 结尾的标签。缓冲在调用返回前保持不变。
        let added = unsafe {
            SendMessageW(
                list,
                LB_ADDSTRING,
                None,
                Some(LPARAM(wide.as_ptr() as isize)),
            )
            .0
        };
        if added < 0 {
            bail!("选择列表无法容纳全部项目");
        }
    }
    // SAFETY: dialog 与 list 都属于当前回调线程，以下查询和消息只使用整数参数。
    unsafe {
        let dpi = GetDpiForWindow(dialog) as usize;
        let extent = widest.saturating_mul(dpi).saturating_mul(9) / 72;
        SendMessageW(list, LB_SETHORIZONTALEXTENT, Some(WPARAM(extent)), None);
        SendMessageW(list, LB_SETCURSEL, Some(WPARAM(state.selected)), None);
    }
    Ok(())
}
