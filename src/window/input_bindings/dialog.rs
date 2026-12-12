//! 键鼠设置对话框。取消时舍弃草稿，确定时检查组合键冲突。

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::Input::KeyboardAndMouse::EnableWindow,
        UI::WindowsAndMessaging::{
            BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CB_ADDSTRING,
            CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, EndDialog, GWLP_USERDATA,
            GetDlgItem, GetWindowLongPtrW, IDCANCEL, IDOK, SendDlgItemMessageW, SetDlgItemTextW,
            SetWindowLongPtrW, WM_COMMAND, WM_INITDIALOG, WS_TABSTOP, WS_VSCROLL,
        },
    },
    core::PCWSTR,
};

use super::{ACTIONS, Assignment, Configuration, DoubleClick, KeyChord, PanButton, Wheel};
use crate::window::dialog_template::{BUTTON, COMBOBOX, DialogTemplate, STATIC};

const ACTION: u16 = 200;
const KEY: u16 = 201;
const CONTROL: u16 = 202;
const SHIFT: u16 = 203;
const WHEEL: u16 = 204;
const DOUBLE_CLICK: u16 = 205;
const PAN: u16 = 206;
const DETAILS: u16 = 207;
const RESET: u16 = 208;
const SAVE: u16 = IDOK.0 as u16;
const CANCEL: u16 = IDCANCEL.0 as u16;

pub(super) const KEYS: &[(u32, &str)] = &[
    (0x41, "A"),
    (0x42, "B"),
    (0x43, "C"),
    (0x44, "D"),
    (0x45, "E"),
    (0x46, "F"),
    (0x47, "G"),
    (0x48, "H"),
    (0x49, "I"),
    (0x4a, "J"),
    (0x4b, "K"),
    (0x4c, "L"),
    (0x4d, "M"),
    (0x4e, "N"),
    (0x4f, "O"),
    (0x50, "P"),
    (0x51, "Q"),
    (0x52, "R"),
    (0x53, "S"),
    (0x54, "T"),
    (0x55, "U"),
    (0x56, "V"),
    (0x57, "W"),
    (0x58, "X"),
    (0x59, "Y"),
    (0x5a, "Z"),
    (0x30, "0"),
    (0x31, "1"),
    (0x32, "2"),
    (0x33, "3"),
    (0x34, "4"),
    (0x35, "5"),
    (0x36, "6"),
    (0x37, "7"),
    (0x38, "8"),
    (0x39, "9"),
    (0x25, "左方向键"),
    (0x26, "上方向键"),
    (0x27, "右方向键"),
    (0x28, "下方向键"),
    (0x21, "Page Up"),
    (0x22, "Page Down"),
    (0x24, "Home"),
    (0x23, "End"),
    (0x20, "空格"),
    (0x08, "退格"),
    (0x2d, "Insert"),
    (0xbb, "+"),
    (0xbd, "-"),
    (0xbc, ","),
    (0xbe, "."),
    (0x70, "F1"),
    (0x71, "F2"),
    (0x72, "F3"),
    (0x73, "F4"),
    (0x74, "F5"),
    (0x75, "F6"),
    (0x76, "F7"),
    (0x77, "F8"),
    (0x78, "F9"),
    (0x7b, "F12"),
];

struct Draft {
    value: Configuration,
    action: usize,
}

pub(super) fn show(owner: HWND, configuration: Configuration) -> Result<Option<Configuration>> {
    let mut draft = Draft {
        value: configuration,
        action: 0,
    };
    // SAFETY: owner 由调用者的 UI 线程持有，draft 在同步模态调用期间不会离开栈。
    let outcome = unsafe {
        template().run(
            owner,
            Some(handle),
            LPARAM((&mut draft as *mut Draft) as isize),
        )
    }?;
    Ok((outcome == SAVE as isize).then_some(draft.value))
}

