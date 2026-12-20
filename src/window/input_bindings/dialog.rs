//! 键鼠设置对话框。取消时舍弃草稿，确定时检查组合键冲突。

use std::cell::RefCell;

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::Input::KeyboardAndMouse::EnableWindow,
        UI::WindowsAndMessaging::{
            BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CB_ADDSTRING,
            CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, EndDialog, GWLP_USERDATA,
            GetDlgItem, GetWindowLongPtrW, IDCANCEL, IDOK, SendDlgItemMessageW, SetDlgItemTextW,
            SetWindowLongPtrW, WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WM_NCDESTROY, WS_TABSTOP,
            WS_VSCROLL,
        },
    },
    core::PCWSTR,
};

use super::{ACTIONS, Assignment, Configuration, DoubleClick, KeyChord, PanButton, Wheel};
use crate::{
    i18n::{TextKey, formatted, t},
    window::{
        choice::Ruler,
        dialog_template::{BUTTON, COMBOBOX, DialogTemplate, STATIC},
    },
};

/// Winuser.h 静态控件样式常量（垂直居中对齐下拉框基线；分隔横线）。
const SS_ETCHEDHORZ: u32 = 0x0010;
const SS_CENTERIMAGE: u32 = 0x0200;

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
    let draft = RefCell::new(Draft {
        value: configuration,
        action: 0,
    });
    // SAFETY: owner 由调用者的 UI 线程持有，draft 在同步模态调用期间存活在栈上，
    // 仅由当前 UI 线程经 `RefCell::try_borrow_mut` 访问。
    let outcome = unsafe {
        template().run(
            owner,
            Some(handle),
            LPARAM(std::ptr::from_ref(&draft) as isize),
        )
    }?;
    Ok((outcome == SAVE as isize).then_some(draft.into_inner().value))
}

/// 按打开时的语言与系统字体实测尺寸搭控件：标签与下拉框同高并通过 `SS_CENTERIMAGE` 垂直居中，
/// 按钮与修饰键复选框按实测宽度留足内边距，消除中英文宽度差与底部多余留白。
fn template() -> DialogTemplate {
    let ruler = Ruler::new();
    let width = 444;
    let margin = 16;
    let inner = width - margin * 2;
    let combo_h = 24;
    let combo_drop_h = 180;
    let row_step = 32;
    let btn_h = 24;

    let label_texts = [
        t(TextKey::BindingsActionColumn),
        t(TextKey::BindingsKeyColumn),
        t(TextKey::BindingsWheel),
        t(TextKey::BindingsDoubleClick),
        t(TextKey::BindingsPan),
    ];
    let label_w = label_texts
        .iter()
        .map(|text| ruler.width(text))
        .max()
        .unwrap_or(64)
        .clamp(60, 128)
        + 8;
    let combo_x = margin + label_w + 10;
    let combo_w = (inner - label_w - 10).max(200);

    let ctrl_w = (ruler.width("Ctrl") + 24).max(48);
    let shift_w = (ruler.width("Shift") + 24).max(52);
    let key_combo_w = (combo_w - ctrl_w - shift_w - 16).max(120);
    let ctrl_x = combo_x + key_combo_w + 10;
    let shift_x = ctrl_x + ctrl_w + 6;

    let y_action = 14;
    let y_key = y_action + row_step;
    let y_sep = y_key + combo_h + 10;
    let y_wheel = y_sep + 12;
    let y_dbl = y_wheel + row_step;
    let y_pan = y_dbl + row_step;
    let y_details = y_pan + combo_h + 8;
    let details_h = 18;
    let y_footer = y_details + details_h + 10;
    let height = y_footer + btn_h + 14;

    let reset_w = (ruler.width(t(TextKey::BindingsReset)) + 24).max(84);
    let ok_cancel_w = ruler
        .width(t(TextKey::DialogOk))
        .max(ruler.width(t(TextKey::DialogCancel)))
        .max(48)
        + 28;
    let cancel_x = width - margin - ok_cancel_w;
    let save_x = cancel_x - 8 - ok_cancel_w;

    let mut dialog = DialogTemplate::new(
        t(TextKey::BindingsTitle),
        ruler.dlu_x(width),
        ruler.dlu_y(height),
    );
    let add_label = |dialog: &mut DialogTemplate, text, y| {
        dialog.add(
            STATIC,
            u16::MAX,
            text,
            ruler.rect([margin, y, label_w, combo_h]),
            SS_CENTERIMAGE,
        );
    };
    let add_combo = |dialog: &mut DialogTemplate, id, y, w| {
        dialog.add(
            COMBOBOX,
            id,
            "",
            ruler.rect([combo_x, y, w, combo_drop_h]),
            WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
        );
    };

    add_label(&mut dialog, t(TextKey::BindingsActionColumn), y_action);
    add_combo(&mut dialog, ACTION, y_action, combo_w);
    add_label(&mut dialog, t(TextKey::BindingsKeyColumn), y_key);
    add_combo(&mut dialog, KEY, y_key, key_combo_w);
    for (id, text, x, w) in [
        (CONTROL, "Ctrl", ctrl_x, ctrl_w),
        (SHIFT, "Shift", shift_x, shift_w),
    ] {
        dialog.add(
            BUTTON,
            id,
            text,
            ruler.rect([x, y_key, w, combo_h]),
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        );
    }
    dialog.add(
        STATIC,
        u16::MAX,
        "",
        ruler.rect([margin, y_sep, inner, 2]),
        SS_ETCHEDHORZ,
    );
    add_label(&mut dialog, t(TextKey::BindingsWheel), y_wheel);
    add_combo(&mut dialog, WHEEL, y_wheel, combo_w);
    add_label(&mut dialog, t(TextKey::BindingsDoubleClick), y_dbl);
    add_combo(&mut dialog, DOUBLE_CLICK, y_dbl, combo_w);
    add_label(&mut dialog, t(TextKey::BindingsPan), y_pan);
    add_combo(&mut dialog, PAN, y_pan, combo_w);
    dialog.add(
        STATIC,
        DETAILS,
        "",
        ruler.rect([margin, y_details, inner, details_h]),
        0,
    );
    dialog.add(
        BUTTON,
        RESET,
        t(TextKey::BindingsReset),
        ruler.rect([margin, y_footer, reset_w, btn_h]),
        WS_TABSTOP.0,
    );
    dialog.add(
        BUTTON,
        SAVE,
        t(TextKey::DialogOk),
        ruler.rect([save_x, y_footer, ok_cancel_w, btn_h]),
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
    );
    dialog.add(
        BUTTON,
        CANCEL,
        t(TextKey::DialogCancel),
        ruler.rect([cancel_x, y_footer, ok_cancel_w, btn_h]),
        WS_TABSTOP.0,
    );
    dialog
}

