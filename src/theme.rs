//! 应用外观：主题模式、系统强调色与各原生表面的调色板。
//!
//! 职责边界：本模块只回答两件事——「系统现在是什么外观」与「某个表面该用哪个颜色」。
//! 画布不参与换肤：棋盘两档灰与照片像素保持原色（设计稿硬要求），所以这里没有任何值会流向
//! 渲染层，`src/checker.rs` 的常量与本模块无耦合。
//!
//! 线程归属：`SystemAppearance::query`、`resolve`、`apply_title_bar`、`apply_control_theme`
//! 读窗口站/注册表状态或改窗口属性，只在 UI 线程调用。纯计算函数（`build_palette`、
//! `accent_strong`、`contrast_ratio`）不碰系统状态，可在任意线程与单元测试里确定性复算——
//! 判据因此不依赖测试机当前的 Windows 主题。

use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmGetColorizationColor, DwmSetWindowAttribute},
        Gdi::{
            COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_MENU,
            COLOR_MENUTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
        },
    },
    UI::{
        Accessibility::HIGHCONTRASTW,
        Controls::SetWindowTheme,
        WindowsAndMessaging::{
            SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        },
    },
};

/// 用户可选的外观模式。落盘键见 `src/settings.rs` 的 `theme`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    /// 跟随系统的浅色/深色选择；系统开启高对比度时让给高对比度。
    System,
    Light,
    Dark,
    /// 高对比度：文字与底色至少 7:1，次要文字不淡化，选中与焦点用实色描边。
    HighContrast,
}

// 键名会写进用户的 settings.ini，改名等于丢配置，只能新增不能重命名。
impl ThemeMode {
    pub(crate) const VALUES: [(ThemeMode, &'static str); 4] = [
        (ThemeMode::System, "system"),
        (ThemeMode::Light, "light"),
        (ThemeMode::Dark, "dark"),
        (ThemeMode::HighContrast, "contrast"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(mode, _)| *mode == self)
            .map_or("system", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(mode, _)| *mode)
    }
}

/// 界面语言选择。`System` 表示跟随系统首选语言，另两项为强制指定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LanguageChoice {
    System,
    ZhCn,
    En,
}

impl LanguageChoice {
    pub(crate) const VALUES: [(LanguageChoice, &'static str); 3] = [
        (LanguageChoice::System, "system"),
        (LanguageChoice::ZhCn, "zh-CN"),
        (LanguageChoice::En, "en"),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::VALUES
            .iter()
            .find(|(choice, _)| *choice == self)
            .map_or("system", |(_, key)| *key)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::VALUES
            .iter()
            .find(|(_, value)| *value == key)
            .map(|(choice, _)| *choice)
    }
}

/// 一个不透明颜色。用结构体而不是 `COLORREF` 传递，是为了能离线断言通道值与对比度：
/// `COLORREF` 的字节序是 BGR，期望值写成 0xRRGGBB 会静默反了。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgb {
    pub(crate) red: u8,
    pub(crate) green: u8,
    pub(crate) blue: u8,
}

impl Rgb {
    pub(crate) const WHITE: Self = Self::new(255, 255, 255);
    pub(crate) const BLACK: Self = Self::new(0, 0, 0);

