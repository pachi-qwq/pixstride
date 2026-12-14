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
//! # 界面字体面名
//!
//! 用户可以不用系统消息字体，改用本机装着的任意字体（含只登记在 `HKCU` 的每用户字体，
//! 如 `LXGW WenKai Screen`）。偏好落盘为 `settings.ini` 的 `ui_font`，运行期收在本文件的
//! [`UI_FACE`] 一处，由 [`message_font`] 在生成字体定义时替换面名——字高、字重、字符集仍取
//! 系统值，所以换面不会把字号换掉。字体被卸载时 [`ui_face_for`] 判不过，无声回落系统字体。
//!
//! # 字体平滑
//!
//! 系统关闭字体平滑（`SPI_GETFONTSMOOTHING`）时一律回落 `DEFAULT_QUALITY`，不擅自替用户开启；
//! 其余情况原样保留系统报的 `lfMessageFont.lfQuality`。
//!
//! 这里**刻意不去动质量档**。曾按「经典 ClearType 的整像素吸附是锯齿主因」这一判断试过
//! `CLEARTYPE_NATURAL_QUALITY`，本机（4K 175%）实测把它与经典档各画一遍逐像素对比：
//! `Segoe UI` 与 `LXGW WenKai Screen` 两支字体下，过渡灰像素数与墨量**完全相同**，
//! 只有拉丁串宽多了 2 像素；暗底白字那组也一样（彩边像素 899 对 898）。
//! 也就是说换档没有取消任何锯齿，反而让自绘文字与原生对话框模板量到的字宽不再一致。
//! 结论与原始证据记在决策台账 `UIF-QUALITY-NATURAL`，别照抄「换自然字距能治锯齿」这个说法。
//!
//! # 线程归属
//!
//! 只查询系统度量与本线程创建的字体对象。返回的 `HFONT` 由调用方（或 [`FontSet`]）删除，
//! 与本仓库既有惯例一致。

use std::{ffi::c_void, sync::Mutex};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, COLOR_BTNFACE, COLOR_WINDOW, COLOR_WINDOWTEXT,
            CreateFontIndirectW, DEFAULT_CHARSET, DEFAULT_QUALITY, DeleteObject,
            EnumFontFamiliesExW, FONT_QUALITY, GetDC, GetSysColor, GetTextExtentPoint32W,
            GetTextMetricsW, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, ReleaseDC,
            SYMBOL_CHARSET, SelectObject, TEXTMETRICW,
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

/// `lfPitchAndFamily` 高半字节的「符号族」标记。`windows` 0.62 没有导出 `FF_SYMBOL`
/// （只给了 `FF_DONTCARE`），这里按 Win32 文档的值写成具名常量，不参与别处计算。
const FF_SYMBOL_FAMILY: u8 = 0xC0;

/// 界面字体面名偏好本身。`None` 表示跟随系统消息字体。
///
/// 归一化规则（哪些写法算「没有偏好」）收在这一个类型里，而不是散在读写两头：进程级存储
/// [`UI_FACE`] 只是拿着它，规则可以脱离全局量在单测里逐条判，用例不必去动那个别的线程也要读的全局量。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FacePreference(Option<String>);

impl FacePreference {
    /// 把一种写法收成内部值。`None`、空白串与 `settings::SYSTEM_FACE` 都算「跟随系统」。
    /// 这里也 trim 一次：正常来源是 `settings::sanitize_face`（已经裁过），但这个类型的契约是
    /// 「任何说法都归同一档」，不该靠调用侧守。面名本身的大小写保留——界面要回显用户那一份写法，
    /// 比较时再按不区分大小写走 `face_in_catalog`。
    pub(crate) fn from_setting(face: Option<&str>) -> Self {
        let Some(face) = face.map(str::trim) else {
            return Self(None);
        };
        if face.is_empty() || face == crate::settings::SYSTEM_FACE {
            Self(None)
        } else {
            Self(Some(face.to_string()))
        }
    }

    pub(crate) fn get(&self) -> Option<String> {
        self.0.clone()
    }
}

