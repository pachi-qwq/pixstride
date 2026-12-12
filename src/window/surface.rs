//! 原生窗口自绘表面的公共部分：实色画刷缓存与控件着色。
//!
//! 为什么需要这一层：设置窗口、图片信息窗口、跳转列表都是原生控件，浅色/深色/高对比度
//! 三套外观下必须一起换色。逐窗口写 `WM_CTLCOLOR*` 会把同一套判断抄三遍，改一处漏两处——
//! 漏掉哪一类控件，哪一类就继续吃系统的 `COLOR_WINDOW`，在深色外观下变成一块刺眼的白。
//!
//! 所有权：GDI 画刷由本结构创建并在 `Drop` 里统一销毁。画刷交给系统后不能在本条消息里删
//! （系统在处理后续绘制时还会用它），所以缓存的生命周期跟着窗口走。

use std::collections::HashMap;

use windows::Win32::{
    Foundation::{COLORREF, LRESULT, WPARAM},
    Graphics::Gdi::{
        CreateSolidBrush, DeleteObject, HBRUSH, HDC, HGDIOBJ, SetBkColor, SetTextColor,
    },
    UI::WindowsAndMessaging::{
        WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORMSGBOX,
        WM_CTLCOLORSTATIC,
    },
};

use crate::theme::{Palette, Rgb};

/// 六个着色类别。`WM_CTLCOLOR*` 在 windows 0.62 里就是裸 `u32` 常量，可以直接进 `match`
/// 的模式位；这里起短名字只是为了让下面那张配表读起来不啰嗦。
const STATIC: u32 = WM_CTLCOLORSTATIC;
const DIALOG: u32 = WM_CTLCOLORDLG;
const LIST: u32 = WM_CTLCOLORLISTBOX;
const EDIT: u32 = WM_CTLCOLOREDIT;
const BUTTON: u32 = WM_CTLCOLORBTN;
const MESSAGE_BOX: u32 = WM_CTLCOLORMSGBOX;

/// 一个窗口的着色状态。每个窗口各持一份，不跨窗口共享：画刷与设备无关，但销毁时机
/// 必须跟着所属窗口，共享会让生命周期变成进程级。
pub(crate) struct Surface {
    brushes: HashMap<u32, HBRUSH>,
}

impl Surface {
    pub(crate) fn new() -> Self {
        Self {
            brushes: HashMap::new(),
        }
    }

    /// 取（或创建）某颜色的实色画刷。同一颜色只建一次——每次消息都 `CreateSolidBrush`
    /// 是 GDI 对象泄漏最常见的一种。
    fn brush(&mut self, color: Rgb) -> HBRUSH {
        // 键用 RGB 打包值，与 COLORREF 的内部顺序无关，避免两处字节序理解不一致。
        let key =
            (u32::from(color.red) << 16) | (u32::from(color.green) << 8) | u32::from(color.blue);
        if let Some(existing) = self.brushes.get(&key) {
            return *existing;
        }
        // SAFETY: COLORREF 是本结构自己算出来的合法颜色；失败时返回 NULL 句柄，
        // 系统按"无画刷"处理，不会越界写。
        let created = unsafe { CreateSolidBrush(COLORREF(color.to_colorref())) };
        self.brushes.insert(key, created);
        created
    }

    /// 处理着色类消息。返回 `Some` 表示本条已由这里回答，调用方应把它作为消息返回值；
    /// 返回 `None` 表示与着色无关，继续走默认处理。
    ///
    /// 覆盖静态文字、对话框底、列表、编辑框、按钮、消息框六类：这正是本项目原生控件会用到的
    /// 全部 `WM_CTLCOLOR*`。列表与编辑框用控件底色（深色外观下比页面底色亮一档，能看出控件边界），
    /// 其余用页面底色。
    pub(crate) fn paint_message(
        &mut self,
        message: u32,
        wparam: WPARAM,
        palette: &Palette,
    ) -> Option<LRESULT> {
        // match 的模式位不能用 `WM_*.0` 这种字段访问，所以先把六个类别落成常量。
        let (foreground, background) = match message {
            STATIC => (palette.text, palette.window),
            DIALOG => (palette.text, palette.window),
            LIST => (palette.control_text, palette.control),
            EDIT => (palette.control_text, palette.control),
            BUTTON => (palette.control_text, palette.control),
            MESSAGE_BOX => (palette.text, palette.window),
            _ => return None,
        };
        // SAFETY: wparam 是系统随本条消息交来的有效 DC，仅在本条消息处理期间可用。
        let dc = HDC(wparam.0 as *mut _);
        // SAFETY: SetTextColor / SetBkColor 只改这个 DC 的绘制状态，不越过它的生命周期。
        unsafe {
            let _ = SetTextColor(dc, COLORREF(foreground.to_colorref()));
            let _ = SetBkColor(dc, COLORREF(background.to_colorref()));
        }
        Some(LRESULT(self.brush(background).0 as isize))
    }