    pub(crate) const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }

    const fn hex_digit(mark: u8) -> u8 {
        if mark.is_ascii_digit() {
            mark - b'0'
        } else {
            (mark | 0x20) - b'a' + 10
        }
    }

    /// 解析 `#RRGGBB`。只用于编译期常量，输入由本文件的字面量决定，不做运行时校验。
    pub(crate) const fn hex(value: &str) -> Self {
        let bytes = value.as_bytes();
        Self::new(
            Self::hex_digit(bytes[1]) << 4 | Self::hex_digit(bytes[2]),
            Self::hex_digit(bytes[3]) << 4 | Self::hex_digit(bytes[4]),
            Self::hex_digit(bytes[5]) << 4 | Self::hex_digit(bytes[6]),
        )
    }

    pub(crate) const fn rgb(value: u32) -> Self {
        Self::new((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    pub(crate) fn to_colorref(self) -> u32 {
        u32::from(self.red) | u32::from(self.green) << 8 | u32::from(self.blue) << 16
    }

    /// 混色：`self_weight` 是自身所占比例，其余分给 `other`。
    /// 调用点一律用 [`Rgb::tinted_with_accent`] 或写明权重，因为这个参数的方向反过来就是
    /// 「底色变强调色」，浅底上会把正文对比度从 12:1 打到 4:1 以下（本轮实测踩过）。
    pub(crate) fn mixed_with(self, other: Self, self_weight: f32) -> Self {
        let keep = 1.0 - self_weight;
        let blend = |near: u8, far: u8| -> u8 {
            (f32::from(near) * self_weight + f32::from(far) * keep)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Self::new(
            blend(self.red, other.red),
            blend(self.green, other.green),
            blend(self.blue, other.blue),
        )
    }

    /// 在底色上叠一层强调色，`accent_share` 是强调色的占比（设计稿取 0.16）。
    pub(crate) fn tinted_with_accent(self, accent: Self, accent_share: f32) -> Self {
        self.mixed_with(accent, 1.0 - accent_share)
    }

    /// WCAG 2.1 相对亮度。
    fn luminance(self) -> f64 {
        fn channel(value: u8) -> f64 {
            let linear = f64::from(value) / 255.0;
            if linear <= 0.03928 {
                linear / 12.92
            } else {
                ((linear + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.red) + 0.7152 * channel(self.green) + 0.0722 * channel(self.blue)
    }
}

/// 两个颜色的 WCAG 对比度，用于钉住「换肤之后文字仍然可读」。
pub(crate) fn contrast_ratio(front: Rgb, back: Rgb) -> f64 {
    let first = front.luminance();
    let second = back.luminance();
    let lighter = first.max(second);
    let darker = first.min(second);
    (lighter + 0.05) / (darker + 0.05)
}

/// 黑或白里在 `back` 上对比更高的那个，用来决定强调色底上的文字色。
pub(crate) fn readable_text_on(back: Rgb) -> Rgb {
    if contrast_ratio(Rgb::WHITE, back) >= contrast_ratio(Rgb::BLACK, back) {
        Rgb::WHITE
    } else {
        Rgb::BLACK
    }
}

/// 强调色的可用变体：浅色主题压暗一档（×0.85），深色主题提亮一档（向白混 20%）。
/// 「用系统强调色」不等于照抄：Windows 允许纯黄这类在浅底上几乎看不清的色值，设计稿对六色
/// 实测后都做了这一步（对照表见单测 `accent_derivation_matches_measured_design_table`）。
pub(crate) fn accent_strong(accent: Rgb, dark: bool) -> Rgb {
    if dark {
        accent.mixed_with(Rgb::WHITE, 0.8)
    } else {
        accent.mixed_with(Rgb::BLACK, 0.85)
    }
}

/// 一次查询得到的系统外观事实。当作参数传给纯函数，单测注入固定值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SystemAppearance {
    pub(crate) system_is_dark: bool,
    pub(crate) high_contrast: bool,
    pub(crate) accent: Rgb,
}

/// 系统给不出强调色时的兜底，取 Windows 11 默认强调蓝，与设计稿样张同值。
const FALLBACK_ACCENT: Rgb = Rgb::hex("#0078D4");

impl SystemAppearance {
    pub(crate) fn query() -> Self {
        Self {
            system_is_dark: apps_use_dark(),
            high_contrast: high_contrast_active(),
            accent: system_accent(),
        }
    }

    /// 把模式解析成实际生效的外观。高对比度优先：开了高对比度的用户已经在 Windows 里
    /// 调好配色，任何模式都不该把它盖掉。
    pub(crate) fn resolve(&self, mode: ThemeMode) -> ResolvedAppearance {
        let high_contrast = mode == ThemeMode::HighContrast || self.high_contrast;
        let dark = if high_contrast {
            self.system_is_dark
        } else {
            match mode {
                ThemeMode::System => self.system_is_dark,
                ThemeMode::Light => false,
                ThemeMode::Dark => true,
                // mode 为 HighContrast 时上面一条已经短路，这里不可能到达。
                ThemeMode::HighContrast => true,
            }
        };
        ResolvedAppearance {
            mode,
            dark,
            high_contrast,
            accent: self.accent,
            palette: build_palette(dark, high_contrast, self.accent),
        }
    }
}

/// 生效外观。UI 侧只读它，不再回头查系统。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedAppearance {
    pub(crate) mode: ThemeMode,
    pub(crate) dark: bool,
    pub(crate) high_contrast: bool,
    pub(crate) accent: Rgb,
    pub(crate) palette: Palette,
}

/// 一个表面的完整取色，分三组：页面（设置、图片信息）、通用控件、菜单。
/// 字段全为不透明色：界面都是原生窗口，没有带 alpha 的合成路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub(crate) window: Rgb,
    pub(crate) text: Rgb,
    /// 说明性小字。高对比度下等于 `text`，不做淡化。
    pub(crate) hint: Rgb,
    pub(crate) divider: Rgb,
    pub(crate) control: Rgb,
    pub(crate) control_text: Rgb,
    pub(crate) control_border: Rgb,
    /// 选中项底色，由强调色派生；与页面底色太接近时会退成实色强调（见 `tinted_selection`）。
    pub(crate) selection: Rgb,
    pub(crate) selection_text: Rgb,
    /// 焦点框与主按钮底色。
    pub(crate) accent: Rgb,
    pub(crate) accent_text: Rgb,
    pub(crate) disabled: Rgb,
    pub(crate) menu_back: Rgb,
    pub(crate) menu_text: Rgb,
    pub(crate) menu_selection: Rgb,
    pub(crate) menu_selection_text: Rgb,
    pub(crate) menu_disabled: Rgb,
    /// 「移入回收站」这类破坏性条目的文字色。
    pub(crate) destructive: Rgb,
}

// 设计稿页面令牌，取自 visual-evidence.json 的 textPairs 取样值。
const LIGHT_WINDOW: Rgb = Rgb::hex("#FAFAFA");
const LIGHT_TEXT: Rgb = Rgb::hex("#202020");
const LIGHT_HINT: Rgb = Rgb::hex("#555555");
const LIGHT_MENU_BACK: Rgb = Rgb::hex("#FBFCFC");
const LIGHT_MENU_TEXT: Rgb = Rgb::hex("#202A32");
const LIGHT_DESTRUCTIVE: Rgb = Rgb::hex("#873D38");
const DARK_WINDOW: Rgb = Rgb::hex("#272727");
const DARK_TEXT: Rgb = Rgb::hex("#F4F4F4");
const DARK_HINT: Rgb = Rgb::hex("#C3C3C3");
const DARK_CONTROL: Rgb = Rgb::hex("#3B3B3B");
const DARK_MENU_BACK: Rgb = Rgb::hex("#252525");
const DARK_MENU_TEXT: Rgb = Rgb::hex("#E3E7EB");
const DARK_DESTRUCTIVE: Rgb = Rgb::hex("#EACBC9");

/// 选中态底色：在页面底色上叠 16% 强调色，与设计稿同一配比（样张的 `#D2E9FB` / `#21334A`
/// 就是这么来的，实测正文对比度 12.68:1 与 11.66:1）。
/// 强调色太淡时（系统强调色允许是纯白）混出来的底色与页面几乎同亮，那种「选中」等于没选中，
/// 所以退成实色强调底并把文字换成黑或白。
fn tinted_selection(base: Rgb, accent: Rgb, text: Rgb, dark: bool) -> (Rgb, Rgb) {
    let tinted = base.tinted_with_accent(accent, 0.16);
    if contrast_ratio(tinted, base) >= 1.12 {
        (tinted, text)
    } else {
        let strong = accent_strong(accent, dark);
        (strong, readable_text_on(strong))
    }
}

/// 由「深浅 + 是否高对比 + 系统强调色」算出调色板。纯函数，可离线断言。
pub(crate) fn build_palette(dark: bool, high_contrast: bool, accent: Rgb) -> Palette {
    let strong = accent_strong(accent, dark);
    if high_contrast {
        // 照抄系统方案。系统没开高对比度而用户选了这一档时，GetSysColor 返回标准配色，
        // 仍是纯黑字白底，配合使用方的实色描边与不淡化规则，判据照样达标（由单测钉住）。
        let window = sys_color(COLOR_WINDOW);
        let text = sys_color(COLOR_WINDOWTEXT);
        let menu_back = sys_color(COLOR_MENU);
        let menu_text = sys_color(COLOR_MENUTEXT);
        let selection = sys_color(COLOR_HIGHLIGHT);
        let selection_text = sys_color(COLOR_HIGHLIGHTTEXT);
        return Palette {
            window,
            text,
            hint: text,
            divider: text,
            control: window,
            control_text: text,
            control_border: text,
            selection,
            selection_text,
            // 高对比度下强调不再靠色相：主按钮用文字色铺底、窗口色写字，保证任何方案都可辨。
            accent: text,
            accent_text: window,
            disabled: text,
            menu_back,
            menu_text,
            menu_selection: selection,
            menu_selection_text: selection_text,
            menu_disabled: sys_color(COLOR_GRAYTEXT).darker_than(text, menu_text, selection_text),
            destructive: text,
        };
    }
    if dark {
        let (selection, selection_text) = tinted_selection(DARK_WINDOW, accent, DARK_TEXT, true);
        let (menu_selection, menu_selection_text) =
            tinted_selection(DARK_MENU_BACK, accent, DARK_MENU_TEXT, true);
        Palette {
            window: DARK_WINDOW,
            text: DARK_TEXT,
            hint: DARK_HINT,
            divider: Rgb::hex("#505050"),
            control: DARK_CONTROL,
            control_text: Rgb::WHITE,
            control_border: Rgb::hex("#5A5A5A"),
            selection,
            selection_text,
            accent: strong,
            accent_text: readable_text_on(strong),
            disabled: Rgb::hex("#8A8A8A"),
            menu_back: DARK_MENU_BACK,
            menu_text: DARK_MENU_TEXT,
            menu_selection,
            menu_selection_text,
            menu_disabled: Rgb::hex("#8A8A8A"),
            destructive: DARK_DESTRUCTIVE,
        }
    } else {
        let (selection, selection_text) = tinted_selection(LIGHT_WINDOW, accent, LIGHT_TEXT, false);
        let (menu_selection, menu_selection_text) =
            tinted_selection(LIGHT_MENU_BACK, accent, LIGHT_MENU_TEXT, false);
        Palette {
            window: LIGHT_WINDOW,
            text: LIGHT_TEXT,
            hint: LIGHT_HINT,
            divider: Rgb::hex("#D8D8D8"),
            control: Rgb::WHITE,
            control_text: Rgb::BLACK,
            control_border: Rgb::hex("#9A9A9A"),
            selection,
            selection_text,
            accent: strong,
            accent_text: readable_text_on(strong),
            disabled: Rgb::hex("#767676"),
            menu_back: LIGHT_MENU_BACK,
            menu_text: LIGHT_MENU_TEXT,
            menu_selection,
            menu_selection_text,
            menu_disabled: Rgb::hex("#A0A0A0"),
            destructive: LIGHT_DESTRUCTIVE,
        }
    }
}

impl Rgb {
    /// 高对比度的禁用态不能用「变灰」表达：那正是这一档要消除的弱对比。候选里若有任何一个
    /// 比 `self` 更接近纯黑，就取纯黑，否则保持自身，交由使用方用其他线索表达禁用。
    fn darker_than(self, reference: Rgb, menu_text: Rgb, selection_text: Rgb) -> Rgb {
        [reference, menu_text, selection_text]
            .into_iter()
            .filter(|candidate| contrast_ratio(*candidate, self) > 1.5)
            .min_by(|left, right| left.luminance().total_cmp(&right.luminance()))
            .unwrap_or(self)
    }
}

fn sys_color(index: SYS_COLOR_INDEX) -> Rgb {
    // SAFETY: GetSysColor 是进程级只读查询，接受任意 SYS_COLOR_INDEX；未知索引返回 0。
    Rgb::rgb(unsafe { GetSysColor(index) })
}

/// 系统「应用模式」是否为深色。注册表读不到时按浅色处理：宁可用默认外观，也不要在
/// 无法判断时强行套用深色。
fn apps_use_dark() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let path = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = windows::core::w!("AppsUseLightTheme");
    let mut raw: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: raw 与 size 指向本次调用期间有效的栈内存，size 按字节如实声明且可被回写。
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut raw).cast()),
            Some(std::ptr::from_mut(&mut size).cast()),
        )
    };
    // 键缺失（老系统或精简镜像）时 status 失败，落到浅色。
    status.0 == 0 && raw == 0
}

