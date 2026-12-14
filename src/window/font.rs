//! 界面字体的唯一来源：面名、字高、实测字宽、系统高对比度辅助色与编辑框内边距均从这里出。
//!
//! # 为什么要有这个文件
//!
//! 本文件收敛所有窗口与自绘控件的字体来源：
//! - 通过 `SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS)` 读取 Windows 系统消息字体，
//!   在所有语言下都直接沿用系统返回的 `lfMessageFont`（面名、字高、字重、斜体与字符集），
//!   不在中文界面下硬编码替换成其他字体，因此用户在 Windows 更改系统字体后所有窗口和
//!   `WM_SETTINGCHANGE` 刷新都能自动跟随。
//! - `dialog_template.rs` 同样从 [`message_font`] 读取 96 DPI 基准定义并转成磅值写入 `DIALOGEX`，
//!   由 User32 按窗口 DPI 缩放一次；其余窗口与自绘代码直接按窗口 DPI 调用 [`create_message_font`]
//!   或 [`FontSet`]，两边同源且各自只缩放一次。
//!
//! # 字体平滑
//!
//! 当 Windows 系统开启字体平滑（`SPI_GETFONTSMOOTHING`）时，完整保留 `lfMessageFont.lfQuality`；
//! 仅当系统关闭平滑或系统度量读取失败走兜底字体时，回落到 `DEFAULT_QUALITY`。
//!
//! # 线程归属
//!
//! 只查询系统度量与本线程创建的字体对象。返回的 `HFONT` 由调用方（或 [`FontSet`]）删除，
//! 与本仓库既有惯例一致。

use std::ffi::c_void;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, COLOR_BTNFACE, COLOR_WINDOW, COLOR_WINDOWTEXT,
            CreateFontIndirectW, DEFAULT_CHARSET, DEFAULT_QUALITY, DeleteObject, FONT_QUALITY,
            GetDC, GetSysColor, GetTextExtentPoint32W, GetTextMetricsW, HDC, HFONT, HGDIOBJ,
            InvalidateRect, LOGFONTW, ReleaseDC, SelectObject, TEXTMETRICW,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{EM_SETMARGINS, EM_SETRECTNP},
            HiDpi::SystemParametersInfoForDpi,
            WindowsAndMessaging::{
                EC_LEFTMARGIN, EC_RIGHTMARGIN, GetClientRect, NONCLIENTMETRICSW,
                SPI_GETFONTSMOOTHING, SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SystemParametersInfoW,
            },
        },
    },
    core::BOOL,
};

/// 半粗字重（主要标题）。注意 `Segoe UI` 与 `Microsoft YaHei UI` 在 GDI 下会把 600 映射到 700
/// 粗体，因此只用于顶层标题，不要大面积套在次级分组和正文字段上。
pub(crate) const WEIGHT_SEMIBOLD: i32 = 600;
/// 常规字重。
pub(crate) const WEIGHT_REGULAR: i32 = 400;

/// 该 DPI 下的系统消息字体定义。
///
/// 忠实沿用 `SPI_GETNONCLIENTMETRICS.lfMessageFont` 的面名、字高、字重、斜体与字符集；
/// 系统开启字体平滑时保留其真实 `lfQuality`，仅在系统关闭平滑或取不到系统度量时回落为
/// `DEFAULT_QUALITY`。`dpi` 以 96 为下限，取不到系统度量时走 [`fallback_font`]。
pub(crate) fn message_font(dpi: u32) -> LOGFONTW {
    let dpi = dpi.max(96);
    let Some(mut font) = metrics_font_at(dpi) else {
        return fallback_font(dpi);
    };
    if !font_smoothing_enabled() {
        font.lfQuality = DEFAULT_QUALITY;
    }
    font
}

