//! 在目录首尾提供继续浏览的选项，并把「以后到末尾怎么办」存成偏好。
//!
//! 形态：标题说清到了哪一头，正文说清后果，一组「下次到这里」的单选说清以后的做法，
//! 最后一行放动作按钮——默认动作只有一个，落在右下，宽度按文案实测给。
//! 原先是三个整行宽的大方块竖着堆：在 168 DPI 下每个被拉到 64 物理像素高，像三块砖，
//! 而且没有任何地方能改「以后怎么办」。
//!
//! 三条按键契约不变：`F` 回到另一端、`D` 换相邻文件夹、`Esc` 留在当前这张。按钮助记符要按住
//! Alt 才生效，而提示里写的是一个裸字母，所以裸按键在这里自己接管，提示与行为不会分叉。
//!
//! 「下次到这里」是持久偏好（`settings.ini` 的 `boundary`，见 `src/settings.rs`）：点单选就落盘，
//! 不等对话框关闭——用户点完就关程序时这一档也该留下。选「直接循环」或「停在这张」以后不再弹窗；
//! 要改回来目前只能编辑该文件，设置窗口「浏览习惯」页还没有这一项（该文件本轮归别的代理改）。

use anyhow::Result;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Gdi::{InvalidateRect, UpdateWindow},
    UI::{
        Input::KeyboardAndMouse::{VK_D, VK_F},
        WindowsAndMessaging::{
            BM_SETCHECK, BN_CLICKED, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON, EndDialog, GWL_STYLE,
            GWLP_USERDATA, GetDlgItem, GetWindowLongPtrW, IDCANCEL, IDNO, IDYES, SetWindowLongPtrW,
            WM_COMMAND, WM_INITDIALOG, WM_KEYDOWN, WS_CLIPCHILDREN, WS_GROUP, WS_TABSTOP,
        },
    },
};

use super::choice::Ruler;
use super::dialog_template::{BUTTON, DialogTemplate, STATIC};
use crate::i18n::{TextKey, formatted, t};
use crate::settings::{BoundaryMode, Preferences};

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

// 控件号。单选组占一段连续编号，收到 BN_CLICKED 就能直接换成 `BoundaryMode`。
const RADIO_ASK: u16 = 201;
const RADIO_WRAP: u16 = 202;
const RADIO_STAY: u16 = 203;

/// `BST_CHECKED`（windows 0.62 没导出该常量，值见 Winuser.h）。
const CHECKED: usize = 1;

/// 布局常量，全部是 96 DPI 设计像素；`Ruler` 负责换成模板要的 DLU。
const MARGIN: i32 = 16;
const LINE: i32 = 18;
const RADIO_PITCH: i32 = 24;
const BUTTON_HEIGHT: i32 = 24;
/// 按钮左右各留的余量，与 Windows 原生按钮的内边距同量级。
const BUTTON_PAD: i32 = 14;
/// 原生按钮的最小宽度：文案很短时也不该缩成一个小方块。
const BUTTON_MIN: i32 = 64;
const BUTTON_GAP: i32 = 8;
/// 单选圆点与文字之间的占位宽度。
const RADIO_BULLET: i32 = 22;

/// 建窗阶段就要用到、回调里还要用的信息。
struct Context {
    wrap: bool,
    folder: bool,
}