/// 界面字体面名的进程级偏好。
///
/// 形状照 `i18n::CURRENT_LOCALE`：启动读盘与设置页改动都落到这一处，避免「设置里选了某个面、
/// 另一处又按盘上的原始值解释」这种两套口径。字体定义只能从 [`message_font`] 出，
/// 所以这一个静态量就足以让全部窗口（含原生对话框模板）一起跟上。
/// 单测不许直接写它——见 [`FacePreference`] 的分工，与本文件 `with_ui_face` 提供的本线程覆盖。
static UI_FACE: Mutex<FacePreference> = Mutex::new(FacePreference(None));

/// 半粗字重（主要标题）。注意 `Segoe UI` 与 `Microsoft YaHei UI` 在 GDI 下会把 600 映射到 700
/// 粗体，因此只用于顶层标题，不要大面积套在次级分组和正文字段上。
pub(crate) const WEIGHT_SEMIBOLD: i32 = 600;
/// 常规字重。
pub(crate) const WEIGHT_REGULAR: i32 = 400;

/// 该 DPI 下的界面字体定义：系统消息字体的度量，加上本进程选定的字体面名。
///
/// 字高、字重、斜体、字符集一律忠实沿用 `SPI_GETNONCLIENTMETRICS.lfMessageFont`；只有面名
/// 允许被用户偏好替换（[`set_ui_face`]，未设置时与改动前逐字节相同）。
/// 质量档同样跟随系统：关掉平滑时回落 `DEFAULT_QUALITY`，绝不擅自开启。
pub(crate) fn message_font(dpi: u32) -> LOGFONTW {
    let dpi = dpi.max(96);
    let Some(system) = metrics_font_at(dpi) else {
        let mut font = fallback_font(dpi);
        if let Some(face) = ui_face() {
            font = with_face(&font, &face);
        }
        return font;
    };
    let mut font = system;
    if !font_smoothing_enabled() {
        font.lfQuality = DEFAULT_QUALITY;
    }
    if let Some(face) = ui_face() {
        font = with_face(&font, &face);
    }
    font
}

/// 纯函数：换掉面名，其余字段一个都不动。
///
/// 面名按 `lfFaceName` 的容量（`[u16; 32]`，含结尾 NUL 即 31 个码元）裁断；裁断处落在代理对
/// 中间时丢掉那个高位代理，免得塞进一个 `U+FFFD` 变成谁也匹配不上的假面名。
pub(crate) fn with_face(base: &LOGFONTW, face: &str) -> LOGFONTW {
    let units: Vec<u16> = face.encode_utf16().take(31).collect();
    let mut end = units.len();
    if end > 0 && (units[end - 1] & 0xFC00) == 0xD800 {
        end -= 1;
    }
    let mut font = *base;
    font.lfFaceName = [0; 32];
    font.lfFaceName[..end].copy_from_slice(&units[..end]);
    font
}

/// 设定界面字体面名偏好。传 `None`、空串或 `settings::SYSTEM_FACE` 都是「跟随系统」。
///
/// 这里**不判可用性**：可用性由 [`ui_face_for`] 在生效前对着系统枚举表判一次。设置窗口改动后
/// 调用本函数，已建好的窗口靠各自的字体重建通路（`rebuild_fonts` / `WM_SETTINGCHANGE`）跟上。
pub(crate) fn set_ui_face(face: Option<&str>) {
    set_ui_face_from(FacePreference::from_setting(face));
}

fn set_ui_face_from(preference: FacePreference) {
    if let Ok(mut slot) = UI_FACE.lock() {
        *slot = preference;
    }
}

/// 当前进程的面名偏好（`None` = 跟随系统）。锁被毒化时按「没有偏好」处理，绝不在画字路径上崩。
///
/// 先查本线程的用例覆盖值：`UI_FACE` 是进程级全局量，用例是多线程跑的，
/// 谁在里面改一次就会污染同一批里断言系统面名的其它用例。形状照 `i18n::current_locale`。
pub(crate) fn ui_face() -> Option<String> {
    if let Some(override_value) = test_face_override() {
        return override_value;
    }
    // 锁被毒化时按「跟随系统」处理：画字路径上宁可退回系统字体，也不 panic。
    match UI_FACE.lock() {
        Ok(slot) => slot.get(),
        Err(_) => None,
    }
}