/// 查询 Windows 是否启用了系统字体平滑（`SPI_GETFONTSMOOTHING`）。
pub(crate) fn font_smoothing_enabled() -> bool {
    let mut enabled = BOOL(0);
    // SAFETY: enabled 是本函数的可写局部 BOOL；SystemParametersInfoW 只读系统字体平滑开关。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETFONTSMOOTHING,
            0,
            Some(&raw mut enabled as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && enabled.as_bool()
}

/// 系统是否处于高对比度模式。高对比度下所有文字必须严格沿用系统前景色，不做混色弱化。
pub(crate) fn high_contrast_active() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: info 是本函数的可写局部量，cbSize 已按结构大小填好；SystemParametersInfoW 只读系统状态。
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            Some(&raw mut info as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && (info.dwFlags & HCF_HIGHCONTRASTON) != Default::default()
}

/// 正常可读次级文字色（字段名、次要说明、行内提示）。
///
/// 高对比度下直接返回 `COLOR_WINDOWTEXT` 保证最高对比度；常规主题下由 `COLOR_WINDOWTEXT` 与背景色
/// （`on_window = true` 为 `COLOR_WINDOW`，`false` 为 `COLOR_BTNFACE`）按 72% : 28% 混合，
/// 避免直接借用 `COLOR_GRAYTEXT` 让正常标签显得像禁用控件。
pub(crate) fn secondary_text_color(on_window: bool) -> COLORREF {
    // SAFETY: GetSysColor 只读当前桌面主题色表，无指针与副作用。
    let fg = unsafe { GetSysColor(COLOR_WINDOWTEXT) };
    if high_contrast_active() {
        return COLORREF(fg);
    }
    // SAFETY: 同上，读取对应背景的系统色。
    let bg = unsafe {
        GetSysColor(if on_window {
            COLOR_WINDOW
        } else {
            COLOR_BTNFACE
        })
    };
    COLORREF(blend_colorref(fg, bg, 72))
}

/// 按 `fg_percent`（0..=100）混合两个 Win32 `COLORREF`（0x00BBGGRR）。
fn blend_colorref(fg: u32, bg: u32, fg_percent: u32) -> u32 {
    let fg_p = fg_percent.min(100);
    let bg_p = 100 - fg_p;
    let mix = |shift: u32| -> u32 {
        let a = (fg >> shift) & 0xff;
        let b = (bg >> shift) & 0xff;
        ((a * fg_p + b * bg_p + 50) / 100) << shift
    };
    mix(0) | mix(8) | mix(16)
}

/// 向系统要该 DPI 下的消息字体。失败（返回 FALSE 或字高为 0）一律回 `None`，不许猜。
fn metrics_font_at(dpi: u32) -> Option<LOGFONTW> {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: metrics 是本函数的可写局部量，cbSize 与结构大小一致；调用失败时返回值被丢弃，
    // 不会读到半截结构。
    let available = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&raw mut metrics as *mut c_void),
            0,
            dpi,
        )
    };
    (available.is_ok() && metrics.lfMessageFont.lfHeight != 0).then_some(metrics.lfMessageFont)
}

/// 兜底定义：面名只能写 `Segoe UI`——它是 Win7 起每版都保证存在的面，而系统度量已经失败，
/// 没有更可靠的信息可用。字高按 96 DPI 的 12px 一档线性放大，仍保持一次缩放。
fn fallback_font(dpi: u32) -> LOGFONTW {
    let pixels = (12 * i32::try_from(dpi).unwrap_or(96) / 96).max(9);
    let mut font = LOGFONTW {
        lfHeight: -pixels,
        lfWeight: WEIGHT_REGULAR,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: DEFAULT_QUALITY,
        ..Default::default()
    };
    for (slot, unit) in font.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *slot = unit;
    }
    font
}