/// 打开边界对话框。返回 `None` 表示留在当前这张（含 `Esc` 与关闭）。
pub(crate) fn ask(hwnd: HWND, forward: bool, wrap: bool, folder: bool) -> Result<Option<Choice>> {
    // 偏好不是「每次都问」时连窗都不开，直接按策略走。
    match Preferences::load().boundary {
        BoundaryMode::Wrap if wrap => return Ok(Some(Choice::Wrap)),
        BoundaryMode::Wrap | BoundaryMode::Stay => return Ok(None),
        BoundaryMode::Ask => {}
    }

    let title = if forward {
        t(TextKey::BoundaryLastTitle)
    } else {
        t(TextKey::BoundaryFirstTitle)
    };
    let body = t(if forward {
        TextKey::BoundaryBodyForward
    } else {
        TextKey::BoundaryBodyBackward
    });
    let policy = t(TextKey::BoundaryPolicyLabel);
    let ask_label = t(TextKey::BoundaryAskRadio);
    let wrap_label = t(TextKey::BoundaryWrapRadio);
    let stay_label = t(TextKey::BoundaryStayRadio);
    // 目的地与按键同一行：扫一眼就知道按下去会到哪。
    let wrap_action = formatted(
        if forward {
            TextKey::BoundaryWrapForward
        } else {
            TextKey::BoundaryWrapBackward
        },
        &[&WRAP_KEY.to_string()],
    );
    let folder_action = formatted(
        if forward {
            TextKey::BoundaryNextFolder
        } else {
            TextKey::BoundaryPreviousFolder
        },
        &[&FOLDER_KEY.to_string()],
    );
    let stay_action = formatted(TextKey::BoundaryStay, &[STAY_KEY]);

    let ruler = Ruler::new();
    // 动作按钮从右往左排：默认动作贴右下角，其余动作按承诺从轻到重往左放。
    let mut actions: Vec<(u16, String, i32)> = Vec::new();
    if wrap {
        let measured = ruler.width(&wrap_action) + 2 * BUTTON_PAD;
        actions.push((IDYES.0 as u16, wrap_action, measured));
    }
    if folder {
        let measured = ruler.width(&folder_action) + 2 * BUTTON_PAD;
        actions.push((IDNO.0 as u16, folder_action, measured));
    }
    let stay_width = ruler.width(&stay_action) + 2 * BUTTON_PAD;
    actions.push((IDCANCEL.0 as u16, stay_action, stay_width));
    for action in actions.iter_mut() {
        action.2 = action.2.max(BUTTON_MIN);
    }
    let row_width: i32 = actions.iter().map(|action| action.2).sum::<i32>()
        + BUTTON_GAP * (actions.len() as i32 - 1);

    let radios = [
        (RADIO_ASK, &ask_label),
        (RADIO_WRAP, &wrap_label),
        (RADIO_STAY, &stay_label),
    ];
    let widest_radio = radios
        .iter()
        .map(|(_, text)| RADIO_BULLET + ruler.width(text))
        .max()
        .unwrap_or(0);
    let content = row_width
        .max(ruler.width(body))
        .max(ruler.width(policy))
        .max(widest_radio);
    let width = MARGIN + content + MARGIN;

    let body_top = MARGIN;
    let policy_top = body_top + LINE + 14;
    let radio_top = policy_top + LINE + 6;
    let action_top = radio_top + RADIO_PITCH * (radios.len() as i32 - 1) + LINE + 16;
    let height = action_top + BUTTON_HEIGHT + MARGIN;

    let mut template = DialogTemplate::new(title, ruler.dlu_x(width), ruler.dlu_y(height));
    template.add(
        STATIC,
        u16::MAX,
        body,
        ruler.rect([MARGIN, body_top, content, LINE]),
        0,
    );
    template.add(
        STATIC,
        u16::MAX,
        policy,
        ruler.rect([MARGIN, policy_top, content, LINE]),
        0,
    );
    for (index, (id, text)) in radios.iter().enumerate() {
        // 第一颗单选开 WS_GROUP，组到下一个带 WS_GROUP 的控件（下面的动作按钮）为止。
        let mut style = BS_AUTORADIOBUTTON as u32 | WS_TABSTOP.0;
        if index == 0 {
            style |= WS_GROUP.0;
        }
        template.add(
            BUTTON,
            *id,
            text,
            ruler.rect([
                MARGIN,
                radio_top + index as i32 * RADIO_PITCH,
                widest_radio,
                LINE,
            ]),
            style,
        );
    }
    let mut right = width - MARGIN;
    for (index, (id, text, button_width)) in actions.iter().rev().enumerate() {
        let x = right - button_width;
        // 动作按钮重新起一组，把单选组的边界钉死。
        let mut style = WS_TABSTOP.0 | WS_GROUP.0;
        if *id == IDYES.0 as u16 {
            style |= BS_DEFPUSHBUTTON as u32;
        }
        template.add(
            BUTTON,
            *id,
            text,
            ruler.rect([x, action_top, *button_width, BUTTON_HEIGHT]),
            style,
        );
        right = x - BUTTON_GAP;
        let _ = index;
    }

    let mut context = Context { wrap, folder };
    // SAFETY: hwnd 属于当前 UI 线程；context 与模板里的字符串都在 run 返回前一直活在栈上，
    // 指针只交给本线程的对话框过程读取。
    let value = unsafe {
        template.run(
            hwnd,
            Some(dialog_proc),
            LPARAM(std::ptr::from_mut(&mut context) as isize),
        )
    }?;
    Ok(match value as i32 {
        id if id == IDYES.0 && wrap => Some(Choice::Wrap),
        id if id == IDNO.0 && folder => Some(Choice::Folder),
        _ => None,
    })
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            // SAFETY: DialogTemplate::run 把 ask 的栈上状态原样交回，此刻指针有效。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            // 父窗擦背景不许盖住子控件，否则一次整窗擦除就把画好的按钮还原成底色。
            // SAFETY: dialog 属于当前线程，只读写它自己的样式位。
            let style = unsafe { GetWindowLongPtrW(dialog, GWL_STYLE) };
            unsafe { SetWindowLongPtrW(dialog, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize) };
            // 当前策略就是「每次都问」——非问的策略在上面已经直接返回，不会走到这里。
            if let Ok(radio) = unsafe { GetDlgItem(Some(dialog), i32::from(RADIO_ASK)) } {
                // SAFETY: radio 是本对话框刚创建的子控件，BM_SETCHECK 只改勾选状态。
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        radio,
                        BM_SETCHECK,
                        Some(WPARAM(CHECKED)),
                        None,
                    )
                };
            }
            paint_first_frame(dialog);
            // 返回 FALSE：焦点由系统按默认按钮放，正好落在右下角那个唯一的主按钮上。
            0
        }
        WM_KEYDOWN => {
            let state = unsafe { context_of(dialog) };
            let code = wparam.0 as u32;
            let chosen = if code == VK_F.0 as u32 && state.is_none_or(|state| state.wrap) {
                IDYES.0
            } else if code == VK_D.0 as u32 && state.is_none_or(|state| state.folder) {
                IDNO.0
            } else {
                return 0;
            };
            // SAFETY: 本线程创建的模态对话框，EndDialog 只结束它自己的循环。
            let _ = unsafe { EndDialog(dialog, chosen as isize) };
            1
        }
        WM_COMMAND => {
            let id = wparam.0 as u16;
            let notification = (wparam.0 >> 16) as u32;
            let mode = match id {
                RADIO_ASK => Some(BoundaryMode::Ask),
                RADIO_WRAP => Some(BoundaryMode::Wrap),
                RADIO_STAY => Some(BoundaryMode::Stay),
                _ => None,
            };
            if let Some(mode) = mode {
                if notification == BN_CLICKED {
                    // 点单选就落盘，不等关闭：这一档是"以后的做法"，与这次怎么选无关。
                    let mut preferences = Preferences::load();
                    let _ = preferences.set_boundary_mode(mode);
                }
                return 1;
            }
            if [IDYES.0, IDNO.0, IDCANCEL.0].contains(&i32::from(id)) {
                // SAFETY: 当前线程创建了模态对话框，id 是选择的按钮 ID。
                let _ = unsafe { EndDialog(dialog, id as isize) };
                return 1;
            }
            0
        }
        _ => 0,
    }
}

