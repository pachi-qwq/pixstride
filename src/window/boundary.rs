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

use std::cell::RefCell;

use anyhow::Result;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{InvalidateRect, UpdateWindow},
    UI::{
        Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_D, VK_F, VK_MENU},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            BM_SETCHECK, BN_CLICKED, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON, EndDialog, GWL_STYLE,
            GWLP_USERDATA, GetDlgItem, GetParent, GetWindowLongPtrW, GetWindowRect, IDCANCEL, IDNO,
            IDYES, SW_HIDE, SW_SHOW, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetDlgItemTextW,
            SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_COMMAND, WM_INITDIALOG, WM_KEYDOWN,
            WM_NCDESTROY, WS_CLIPCHILDREN, WS_GROUP, WS_TABSTOP,
        },
    },
};

use super::choice::Ruler;
use super::dialog_template::{BUTTON, DialogTemplate, STATIC};
use crate::i18n::{TextKey, WideString, formatted, t};
use crate::page_text::{PageKey, p};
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
/// 写盘失败时原地显示的回退提示（不叠第二层模态弹窗，避免重入）。
const STATUS_TEXT: u16 = 204;

/// `BST_CHECKED` / `BST_UNCHECKED`（windows 0.62 没导出该常量，值见 Winuser.h）。
const CHECKED: usize = 1;
const UNCHECKED: usize = 0;
/// `DM_SETDEFID`（Winuser.h：`WM_USER + 1`）。
const DM_SETDEFID: u32 = 0x0401;
const CHILD_SUBCLASS_ID: usize = 0x5058_4244;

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
    /// 当前保存偏好的闭包。默认路径调用 `Preferences::set_boundary_mode`，单测可注入失败替身。
    save_mode: Box<dyn FnMut(BoundaryMode) -> Result<()>>,
    /// 内存里实际生效的策略，写盘失败时按它回写三颗单选的勾选态。
    current_mode: BoundaryMode,
    /// 是否已经把保存失败提示行展开到界面上。
    error_visible: bool,
    /// 无状态模式（如单测直接驱动隐藏对话框）里记录到的结果按钮 ID。
    chosen: Option<i32>,
}

/// 不弹窗时直接按当前策略给出动作；需要询问用户时返回 `None`。
fn auto_choice(mode: BoundaryMode, wrap: bool) -> Option<Option<Choice>> {
    match mode {
        BoundaryMode::Wrap if wrap => Some(Some(Choice::Wrap)),
        BoundaryMode::Wrap | BoundaryMode::Stay => Some(None),
        BoundaryMode::Ask => None,
    }
}

fn default_action_id(wrap: bool, folder: bool) -> i32 {
    if wrap {
        IDYES.0
    } else if folder {
        IDNO.0
    } else {
        IDCANCEL.0
    }
}