/// 为 Win32 `EDIT` 控件应用按 DPI 缩放的内边距，避免文字紧贴边框。
///
/// 单行编辑框通过 `EM_SETMARGINS` 设置左右留白；多行编辑框在客户区足够容纳内边距时，
/// 通过 `EM_SETRECTNP` 缩进排版矩形并触发重绘。供设置窗与跳转框共用。
pub(crate) fn apply_edit_padding(edit: HWND, dpi: i32, multiline: bool) {
    if edit.0.is_null() {
        return;
    }
    let dpi = i64::from(dpi.max(96));
    let pad_x = ((6 * dpi + 48) / 96).min(i64::from(i32::MAX)) as i32;
    let pad_y = ((4 * dpi + 48) / 96).min(i64::from(i32::MAX)) as i32;
    if !multiline {
        let margin = u16::try_from(pad_x.max(0)).unwrap_or(u16::MAX);
        let packed = usize::from(margin) | (usize::from(margin) << 16);
        // SAFETY: edit 由调用方保证属于当前 UI 线程且有效；EM_SETMARGINS 只传递值类型边距。
        unsafe {
            let _ = SendMessageW(
                edit,
                EM_SETMARGINS,
                Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                Some(LPARAM(packed as isize)),
            );
        }
        return;
    }
    let mut client = RECT::default();
    // SAFETY: edit 由调用方保证有效；client 是本函数栈上的可写结构。
    if unsafe { GetClientRect(edit, &raw mut client) }.is_err() {
        return;
    }
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    if width > 2 * pad_x && height > 2 * pad_y {
        let inset = RECT {
            left: pad_x,
            top: pad_y,
            right: width - pad_x,
            bottom: height - pad_y,
        };
        // SAFETY: edit 由调用方保证有效；inset 位于本函数栈上，EM_SETRECTNP 在同步返回前读取其内容。
        unsafe {
            let _ = SendMessageW(
                edit,
                EM_SETRECTNP,
                None,
                Some(LPARAM((&raw const inset) as isize)),
            );
            let _ = InvalidateRect(Some(edit), None, true);
        }
    }
}

/// 按系统消息字体建一个指定字重的字体句柄。`dpi` 取 `GetDpiForWindow`（96 为下限）。
///
/// 返回的句柄由调用方删除；批量场景用 [`FontSet`]，它负责成对释放。
pub(crate) fn create_message_font(dpi: u32, weight: i32) -> HFONT {
    let mut descriptor = message_font(dpi);
    descriptor.lfWeight = weight;
    // SAFETY: descriptor 是本次调用期间有效的栈结构，CreateFontIndirectW 会把定义复制进新对象。
    unsafe { CreateFontIndirectW(&raw const descriptor) }
}

/// 深色底浮层上的文字该用哪一档抗锯齿。返回 `None` 表示沿用系统值，不改。
///
/// - 高对比度模式：不改。那一档是用户在辅助功能里为自己定的，程序替他改主意是越界。
/// - 系统关闭字体平滑：不改。此时 [`message_font`] 已经是 `DEFAULT_QUALITY`，没有彩边可言。
/// - 其余情况：改 `ANTIALIASED_QUALITY`（灰度）。ClearType 是把同一条灰度斜坡按红绿蓝三条
///   子像素错开铺出来的，浅字配深底时这个错位就表现为字边缘的彩色毛边。判据落在
///   `window::notice::tests::dark_card_text_draws_without_subpixel_fringing`：同一行白字画在
///   卡片实际底色上，接管后彩边 0 个像素，不接管（走系统 ClearType）实测 1664 与 1876 个——
///   对照组的绝对值随系统消息字体的字形覆盖变化，所以断言只要求它大于 0，不比数字。
pub(crate) fn dark_surface_quality(high_contrast: bool, smoothing: bool) -> Option<FONT_QUALITY> {
    if high_contrast || !smoothing {
        None
    } else {
        Some(ANTIALIASED_QUALITY)
    }
}

/// 带质量档覆盖的界面字体定义。覆盖只动 `lfQuality`，面名与全部度量仍走 [`message_font`]。
pub(crate) fn message_font_with_quality(dpi: u32, quality: Option<FONT_QUALITY>) -> LOGFONTW {
    let mut font = message_font(dpi);
    if let Some(quality) = quality {
        font.lfQuality = quality;
    }
    font
}

