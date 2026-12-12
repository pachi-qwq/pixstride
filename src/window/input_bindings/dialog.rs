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
use crate::{
    i18n::{TextKey, formatted, t},
    window::dialog_template::{BUTTON, COMBOBOX, DialogTemplate, STATIC},
};

// 下面八条选项文案在 `src/i18n.rs` 里还没有对应键（回执按「键名 + 中英建议文案」列了一份），
// 先留中文常量：英文界面在这几处会显示中文，补键后逐项换成 `t(...)`。已有键能覆盖的不在此列 ——
// 「上一张 / 下一张」直接复用 `ActionPrevious` / `ActionNext`，与菜单同字，避免同一动作换地方改名。
/// 按键下拉的第二项：把动作的键彻底去掉。（申请键名 `BindingsUnassign`）
const UNASSIGN: &str = "取消绑定";
/// 滚轮选项。（申请键名 `BindingsWheelZoom`）
const WHEEL_ZOOM: &str = "以鼠标为中心缩放";
/// 滚轮选项。（申请键名 `BindingsWheelScroll`）
const WHEEL_SCROLL: &str = "垂直滚动";
/// 三组鼠标选项共用的「不做任何事」。（申请键名 `BindingsDisabled`；`DialogClose` 的英文是
/// Close，用在这里会被读成「关闭窗口」，所以不复用）
const MOUSE_DISABLED: &str = "关闭";
/// 双击选项。（申请键名 `BindingsDoubleClickFit`）
const DOUBLE_CLICK_FIT: &str = "切换适应窗口 / 原始像素";
/// 双击选项。（申请键名 `BindingsDoubleClickMaximize`）
const DOUBLE_CLICK_MAXIMIZE: &str = "最大化 / 还原窗口";
/// 拖动选项。（申请键名 `BindingsPanLeft`）
const PAN_LEFT: &str = "按住左键";
/// 拖动选项。（申请键名 `BindingsPanMiddle`）
const PAN_MIDDLE: &str = "按住中键";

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

/// 只有这几项的名字随语言变化：字母、数字、F1–F12、Page Up/Page Down、Home、End、以及
/// 符号键在两种语言里同字。单测 `every_non_ascii_key_name_has_an_english_label` 会盯住这点，
/// 否则新增一个中文名而没有英文对照，英文界面里就会漏出中文。
const ENGLISH_NAMES: &[(u32, &str)] = &[
    (0x25, "Left Arrow"),
    (0x26, "Up Arrow"),
    (0x27, "Right Arrow"),
    (0x28, "Down Arrow"),
    (0x20, "Space"),
    (0x08, "Backspace"),
];

/// 只用于显示、不提供重绑的按键。`KEYS` 是可绑定的候选表 —— Delete 这类固定快捷键故意不在其中，
/// 否则下拉里会多出一个「选了必然冲突」的选项；但菜单的绑定列仍要能把这个键念出来。
pub(super) const RESERVED_KEYS: &[(u32, &str)] = &[(0x2e, "Delete")];

/// 按键在当前语言下的显示名。菜单里的绑定列与本对话框的下拉候选共用这一份，
/// 两处叫法不一致的话用户按菜单里的名字去设置里找不到那个键。
pub(super) fn key_label(code: u32) -> Option<&'static str> {
    let base = KEYS
        .iter()
        .chain(RESERVED_KEYS)
        .find(|(known, _)| *known == code)
        .map(|(_, name)| *name)?;
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        ENGLISH_NAMES
            .iter()
            .find(|(known, _)| *known == code)
            .map(|(_, name)| *name)
            .or(Some(base))
    } else {
        Some(base)
    }
}

/// 按显示名反查虚拟键码，语言两种都接受：`default_key` 表里存的是中文，
/// 而界面可能正处于英文，反查不能只认当前语言。
pub(super) fn key_code(label: &str) -> Option<u32> {
    KEYS.iter()
        .chain(RESERVED_KEYS)
        .find(|(_, name)| *name == label)
        .map(|(code, _)| *code)
        .or_else(|| {
            ENGLISH_NAMES
                .iter()
                .find(|(_, name)| *name == label)
                .map(|(code, _)| *code)
        })
}

/// 显示串 → 组合键。`ACTIONS` 表里的 `default_key` 只有这一种读法。
///
/// 整串先当键名试一次：`"+"` 与 `"-"` 本身就是键名，按 `+` 切会把它们切成两段空串。
pub(super) fn chord_from_label(text: &str) -> Option<KeyChord> {
    if let Some(key) = key_code(text) {
        return Some(KeyChord {
            key,
            control: false,
            shift: false,
        });
    }
    let mut parts = text.split('+');
    let key = parts.next_back().and_then(|name| key_code(name.trim()))?;
    let mut control = false;
    let mut shift = false;
    for modifier in parts {
        match modifier.trim() {
            "Ctrl" => control = true,
            "Shift" => shift = true,
            _ => return None,
        }
    }
    Some(KeyChord {
        key,
        control,
        shift,
    })
}