fn with_draft<R>(dialog: HWND, action: impl FnOnce(&mut Draft) -> R) -> Option<R> {
    // SAFETY: GWLP_USERDATA 仅由本对话框 WM_INITDIALOG 写入并在 WM_NCDESTROY 清零，
    // 指向 `show`（或测试）栈帧上的 `RefCell<Draft>`，仅当前 UI 线程访问。
    let raw = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *const RefCell<Draft>;
    if raw.is_null() {
        return None;
    }
    // SAFETY: 非空指针在模态调用结束前保持存活；`try_borrow_mut` 防止重入别名。
    let cell = unsafe { &*raw };
    let Ok(mut guard) = cell.try_borrow_mut() else {
        return None;
    };
    Some(action(&mut guard))
}

unsafe extern "system" fn handle(dialog: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    crate::window::app_icon::on_message(dialog, msg, wparam);
    match msg {
        WM_INITDIALOG => {
            // SAFETY: 模态初始化参数指向调用者仍持有的 `RefCell<Draft>`，仅由本 UI 线程使用。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            with_draft(dialog, |draft| initialize(dialog, draft));
            1
        }
        WM_CLOSE => {
            // SAFETY: 无借用持有；关闭按钮按取消结束模态对话框。
            let _ = unsafe { EndDialog(dialog, CANCEL as isize) };
            1
        }
        WM_NCDESTROY => {
            // SAFETY: 子控件均已销毁，清零槽位避免极晚期消息再解引用。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            0
        }
        WM_COMMAND => {
            let id = wparam.0 as u16;
            let code = (wparam.0 >> 16) as u32;
            if id == CANCEL && code == 0 {
                // SAFETY: dialog 为本回调的活动模态对话框，不提交草稿。
                let _ = unsafe { EndDialog(dialog, CANCEL as isize) };
                return 1;
            }
            let outcome = with_draft(dialog, |draft| match (id, code) {
                (ACTION, CBN_SELCHANGE) => {
                    let Some(selection) =
                        selected(dialog, ACTION).filter(|&index| index < ACTIONS.len())
                    else {
                        return Some(false);
                    };
                    draft.value.keyboard[draft.action] = read_key(dialog);
                    draft.action = selection;
                    show_key(dialog, draft.value.keyboard[selection]);
                    details(dialog, "");
                    Some(true)
                }
                (KEY, CBN_SELCHANGE) => {
                    enable_modifiers(
                        dialog,
                        selected(dialog, KEY).is_some_and(|index| index >= 2),
                    );
                    details(dialog, "");
                    Some(true)
                }
                (RESET, 0) => {
                    draft.value = Configuration::default();
                    refresh(dialog, draft);
                    details(dialog, "");
                    Some(true)
                }
                (SAVE, 0) => {
                    draft.value.keyboard[draft.action] = read_key(dialog);
                    if let Some((first, second)) = draft.value.conflicting_actions() {
                        details(
                            dialog,
                            &formatted(TextKey::BindingsConflict, &[t(first), t(second)]),
                        );
                        return Some(true);
                    }
                    if let Some(choice) = selected(dialog, WHEEL).and_then(|i| Wheel::VALUES.get(i))
                    {
                        draft.value.wheel = *choice;
                    }
                    if let Some(choice) =
                        selected(dialog, DOUBLE_CLICK).and_then(|i| DoubleClick::VALUES.get(i))
                    {
                        draft.value.double_click = *choice;
                    }
                    if let Some(choice) =
                        selected(dialog, PAN).and_then(|i| PanButton::VALUES.get(i))
                    {
                        draft.value.pan = *choice;
                    }
                    None
                }
                _ => Some(false),
            });
            match outcome {
                None => 0,
                Some(None) => {
                    // SAFETY: RefCell 借用已释放；保存通过，提交草稿并关闭模态对话框。
                    let _ = unsafe { EndDialog(dialog, SAVE as isize) };
                    1
                }
                Some(Some(handled)) => isize::from(handled),
            }
        }
        _ => 0,
    }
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
            formatted(TextKey::BindingsActionDefault, &[t(spec.label), &key])
        }),
    );
    populate(
        dialog,
        KEY,
        [
            t(TextKey::BindingsDefaultHint),
            t(TextKey::BindingsUnassign),
        ]
        .into_iter()
        .chain(
            KEYS.iter()
                .map(|&(code, label)| key_label(code).unwrap_or(label)),
        ),
    );
    let prev_next = format!(
        "{} / {}",
        t(TextKey::ActionPrevious),
        t(TextKey::ActionNext)
    );
    populate(
        dialog,
        WHEEL,
        [
            t(TextKey::BindingsWheelZoom),
            prev_next.as_str(),
            t(TextKey::BindingsWheelScroll),
            t(TextKey::BindingsOff),
        ],
    );
    populate(
        dialog,
        DOUBLE_CLICK,
        [
            t(TextKey::BindingsDoubleClickFit),
            t(TextKey::ActionPrevious),
            t(TextKey::ActionNext),
            t(TextKey::BindingsOff),
            t(TextKey::BindingsDoubleClickMaximize),
        ],
    );
    populate(
        dialog,
        PAN,
        [
            t(TextKey::BindingsPanLeft),
            t(TextKey::BindingsPanMiddle),
            t(TextKey::BindingsOff),
        ],
    );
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

        let draft = RefCell::new(Draft {
            value: Configuration::default(),
            action: 0,
        });
        // SAFETY: draft 在隐藏对话框被当前线程销毁前有效，模板不设置 WS_VISIBLE。
        let dialog = HiddenDialog(unsafe {
            template().create_hidden(Some(handle), LPARAM(std::ptr::from_ref(&draft) as isize))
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
            draft.borrow().value.key_action(chord, true),
            Some(WindowAction::Next)
        );
        assert_eq!(selected(dialog.0, KEY), Some(0));
        select_action(next);
        assert_eq!(read_key(dialog.0), Assignment::Key(chord));
        Ok(())
    }

    #[test]
    fn english_locale_dropdown_options_contain_no_chinese_labels() {
        with_locale(Locale::En, || {
            for key in [
                TextKey::BindingsDefaultHint,
                TextKey::BindingsUnassign,
                TextKey::BindingsWheelZoom,
                TextKey::BindingsWheelScroll,
                TextKey::BindingsOff,
                TextKey::BindingsDoubleClickFit,
                TextKey::BindingsDoubleClickMaximize,
                TextKey::BindingsPanLeft,
                TextKey::BindingsPanMiddle,
            ] {
                let text = t(key);
                assert!(
                    text.is_ascii(),
                    "英文界面下 {key:?} 出现非 ASCII 文案：{text:?}"
                );
            }
            let sample = formatted(TextKey::BindingsActionDefault, &["Next", "Right Arrow"]);
            assert!(
                sample.is_ascii(),
                "英文界面下动作默认模板出现非 ASCII 文案：{sample:?}"
            );
        });
    }
}