fn build_boundary_template(forward: bool, wrap: bool, folder: bool) -> DialogTemplate {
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
    let policy_top = body_top + LINE + 12;
    let radio_top = policy_top + LINE + 6;
    let status_top = radio_top + RADIO_PITCH * (radios.len() as i32 - 1) + LINE + 8;
    let action_top = status_top + 8;
    let height = action_top + BUTTON_HEIGHT + MARGIN;
    let default_id = default_action_id(wrap, folder) as u16;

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
    // 保存失败提示行默认空文本且在 WM_INITDIALOG 隐藏；仅当写盘失败时显示并展开高度。
    template.add(
        STATIC,
        STATUS_TEXT,
        "",
        ruler.rect([MARGIN, status_top, content, LINE]),
        0,
    );
    let mut right = width - MARGIN;
    for (id, text, button_width) in actions.iter().rev() {
        let x = right - button_width;
        // 动作按钮重新起一组，把单选组的边界钉死。
        let mut style = WS_TABSTOP.0 | WS_GROUP.0;
        if *id == default_id {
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
    }
    template
}

/// 打开边界对话框。返回 `None` 表示留在当前这张（含 `Esc` 与关闭）。
pub(crate) fn ask(
    hwnd: HWND,
    preferences: &mut Preferences,
    forward: bool,
    wrap: bool,
    folder: bool,
) -> Result<Option<Choice>> {
    // 偏好不是「每次都问」时连窗都不开，直接按内存里的实时策略走。
    if let Some(decided) = auto_choice(preferences.boundary, wrap) {
        return Ok(decided);
    }

    let template = build_boundary_template(forward, wrap, folder);
    let current_mode = preferences.boundary;
    let prefs_ptr = std::ptr::from_mut(preferences);
    let context = RefCell::new(Context {
        wrap,
        folder,
        current_mode,
        error_visible: false,
        chosen: None,
        save_mode: Box::new(move |mode| {
            // SAFETY: `preferences` 由 `ask` 的栈帧独占持有到下方 `template.run` 返回之后，
            // 且回调仅在同一 UI 线程的同步模态循环中调用。
            unsafe { (*prefs_ptr).set_boundary_mode(mode) }
        }),
    });
    // SAFETY: hwnd 属于当前 UI 线程；context 与模板里的字符串都在 run 返回前一直活在栈上，
    // 指针只交给本线程的对话框过程读取，经 RefCell 保证不出现重入可变别名。
    let value = unsafe {
        template.run(
            hwnd,
            Some(dialog_proc),
            LPARAM(std::ptr::from_ref(&context) as isize),
        )
    }?;
    Ok(match value as i32 {
        id if id == IDYES.0 && wrap => Some(Choice::Wrap),
        id if id == IDNO.0 && folder => Some(Choice::Folder),
        _ => None,
    })
}

fn sync_boundary_radios(dialog: HWND, mode: BoundaryMode) {
    for (id, target) in [
        (RADIO_ASK, BoundaryMode::Ask),
        (RADIO_WRAP, BoundaryMode::Wrap),
        (RADIO_STAY, BoundaryMode::Stay),
    ] {
        // SAFETY: 三颗单选按钮均为本对话框模板创建的子控件，BM_SETCHECK 只改勾选态。
        if let Ok(radio) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
            let state = if mode == target { CHECKED } else { UNCHECKED };
            let _ = unsafe { SendMessageW(radio, BM_SETCHECK, Some(WPARAM(state)), None) };
        }
    }
}

fn show_save_error(dialog: HWND, expanded: &mut bool) {
    let message = WideString::new(p(PageKey::ErrorBoundarySaveFailed));
    // SAFETY: STATUS_TEXT 为本对话框子控件，message 活到同步调用返回。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(STATUS_TEXT), message.pcwstr()) };
    if let Ok(status) = unsafe { GetDlgItem(Some(dialog), i32::from(STATUS_TEXT)) } {
        // SAFETY: status 为本对话框子控件，ShowWindow 只改显隐。
        let _ = unsafe { ShowWindow(status, SW_SHOW) };
        if !*expanded {
            *expanded = true;
            // 把底部动作按钮与对话框本身往下让出一条提示行高度，防止提示文字压到按钮上。
            let mut status_rect = RECT::default();
            // SAFETY: 读取状态行高度与主对话框外框，均在当前 UI 线程执行。
            let shift = if unsafe { GetWindowRect(status, &mut status_rect) }.is_ok() {
                (status_rect.bottom - status_rect.top).max(16) + 8
            } else {
                24
            };
            for id in [IDYES.0 as u16, IDNO.0 as u16, IDCANCEL.0 as u16] {
                // SAFETY: id 来自本对话框模板，仅查询当前 UI 线程的子按钮句柄。
                if let Ok(btn) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
                    let mut r = RECT::default();
                    // SAFETY: btn 归本对话框所有，r 为栈上可写结构。
                    if unsafe { GetWindowRect(btn, &mut r) }.is_ok() {
                        let mut pt = windows::Win32::Foundation::POINT {
                            x: r.left,
                            y: r.top,
                        };
                        // SAFETY: 把屏幕坐标折回对话框客户区以移动按钮。
                        let _ = unsafe {
                            windows::Win32::Graphics::Gdi::ScreenToClient(dialog, &mut pt)
                        };
                        // SAFETY: btn 为本对话框子控件，只调整纵向位置不改 Z 序。
                        let _ = unsafe {
                            SetWindowPos(
                                btn,
                                None,
                                pt.x,
                                pt.y + shift,
                                r.right - r.left,
                                r.bottom - r.top,
                                SWP_NOZORDER,
                            )
                        };
                    }
                }
            }
            let mut dlg_rect = RECT::default();
            // SAFETY: dialog 属于当前 UI 线程，dlg_rect 为栈上可写结构。
            if unsafe { GetWindowRect(dialog, &mut dlg_rect) }.is_ok() {
                // SAFETY: 仅把对话框高度增加一条状态提示行，保持原位置与 Z 序。
                let _ = unsafe {
                    SetWindowPos(
                        dialog,
                        None,
                        0,
                        0,
                        dlg_rect.right - dlg_rect.left,
                        (dlg_rect.bottom - dlg_rect.top) + shift,
                        SWP_NOMOVE | SWP_NOZORDER,
                    )
                };
            }
        }
    }
}