/// 组合键 → 显示串，一律 `Ctrl+Shift+<键名>`，无修饰就只留键名。键名按当前语言取，
/// 所以菜单、设置页与对话框三处显示的永远是同一个名字。
pub(super) fn chord_to_label(chord: KeyChord) -> Option<String> {
    let key = key_label(chord.key)?;
    let mut text = String::new();
    for (held, modifier) in [(chord.control, "Ctrl"), (chord.shift, "Shift")] {
        if held {
            text.push_str(modifier);
            text.push('+');
        }
    }
    text.push_str(key);
    Some(text)
}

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

/// 按打开时的语言搭控件：文案全部来自 `TextKey`，与右键菜单同源，切换语言后重新打开即生效。
fn template() -> DialogTemplate {
    let mut dialog = DialogTemplate::new(t(TextKey::BindingsTitle), 286, 165);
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
    label(&mut dialog, t(TextKey::BindingsActionColumn), 13);
    combo(&mut dialog, ACTION, 10, 203);
    label(&mut dialog, t(TextKey::BindingsKeyColumn), 34);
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
    label(&mut dialog, t(TextKey::BindingsWheel), 59);
    combo(&mut dialog, WHEEL, 56, 203);
    label(&mut dialog, t(TextKey::BindingsDoubleClick), 80);
    combo(&mut dialog, DOUBLE_CLICK, 77, 203);
    label(&mut dialog, t(TextKey::BindingsPan), 101);
    combo(&mut dialog, PAN, 98, 203);
    dialog.add(STATIC, DETAILS, "", [10, 120, 266, 16], 0);
    dialog.add(
        BUTTON,
        RESET,
        t(TextKey::BindingsReset),
        [10, 141, 61, 15],
        WS_TABSTOP.0,
    );
    dialog.add(
        BUTTON,
        SAVE,
        t(TextKey::DialogOk),
        [164, 141, 53, 15],
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    dialog.add(
        BUTTON,
        CANCEL,
        t(TextKey::DialogCancel),
        [222, 141, 54, 15],
        WS_TABSTOP.0,
    );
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
                    &formatted(TextKey::BindingsConflict, &[t(first), t(second)]),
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
    // 顺序必须与 `Wheel::VALUES` / `DoubleClick::VALUES` / `PanButton::VALUES` 一致，
    // `refresh` 是按枚举的判别值选中的。
    populate(
        dialog,
        ACTION,
        ACTIONS.iter().map(|spec| {
            let key = spec
                .default_chord()
                .and_then(chord_to_label)
                .unwrap_or_else(|| spec.default_key.to_owned());
            // 没有「{0}（默认 {1}）」这类模板键（回执里申请为 BindingsActionDefault），
            // 这里只用不含词形的中性拼接，两种语言都读得通，也不在界面里留中文字面量。
            format!("{} ({})", t(spec.label), key)
        }),
    );
    populate(
        dialog,
        KEY,
        [t(TextKey::BindingsDefaultHint), UNASSIGN]
            .into_iter()
            .chain(KEYS.iter().map(|&(_, label)| label)),
    );
    let prev_next = format!(
        "{} / {}",
        t(TextKey::ActionPrevious),
        t(TextKey::ActionNext)
    );
    populate(
        dialog,
        WHEEL,
        [WHEEL_ZOOM, prev_next.as_str(), WHEEL_SCROLL, MOUSE_DISABLED],
    );
    populate(
        dialog,
        DOUBLE_CLICK,
        [
            DOUBLE_CLICK_FIT,
            t(TextKey::ActionPrevious),
            t(TextKey::ActionNext),
            MOUSE_DISABLED,
            DOUBLE_CLICK_MAXIMIZE,
        ],
    );
    populate(dialog, PAN, [PAN_LEFT, PAN_MIDDLE, MOUSE_DISABLED]);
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
    use crate::{
        app::WindowAction,
        i18n::{Locale, with_locale},
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindowVisible, SendMessageW};

    /// 新增中文名而不给英文对照，英文界面就会漏出中文，而这在中文机器上一切正常 —— 所以这里
    /// 反过来查：凡是中文名（非纯 ASCII）都必须能从 `ENGLISH_NAMES` 取到英文，且反查回同一个键码。
    #[test]
    fn every_non_ascii_key_name_has_an_english_label() {
        with_locale(Locale::En, || {
            for &(code, name) in KEYS.iter().chain(RESERVED_KEYS) {
                if name.is_ascii() {
                    continue;
                }
                let label = key_label(code)
                    .unwrap_or_else(|| panic!("按键 0x{code:02x} 在当前语言取不到显示名"));
                assert!(
                    label.is_ascii(),
                    "「{name}」缺英文对照，英文界面会漏出中文：给 ENGLISH_NAMES 补 (0x{code:02x}, \"English Name\")"
                );
                assert_eq!(
                    key_code(label),
                    Some(code),
                    "英文名 {label} 反查不回 0x{code:02x}，两种语言的键名没对上"
                );
            }
        });
    }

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