/// 同 [`create_message_font`]，但允许覆盖抗锯齿质量档（见 [`dark_surface_quality`]）。
pub(crate) fn create_font_with_quality(
    dpi: u32,
    weight: i32,
    quality: Option<FONT_QUALITY>,
) -> HFONT {
    let mut descriptor = message_font_with_quality(dpi, quality);
    descriptor.lfWeight = weight;
    // SAFETY: descriptor 是本次调用期间有效的栈结构，CreateFontIndirectW 会把定义复制进新对象。
    unsafe { CreateFontIndirectW(&raw const descriptor) }
}

/// 一个 DPI 下成套的字体：常规 + 半粗。句柄在这里成对创建、成对删除，
/// 免得调用侧漏掉某一句柄（`notice.rs` 的 `Fonts` 就是这个形状，这里收成公共件）。
pub(crate) struct FontSet {
    #[cfg(test)]
    dpi: u32,
    regular: HFONT,
    semibold: HFONT,
}

impl FontSet {
    pub(crate) fn new(dpi: u32) -> Self {
        Self::with_quality(dpi, None)
    }

    /// 建一套指定抗锯齿质量档的字体。`None` 与 [`FontSet::new`] 逐字节相同。
    /// 深色底浮层走这里拿灰度档，见 [`dark_surface_quality`]。
    pub(crate) fn with_quality(dpi: u32, quality: Option<FONT_QUALITY>) -> Self {
        let dpi = dpi.max(96);
        Self {
            #[cfg(test)]
            dpi,
            regular: create_font_with_quality(dpi, WEIGHT_REGULAR, quality),
            semibold: create_font_with_quality(dpi, WEIGHT_SEMIBOLD, quality),
        }
    }

    pub(crate) fn regular(&self) -> HFONT {
        self.regular
    }

    pub(crate) fn semibold(&self) -> HFONT {
        self.semibold
    }

    #[cfg(test)]
    pub(crate) fn dpi(&self) -> u32 {
        self.dpi
    }
}

impl Drop for FontSet {
    fn drop(&mut self) {
        for font in [self.regular, self.semibold] {
            // SAFETY: 两个句柄都由本结构创建；删除时调用方已保证没有 DC 还选着它们
            // （与 `notice.rs::Fonts::clear` 同一约定）。
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }
}

/// 一段文字的单行像素宽。量不到（空串、DC 取不到、调用失败）一律回 0，由调用侧走兜底。
///
/// 这是**生产路径唯一允许的字宽来源**。`notice.rs` 里那套「表意字一格、其余半格」的粗估
/// 只许留在拿不到 DC 的单元测试里当兜底，不许再参与排版。
pub(crate) fn text_width(font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: GetDC(None) 取屏幕 DC（只读度量用途），与 ReleaseDC 严格配对；
    // units 是本函数局部量；字体只借不删。
    unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return 0;
        }
        let measured = measure_text_in_dc(dc, font, &units);
        ReleaseDC(None, dc);
        measured
    }
}

/// 在给定 DC 上量一段文字的单行宽度。调用方负责 DC 的生命周期与字体句柄的所有权。
///
/// # Safety
/// `dc` 必须在本次调用期间有效；`font` 由调用方持有，本函数只选入再还原，绝不删除。
pub(crate) unsafe fn measure_text_in_dc(dc: HDC, font: HFONT, units: &[u16]) -> i32 {
    if units.is_empty() {
        return 0;
    }
    let mut size = SIZE::default();
    // SAFETY: 由调用方保证 dc 有效；size 是本函数局部量；选入的字体在同一作用域换回。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let ok = GetTextExtentPoint32W(dc, units, &raw mut size).as_bool();
        SelectObject(dc, previous);
        if ok { size.cx.max(0) } else { 0 }
    }
}

/// 该字体的一行占多少像素（`tmHeight + tmExternalLeading`）。量不到回 0，调用侧走兜底。
pub(crate) fn line_height(font: HFONT) -> i32 {
    // SAFETY: 屏幕 DC 只用于取度量，随即归还；字体句柄只借不删。
    unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return 0;
        }
        let height = line_height_in_dc(dc, font);
        ReleaseDC(None, dc);
        height
    }
}