    /// 窗口正在被销毁时释放画刷。调用方在 `WM_DESTROY` 里调一次，`Drop` 只是兜底。
    pub(crate) fn clear(&mut self) {
        for (_, brush) in self.brushes.drain() {
            // SAFETY: 这些句柄全部由本结构的 CreateSolidBrush 产生，且窗口已经不再绘制。
            // HBRUSH 与 HGDIOBJ 是同一个 GDI 句柄的不同视图，DeleteObject 接受任一种。
            let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        }
    }
}

impl Default for Surface {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 我们自己画的那几处描边（跳转列表的搜索行、信息页的分组线）该多粗。
/// 高对比度下加粗到 2px，对应设计稿 `outline:2px solid --ui-accent` 的焦点环。
pub(crate) fn border_width(palette_is_high_contrast: bool) -> i32 {
    if palette_is_high_contrast { 2 } else { 1 }
}

/// 用于断言：着色消息必须覆盖到的六个类别。列在这里，漏接一类时单测能点名。
#[cfg(test)]
pub(crate) const HANDLED_MESSAGES: [u32; 6] = [STATIC, DIALOG, LIST, EDIT, BUTTON, MESSAGE_BOX];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeMode;

    fn palette(dark: bool) -> Palette {
        crate::theme::build_palette(dark, false, Rgb::hex("#0075ff"))
    }

    /// 六类着色消息都必须有答案。少接一类就是深色外观下的一块白。
    #[test]
    fn every_ctlcolor_class_is_answered() {
        for dark in [false, true] {
            let mut surface = Surface::new();
            for message in HANDLED_MESSAGES {
                let answer = surface.paint_message(message, WPARAM(0), &palette(dark));
                assert!(
                    answer.is_some(),
                    "深色={dark} 下消息 {message} 没有着色处理"
                );
            }
            // 无关消息必须放行给默认处理，否则会吃掉键盘与绘制消息。
            assert!(
                surface
                    .paint_message(
                        windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN,
                        WPARAM(0),
                        &palette(dark)
                    )
                    .is_none()
            );
        }
    }

    /// 画刷按颜色复用：同一个浅色反复请求只能有一个 GDI 对象。
    /// 这条判住的是"每条消息都 CreateSolidBrush"那种写法。
    #[test]
    fn brushes_are_reused_per_color() {
        let mut surface = Surface::new();
        let scheme = palette(false);
        let before = surface.brushes.len();
        for _ in 0..40 {
            surface.paint_message(STATIC, WPARAM(0), &scheme);
            surface.paint_message(LIST, WPARAM(0), &scheme);
        }
        let created = surface.brushes.len() - before;
        assert!(
            created <= 3,
            "两轮着色创建了 {created} 个画刷，说明没有按颜色复用"
        );
    }

    /// 高对比度外观也必须有着色答案：判据不是颜色值，而是"三套外观走同一条分发"。
    #[test]
    fn high_contrast_scheme_is_handled_like_the_others() {
        let appearance = crate::theme::SystemAppearance {
            system_is_dark: false,
            high_contrast: true,
            accent: Rgb::hex("#0075ff"),
        }
        .resolve(ThemeMode::HighContrast);
        let mut surface = Surface::new();
        assert!(
            surface
                .paint_message(STATIC, WPARAM(0), &appearance.palette)
                .is_some()
        );
    }

    #[test]
    fn border_width_thickens_only_for_high_contrast() {
        assert_eq!(border_width(false), 1);
        assert_eq!(border_width(true), 2);
    }
}