fn high_contrast_active() -> bool {
    use windows::Win32::UI::Accessibility::HCF_HIGHCONTRASTON;
    let mut state = HIGHCONTRASTW::default();
    state.cbSize = size_of::<HIGHCONTRASTW>() as u32;
    // SAFETY: 传入结构体自身的指针并如实声明大小；dwFlags 只读不回写字符串字段。
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size_of::<HIGHCONTRASTW>() as u32,
            Some(std::ptr::from_mut(&mut state).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
    };
    read.is_ok() && state.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// 系统强调色。`DwmGetColorizationColor` 的高字节是「透明效果」强度，不属于颜色，舍掉。
fn system_accent() -> Rgb {
    let mut raw: u32 = 0;
    let mut opaque = windows::core::BOOL::from(false);
    // SAFETY: 两个出参指向本次调用期间有效的栈内存，类型与 API 声明一致。
    if unsafe { DwmGetColorizationColor(&mut raw, &mut opaque) }.is_ok() {
        let color = Rgb::rgb(raw & 0x00FF_FFFF);
        // 全 0 意味着系统没给出色值（远程会话、精简主题），用兜底而不是画出一片黑。
        if color != Rgb::BLACK {
            return color;
        }
    }
    FALLBACK_ACCENT
}

/// 把标题栏（以及 Windows 11 的菜单弹层）切成与当前外观一致的深浅。
pub(crate) fn apply_title_bar(hwnd: HWND, dark: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let enabled = windows::core::BOOL::from(dark);
    // SAFETY: hwnd 由调用方保证存活；BOOL 是 4 字节整型，与该属性期望的尺寸一致。
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&enabled).cast(),
            size_of::<windows::core::BOOL>() as u32,
        )
    };
}