/// 在给定 DC 上量一行的高度。
///
/// # Safety
/// 同 [`measure_text_in_dc`]：DC 由调用方保证有效，字体只选入再还原。
pub(crate) unsafe fn line_height_in_dc(dc: HDC, font: HFONT) -> i32 {
    let mut metric = TEXTMETRICW::default();
    // SAFETY: 由调用方保证 dc 有效；metric 是本函数局部可写量。
    unsafe {
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let ok = GetTextMetricsW(dc, &raw mut metric).as_bool();
        SelectObject(dc, previous);
        if ok {
            (metric.tmHeight + metric.tmExternalLeading).max(0)
        } else {
            0
        }
    }
}

/// 读一个字体句柄的 LOGFONTW。句柄无效或长度不符时回 `None`，调用侧不许猜。
#[cfg(test)]
pub(crate) fn font_descriptor(font: HFONT) -> Option<LOGFONTW> {
    use windows::Win32::Graphics::Gdi::GetObjectW;
    let mut descriptor = LOGFONTW::default();
    // SAFETY: descriptor 是本函数的可写局部量，第三个参数与它的大小一致；
    // 传入句柄可能是空值，那时 GetObjectW 直接返回 0，被下面的长度检查挡住。
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(font.0),
            std::mem::size_of::<LOGFONTW>() as i32,
            Some(&raw mut descriptor as *mut c_void),
        )
    };
    (read == std::mem::size_of::<LOGFONTW>() as i32).then_some(descriptor)
}