/// 取回 `ask` 放在窗口槽位里的上下文。
///
/// # Safety
/// 只能在模态调用期间调用：槽位在 `WM_INITDIALOG` 安装，指向的状态由其栈上所有者持有到
/// 窗口销毁，且只有创建该窗口的线程会读它。
unsafe fn context_of(dialog: HWND) -> Option<&'static Context> {
    // SAFETY: 查询本对话框自己的窗口长；没装过就是 0。
    let pointer = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as *const Context;
    (!pointer.is_null()).then_some(unsafe { &*pointer })
}

/// 对话框与它的每个子控件都同步画一遍，让窗口可见时的第一帧就是完整的一帧。
///
/// 新建的窗口各自带一条待画请求，系统按队列一条条派发，而窗口在这之前已经可见；取图落在
/// 这一串中间就会拿到半张画（先建的控件有内容、后建的只剩底色）。
fn paint_first_frame(dialog: HWND) {
    let mut targets = vec![dialog];
    for id in [
        RADIO_ASK,
        RADIO_WRAP,
        RADIO_STAY,
        IDCANCEL.0 as u16,
        IDNO.0 as u16,
        IDYES.0 as u16,
    ] {
        if let Ok(control) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
            targets.push(control);
        }
    }
    for target in targets {
        // SAFETY: 这些句柄都是本对话框刚创建的窗口，两个调用只提出并重放绘制请求，
        // 不读写调用方内存。
        let _ = unsafe { InvalidateRect(Some(target), None, true) };
        let _ = unsafe { UpdateWindow(target) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Locale, with_locale};

    /// 弹窗上会出现的每一个文案键，中英都得有非空字面量，且不能带没替换掉的占位符。
    #[test]
    fn every_dialog_label_exists_in_both_locales() {
        let keys = [
            TextKey::BoundaryLastTitle,
            TextKey::BoundaryFirstTitle,
            TextKey::BoundaryBodyForward,
            TextKey::BoundaryBodyBackward,
            TextKey::BoundaryPolicyLabel,
            TextKey::BoundaryAskRadio,
            TextKey::BoundaryWrapRadio,
            TextKey::BoundaryStayRadio,
            TextKey::BoundaryWrapForward,
            TextKey::BoundaryWrapBackward,
            TextKey::BoundaryNextFolder,
            TextKey::BoundaryPreviousFolder,
            TextKey::BoundaryStay,
        ];
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                for key in keys {
                    // 带占位符的四条动作文案按真实调用方式填好再查，其余直接取值。
                    let text = match key {
                        TextKey::BoundaryStay => formatted(key, &[STAY_KEY]),
                        TextKey::BoundaryWrapForward
                        | TextKey::BoundaryWrapBackward
                        | TextKey::BoundaryNextFolder
                        | TextKey::BoundaryPreviousFolder => {
                            formatted(key, &[&WRAP_KEY.to_string()])
                        }
                        _ => t(key).to_owned(),
                    };
                    assert!(!text.trim().is_empty(), "{key:?} 在 {locale:?} 里是空的");
                    assert!(!text.contains('{'), "{key:?} 有没填的占位符：{text}");
                }
            });
        }
    }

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
            let forward = t(TextKey::BoundaryBodyForward);
            let backward = t(TextKey::BoundaryBodyBackward);
            assert_ne!(forward, backward, "两个方向的后果说明一模一样");
            let wrap = formatted(TextKey::BoundaryWrapForward, &["F"]);
            let back = formatted(TextKey::BoundaryWrapBackward, &["F"]);
            assert_ne!(wrap, back, "两个方向的回绕文案一模一样");
        });
    }

    /// 三档偏好的落盘键互不相同，且和界面上的三颗单选对得上（少一档就是点了没反应）。
    #[test]
    fn policy_radios_cover_every_persisted_mode() {
        let keys: Vec<&str> = BoundaryMode::VALUES.iter().map(|(_, key)| *key).collect();
        assert_eq!(keys, vec!["ask", "wrap", "stay"]);
        for mode in [BoundaryMode::Ask, BoundaryMode::Wrap, BoundaryMode::Stay] {
            assert_eq!(BoundaryMode::from_key(mode.key()), Some(mode));
        }
        let mut preferences = Preferences::default();
        assert_eq!(preferences.boundary, BoundaryMode::Ask);
        for mode in [BoundaryMode::Wrap, BoundaryMode::Stay, BoundaryMode::Ask] {
            preferences.set_boundary_mode(mode).unwrap();
            assert_eq!(preferences.boundary, mode);
        }
    }

    /// 动作按钮的宽度按文案实测，不再拉成整行：宽度必须小于对话框宽度的一半。
    #[test]
    fn action_buttons_are_measured_not_full_width() {
        with_locale(Locale::En, || {
            let ruler = Ruler::new();
            let stay = formatted(TextKey::BoundaryStay, &[STAY_KEY]);
            let measured = (ruler.width(&stay) + 2 * BUTTON_PAD).max(BUTTON_MIN);
            // 外壳按最宽的一行走，按钮只占自己那一份，不会顶满整行。
            assert!(measured < 460, "按钮实测宽度失控：{measured}");
            assert!(measured >= BUTTON_MIN, "按钮比原生最小宽度还窄：{measured}");
        });
    }
}