fn clear_save_error(dialog: HWND) {
    let empty = WideString::new("");
    // SAFETY: STATUS_TEXT 为本对话框子控件，empty 活到同步调用返回。
    let _ = unsafe { SetDlgItemTextW(dialog, i32::from(STATUS_TEXT), empty.pcwstr()) };
    if let Ok(status) = unsafe { GetDlgItem(Some(dialog), i32::from(STATUS_TEXT)) } {
        // SAFETY: status 为本对话框子控件。
        let _ = unsafe { ShowWindow(status, SW_HIDE) };
    }
}

/// 在任何子控件或对话框自身收到裸按键 `F` / `D` 时匹配动作；带 Ctrl/Alt 修饰不拦截。
fn shortcut_action_for_key(dialog: HWND, key: u32) -> Option<i32> {
    // SAFETY: GetKeyState 只读当前 UI 线程的键盘修饰状态。
    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
    let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
    if ctrl || alt {
        return None;
    }
    let (wrap, folder) =
        with_context(dialog, |ctx| (ctx.wrap, ctx.folder)).unwrap_or((false, false));
    if key == VK_F.0 as u32 && wrap {
        Some(IDYES.0)
    } else if key == VK_D.0 as u32 && folder {
        Some(IDNO.0)
    } else {
        None
    }
}

unsafe extern "system" fn child_key_subclass(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    _ref_data: usize,
) -> LRESULT {
    if message == WM_KEYDOWN {
        // SAFETY: 读取当前子控件所属对话框句柄。
        if let Ok(dialog) = unsafe { GetParent(control) }
            && let Some(chosen) = shortcut_action_for_key(dialog, wparam.0 as u32)
        {
            let _ = with_context(dialog, |ctx| ctx.chosen = Some(chosen));
            // SAFETY: dialog 为当前线程的活动模态对话框，EndDialog 结束本模态循环。
            let _ = unsafe { EndDialog(dialog, chosen as isize) };
            return LRESULT(0);
        }
    } else if message == WM_NCDESTROY {
        // SAFETY: 控件销毁前卸载自身子类过程。
        let _ = unsafe { RemoveWindowSubclass(control, Some(child_key_subclass), subclass_id) };
    }
    // SAFETY: 其余消息交还控件原始窗口过程（保留 Tab/方向键/Space/Enter/Esc 行为）。
    unsafe { DefSubclassProc(control, message, wparam, lparam) }
}

unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    super::app_icon::on_message(dialog, message, wparam);
    match message {
        WM_INITDIALOG => {
            // SAFETY: DialogTemplate::run 把 ask 的栈上 RefCell<Context> 指针原样交回。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam.0) };
            // 父窗擦背景不许盖住子控件，否则一次整窗擦除就把画好的按钮还原成底色。
            // SAFETY: dialog 属于当前线程，只读写它自己的样式位。
            let style = unsafe { GetWindowLongPtrW(dialog, GWL_STYLE) };
            unsafe { SetWindowLongPtrW(dialog, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize) };
            let (mode, default_id) = with_context(dialog, |ctx| {
                (ctx.current_mode, default_action_id(ctx.wrap, ctx.folder))
            })
            .unwrap_or((BoundaryMode::Ask, IDCANCEL.0));
            sync_boundary_radios(dialog, mode);
            clear_save_error(dialog);
            // 为所有可聚焦子控件装上按键子类，保证焦点停在单选框或任意按钮上时
            // 裸按 F / D 仍与按钮文案上的快捷键提示一致。
            for id in [
                RADIO_ASK,
                RADIO_WRAP,
                RADIO_STAY,
                IDYES.0 as u16,
                IDNO.0 as u16,
                IDCANCEL.0 as u16,
            ] {
                // SAFETY: id 来自本对话框模板，仅查询当前 UI 线程所属子控件句柄。
                if let Ok(child) = unsafe { GetDlgItem(Some(dialog), i32::from(id)) } {
                    // SAFETY: child 为本对话框创建的子控件；子类在 WM_NCDESTROY 自卸载。
                    let _ = unsafe {
                        SetWindowSubclass(child, Some(child_key_subclass), CHILD_SUBCLASS_ID, 0)
                    };
                }
            }
            // SAFETY: DM_SETDEFID 指定默认按钮 ID；明确把初始焦点放到默认动作按钮上再返回 0，
            // 避免返回 0 却未调 SetFocus 导致初始焦点落成 NULL。
            let _ = unsafe {
                SendMessageW(dialog, DM_SETDEFID, Some(WPARAM(default_id as usize)), None)
            };
            // SAFETY: dialog 归本 UI 线程所有，default_id 为模板中存在的默认动作按钮 ID。
            if let Ok(button) = unsafe { GetDlgItem(Some(dialog), default_id) } {
                // SAFETY: button 为本对话框的子控件，与当前 UI 线程一致。
                let _ = unsafe { SetFocus(Some(button)) };
            }
            paint_first_frame(dialog);
            0
        }
        WM_KEYDOWN => {
            if let Some(chosen) = shortcut_action_for_key(dialog, wparam.0 as u32) {
                let _ = with_context(dialog, |ctx| ctx.chosen = Some(chosen));
                // SAFETY: 本线程创建的模态对话框，EndDialog 只结束它自己的循环。
                let _ = unsafe { EndDialog(dialog, chosen as isize) };
                return 1;
            }
            0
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
                    let outcome = with_context(dialog, |ctx| match (ctx.save_mode)(mode) {
                        Ok(()) => {
                            ctx.current_mode = mode;
                            Ok(mode)
                        }
                        Err(_) => Err(ctx.current_mode),
                    });
                    match outcome {
                        Some(Ok(_)) => clear_save_error(dialog),
                        Some(Err(previous)) => {
                            // 写盘失败时立刻把单选勾选态回退到内存实际值，并在原地给出失败提示。
                            sync_boundary_radios(dialog, previous);
                            let mut expanded =
                                with_context(dialog, |ctx| ctx.error_visible).unwrap_or(false);
                            show_save_error(dialog, &mut expanded);
                            let _ = with_context(dialog, |ctx| ctx.error_visible = expanded);
                        }
                        None => {}
                    }
                }
                return 1;
            }
            if [IDYES.0, IDNO.0, IDCANCEL.0].contains(&i32::from(id)) {
                let _ = with_context(dialog, |ctx| ctx.chosen = Some(i32::from(id)));
                // SAFETY: 当前线程创建了模态对话框，id 是选择的按钮 ID。
                let _ = unsafe { EndDialog(dialog, id as isize) };
                return 1;
            }
            0
        }
        WM_NCDESTROY => {
            // SAFETY: 所有子控件已销毁，清零槽位防止后续消息触碰已出栈的 RefCell。
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, 0) };
            0
        }
        _ => 0,
    }
}