#[cfg(test)]
thread_local! {
    /// 外层 `Option` 区分两件事：`None` = 这条线程没设覆盖，`Some(None)` = 覆盖成「跟随系统」。
    /// 用 `RefCell` 而不是 `Cell`：里面装着 `String`，不是 `Copy`。
    static TEST_UI_FACE: std::cell::RefCell<Option<Option<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// 用例侧的本线程覆盖值。生产构建里恒为 `None`，因此这条分支不参与发布路径。
#[cfg(test)]
fn test_face_override() -> Option<Option<String>> {
    TEST_UI_FACE.with(|slot| slot.borrow().clone())
}

#[cfg(not(test))]
fn test_face_override() -> Option<Option<String>> {
    None
}

/// 在本线程临时把面名偏好换成 `face`（`None` = 跟随系统），闭包返回后原样恢复。仅用例使用。
#[cfg(test)]
pub(crate) fn with_ui_face<R>(face: Option<&str>, run: impl FnOnce() -> R) -> R {
    let outer = TEST_UI_FACE.with(|slot| slot.replace(Some(face.map(str::to_string))));
    let value = run();
    TEST_UI_FACE.with(|slot| slot.replace(outer));
    value
}

/// 把盘上的 `ui_font` 收成能直接生效的面名：跟随系统或本机确实装着这个字体时回 `Some`，
/// 字体已被卸载时回 `None`（于是 [`message_font`] 沿用系统消息字体）。
/// 用户卸载字体之后程序不该弹窗、不该报错、更不该起不来。
pub(crate) fn ui_face_for(preferred: &str) -> Option<String> {
    face_in_catalog(&installed_ui_faces(), preferred)
}

/// 纯函数版本：在给定的一份字体族表里找 `preferred`，按不区分大小写比（Windows 的面名本就
/// 不区分大小写，`Segoe UI` 与 `segoe ui` 是同一支）。跟随系统或表里没有都回 `None`。
/// 设置窗口用开框时枚举好的那份表判，避免每改一次就重跑整张表。
pub(crate) fn face_in_catalog(catalog: &[String], preferred: &str) -> Option<String> {
    if preferred == crate::settings::SYSTEM_FACE {
        return None;
    }
    let wanted = preferred.to_lowercase();
    catalog
        .iter()
        .find(|face| face.to_lowercase() == wanted)
        .cloned()
}

/// 本机可枚举的字体族名，取自 `EnumFontFamiliesExW`。系统级与**每用户安装的字体都会出现**
/// （本机 `LXGW WenKai Screen` 等 8 支就登记在 `HKCU\...\Fonts`）。
///
/// 过滤掉两类不该进「界面字体」下拉的：`@` 前缀的竖排专用面，以及符号族（`Wingdings` 那一类）。
/// 返回顺序按不区分大小写的面名排，同一面名的多种大小写写法收成一条。
pub(crate) fn installed_ui_faces() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    // SAFETY: GetDC(None) 取屏幕 DC 只用于枚举，随即归还；found 是本函数的局部量，
    // 其可变指针作为 LPARAM 传给回调，回调在 EnumFontFamiliesExW 返回前不再被别处引用。
    unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return Vec::new();
        }
        let base = LOGFONTW {
            lfCharSet: DEFAULT_CHARSET,
            ..Default::default()
        };
        EnumFontFamiliesExW(
            dc,
            &raw const base,
            Some(collect_face),
            LPARAM(&raw mut found as *mut c_void as isize),
            0,
        );
        ReleaseDC(None, dc);
    }
    let mut seen: Vec<String> = Vec::with_capacity(found.len());
    for face in found {
        if !seen.iter().any(|kept| kept.eq_ignore_ascii_case(&face)) {
            seen.push(face);
        }
    }
    seen.sort_by_key(|face| face.to_lowercase());
    seen
}

