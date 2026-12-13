//! 界面字体的唯一来源：面名、字高、实测字宽都从这里出。
//!
//! # 为什么要有这个文件
//!
//! 改动前有三条各自为政的取字体路子：`dialog_template.rs` 走
//! `SPI_GETNONCLIENTMETRICS.lfMessageFont`（96 DPI + 磅值，交给 User32 缩放），
//! 而 `notice.rs` / `info.rs` / `choice.rs` 的自绘文字一律硬编码 `"Segoe UI"` 加自己算的像素高。
//! Windows 11 的系统消息字体是 **Segoe UI Variable Text**（带光学尺寸），硬编码旧面名会让
//! 自绘文字与同屏的原生控件**字形不同、笔画粗细不同**——这就是「字体渲染不好」的主因，
//! 不是 ClearType 开关的问题。本文件把面名收敛到系统消息字体一个来源。
//!
//! # 缩放只发生一次
//!
//! [`message_font`] 用 `SystemParametersInfoForDpi` 按**目标 DPI** 取 `lfMessageFont`，
//! 拿到的 `lfHeight` 已经是该 DPI 下的像素值，直接交给 `CreateFontIndirectW`，
//! 调用侧**不许再乘任何缩放系数**。`dialog_template.rs` 那条 96 DPI + 磅值的路子保持原样
//! （由 User32 负责按窗口 DPI 缩放），两条路各自只有一次缩放，互不叠加——
//! 用例 [`message_font_face_matches_system_dialog_font`] 用「字高最多差 1px」钉住这一点。
//!
//! # 字体平滑
//!
//! `lfQuality` 一律保持 `DEFAULT_QUALITY`。**不许**改成 `CLEARTOOL_QUALITY`：那会盖掉用户
//! 在「轻松使用 → 显示」里关掉字体平滑的选择。面名对了之后，系统自己会按用户设置选平滑方式。
//!
//! # 线程归属
//!
//! 只查询系统度量与本线程创建的字体对象。返回的 `HFONT` 由调用方（或 [`FontSet`]）删除，
//! 与本仓库既有惯例一致。

// 本文件是「先落公共件、再接消费者」的那一步：设置窗口与画布反馈层分两批接进来，
// 落地顺序里必然出现「已建好但还没人调」的状态。项目门禁是 `clippy -D warnings`，
// 所以这里显式放过 dead_code，而不是把公共件和两处改造挤进同一个提交。
// 消费者接完（`window::settings` 与 `window::notice` 都改走本文件）之后应当删掉这一条，
// 由 `scripts/tests/test_gate_contract.py` 之外的评审负责提醒。
#![allow(dead_code)]

use std::ffi::c_void;

use windows::Win32::{
    Foundation::SIZE,
    Graphics::Gdi::{
        CreateFontIndirectW, DEFAULT_CHARSET, DeleteObject, GetDC, GetObjectW,
        GetTextExtentPoint32W, GetTextMetricsW, HDC, HFONT, HGDIOBJ, LOGFONTW, ReleaseDC,
        SelectObject, TEXTMETRICW,
    },
    UI::{
        HiDpi::SystemParametersInfoForDpi,
        WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS},
    },
};

/// 半粗字重（分区标题与卡片标题）。与 `settings.rs` / `info.rs` 原来用的 600 同值。
pub(crate) const WEIGHT_SEMIBOLD: i32 = 600;
/// 常规字重。
pub(crate) const WEIGHT_REGULAR: i32 = 400;

/// 该 DPI 下的系统消息字体定义。`lfHeight` 已是该 DPI 的像素值（负数＝按 em 匹配，
/// 中文才不会挑到衬线体）。`dpi` 以 96 为下限，取不到系统度量时走 [`fallback_font`]。
pub(crate) fn message_font(dpi: u32) -> LOGFONTW {
    let dpi = dpi.max(96);
    if let Some(font) = metrics_font_at(dpi) {
        return font;
    }
    fallback_font(dpi)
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
        ..Default::default()
    };
    for (slot, unit) in font.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *slot = unit;
    }
    font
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

/// 一个 DPI 下成套的字体：常规 + 半粗。句柄在这里成对创建、成对删除，
/// 免得调用侧漏掉某一句柄（`notice.rs` 的 `Fonts` 就是这个形状，这里收成公共件）。
pub(crate) struct FontSet {
    dpi: u32,
    regular: HFONT,
    semibold: HFONT,
}

impl FontSet {
    pub(crate) fn new(dpi: u32) -> Self {
        let dpi = dpi.max(96);
        Self {
            dpi,
            regular: create_message_font(dpi, WEIGHT_REGULAR),
            semibold: create_message_font(dpi, WEIGHT_SEMIBOLD),
        }
    }

    pub(crate) fn regular(&self) -> HFONT {
        self.regular
    }

    pub(crate) fn semibold(&self) -> HFONT {
        self.semibold
    }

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
pub(crate) fn font_descriptor(font: HFONT) -> Option<LOGFONTW> {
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
    use crate::window::dialog_template::DialogTemplate;
    use windows::Win32::{
        Foundation::LPARAM,
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_GETFONT},
        },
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
}