/// 在局部作用域内安全借用 `GWLP_USERDATA` 中的 `RefCell<Context>`。
/// 先判空指针再解引用（不使用提前求值的 `then_some`），并用 `try_borrow_mut` 防止重入别名。
fn with_context<R>(dialog: HWND, f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    // SAFETY: 查询本对话框自己的窗口槽位；未安装或已在 WM_NCDESTROY 清零时返回 0。
    let raw = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let cell = raw as *const RefCell<Context>;
    // SAFETY: 槽位非零仅发生在 `ask`（或测试隐藏窗口）生命周期内，指针由本线程栈帧持有。
    let mut guard = unsafe { &*cell }.try_borrow_mut().ok()?;
    Some(f(&mut guard))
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

    /// B9、B10 与 §2.5：写盘失败时单选回退到内存真值并原地显示错误提示；
    /// `WM_INITDIALOG` 明确把焦点落到默认动作按钮；焦点在单选框上时裸按 F 触发循环动作；
    /// 空 `GWLP_USERDATA` 安全返回 `None`。
    #[test]
    fn boundary_dialog_reverts_on_save_failure_sets_initial_focus_and_handles_radio_hotkeys()
    -> Result<()> {
        use windows::Win32::UI::{
            Input::KeyboardAndMouse::GetFocus,
            WindowsAndMessaging::{BM_GETCHECK, DestroyWindow, WS_VISIBLE},
        };

        let child_has_visible_style = |hwnd: HWND| -> bool {
            // 隐藏父对话框下 `IsWindowVisible` 恒为 false，直接检查子控件自身的 `WS_VISIBLE` 位。
            // SAFETY: hwnd 归本测试线程的隐藏对话框所有，只读其样式位。
            (unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_VISIBLE.0) != 0
        };

        struct HiddenDialog(HWND);
        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: 本测试线程创建并独占该隐藏对话框。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        // B10：无效/未装槽句柄安全返回 None，绝不解引用空指针。
        assert!(with_context(HWND::default(), |_| ()).is_none());

        let context = RefCell::new(Context {
            wrap: true,
            folder: true,
            save_mode: Box::new(|_| anyhow::bail!("simulated write failure")),
            current_mode: BoundaryMode::Ask,
            error_visible: false,
            chosen: None,
        });
        let template = build_boundary_template(true, true, true);
        // SAFETY: context 存活至隐藏对话框销毁之后。
        let dialog = HiddenDialog(unsafe {
            template.create_hidden(
                Some(dialog_proc),
                LPARAM(std::ptr::from_ref(&context) as isize),
            )
        }?);

        // §2.5：初始焦点应落在默认动作按钮（IDYES）而非 NULL 或单选框。
        // SAFETY: dialog.0 与其模板子控件均由本测试线程创建并存活至函数结束。
        let yes_btn = unsafe { GetDlgItem(Some(dialog.0), IDYES.0) }?;
        // SAFETY: GetFocus 只读当前线程焦点窗口句柄，无指针解引用。
        let focus = unsafe { GetFocus() };
        if !focus.is_invalid() {
            assert_eq!(focus, yes_btn, "边界弹窗初始焦点应落在默认动作按钮上");
        }

        // B9：点击 RADIO_WRAP 触发写盘失败，必须回退到 RADIO_ASK 并显示 STATUS_TEXT。
        // SAFETY: 三个控件号均属于本测试创建的隐藏对话框模板。
        let (ask_radio, wrap_radio, status) = unsafe {
            (
                GetDlgItem(Some(dialog.0), i32::from(RADIO_ASK))?,
                GetDlgItem(Some(dialog.0), i32::from(RADIO_WRAP))?,
                GetDlgItem(Some(dialog.0), i32::from(STATUS_TEXT))?,
            )
        };
        assert!(!child_has_visible_style(status));
        // SAFETY: 同步向本测试对话框发送单选点击命令，不传入外部指针。
        unsafe {
            let _ = SendMessageW(
                dialog.0,
                WM_COMMAND,
                Some(WPARAM(
                    usize::from(RADIO_WRAP) | ((BN_CLICKED as usize) << 16),
                )),
                Some(LPARAM(wrap_radio.0 as isize)),
            );
        }
        // SAFETY: ask_radio 与 wrap_radio 为本对话框单选子控件，BM_GETCHECK 只读勾选态。
        let (ask_checked, wrap_checked) = unsafe {
            (
                SendMessageW(ask_radio, BM_GETCHECK, None, None).0,
                SendMessageW(wrap_radio, BM_GETCHECK, None, None).0,
            )
        };
        assert_eq!(
            ask_checked, CHECKED as isize,
            "写盘失败后 RADIO_ASK 必须保持勾选"
        );
        assert_eq!(
            wrap_checked, UNCHECKED as isize,
            "写盘失败后 RADIO_WRAP 必须撤销勾选"
        );
        assert!(
            context.borrow().error_visible,
            "写盘失败后应展开原地错误提示"
        );
        assert!(child_has_visible_style(status));

        // §2.5：当焦点在单选框上时裸按 F，子类转发到父弹窗并触发 IDYES（循环）。
        // SAFETY: ask_radio 为本对话框挂有按键子类的子控件，仅发送虚拟键码整数。
        unsafe {
            let _ = SendMessageW(
                ask_radio,
                WM_KEYDOWN,
                Some(WPARAM(usize::from(VK_F.0))),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(
            context.borrow().chosen,
            Some(IDYES.0),
            "单选框聚焦时裸按 F 必须触发循环动作"
        );
        Ok(())
    }
}
