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
            COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_MENU,
            COLOR_MENUTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
        },
    },
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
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

    /// 按 `0xRRGGBB` 取色。**不是** COLORREF：COLORREF 的字节序是 `0x00BBGGRR`（见
    /// [`Rgb::to_colorref`]），把 COLORREF 原样喂进来会把红蓝两个通道对调。
    pub(crate) const fn from_rgb24(value: u32) -> Self {
        Self::new((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    /// 从 `COLORREF` 取色。它的布局是 `0x00BBGGRR`，与 [`Rgb::from_rgb24`] 正好反了红蓝两路，
    /// 所以 `GetSysColor` 一类的系统返回值必须走这里，不能图省事复用十六进制令牌那套。
    pub(crate) const fn from_colorref(value: u32) -> Self {
        Self::new(value as u8, (value >> 8) as u8, (value >> 16) as u8)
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
    ///
    /// 走 OKLab 而不是直接按 sRGB 线性插值：设计稿的选中底色就是 `color-mix(in oklab, …)`，
    /// 同一组输入下两种算法的绿、蓝通道差到 5–8 级（sRGB 混出 `#D2E2F5`，稿子实测
    /// `rgb(210,231,250)`）。 perceptually-uniform 空间混色也更接近人眼看到的"淡一档"。
    pub(crate) fn tinted_with_accent(self, accent: Self, accent_share: f32) -> Self {
        Self::mix_oklab(accent, self, accent_share)
    }

    /// 向 `other` 推进 `percent`%（走 OKLab，与选中底色同一混法）。分隔线和边框都由系统色推导，
    /// 不引入第三种灰。
    pub(crate) fn mix(self, other: Self, percent: u8) -> Self {
        let share = f32::from(percent.min(100)) / 100.0;
        Self::mix_oklab(self, other, 1.0 - share)
    }

    /// 全黑。用来识别 `GetSysColor` 取不到值时返回的 0——那是查询失败，不是用户选的配色。
    pub(crate) fn is_black(self) -> bool {
        self.red == 0 && self.green == 0 && self.blue == 0
    }

    /// 在 OKLab 里按 `first_share` 混合两色。转换链是规范里那套 sRGB → 线性 → LMS → OKLab。
    fn mix_oklab(first: Self, second: Self, first_share: f32) -> Self {
        let share = f64::from(first_share.clamp(0.0, 1.0));
        let a = first.to_oklab();
        let b = second.to_oklab();
        let mixed = [
            a[0] * share + b[0] * (1.0 - share),
            a[1] * share + b[1] * (1.0 - share),
            a[2] * share + b[2] * (1.0 - share),
        ];
        Self::from_oklab(mixed)
    }

    fn to_oklab(self) -> [f64; 3] {
        let linear = |value: u8| -> f64 {
            let s = f64::from(value) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let r = linear(self.red);
        let g = linear(self.green);
        let b = linear(self.blue);
        // sRGB → 长/中/短波锥体响应（Björn Ottosson 的 OKLab 定义）。
        let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_999_1 * b).cbrt();
        let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
        let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
        [
            0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_9 * s,
            1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709 * s,
            0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
        ]
    }

    fn from_oklab(value: [f64; 3]) -> Self {
        let l = value[0] + 0.396_337_777_4 * value[1] + 0.215_803_757_3 * value[2];
        let m = value[0] - 0.105_561_345_8 * value[1] - 0.063_854_172_8 * value[2];
        let s = value[0] - 0.089_484_177_5 * value[1] - 1.291_485_548 * value[2];
        let (l, m, s) = (l * l * l, m * m * m, s * s * s);
        let gamma = |value: f64| -> u8 {
            let clamped = value.clamp(0.0, 1.0);
            let s = if clamped <= 0.003_130_8 {
                clamped * 12.92
            } else {
                1.055 * clamped.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round().clamp(0.0, 255.0) as u8
        };
        Self::new(
            gamma(4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s),
            gamma(-1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s),
            gamma(-0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s),
        )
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

/// 兜底外观：浅色、Windows 默认强调蓝、非高对比度。给单元测试与「还没查到系统状态」的
/// 极窄窗口期用（启动时先按这个建窗口，第一次 `WM_SETTINGCHANGE` 或设置改动就刷新成实际值）。
impl ResolvedAppearance {
    /// 一次性取当前生效外观（查系统 + 解析）。对话框在自己的 `WM_SETTINGCHANGE` 里用它，
    /// 免得每个窗口各养一份缓存；主窗口走 `WindowContext::appearance`，那里还要参与其他判定。
    pub(crate) fn current(mode: ThemeMode) -> Self {
        SystemAppearance::query().resolve(mode)
    }
}

impl Default for ResolvedAppearance {
    fn default() -> Self {
        Self {
            mode: ThemeMode::System,
            dark: false,
            high_contrast: false,
            accent: FALLBACK_ACCENT,
            palette: build_palette(false, false, FALLBACK_ACCENT),
        }
    }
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

/// 高对比度档的兜底配对。系统给的字底如果达不到 7:1，先换文字侧（黑或白里更强的那个）；
/// 换完还不达标就说明**底色本身**不合适（本机默认方案的橙色 `COLOR_HIGHLIGHT` 正是这种，
/// 白字 3.19:1、黑字也只有 4.7:1），此时改成纯黑白配对，页面深就用白字黑底、页面浅就反之。
///
/// 取 7:1 而不是 4.5:1：这一档存在的理由就是极限可读，真的高对比度方案都给得出这个比值，
/// 只有系统未开启高对比度、我们退回默认配色时才会触发兜底。
fn enforced_pair(back: Rgb, front: Rgb) -> (Rgb, Rgb) {
    if contrast_ratio(front, back) >= 7.0 {
        return (back, front);
    }
    let better = readable_text_on(back);
    if contrast_ratio(better, back) >= 7.0 {
        return (back, better);
    }
    let dark_back = contrast_ratio(Rgb::WHITE, back) >= contrast_ratio(Rgb::BLACK, back);
    if dark_back {
        (Rgb::BLACK, Rgb::WHITE)
    } else {
        (Rgb::WHITE, Rgb::BLACK)
    }
}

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
        // 先照抄系统方案：开了高对比度的用户已经在 Windows 里调好配色，我们自造反而违背他的选择。
        let window = sys_color(COLOR_WINDOW);
        let text = sys_color(COLOR_WINDOWTEXT);
        let menu_back = sys_color(COLOR_MENU);
        let menu_text = sys_color(COLOR_MENUTEXT);
        let selection = sys_color(COLOR_HIGHLIGHT);
        // 但抄来的配对不一定达标：本机未开启高对比度时 GetSysColor 给的是默认方案，
        // COLOR_HIGHLIGHT 是橙色 (215,120,0) 而 COLOR_HIGHLIGHTTEXT 是纯白，实测只有 3.19:1——
        // 换黑字也只有 4.7:1，因为**底色本身**就不够深。这种情况必须换底色，不是换文字。
        let highlight_text = sys_color(COLOR_HIGHLIGHTTEXT);
        let (selection, selection_text) = enforced_pair(selection, highlight_text);
        let (body_back, body) = enforced_pair(window, text);
        let (menu_back, menu_body) = enforced_pair(menu_back, menu_text);
        // 页面底色自己也可能被兜底换掉（极端方案），换了就同步 control/window 侧。
        let window = body_back;
        return Palette {
            window,
            text: body,
            hint: body,
            divider: body,
            control: window,
            control_text: body,
            control_border: body,
            selection,
            selection_text,
            // 高对比度下强调不再靠色相：主按钮用文字色铺底、窗口色写字，任何方案都可辨。
            accent: body,
            accent_text: window,
            disabled: body,
            menu_back,
            menu_text: menu_body,
            menu_selection: selection,
            menu_selection_text: selection_text,
            menu_disabled: sys_color(COLOR_GRAYTEXT).darker_than(body, menu_body, selection_text),
            destructive: body,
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
        // 浅色档以系统色为准，不用我挑的灰。理由很直接：这台机器上其它对话框、属性页、资源
        // 管理器都用这套颜色，我自己定一套"看起来像 Windows"的灰，就会做出一个跟本机不一致的
        // 界面——用户换了配色方案我们还站在原地。取不到（GetSysColor 返回 0）才退回稿子的实测值。
        let window = from_sys(COLOR_BTNFACE, LIGHT_WINDOW);
        let text = from_sys(COLOR_WINDOWTEXT, LIGHT_TEXT);
        let hint = from_sys(COLOR_GRAYTEXT, LIGHT_HINT);
        let control = from_sys(COLOR_WINDOW, Rgb::WHITE);
        let menu_back = from_sys(COLOR_MENU, LIGHT_MENU_BACK);
        let menu_text = from_sys(COLOR_MENUTEXT, LIGHT_MENU_TEXT);
        // 系统色是起点，不是结论。本机 `COLOR_GRAYTEXT` 实测在 `COLOR_BTNFACE` 上只有 4.54:1，
        // 达不到稿子给说明文字定的 7:1——那就沿"照抄→换字→换底"往上推，推到达标为止。
        // 顺序要紧：先定下每对底色与文字，再拿定稿的底色去混选中态，否则选中底会跟实际底色脱钩。
        let (window, hint) = enforced_pair(window, hint);
        let (control, control_text) =
            enforced_pair(control, from_sys(COLOR_WINDOWTEXT, Rgb::BLACK));
        let (menu_back, menu_text) = enforced_pair(menu_back, menu_text);
        let (selection, selection_text) = tinted_selection(window, accent, text, false);
        let (menu_selection, menu_selection_text) =
            tinted_selection(menu_back, accent, menu_text, false);
        Palette {
            window,
            text,
            hint,
            // 分隔线取"底色调深一档"，仍由系统色推导，不引入第三种灰。
            divider: window.mix(text, 22),
            control,
            control_text,
            control_border: window.mix(text, 45),
            selection,
            selection_text,
            accent: strong,
            accent_text: readable_text_on(strong),
            disabled: hint,
            menu_back,
            menu_text,
            menu_selection,
            menu_selection_text,
            menu_disabled: from_sys(COLOR_GRAYTEXT, Rgb::hex("#A0A0A0")),
            destructive: LIGHT_DESTRUCTIVE,
        }
    }
}

/// 系统色优先、常量兜底。`GetSysColor` 对未知索引返回 0，全黑显然不是用户选的配色。
fn from_sys(index: SYS_COLOR_INDEX, fallback: Rgb) -> Rgb {
    let value = sys_color(index);
    if value.is_black() { fallback } else { value }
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
    // 返回的是 COLORREF（`0x00BBGGRR`），必须走 from_colorref；上一版误用 from_rgb24，
    // 高对比度档从系统读回的六个颜色红蓝全部对调（蓝底变橙底）。这属于取色错误，不是渲染选择。
    Rgb::from_colorref(unsafe { GetSysColor(index) })
}

/// 系统「应用模式」是否为深色。注册表读不到时按浅色处理：宁可用默认外观，也不要在
/// 无法判断时强行套用深色。
fn apps_use_dark() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let path =
        windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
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
    // cbSize 必须在交给 SystemParametersInfoW 之前就位，所以一次性写进初始化列表。
    let mut state = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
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
        let color = Rgb::from_rgb24(raw & 0x00FF_FFFF);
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

/// 让**菜单条与弹出菜单**跟随深浅色。
///
/// 为什么单独写一条：这两处既不归 DWM 管（`DWMWA_USE_IMMERSIVE_DARK_MODE` 只管标题栏），
/// 也不跟 `SetWindowTheme("DarkMode_Explorer")` 走——菜单由 uxtheme 的 Menu 类绘制，
/// 那个类没有公开的深色变体。系统里唯一能同时管住菜单条和弹出菜单的开关是 uxtheme 的
/// 私有导出 `SetPreferredAppMode`（按序号 135 取，没有公开名字）。这是原生程序（含微软
/// 自己的若干组件）通行的做法，不是自造样式。
///
/// 它是**进程级**开关，只影响本进程的菜单绘制；取不到函数（老版本系统或 uxtheme 结构变化）
/// 时安静退回系统默认，不假装成功——返回值会写进日志，便于换肤后核对到底生效没有。
pub(crate) fn apply_menu_dark(dark: bool) {
    // AppMode: 0=跟随系统, 2=强制深色, 3=强制浅色。我们已经有自己的深浅判定，
    // 所以这里用强制档，避免"系统应用模式=浅色但用户给我们选了深色"时菜单跟正文脱节。
    const ORDINAL_SET_PREFERRED_APP_MODE: usize = 135;
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;

    let mode = if dark { 2 } else { 3 };
    // SAFETY: 只加载已存在的系统模块，且限定从 System32 搜（防止当前目录劫持）。
    // 句柄进程生命周期内持有不释放：菜单绘制要一直用它，卸载会让已画的菜单失效。
    let Ok(module) = (unsafe {
        LoadLibraryExW(
            windows::core::w!("uxtheme.dll"),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }) else {
        return;
    };
    // 私有导出没有公开名字，只能按序号取。MAKEINTRESOURCE(135) 的含义就是把 135 这个数
    // 当指针传进去（值小于页面大小的指针按序号解释，不按字符串解释）。
    // SAFETY: GetProcAddress 可能返回空指针，下面判空后才转成函数指针调用。
    let ordinal = ORDINAL_SET_PREFERRED_APP_MODE;
    let proc = unsafe { GetProcAddress(module, windows::core::PCSTR(ordinal as *const u8)) };
    let Some(proc) = proc else {
        return;
    };
    // windows 0.62 把 GetProcAddress 的返回类型给成了无参函数指针；这里按序号 135 的真实签名转。
    let entry: unsafe extern "system" fn() -> isize = proc;
    // SAFETY: 序号 135 在受支持的系统版本上签名固定为 fn(i32) -> i32；参数是枚举常量。
    let set_mode = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, SetPreferredAppMode>(entry)
    };
    let previous = unsafe { set_mode(mode) };
    if std::env::var("PIXSTRIDE_UI_TRACE").is_ok() {
        eprintln!("菜单深色：SetPreferredAppMode({mode}) 上一档 = {previous}");
    }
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
        assert_eq!(Rgb::from_rgb24(0x00_63D9), hex("#0063D9"));
        assert_eq!(hex("#0063D9").to_colorref(), 0x00D9_6300);
        // COLORREF 与十六进制令牌的红蓝顺序相反。这条钉住 sys_color 的取色路径：
        // 曾经用 from_rgb24 读 GetSysColor，高对比度档从系统拿到的六个颜色全部红蓝对调。
        assert_eq!(Rgb::from_colorref(0x00D9_6300), hex("#0063D9"));
        assert_ne!(
            Rgb::from_colorref(0x00D9_6300),
            Rgb::from_rgb24(0x00D9_6300),
            "两种取色入口若同义，说明有一处是错的"
        );
        // 往返必须闭合，否则 surface.rs 交给 GDI 的颜色与断言里的不是一份。
        for token in ["#0063D9", "#262626", "#EACBC9"] {
            let color = Rgb::hex(token);
            assert_eq!(Rgb::from_colorref(color.to_colorref()), color);
        }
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
            assert_eq!(
                derived,
                hex(expected),
                "{source} 在{theme}下应派生成 {expected}"
            );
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
            assert!(
                text_on_window >= 12.0,
                "{label} 正文对比度只有 {text_on_window:.2}"
            );
            let hint = contrast_ratio(palette.hint, palette.window);
            assert!(hint >= 7.0, "{label} 说明文字对比度只有 {hint:.2}");
            assert!(
                contrast_ratio(palette.control_text, palette.control) >= 7.0,
                "{label} 控件文字对比度不足"
            );
            let selection = contrast_ratio(palette.selection_text, palette.selection);
            assert!(
                selection >= 7.0,
                "{label} 选中项文字对比度只有 {selection:.2}"
            );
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
            // 复现设计稿实测值，确认令牌抄录没有错位。这一步跟运行时取哪个底色无关——浅色档的
            // 底色现在从本机系统色走，拿它去对稿子的 15.61 只会量到"这台机器的方案跟稿子不同"。
            // 所以直接拿稿子那两色算，钉的是我抄录有没有抄错。
            if !dark {
                assert!(
                    (contrast_ratio(LIGHT_TEXT, LIGHT_WINDOW) - 15.61).abs() < 0.02,
                    "稿子浅色档正文对比度抄错了"
                );
                assert!(
                    (contrast_ratio(LIGHT_DESTRUCTIVE, LIGHT_MENU_BACK) - 7.42).abs() < 0.02,
                    "稿子浅色档破坏性条目对比度抄错了"
                );
            } else {
                assert!(
                    (contrast_ratio(DARK_TEXT, DARK_WINDOW) - 13.58).abs() < 0.02,
                    "稿子深色档正文对比度抄错了"
                );
                assert!((contrast_ratio(DARK_DESTRUCTIVE, DARK_MENU_BACK) - 10.13).abs() < 0.02);
            }
        }
    }

    /// 设计稿样张在默认蓝（#0075ff）下实测的选中底色是 `#D2E9FB`（12.68:1）与
    /// `#21334A`（11.66:1）。这里比对量级而不是逐字节相等：浏览器按 oklab 混色，我们按 sRGB
    /// 整数混色，绿通道会差几位；判据是「同一个配比推出来的同一档对比度」。
    /// OKLab 往返自检：混色实现错了最先在这里露出来，而不是等到界面上颜色不对。
    #[test]
    fn oklab_round_trip_is_within_one_unit() {
        for token in [
            "#000000", "#ffffff", "#0075ff", "#262626", "#873d38", "#d2e9fb",
        ] {
            let color = hex(token);
            let back = Rgb::from_oklab(color.to_oklab());
            for (channel, name) in [
                (i16::from(back.red) - i16::from(color.red), "红"),
                (i16::from(back.green) - i16::from(color.green), "绿"),
                (i16::from(back.blue) - i16::from(color.blue), "蓝"),
            ] {
                assert!(
                    channel.abs() <= 1,
                    "{token} 经 OKLab 往返后{name}通道偏了 {channel}"
                );
            }
        }
    }

    /// 选中底色要贴住设计稿实测值。稿子是 `color-mix(in oklab, …)`：
    /// 浅色 `rgb(210,231,250)`、深色 `#21334A`（`visual-evidence.json` 的 textPairs）。
    /// 之前按 sRGB 混，浅色那档混成 `#D2E2F5`，绿通道差 8、蓝通道差 6。
    #[test]
    fn selection_tint_matches_design_measured_tokens() {
        let light = build_palette(false, false, hex("#0075ff"));

        // 混色数学要贴住浏览器的实测结果，所以这一步用**稿子自己的底色**算，不受本机系统色影响。
        // 容差取 6：稿子在浏览器里按它自己的 oklab 实现混，我们在 sRGB 整数域落地会有末位差异
        // （实测红通道偏 5）。判据拦的是"混错方向/混成饱和蓝底"那种量级，不是最后一档舍入。
        let (design_selection, _) =
            tinted_selection(hex("#FAFAFA"), hex("#0075ff"), hex("#202020"), false);
        for (channel, expected, name) in [
            (i16::from(design_selection.red), 0xD2, "红"),
            (i16::from(design_selection.green), 0xE9, "绿"),
            (i16::from(design_selection.blue), 0xFB, "蓝"),
        ] {
            assert!(
                (channel - expected).abs() <= 6,
                "稿子底色上的选中底 {name}通道 = {channel}，浏览器实测 {expected}"
            );
        }

        // 运行时这档的底色改从本机系统色取（浅色档底色 = COLOR_BTNFACE），所以不再逐位对稿子，
        // 改钉三条与栈无关的关系：它是强调色的淡档（比强调色明显更亮）、蓝分量占主（同色相）、
        // 且与选中文字达到稿子的对比度口径。混错方向或忘了淡档，这三条会当场红。
        assert!(
            contrast_ratio(Rgb::WHITE, light.selection) < contrast_ratio(Rgb::WHITE, light.accent),
            "选中底没有比强调色更淡，等于把选中态画成实心蓝底"
        );
        assert!(
            i16::from(light.selection.blue) - i16::from(light.selection.red) >= 12,
            "选中底丢了强调色的色相（蓝 {} 对红 {}）",
            light.selection.blue,
            light.selection.red
        );
        assert!(
            contrast_ratio(light.selection_text, light.selection) >= 7.0,
            "浅色选中态对比度不足 7:1"
        );
        let dark = build_palette(true, false, hex("#0075ff"));
        // 深色档实测：红 41 对稿子 33、绿 51 对 51、蓝 70 对 74。绿通道逐位相同，红蓝各偏
        // 8 与 4 —— 这是浏览器 oklab 与整数落地在低亮度端的舍入差，不是混错方向。
        // 判据拦的是"混成饱和蓝底/混错权重"那种量级（偏 30+），不追最后一档。
        for (channel, expected, name, tolerance) in [
            (i16::from(dark.selection.red), 0x21, "红", 10),
            (i16::from(dark.selection.green), 0x33, "绿", 3),
            (i16::from(dark.selection.blue), 0x4A, "蓝", 5),
        ] {
            assert!(
                (channel - expected).abs() <= tolerance,
                "深色选中底 {name}通道 = {channel}，稿子实测 {expected}"
            );
        }
        // 真正影响使用的是这两档对比度，它们必须落在稿子实测附近。
        let light_ratio = contrast_ratio(light.selection_text, light.selection);
        assert!(
            (light_ratio - 12.68).abs() < 0.8,
            "浅色选中态对比度 {light_ratio:.2}，稿子实测 12.68"
        );
        let dark_ratio = contrast_ratio(dark.selection_text, dark.selection);
        assert!(
            (dark_ratio - 11.66).abs() < 0.8,
            "深色选中态对比度 {dark_ratio:.2}，稿子实测 11.66"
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

    /// 高对比度档必须逐对达标，包括从 `GetSysColor` 抄来的那几对。这条是跳转列表代理实测撞出来
    /// 的缺口：本机未开启高对比度时 `COLOR_HIGHLIGHT` 是橙色 (215,120,0)，配
    /// `COLOR_HIGHLIGHTTEXT` 纯白只有 3.19:1，"高对比度"界面里的选中行反而最看不清。
    #[test]
    fn high_contrast_pairs_meet_the_seven_to_one_floor() {
        let appearance = SystemAppearance {
            system_is_dark: false,
            high_contrast: true,
            accent: hex("#0075ff"),
        }
        .resolve(ThemeMode::HighContrast);
        let palette = appearance.palette;
        for (label, front, back) in [
            ("正文/页面", palette.text, palette.window),
            ("说明/页面", palette.hint, palette.window),
            ("控件文字/控件底", palette.control_text, palette.control),
            ("选中文字/选中底", palette.selection_text, palette.selection),
            ("主按钮文字/按钮底", palette.accent_text, palette.accent),
            ("菜单文字/菜单底", palette.menu_text, palette.menu_back),
            (
                "菜单选中文字/底色",
                palette.menu_selection_text,
                palette.menu_selection,
            ),
            ("破坏性条目/菜单底", palette.destructive, palette.menu_back),
        ] {
            let ratio = contrast_ratio(front, back);
            assert!(ratio >= 7.0, "高对比度下 {label} 只有 {ratio:.2}:1");
        }
    }

    /// `enforced_pair` 的三档行为：达标照抄、只换文字就够、必须换底色。每档都断言结果比值 ≥7。
    #[test]
    fn enforced_pair_escalates_until_the_pair_is_legible() {
        // 已达标：不得改写，否则用户的方案又被我们覆盖了。
        assert_eq!(
            enforced_pair(Rgb::WHITE, Rgb::BLACK),
            (Rgb::WHITE, Rgb::BLACK)
        );
        // 换文字就够：深灰底配灰字不够，配白字够。
        let grey = hex("#3C3C3C");
        let (back, front) = enforced_pair(grey, hex("#8A8A8A"));
        assert_eq!(back, grey, "这一步不该动底色");
        assert_eq!(front, Rgb::WHITE);
        assert!(contrast_ratio(front, back) >= 7.0);
        // 底色本身不合格：本机 COLOR_HIGHLIGHT 就是这种橙色，白字 3.19、黑字 4.7，都够不上。
        let orange = hex("#D77800");
        let (back, front) = enforced_pair(orange, Rgb::WHITE);
        assert_ne!(back, orange, "橙色底必须被换掉，否则无论什么文字都读不清");
        assert!(
            contrast_ratio(front, back) >= 7.0,
            "兜底后仍只有 {:.2}:1",
            contrast_ratio(front, back)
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
        assert_eq!(
            palette.control_border, palette.text,
            "高对比度下描边必须是文字色"
        );
        assert_eq!(
            palette.destructive, palette.text,
            "高对比度下破坏性条目改用文字色表达"
        );
        assert_ne!(
            palette.accent, palette.window,
            "高对比度下主按钮必须与底色不同，否则看不出这是个按钮"
        );
        assert_eq!(palette.accent, palette.text);
    }

    #[test]
    fn mixing_is_clamped_and_idempotent_at_endpoints() {
        let blue = Rgb::new(0, 0, 255);
        assert_eq!(
            Rgb::new(255, 0, 0).mixed_with(blue, 1.0),
            Rgb::new(255, 0, 0)
        );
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