fn template() -> DialogTemplate {
    let mut dialog = DialogTemplate::new("快捷键与鼠标", 286, 165);
    let label = |dialog: &mut DialogTemplate, text, y| {
        dialog.add(STATIC, u16::MAX, text, [10, y, 61, 11], 0)
    };
    let combo = |dialog: &mut DialogTemplate, id, y, w| {
        dialog.add(
            COMBOBOX,
            id,
            "",
            [73, y, w, 110],
            WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        );
    };
    label(&mut dialog, "快捷键命令", 13);
    combo(&mut dialog, ACTION, 10, 203);
    label(&mut dialog, "按键", 34);
    combo(&mut dialog, KEY, 31, 126);
    for (id, text, x, w) in [(CONTROL, "Ctrl", 207, 31), (SHIFT, "Shift", 241, 34)] {
        dialog.add(
            BUTTON,
            id,
            text,
            [x, 33, w, 13],
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        );
    }
    label(&mut dialog, "滚轮", 59);
    combo(&mut dialog, WHEEL, 56, 203);
    label(&mut dialog, "双击左键", 80);
    combo(&mut dialog, DOUBLE_CLICK, 77, 203);
    label(&mut dialog, "拖动画面", 101);
    combo(&mut dialog, PAN, 98, 203);
    dialog.add(STATIC, DETAILS, "", [10, 120, 266, 16], 0);
    dialog.add(BUTTON, RESET, "恢复默认", [10, 141, 61, 15], WS_TABSTOP.0);
    dialog.add(
        BUTTON,
        SAVE,
        "确定",
        [164, 141, 53, 15],
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    dialog.add(BUTTON, CANCEL, "取消", [222, 141, 54, 15], WS_TABSTOP.0);
    dialog
}

unsafe extern "system" fn handle(dialog: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // SAFETY: 模态初始化参数指向调用者仍持有的 draft，仅由本 UI 线程使用。
        unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
        // SAFETY: 模态创建时的 lparam 是 show 传入的草稿指针。
        let draft = unsafe { &*(lparam.0 as *const Draft) };
        initialize(dialog, draft);
        return 1;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    // SAFETY: 对话框只在当前 UI 线程使用，窗口槽位在 WM_INITDIALOG 由本回调安装。
    let state = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *mut Draft;
    if state.is_null() {
        return 0;
    }
    // SAFETY: 模态调用还未返回，state 指向调用前创建的草稿。下列控件消息不发送新的 WM_COMMAND。
    let draft = unsafe { &mut *state };
    match (wparam.0 as u16, (wparam.0 >> 16) as u32) {
        (ACTION, CBN_SELCHANGE) => {
            let Some(selection) = selected(dialog, ACTION).filter(|&index| index < ACTIONS.len())
            else {
                return 0;
            };
            draft.value.keyboard[draft.action] = read_key(dialog);
            draft.action = selection;
            show_key(dialog, draft.value.keyboard[selection]);
            details(dialog, "");
        }
        (KEY, CBN_SELCHANGE) => {
            enable_modifiers(
                dialog,
                selected(dialog, KEY).is_some_and(|index| index >= 2),
            );
            details(dialog, "");
        }
        (RESET, 0) => {
            draft.value = Configuration::default();
            refresh(dialog, draft);
            details(dialog, "");
        }
        (SAVE, 0) => {
            draft.value.keyboard[draft.action] = read_key(dialog);
            if let Some((first, second)) = draft.value.conflicting_actions() {
                details(
                    dialog,
                    &format!("「{first}」与「{second}」使用了同一组合键。"),
                );
                return 1;
            }
            if let Some(choice) = selected(dialog, WHEEL).and_then(|i| Wheel::VALUES.get(i)) {
                draft.value.wheel = *choice;
            }
            if let Some(choice) =
                selected(dialog, DOUBLE_CLICK).and_then(|i| DoubleClick::VALUES.get(i))
            {
                draft.value.double_click = *choice;
            }
            if let Some(choice) = selected(dialog, PAN).and_then(|i| PanButton::VALUES.get(i)) {
                draft.value.pan = *choice;
            }
            // SAFETY: dialog 为本回调的活动模态对话框，Win32 在回调结束后析构它。
            let _ = unsafe { EndDialog(dialog, SAVE as isize) };
        }
        (CANCEL, 0) => {
            // SAFETY: dialog 为本回调的活动模态对话框，不提交草稿。
            let _ = unsafe { EndDialog(dialog, CANCEL as isize) };
        }
        _ => return 0,
    }
    1
}

fn initialize(dialog: HWND, draft: &Draft) {
    populate(
        dialog,
        ACTION,
        ACTIONS
            .iter()
            .map(|spec| format!("{}（默认 {}）", spec.label, spec.default_key)),
    );
    populate(
        dialog,
        KEY,
        ["使用默认快捷键", "取消绑定"]
            .into_iter()
            .chain(KEYS.iter().map(|&(_, label)| label)),
    );
    populate(
        dialog,
        WHEEL,
        ["以鼠标为中心缩放", "上一张 / 下一张", "垂直滚动", "关闭"],
    );
    populate(
        dialog,
        DOUBLE_CLICK,
        [
            "切换适应窗口 / 原始像素",
            "上一张",
            "下一张",
            "关闭",
            "最大化 / 还原窗口",
        ],
    );
    populate(dialog, PAN, ["按住左键", "按住中键", "关闭"]);
    refresh(dialog, draft);
}

fn refresh(dialog: HWND, draft: &Draft) {
    select(dialog, ACTION, draft.action);
    show_key(dialog, draft.value.keyboard[draft.action]);
    select(dialog, WHEEL, draft.value.wheel as usize);
    select(dialog, DOUBLE_CLICK, draft.value.double_click as usize);
    select(dialog, PAN, draft.value.pan as usize);
}

fn show_key(dialog: HWND, assignment: Assignment) {
    let (index, control, shift) = match assignment {
        Assignment::Default => (0, false, false),
        Assignment::Unassigned => (1, false, false),
        Assignment::Key(chord) => (
            KEYS.iter()
                .position(|&(code, _)| code == chord.key)
                .map_or(0, |i| i + 2),
            chord.control,
            chord.shift,
        ),
    };
    select(dialog, KEY, index);
    message(dialog, CONTROL, BM_SETCHECK, usize::from(control));
    message(dialog, SHIFT, BM_SETCHECK, usize::from(shift));
    enable_modifiers(dialog, index >= 2);
}

fn enable_modifiers(dialog: HWND, enabled: bool) {
    for id in [CONTROL, SHIFT] {
        // SAFETY: 控件属于当前 UI 线程的活动对话框。
        if let Ok(control) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
            // SAFETY: control 是刚取得的修饰键复选框 HWND。
            let _ = unsafe { EnableWindow(control, enabled) };
        }
    }
}