/// 让通用控件（列表、组合框、编辑框、滚动条）跟随深浅。这是 uxtheme 提供的子应用主题名，
/// 失败只会退回经典配色；页面底色与文字始终由我们自己绘制，所以可读性判据不受它影响。
/// 浅色传空串以清除子主题，否则窗口从深色切回来会继续吃深色绘制。
pub(crate) fn apply_control_theme(hwnd: HWND, dark: bool) {
    if hwnd.is_invalid() {
        return;
    }
    let name = if dark {
        windows::core::w!("DarkMode_Explorer")
    } else {
        windows::core::w!("")
    };
    // SAFETY: hwnd 由调用方保证存活；两个参数来自静态宽字面量，不会是悬垂指针。
    let _ = unsafe { SetWindowTheme(hwnd, name, windows::core::PCWSTR::null()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn hex(value: &str) -> Rgb {
        Rgb::hex(value)
    }

    #[test]
    fn theme_and_language_keys_round_trip() {
        for (mode, key) in ThemeMode::VALUES {
            assert_eq!(ThemeMode::from_key(key), Some(mode));
            assert_eq!(mode.key(), key);
        }
        assert_eq!(ThemeMode::from_key("neon"), None);
        for (choice, key) in LanguageChoice::VALUES {
            assert_eq!(LanguageChoice::from_key(key), Some(choice));
            assert_eq!(choice.key(), key);
        }
        assert_eq!(LanguageChoice::from_key("fr-FR"), None);
        // 默认必须跟随系统，否则升级会把用户自己的 Windows 选择盖掉。
        assert_eq!(ThemeMode::System.key(), "system");
        assert_eq!(LanguageChoice::System.key(), "system");
    }

    #[test]
    fn hex_tokens_parse_as_designed() {
        assert_eq!(hex("#262626"), Rgb::new(38, 38, 38));
        assert_eq!(hex("#0063D9"), Rgb::new(0, 99, 217));
        assert_eq!(hex("#3391FF"), Rgb::new(51, 145, 255));
        assert_eq!(Rgb::rgb(0x00_63D9), hex("#0063D9"));
        assert_eq!(hex("#0063D9").to_colorref(), 0x00_D963_00);
    }

    /// 复算设计稿的强调色派生表（visual-evidence.json 的 accentTests：六色 × 深浅，
    /// 含派生底色与底色上的文字色）。逐档断言，防止将来改公式时无声走样。
    #[test]
    fn accent_derivation_matches_measured_design_table() {
        let white = true;
        let black = false;
        let cases = [
            ("#ffffff", false, "#D9D9D9", black),
            ("#000000", false, "#000000", white),
            ("#ffff00", false, "#D9D900", black),
            ("#6f00ff", false, "#5E00D9", white),
            ("#0075ff", false, "#0063D9", white),
            ("#167326", false, "#136220", white),
            ("#ffffff", true, "#FFFFFF", black),
            ("#000000", true, "#333333", white),
            ("#ffff00", true, "#FFFF33", black),
            ("#6f00ff", true, "#8C33FF", white),
            ("#0075ff", true, "#3391FF", black),
            ("#167326", true, "#458F51", black),
        ];
        for (source, dark, expected, want_white_text) in cases {
            let derived = accent_strong(hex(source), dark);
            let theme = if dark { "深色" } else { "浅色" };
            assert_eq!(derived, hex(expected), "{source} 在{theme}下应派生成 {expected}");
            assert_eq!(
                readable_text_on(derived) == Rgb::WHITE,
                want_white_text,
                "{expected} 上的文字色判断错了"
            );
        }
        // 实测对比度也要复现：设计稿记录白字配 #0063D9 为 5.55，配 #3391FF 为 6.63。
        assert!((contrast_ratio(Rgb::WHITE, hex("#0063D9")) - 5.5457).abs() < 0.001);
        assert!((contrast_ratio(Rgb::BLACK, hex("#3391FF")) - 6.6349).abs() < 0.001);
        // 起始稿被判不合格的白字配 #0075ff（4.21:1）说明「直接用系统原色」不够，必须派生。
        assert!(contrast_ratio(Rgb::WHITE, hex("#0075FF")) < 4.5);
    }

    #[test]
    fn every_role_meets_design_contrast_thresholds() {
        for (label, dark) in [("浅色", false), ("深色", true)] {
            let palette = build_palette(dark, false, hex("#0075ff"));
            let text_on_window = contrast_ratio(palette.text, palette.window);
            assert!(text_on_window >= 12.0, "{label} 正文对比度只有 {text_on_window:.2}");
            let hint = contrast_ratio(palette.hint, palette.window);
            assert!(hint >= 7.0, "{label} 说明文字对比度只有 {hint:.2}");
            assert!(
                contrast_ratio(palette.control_text, palette.control) >= 7.0,
                "{label} 控件文字对比度不足"
            );
            let selection = contrast_ratio(palette.selection_text, palette.selection);
            assert!(selection >= 7.0, "{label} 选中项文字对比度只有 {selection:.2}");
            let accent = contrast_ratio(palette.accent_text, palette.accent);
            assert!(accent >= 4.5, "{label} 主按钮文字对比度只有 {accent:.2}");
            assert!(
                contrast_ratio(palette.menu_text, palette.menu_back) >= 12.0,
                "{label} 菜单文字对比度不足"
            );
            let destructive = contrast_ratio(palette.destructive, palette.menu_back);
            assert!(
                destructive >= 4.5,
                "{label} 破坏性条目对比度只有 {destructive:.2}"
            );
            // 复现设计稿实测值，确认令牌抄录没有错位。
            if !dark {
                assert!((contrast_ratio(palette.text, palette.window) - 15.61).abs() < 0.02);
                assert!((contrast_ratio(palette.destructive, palette.menu_back) - 7.42).abs() < 0.02);
            } else {
                assert!((contrast_ratio(palette.text, palette.window) - 13.58).abs() < 0.02);
                assert!(
                    (contrast_ratio(palette.destructive, palette.menu_back) - 10.13).abs() < 0.02
                );
            }
        }
    }

    /// 设计稿样张在默认蓝（#0075ff）下实测的选中底色是 `#D2E9FB`（12.68:1）与
    /// `#21334A`（11.66:1）。这里比对量级而不是逐字节相等：浏览器按 oklab 混色，我们按 sRGB
    /// 整数混色，绿通道会差几位；判据是「同一个配比推出来的同一档对比度」。
    #[test]
    fn selection_tint_tracks_the_design_token() {
        let light = build_palette(false, false, hex("#0075ff"));
        assert!(
            (i16::from(light.selection.red) - 0xD2).abs() <= 8
                && (i16::from(light.selection.green) - 0xE9).abs() <= 8
                && (i16::from(light.selection.blue) - 0xFB).abs() <= 8,
            "浅色选中底色跑偏：#{:02X}{:02X}{:02X}",
            light.selection.red,
            light.selection.green,
            light.selection.blue
        );
        let light_ratio = contrast_ratio(light.selection_text, light.selection);
        assert!(
            (light_ratio - 12.68).abs() < 0.6,
            "浅色选中态对比度 {light_ratio:.2}，设计稿实测 12.68"
        );
        let dark = build_palette(true, false, hex("#0075ff"));
        let dark_ratio = contrast_ratio(dark.selection_text, dark.selection);
        assert!(
            (dark_ratio - 11.66).abs() < 0.6,
            "深色选中态对比度 {dark_ratio:.2}，设计稿实测 11.66"
        );
    }

    /// 系统强调色可能等于页面底色（纯白强调 + 浅色主题）。此时「淡色选中底」会画出一片
    /// 看不见的选中态，必须退成实色强调。这条判住的是四角强调色 × 两种深浅共八种组合。
    #[test]
    fn selection_stays_visible_for_extreme_accents() {
        for accent in ["#ffffff", "#000000", "#ffff00", "#6f00ff", "#fafafa"] {
            for dark in [false, true] {
                let palette = build_palette(dark, false, hex(accent));
                let base = if dark { DARK_WINDOW } else { LIGHT_WINDOW };
                let distinguishable = contrast_ratio(palette.selection, base) >= 1.12;
                assert!(
                    distinguishable,
                    "{accent} 在深色={dark} 下选中底与页面底色对比只有 {:.2}",
                    contrast_ratio(palette.selection, base)
                );
                assert!(
                    contrast_ratio(palette.selection_text, palette.selection) >= 4.5,
                    "{accent} 在深色={dark} 下选中文字不可读"
                );
            }
        }
    }

    #[test]
    fn resolve_prefers_contrast_then_system() {
        let system_dark = SystemAppearance {
            system_is_dark: true,
            high_contrast: false,
            accent: hex("#0075ff"),
        };
        assert!(system_dark.resolve(ThemeMode::System).dark);
        assert!(!system_dark.resolve(ThemeMode::System).high_contrast);
        // 强制浅色要压过系统的深色。
        assert!(!system_dark.resolve(ThemeMode::Light).dark);
        assert!(system_dark.resolve(ThemeMode::Dark).dark);

        let contrast_on = SystemAppearance {
            system_is_dark: false,
            high_contrast: true,
            accent: hex("#0075ff"),
        };
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            assert!(
                contrast_on.resolve(mode).high_contrast,
                "系统开启高对比度时，{mode:?} 不得用自造配色盖掉系统方案"
            );
        }
        assert_eq!(
            system_dark.resolve(ThemeMode::HighContrast).mode,
            ThemeMode::HighContrast,
            "解析结果要保留用户选的那一档，界面上的选择框才不会跳回去"
        );
    }

    #[test]
    fn high_contrast_does_not_dim_secondary_text() {
        let appearance = SystemAppearance {
            system_is_dark: true,
            high_contrast: true,
            accent: hex("#0075ff"),
        };
        let palette = appearance.resolve(ThemeMode::HighContrast).palette;
        assert_eq!(palette.hint, palette.text, "高对比度下说明文字不得淡化");
        assert_eq!(palette.control_border, palette.text, "高对比度下描边必须是文字色");
        assert_eq!(palette.destructive, palette.text, "高对比度下破坏性条目改用文字色表达");
        assert_ne!(
            palette.accent, palette.window,
            "高对比度下主按钮必须与底色不同，否则看不出这是个按钮"
        );
        assert_eq!(palette.accent, palette.text);
    }

    #[test]
    fn mixing_is_clamped_and_idempotent_at_endpoints() {
        let blue = Rgb::new(0, 0, 255);
        assert_eq!(Rgb::new(255, 0, 0).mixed_with(blue, 1.0), Rgb::new(255, 0, 0));
        assert_eq!(Rgb::new(255, 0, 0).mixed_with(blue, 0.0), blue);
        assert_eq!(
            Rgb::WHITE.mixed_with(Rgb::BLACK, 0.5),
            Rgb::new(128, 128, 128)
        );
        // 超界权重不得溢出成别的颜色。
        assert_eq!(Rgb::WHITE.mixed_with(Rgb::BLACK, 2.0), Rgb::WHITE);
    }

    #[test]
    fn system_query_never_panics() {
        // 这一条只证明查询链路在真实窗口站里可用且不 panic；具体值随测试机变化，不断言。
        let appearance = SystemAppearance::query();
        assert_ne!(appearance.accent, Rgb::new(0, 0, 0));
        let palette = appearance.resolve(ThemeMode::System).palette;
        assert!(contrast_ratio(palette.text, palette.window) > 1.0);
    }
}