/// 把 LOGFONTW 的面名取出来（截到第一个 0）。
#[cfg(test)]
pub(crate) fn face_name(descriptor: &LOGFONTW) -> String {
    let end = descriptor
        .lfFaceName
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(descriptor.lfFaceName.len());
    String::from_utf16_lossy(&descriptor.lfFaceName[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        i18n::{self, Locale},
        window::dialog_template::DialogTemplate,
    };
    use windows::{
        Win32::{
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Controls::{EM_GETMARGINS, EM_GETRECT},
                HiDpi::GetDpiForWindow,
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, ES_AUTOHSCROLL, ES_MULTILINE, WINDOW_EX_STYLE,
                    WINDOW_STYLE, WM_GETFONT, WS_BORDER, WS_CHILD, WS_POPUP,
                },
            },
        },
        core::w,
    };

    struct HiddenDialog(HFONT);
    impl Drop for HiddenDialog {
        fn drop(&mut self) {
            // SAFETY: 该句柄由本测试创建，此刻没有 DC 还选着它。
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }

    /// 自绘文字必须与原生对话框控件用**同一个字体面**，否则同屏不同形。
    /// 判据取对话框自己的 `WM_GETFONT`：那是 User32 按模板磅值与窗口 DPI 放好的结果。
    #[test]
    fn message_font_face_matches_system_dialog_font() {
        let template = DialogTemplate::new("字体同源检查", 160, 60);
        // SAFETY: 模板创建为隐藏窗口，无回调与 init 状态；本线程负责销毁。
        let dialog = unsafe { template.create_hidden(None, LPARAM(0)) }
            .expect("隐藏对话框应能创建（与 dialog_template.rs 的同类用例同一前提）");
        struct Guard(windows::Win32::Foundation::HWND);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: 当前测试线程创建并持有此窗口。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let _guard = Guard(dialog);
        // SAFETY: WM_GETFONT 只读字体句柄；对话框由本线程刚创建。
        let dialog_font =
            HFONT(unsafe { SendMessageW(dialog, WM_GETFONT, None, None) }.0 as *mut c_void);
        assert!(!dialog_font.0.is_null(), "对话框应已备好字体");
        // SAFETY: 查询本线程刚创建的隐藏窗口的 DPI，不改状态。
        let dpi = unsafe { GetDpiForWindow(dialog) }.max(96) as u32;
        let ours = create_message_font(dpi, WEIGHT_REGULAR);
        let _guard = HiddenDialog(ours);
        let dialog_face = face_name(&font_descriptor(dialog_font).expect("读对话框字体定义"));
        let our_face = face_name(&font_descriptor(ours).expect("读自建字体定义"));
        assert_eq!(
            dialog_face, our_face,
            "自绘文字与对话框字体不同面：对话框 {dialog_face:?}，自建 {our_face:?}"
        );
        let dialog_descriptor = font_descriptor(dialog_font).expect("对话框字体定义");
        let our_descriptor = font_descriptor(ours).expect("自建字体定义");
        // 字符集**不**拿来当判据：模板里写的是系统度量的请求值（本机 `DEFAULT_CHARSET`），
        // 而 `GetObjectW` 读回的是 GDI 实际匹配到某个面之后填的解析值（本机 254）。
        // 两者本就不同，比它只会误报。真正要证的是「两支句柄画出来的字一模一样」，
        // 所以下面直接比同一批文案的实测字宽——同形同宽才叫同源。
        let probes = [
            "常规",
            "默认应用与资源管理器右键入口",
            "AgMWil1024",
            "Pixstride 0.1.0",
            "…—“”",
        ];
        for probe in probes {
            let units: Vec<u16> = probe.encode_utf16().collect();
            // SAFETY: 屏幕 DC 只用于取度量，随即归还；两支字体句柄都还活着且只借不删。
            let (dialog_w, our_w) = unsafe {
                let dc = GetDC(None);
                assert!(!dc.0.is_null(), "取不到屏幕 DC");
                let a = measure_text_in_dc(dc, dialog_font, &units);
                let b = measure_text_in_dc(dc, ours, &units);
                ReleaseDC(None, dc);
                (a, b)
            };
            assert_eq!(
                dialog_w, our_w,
                "同一串文案在对话框字体与自建字体下量到不同宽度（{probe:?}：{dialog_w} vs {our_w}），说明两者不同源"
            );
            assert!(dialog_w > 0, "{probe:?} 量到 0 宽，字体句柄可能无效");
        }
        // 字高允许差 1px：模板走磅值换算（点数取整），本文件走按 DPI 的像素值，
        // 两条路各自只有一次缩放，整数除法可能差一像素。差 2px 以上就是缩放叠了两次。
        let delta = (dialog_descriptor.lfHeight - our_descriptor.lfHeight).abs();
        assert!(
            delta <= 1,
            "字高差 {delta}px，怀疑缩放叠了两次（对话框 {}，自建 {}）",
            dialog_descriptor.lfHeight,
            our_descriptor.lfHeight
        );
    }

    /// 按 DPI 取到的字高必须随 DPI 线性变化，且只变一次（192 是 96 的两倍）。
    #[test]
    fn message_font_scales_height_with_dpi() {
        let base = message_font(96).lfHeight;
        let double = message_font(192).lfHeight;
        assert!(base < 0, "lfHeight 应为负值（按 em 匹配）");
        let expected = base * 2;
        assert!(
            (double - expected).abs() <= 1,
            "96→192 DPI 字高应从 {base} 变成 {expected}，实得 {double}"
        );
        // dpi 传 0 会被夹到 96，不许给出 0 或正值。
        assert!(message_font(0).lfHeight < 0);
    }

    /// 兜底路径也不许给出无面名或正字高的定义。
    #[test]
    fn fallback_descriptor_still_names_a_face() {
        let font = fallback_font(144);
        assert_eq!(face_name(&font), "Segoe UI");
        assert_eq!(font.lfHeight, -18, "144 DPI 下应按 12px 线性放大到 18px");
        assert_eq!(font.lfWeight, WEIGHT_REGULAR);
    }

    /// 实测字宽必须真的随文案变化：这条挡住「把估算函数当实测用」的写法。
    #[test]
    fn measured_text_width_tracks_the_real_font() {
        let font = create_message_font(96, WEIGHT_REGULAR);
        let _guard = HiddenDialog(font);
        assert_eq!(text_width(font, ""), 0, "空串不该有宽度");
        let short = text_width(font, "常规");
        let long = text_width(font, "默认应用与资源管理器右键入口");
        assert!(
            short > 0 && long > short,
            "实测字宽没随文案变长：{short} → {long}"
        );
        let narrow = text_width(font, "IIIIIIII");
        let wide = text_width(font, "MMMMMMMM");
        assert!(
            wide > narrow,
            "同一字号下 M 应比 I 宽，说明量到的不是真字体"
        );
        let line = line_height(font);
        assert!((12..=64).contains(&line), "行高离谱：{line}px");
    }

    /// 半粗档要真的只改字重：换面名会让标题与正文不同形，改字号会破坏「层级靠字重」这条规矩。
    #[test]
    fn semibold_keeps_the_same_face() {
        let regular = create_message_font(120, WEIGHT_REGULAR);
        let semibold = create_message_font(120, WEIGHT_SEMIBOLD);
        let _guards = (HiddenDialog(regular), HiddenDialog(semibold));
        let regular = font_descriptor(regular).expect("读常规定义");
        let semibold = font_descriptor(semibold).expect("读半粗定义");
        assert_eq!(face_name(&semibold), face_name(&regular));
        assert_eq!(semibold.lfHeight, regular.lfHeight, "半粗档不该改字号");
        assert_eq!(semibold.lfWeight, WEIGHT_SEMIBOLD);
        assert_eq!(regular.lfWeight, WEIGHT_REGULAR);
    }

    /// `FontSet` 的两个句柄必须都有效（漏建一个会让某档文字退回系统默认字体）。
    #[test]
    fn font_set_holds_both_faces() {
        let set = FontSet::new(120);
        assert!(!set.regular().0.is_null() && !set.semibold().0.is_null());
        assert_eq!(set.dpi(), 120);
        assert_eq!(set.regular().0, set.regular().0);
        assert_ne!(
            font_descriptor(set.regular()).expect("常规定义").lfWeight,
            font_descriptor(set.semibold()).expect("半粗定义").lfWeight
        );
        // dpi 低于 96 要夹住，否则字高会被算成 0 甚至正值。
        assert_eq!(FontSet::new(0).dpi(), 96);
    }

    /// 字体核实：无论简体中文还是英文，[`message_font`] 都忠实返回系统
    /// `NONCLIENTMETRICSW.lfMessageFont` 的面名（不做硬编码覆盖），并在开启系统平滑时保留
    /// 其原始 `lfQuality`（关闭平滑时回落 `DEFAULT_QUALITY`）；辅助文字混色结果高对比且清晰。
    #[test]
    fn message_font_respects_smoothing_and_locale_cjk_coverage() {
        let system = metrics_font_at(144).expect("当前 Windows 环境应能读取系统消息字体");
        let expected_face = face_name(&system);
        let expected_quality = if font_smoothing_enabled() {
            system.lfQuality
        } else {
            DEFAULT_QUALITY
        };
        for locale in [Locale::ZhCn, Locale::En] {
            i18n::with_locale(locale, || {
                let descriptor = message_font(144);
                assert_eq!(
                    face_name(&descriptor),
                    expected_face,
                    "{locale:?} 必须忠实匹配 Windows 系统消息字体面名，不能硬编码覆盖"
                );
                assert_eq!(
                    descriptor.lfQuality, expected_quality,
                    "{locale:?} 的 lfQuality 必须遵循系统字体平滑设置"
                );
            });
        }
        // 标准浅色主题（黑字配白底）下 72% 混色应落在深灰区间（约 #474747），避免退化成禁用灰。
        let mixed = blend_colorref(0x0000_0000, 0x00FF_FFFF, 72);
        let channel = mixed & 0xff;
        assert!(
            (0x40..=0x50).contains(&channel),
            "浅色主题次级文字色应为深灰，实得 #{channel:02X}"
        );
    }

    /// 隐藏 `EDIT` 控件调用 [`apply_edit_padding`] 后：单行控件的左右边距通过 `EM_GETMARGINS`
    /// 读回为非零预期像素值，多行控件的排版矩形通过 `EM_GETRECT` 读回为对应缩进矩形，并在
    /// 退出时完整销毁窗口。
    #[test]
    fn apply_edit_padding_sets_nonzero_margins_on_hidden_edit() {
        struct HostGuard(HWND);
        impl Drop for HostGuard {
            fn drop(&mut self) {
                // SAFETY: host 由本测试线程创建并持有，退出时连同子控件一并销毁。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        // SAFETY: 读取当前进程模块句柄，创建隐藏宿主与子 EDIT 控件，仅在本测试线程内操作。
        let (host, single, multi) = unsafe {
            let instance = GetModuleHandleW(None).expect("获取模块句柄失败");
            let host = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                260,
                120,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("创建隐藏宿主窗口失败");
            let single = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32),
                0,
                0,
                220,
                28,
                Some(host),
                None,
                Some(instance.into()),
                None,
            )
            .expect("创建隐藏单行 EDIT 失败");
            let multi = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_BORDER.0 | ES_MULTILINE as u32),
                0,
                32,
                220,
                80,
                Some(host),
                None,
                Some(instance.into()),
                None,
            )
            .expect("创建隐藏多行 EDIT 失败");
            (HostGuard(host), single, multi)
        };
        let _keep_host_alive = &host;

        let dpi = 144;
        let expected_x = (6 * dpi + 48) / 96;
        let expected_y = (4 * dpi + 48) / 96;

        apply_edit_padding(single, dpi, false);
        // SAFETY: single 属于当前测试线程且仍存活，EM_GETMARGINS 只读边距值。
        let margins = unsafe { SendMessageW(single, EM_GETMARGINS, None, None) }.0 as u32;
        let left = (margins & 0xFFFF) as i32;
        let right = ((margins >> 16) & 0xFFFF) as i32;
        assert_eq!(left, expected_x, "单行 EDIT 左边距应按 DPI 设好");
        assert_eq!(right, expected_x, "单行 EDIT 右边距应按 DPI 设好");
        assert!(left > 0 && right > 0, "单行 EDIT 左右边距必须非零");

        let mut client = RECT::default();
        // SAFETY: multi 仍存活，client 为本函数可写栈局部量。
        unsafe { GetClientRect(multi, &raw mut client) }.expect("读取多行 EDIT 客户区失败");
        let mut before = RECT::default();
        // SAFETY: multi 仍存活，EM_GETRECT 读取设置前的默认排版矩形。
        unsafe {
            let _ = SendMessageW(
                multi,
                EM_GETRECT,
                None,
                Some(LPARAM((&raw mut before) as isize)),
            );
        }
        apply_edit_padding(multi, dpi, true);
        let mut after = RECT::default();
        // SAFETY: multi 仍存活，EM_GETRECT 将更新后的排版矩形写入栈上的 after。
        unsafe {
            let _ = SendMessageW(
                multi,
                EM_GETRECT,
                None,
                Some(LPARAM((&raw mut after) as isize)),
            );
        }
        // User32 处理 EM_SETRECTNP 时会在传入矩形之上叠加控件既有的左右字符边距，
        // 因此实际排版矩形在四个方向上至少内缩到 (expected_x, expected_y) 且比默认更紧。
        assert!(
            after.left >= expected_x && after.left > before.left,
            "多行 EDIT 左内缩未生效：before={} after={} expected>={expected_x}",
            before.left,
            after.left
        );
        assert!(
            after.top >= expected_y && after.top > before.top,
            "多行 EDIT 上内缩未生效：before={} after={} expected>={expected_y}",
            before.top,
            after.top
        );
        assert!(
            after.right <= (client.right - client.left) - expected_x && after.right < before.right,
            "多行 EDIT 右内缩未生效：before={} after={}",
            before.right,
            after.right
        );
        assert!(
            after.bottom <= (client.bottom - client.top) - expected_y
                && after.bottom < before.bottom,
            "多行 EDIT 下内缩未生效：before={} after={}",
            before.bottom,
            after.bottom
        );
    }
}