fn read_key(dialog: HWND) -> Assignment {
    match selected(dialog, KEY) {
        None | Some(0) => Assignment::Default,
        Some(1) => Assignment::Unassigned,
        Some(index) => KEYS
            .get(index - 2)
            .map_or(Assignment::Default, |&(key, _)| {
                Assignment::Key(KeyChord {
                    key,
                    control: message(dialog, CONTROL, BM_GETCHECK, 0) == 1,
                    shift: message(dialog, SHIFT, BM_GETCHECK, 0) == 1,
                })
            }),
    }
}

fn selected(dialog: HWND, id: u16) -> Option<usize> {
    message(dialog, id, CB_GETCURSEL, 0).try_into().ok()
}

fn select(dialog: HWND, id: u16, index: usize) {
    message(dialog, id, CB_SETCURSEL, index);
}

fn message(dialog: HWND, id: u16, msg: u32, value: usize) -> isize {
    // SAFETY: 控件属于当前回调的 dialog，消息仅传入数值，不含指针。
    unsafe { SendDlgItemMessageW(dialog, i32::from(id), msg, WPARAM(value), LPARAM(0)).0 }
}

fn populate(dialog: HWND, id: u16, choices: impl IntoIterator<Item = impl AsRef<str>>) {
    for choice in choices {
        let label: Vec<_> = choice.as_ref().encode_utf16().chain([0]).collect();
        // SAFETY: CB_ADDSTRING 同步复制 NUL 结尾的 UTF-16 字符串，标签在调用返回前存活。
        unsafe {
            SendDlgItemMessageW(
                dialog,
                i32::from(id),
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(label.as_ptr() as isize),
            );
        }
    }
}

fn details(dialog: HWND, text: &str) {
    let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
    // SAFETY: 文本缓冲以 NUL 结尾，SetDlgItemTextW 同步读取。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(DETAILS), PCWSTR(wide.as_ptr())) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::WindowAction;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindowVisible, SendMessageW};

    #[test]
    fn hidden_native_controls_record_shortcuts_by_selected_command() -> Result<()> {
        struct HiddenDialog(HWND);
        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: HWND 为本测试线程创建的隐藏对话框，在此释放后草稿仍然存活。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let mut draft = Draft {
            value: Configuration::default(),
            action: 0,
        };
        // SAFETY: draft 在隐藏对话框被当前线程销毁前有效，模板不设置 WS_VISIBLE。
        let dialog = HiddenDialog(unsafe {
            template().create_hidden(Some(handle), LPARAM((&mut draft as *mut Draft) as isize))
        }?);
        // SAFETY: HWND 由本测试线程持有，检查创建结果不改变窗口可见性。
        assert!(!unsafe { IsWindowVisible(dialog.0) }.as_bool());
        assert_eq!(selected(dialog.0, KEY), Some(0));

        let select_action = |index| {
            select(dialog.0, ACTION, index);
            // SAFETY: 模拟下拉框的 WM_COMMAND，真实回调从当前 UI 线程的控件读取选项。
            unsafe {
                SendMessageW(
                    dialog.0,
                    WM_COMMAND,
                    Some(WPARAM(
                        usize::from(ACTION) | ((CBN_SELCHANGE as usize) << 16),
                    )),
                    None,
                );
            }
        };
        let next = ACTIONS
            .iter()
            .position(|spec| spec.action == WindowAction::Next)
            .unwrap();
        let key = KEYS
            .iter()
            .position(|&(key, _)| key == u32::from(b'K'))
            .unwrap();
        select_action(next);
        select(dialog.0, KEY, key + 2);
        message(dialog.0, CONTROL, BM_SETCHECK, 1);
        select_action(0);
        let chord = KeyChord {
            key: u32::from(b'K'),
            control: true,
            shift: false,
        };
        assert_eq!(
            draft.value.key_action(chord, true),
            Some(WindowAction::Next)
        );
        assert_eq!(selected(dialog.0, KEY), Some(0));
        select_action(next);
        assert_eq!(read_key(dialog.0), Assignment::Key(chord));
        Ok(())
    }
}