/// `EnumFontFamiliesExW` 的回调。第一个参数指向 `ENUMLOGFONTEXDW` 的开头，而该结构的第一个
/// 字段就是 `LOGFONTW`，所以按 `LOGFONTW` 读 `lfFaceName` 是合法偏移，不是猜内存布局。
/// 返回 1 表示继续枚举，返回 0 会让 GDI 提前停下——这里永远继续，收不收这一支由过滤决定。
unsafe extern "system" fn collect_face(
    logfont: *const LOGFONTW,
    _metrics: *const TEXTMETRICW,
    _font_type: u32,
    lparam: LPARAM,
) -> i32 {
    if logfont.is_null() {
        return 1;
    }
    // SAFETY: 调用方保证 logfont 在本次回调期间有效，lparam 由 installed_ui_faces 传入
    // 且指向它自己持有的 Vec。
    unsafe {
        let descriptor = &*logfont;
        let face = face_name(descriptor);
        let vertical = face.starts_with('@');
        let symbol = descriptor.lfCharSet == SYMBOL_CHARSET
            || (descriptor.lfPitchAndFamily & 0xF0) == FF_SYMBOL_FAMILY;
        if !face.is_empty() && !vertical && !symbol {
            if let Some(sink) = (lparam.0 as *mut Vec<String>).as_mut() {
                sink.push(face);
            }
        }
    }
    1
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

/// 深色底浮层上的文字该用哪一档抗锯齿。返回 `None` 表示沿用系统值，不改。
///
/// - 高对比度模式：不改。那一档是用户在辅助功能里为自己定的，程序替他改主意是越界。
/// - 系统关闭字体平滑：不改。此时 [`message_font`] 已经是 `DEFAULT_QUALITY`，没有彩边可言。
/// - 其余情况：改 `ANTIALIASED_QUALITY`（灰度）。ClearType 是把同一条灰度斜坡按红绿蓝三条
///   子像素错开铺出来的，浅字配深底时这个错位就表现为字边缘的彩色毛边。判据落在
///   `window::notice::tests::dark_card_text_draws_without_subpixel_fringing`：同一行白字画在
///   卡片实际底色上，接管后彩边 0 个像素，不接管（走系统 ClearType）实测 1664 个。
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

/// 按系统消息字体建一个指定字重的字体句柄。`dpi` 取 `GetDpiForWindow`（96 为下限）。
///
/// 返回的句柄由调用方删除；批量场景用 [`FontSet`]，它负责成对释放。
pub(crate) fn create_message_font(dpi: u32, weight: i32) -> HFONT {
    let mut descriptor = message_font(dpi);
    descriptor.lfWeight = weight;
    // SAFETY: descriptor 是本次调用期间有效的栈结构，CreateFontIndirectW 会把定义复制进新对象。
    unsafe { CreateFontIndirectW(&raw const descriptor) }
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

/// 把 LOGFONTW 的面名取出来（截到第一个 0）。字体枚举回调与用例都走这一条，不留两套读法。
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

    /// 枚举必须给出**能直接填进 `lfFaceName` 的那一套名字**，并且把两类不该出现在界面字体里的
    /// 条目挡掉：竖排专用面（`@` 前缀）与符号族。判据只用必然成立的性质，不依赖本机装了哪
    /// 几支第三方字体——那会让换机就跑红。
    #[test]
    fn installed_faces_are_filtered_and_sorted() {
        let faces = installed_ui_faces();
        assert!(
            faces.len() > 10,
            "枚举几乎不可能只回 {} 条，怀疑调用失败被吞了",
            faces.len()
        );
        assert!(
            faces
                .iter()
                .any(|face| face.eq_ignore_ascii_case("Segoe UI")),
            "系统必然装着 Segoe UI，枚举里却没有它"
        );
        for face in &faces {
            assert!(!face.starts_with('@'), "竖排面 {face:?} 不该进界面字体列表");
            assert!(!face.is_empty(), "枚举不该交回空面名");
            assert!(
                face.encode_utf16().count() <= 31,
                "面名 {face:?} 超过 lfFaceName 容量，填回去会被截断"
            );
        }
        let lowered: Vec<String> = faces.iter().map(|face| face.to_lowercase()).collect();
        let mut pairs = lowered.windows(2);
        assert!(
            pairs.all(|pair| pair[0] <= pair[1]),
            "列表没有按不区分大小写排好，下拉里会乱序"
        );
        let mut deduped = lowered.clone();
        deduped.dedup();
        assert_eq!(
            deduped.len(),
            lowered.len(),
            "同一面名出现了两次以上，下拉里会有重复条目"
        );
    }

    /// 面名比对必须不区分大小写（Windows 的面名本就如此），且 `system` 必须被当成「没有偏好」。
    #[test]
    fn catalog_lookup_is_case_insensitive_and_system_means_none() {
        let catalog = vec!["Segoe UI".to_string(), "LXGW WenKai Screen".to_string()];
        assert_eq!(
            face_in_catalog(&catalog, crate::settings::SYSTEM_FACE).as_deref(),
            None,
            "跟随系统不该被当成一个真实面名"
        );
        assert_eq!(
            face_in_catalog(&catalog, "segoe ui").as_deref(),
            Some("Segoe UI"),
            "小写写法应当命中同一支字体"
        );
        assert_eq!(
            face_in_catalog(&catalog, "LXGW WenKai GB Screen").as_deref(),
            None,
            "表里没有的面名必须判为不可用，而不是原样返回"
        );
    }

    /// 换面只许动面名：字高、字重、字符集、质量档全部保持系统值——否则用户在设置里换字体
    /// 会连带把字号也换掉。
    #[test]
    fn with_face_replaces_only_the_face_name() {
        let base = message_font(144);
        let swapped = with_face(&base, "LXGW WenKai Screen");
        assert_eq!(face_name(&swapped), "LXGW WenKai Screen");
        assert_eq!(swapped.lfHeight, base.lfHeight, "换面不该改字高");
        assert_eq!(swapped.lfWeight, base.lfWeight, "换面不该改字重");
        assert_eq!(swapped.lfCharSet, base.lfCharSet, "换面不该改字符集");
        assert_eq!(swapped.lfQuality, base.lfQuality, "换面不该改质量档");
        assert_eq!(
            face_name(&base),
            face_name(&message_font(144)),
            "原定义不该被改到"
        );
    }

    /// 面名超过 `lfFaceName` 容量时按 UTF-16 码元裁断，且不得留下半个代理对。
    #[test]
    fn with_face_truncates_a_name_that_does_not_fit() {
        let base = message_font(96);
        let long = format!("{}尾", "面".repeat(40));
        let cut = with_face(&base, &long);
        let got = face_name(&cut);
        assert_eq!(got.encode_utf16().count(), 31, "裁断没有落在 31 个码元上");
        let units: Vec<u16> = got.encode_utf16().collect();
        assert!(
            String::from_utf16(&units).is_ok(),
            "裁断把代理对切开了，面名里会出现替换字符"
        );
        assert!(!got.ends_with(char::REPLACEMENT_CHARACTER));
    }

    /// 生效通路：设了面名之后 `message_font` 与 `FontSet` 都跟着换，且度量不变。
    /// 用 `with_ui_face` 而不是直接改全局量——用例是多线程跑的，改全局会污染同批其它断言。
    #[test]
    fn message_font_adopts_the_selected_face_end_to_end() {
        let system_face = face_name(&message_font(144));
        let chosen = "Microsoft YaHei UI";
        with_ui_face(Some(chosen), || {
            let descriptor = message_font(144);
            assert_eq!(face_name(&descriptor), chosen);
            let set = FontSet::new(144);
            assert_eq!(
                face_name(&font_descriptor(set.regular()).expect("常规定义")),
                chosen,
                "FontSet 没跟上面名偏好，自绘文字仍是系统字体"
            );
            assert_eq!(descriptor.lfHeight, message_font(144).lfHeight);
        });
        assert_eq!(
            face_name(&message_font(144)),
            system_face,
            "闭包结束后没有恢复成系统面名"
        );
    }

    /// 归一化规则本身：哪些写法算「跟随系统」。刻意不经过进程级槽位——`UI_FACE` 是别的线程
    /// 也要读的全局量，用例写它就会引入跨线程串值；生产那一环由 `message_font` 那两条覆盖。
    #[test]
    fn face_preference_normalizes_every_way_of_saying_system() {
        for not_a_choice in [
            None,
            Some(""),
            Some("   "),
            Some(crate::settings::SYSTEM_FACE),
        ] {
            assert_eq!(
                FacePreference::from_setting(not_a_choice).get(),
                None,
                "写法 {not_a_choice:?} 应当被收成「没有偏好」"
            );
        }
        assert_eq!(
            FacePreference::from_setting(Some("LXGW WenKai Screen"))
                .get()
                .as_deref(),
            Some("LXGW WenKai Screen"),
            "真实面名不该被归一化掉"
        );
        // 大小写敏感的存储：Windows 找字体不区分大小写，但界面要回显用户那一份写法，
        // 所以这里归一化的只有「是不是 system」，不是面名本身。
        assert_eq!(
            FacePreference::from_setting(Some("SYSTEM"))
                .get()
                .as_deref(),
            Some("SYSTEM"),
            "非 `system` 原样大小写不该被当成跟随系统——它更可能是一支真叫这名的字体"
        );
    }

    /// 换面不能只是「我们把面名写进了 `LOGFONTW`」——必须证 GDI 真的解析到了那一支字体。
    /// 判据取 `GetTextFaceW`：它返回的是这个字体对象**实际选用**的面名，GDI 找不到时会
    /// 悄悄换成别的面并把那个名字交回来，所以这一条能抓住「枚举表里有、但建不出来」的情况。
    #[test]
    fn selected_face_is_the_one_gdi_actually_resolves() {
        // 只在本用例里引：它是「证 GDI 真解析到了那一支」这一步的专用 API，
        // 放进文件顶部会在非 test 构建里成为未使用导入。
        use windows::Win32::Graphics::Gdi::GetTextFaceW;
        // 取整个字母表的抽样而不是前 12 条：按排序取前 N 条只会测到 A 打头的那几支，
        // 而用户真正想用的（本机是 `LXGW WenKai Screen`）在中间。每隔 20 支取一支，
        // 首尾各保一条，样本量固定在二十上下，换机器也不会跑爆。
        let all = installed_ui_faces();
        assert!(!all.is_empty(), "枚举不该交回空表");
        let mut sample: Vec<&String> = Vec::new();
        for (index, face) in all.iter().enumerate() {
            if index % 20 == 0 || index + 1 == all.len() {
                sample.push(face);
            }
        }
        for face in sample {
            let mut descriptor = message_font(144);
            descriptor.lfFaceName = [0; 32];
            for (index, unit) in face.encode_utf16().enumerate() {
                descriptor.lfFaceName[index] = unit;
            }
            let font = unsafe { CreateFontIndirectW(&raw const descriptor) };
            assert!(
                !font.is_invalid(),
                "枚举报出的面 {face:?} 竟然建不出字体对象"
            );
            // SAFETY: 屏幕 DC 只用于查这个字体的实际面名，同函数内配对 SelectObject 还原、
            // ReleaseDC 归还；buffer 是本用例的可写局部量。
            let resolved = unsafe {
                let dc = GetDC(None);
                let previous = SelectObject(dc, HGDIOBJ(font.0));
                let mut buffer = [0u16; 64];
                let written = GetTextFaceW(dc, Some(&mut buffer)).max(0) as usize;
                SelectObject(dc, previous);
                ReleaseDC(None, dc);
                let end = buffer
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or_else(|| written.min(buffer.len()));
                String::from_utf16_lossy(&buffer[..end])
            };
            // GDI 可能在面名尾巴带上风格后缀（如 `Bold`），所以比前缀而不是比全等。
            assert!(
                resolved.eq_ignore_ascii_case(face.as_str())
                    || resolved.to_lowercase().starts_with(&face.to_lowercase()),
                "请求 {face:?}，GDI 实际用的是 {resolved:?}"
            );
            // SAFETY: 该句柄由本用例创建，此刻没有 DC 还选着它。
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
        }
    }

    /// 字体被卸载：判不过枚举表 → 回落系统字体，不报错。这是设置里存着旧面名、下次启动时
    /// 字体已经不在的唯一通路。
    #[test]
    fn uninstalled_face_falls_back_to_system_font() {
        let resolved = face_in_catalog(&installed_ui_faces(), "NoSuchFace Anyone Would Install");
        assert_eq!(resolved, None, "没装着的字体不该被当成可用面名");
        let system_face = face_name(&message_font(144));
        with_ui_face(resolved.as_deref(), || {
            assert_eq!(
                face_name(&message_font(144)),
                system_face,
                "回落之后又换了别的面名，与系统值不一致"
            );
        });
    }
}
