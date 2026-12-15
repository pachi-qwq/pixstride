//! 查看器键鼠绑定及其持久化。系统窗口快捷键仍由窗口过程处理。

mod dialog;

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use windows::Win32::Foundation::HWND;

use crate::{app::WindowAction, i18n::TextKey, settings::user_state_dir};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct KeyChord {
    key: u32,
    control: bool,
    shift: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Assignment {
    #[default]
    Default,
    Unassigned,
    Key(KeyChord),
}

struct ActionSpec {
    id: &'static str,
    /// 动作名的唯一来源。右键菜单、主菜单与本表共用同一个 `TextKey`，所以「同一个动作在
    /// 两处叫不同名字」在结构上写不出来；中文写法以 `src/i18n.rs` 的表为准。
    label: TextKey,
    default_key: &'static str,
    action: WindowAction,
    repeats: bool,
}

impl ActionSpec {
    /// 表里 `default_key` 字面量解析出的内置默认组合键 —— 「默认键是什么」只由这条字符串回答一次。
    /// 解析与格式化共用 `dialog` 里的一对函数，菜单显示与反查就不会各说一套。
    fn default_chord(&self) -> Option<KeyChord> {
        dialog::chord_from_label(self.default_key)
    }
}

const ACTIONS: &[ActionSpec; 23] = &[
    ActionSpec {
        id: "open",
        label: TextKey::ActionOpen,
        default_key: "Ctrl+O",
        action: WindowAction::Open,
        repeats: false,
    },
    ActionSpec {
        id: "previous",
        label: TextKey::ActionPrevious,
        default_key: "左方向键",
        action: WindowAction::Previous,
        repeats: true,
    },
    ActionSpec {
        id: "next",
        label: TextKey::ActionNext,
        default_key: "右方向键",
        action: WindowAction::Next,
        repeats: true,
    },
    ActionSpec {
        id: "first",
        label: TextKey::ActionFirst,
        default_key: "Home",
        action: WindowAction::First,
        repeats: false,
    },
    ActionSpec {
        id: "last",
        label: TextKey::ActionLast,
        default_key: "End",
        action: WindowAction::Last,
        repeats: false,
    },
    ActionSpec {
        id: "page_previous",
        label: TextKey::ActionPagePrevious,
        default_key: "Page Up",
        action: WindowAction::PagePrevious,
        repeats: true,
    },
    ActionSpec {
        id: "page_next",
        label: TextKey::ActionPageNext,
        default_key: "Page Down",
        action: WindowAction::PageNext,
        repeats: true,
    },
    ActionSpec {
        id: "fit",
        label: TextKey::ActionFit,
        default_key: "F",
        action: WindowAction::Fit,
        repeats: false,
    },
    ActionSpec {
        id: "native",
        label: TextKey::ActionNative,
        default_key: "1",
        action: WindowAction::NativePixels,
        repeats: false,
    },
    ActionSpec {
        id: "zoom_in",
        label: TextKey::ActionZoomIn,
        default_key: "+",
        action: WindowAction::ZoomIn,
        repeats: true,
    },
    ActionSpec {
        id: "zoom_out",
        label: TextKey::ActionZoomOut,
        default_key: "-",
        action: WindowAction::ZoomOut,
        repeats: true,
    },
    ActionSpec {
        id: "reset_view",
        label: TextKey::ActionResetView,
        default_key: "0",
        action: WindowAction::ResetView,
        repeats: false,
    },
    ActionSpec {
        id: "mirror",
        label: TextKey::ActionMirror,
        default_key: "H",
        action: WindowAction::FlipHorizontal,
        repeats: false,
    },
    ActionSpec {
        id: "rotate_cw",
        label: TextKey::ActionRotateCw,
        default_key: "R",
        action: WindowAction::RotateClockwise,
        repeats: false,
    },
    ActionSpec {
        id: "rotate_ccw",
        label: TextKey::ActionRotateCcw,
        default_key: "Shift+R",
        action: WindowAction::RotateCounterClockwise,
        repeats: false,
    },
    ActionSpec {
        id: "copy",
        label: TextKey::ActionCopy,
        default_key: "Ctrl+C",
        action: WindowAction::CopyImage,
        repeats: false,
    },
    ActionSpec {
        id: "animation",
        label: TextKey::ActionAnimation,
        default_key: "空格",
        action: WindowAction::ToggleAnimation,
        repeats: false,
    },
    ActionSpec {
        id: "frame_previous",
        label: TextKey::ActionFramePrevious,
        default_key: ",",
        action: WindowAction::FrameStepBackward,
        repeats: false,
    },
    ActionSpec {
        id: "sample",
        label: TextKey::ActionSample,
        default_key: "N",
        action: WindowAction::ToggleSampling,
        repeats: false,
    },
    ActionSpec {
        id: "frame_next",
        label: TextKey::ActionFrameNext,
        default_key: ".",
        action: WindowAction::FrameStepForward,
        repeats: false,
    },
    ActionSpec {
        id: "spread",
        label: TextKey::MenuSpread,
        default_key: "D",
        action: WindowAction::ToggleSpread,
        repeats: false,
    },
    ActionSpec {
        id: "spread_offset",
        label: TextKey::MenuSpreadOffset,
        default_key: "Shift+D",
        action: WindowAction::ToggleSpreadOffset,
        repeats: false,
    },
    ActionSpec {
        id: "spread_gap",
        label: TextKey::MenuSpreadGap,
        default_key: "Ctrl+Shift+D",
        action: WindowAction::ToggleSpreadGap,
        repeats: false,
    },
];

/// 不随设置改变、也不提供重绑的固定快捷键：动作 → 组合键。菜单绑定列要靠它显示「Delete」，
/// 键码必须与 `src/window.rs` 的 `key_action` 一致（由 `default_key_labels_agree_with_the_live_mapping`
/// 盯住）。显示名不在这里重复一份，走 `dialog::RESERVED_KEYS`。
const FIXED_ACTIONS: &[(WindowAction, KeyChord)] = &[
    // 移入回收站：只有无修饰的 Delete，Ctrl/Shift 组合留给宿主。
    (
        WindowAction::DeleteImage,
        KeyChord {
            key: 0x2e,
            control: false,
            shift: false,
        },
    ),
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Wheel {
    #[default]
    Zoom,
    Browse,
    PanVertical,
    Disabled,
}

impl Wheel {
    const VALUES: [Self; 4] = [Self::Zoom, Self::Browse, Self::PanVertical, Self::Disabled];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum DoubleClick {
    ToggleFit,
    Previous,
    Next,
    Disabled,
    #[default]
    ToggleMaximize,
}

impl DoubleClick {
    const VALUES: [Self; 5] = [
        Self::ToggleFit,
        Self::Previous,
        Self::Next,
        Self::Disabled,
        Self::ToggleMaximize,
    ];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum PanButton {
    #[default]
    Left,
    Middle,
    Disabled,
}

impl PanButton {
    const VALUES: [Self; 3] = [Self::Left, Self::Middle, Self::Disabled];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Configuration {
    keyboard: [Assignment; ACTIONS.len()],
    wheel: Wheel,
    double_click: DoubleClick,
    pan: PanButton,
}

impl Configuration {
    fn key_action(&self, chord: KeyChord, repeat: bool) -> Option<WindowAction> {
        if let Some(index) = self
            .keyboard
            .iter()
            .position(|assignment| *assignment == Assignment::Key(chord))
        {
            let spec = &ACTIONS[index];
            return (!repeat || spec.repeats).then(|| spec.action.clone());
        }
        let action = super::key_action(chord.key, chord.control, chord.shift, repeat)?;
        if ACTIONS.iter().enumerate().any(|(index, spec)| {
            action == spec.action && self.keyboard[index] != Assignment::Default
        }) {
            return None;
        }
        Some(action)
    }

    /// 某动作当前真正生效的组合键：用户自定义优先，取消绑定就没有键，默认档取表里的内置默认键。
    fn effective_chord(&self, index: usize) -> Option<KeyChord> {
        match self.keyboard[index] {
            Assignment::Key(chord) => Some(chord),
            Assignment::Unassigned => None,
            Assignment::Default => ACTIONS[index].default_chord(),
        }
    }

    /// 返回撞键的两项动作名。第二项可能是 `BindingsFixedKey`：撞上了不可重绑的固定快捷键时，
    /// 对方没有可显示的动作名，只能说「那是固定键」。
    fn conflicting_actions(&self) -> Option<(TextKey, TextKey)> {
        for (index, &assignment) in self.keyboard.iter().enumerate() {
            let Assignment::Key(chord) = assignment else {
                continue;
            };
            if let Some(other) = self.keyboard[..index]
                .iter()
                .position(|entry| *entry == assignment)
            {
                return Some((ACTIONS[index].label, ACTIONS[other].label));
            }
            if let Some(default) = super::key_action(chord.key, chord.control, chord.shift, false) {
                let inherited = ACTIONS.iter().enumerate().position(|(other, spec)| {
                    spec.action == default && self.keyboard[other] == Assignment::Default
                });
                if let Some(other) = inherited {
                    return Some((ACTIONS[index].label, ACTIONS[other].label));
                }
                if !ACTIONS.iter().any(|spec| spec.action == default) {
                    // Delete 等固定功能保留原键，定制项不能覆盖。
                    return Some((ACTIONS[index].label, TextKey::BindingsFixedKey));
                }
            }
        }
        None
    }

    fn decode(text: &str) -> Self {
        let mut configuration = Self::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "wheel" => configuration.wheel = indexed(&Wheel::VALUES, value),
                "double_click" => configuration.double_click = indexed(&DoubleClick::VALUES, value),
                "pan" => configuration.pan = indexed(&PanButton::VALUES, value),
                _ => {
                    if let Some(index) = ACTIONS.iter().position(|spec| spec.id == key) {
                        configuration.keyboard[index] = decode_assignment(value);
                    }
                }
            }
        }
        // 老配置可能已经把 D 等键分给了其他动作。只让新增的默认快捷键让位，保留用户的绑定。
        for (index, spec) in ACTIONS.iter().enumerate() {
            if matches!(
                spec.action,
                WindowAction::ToggleSpread
                    | WindowAction::ToggleSpreadOffset
                    | WindowAction::ToggleSpreadGap
            ) && configuration.keyboard[index] == Assignment::Default
                && spec
                    .default_chord()
                    .is_some_and(|key| configuration.keyboard.contains(&Assignment::Key(key)))
            {
                configuration.keyboard[index] = Assignment::Unassigned;
            }
        }
        if configuration.conflicting_actions().is_some() {
            configuration.keyboard = [Assignment::Default; ACTIONS.len()];
        }
        configuration
    }

    fn encode(self) -> String {
        let mut text = format!(
            "wheel={}\ndouble_click={}\npan={}\n",
            self.wheel as u8, self.double_click as u8, self.pan as u8
        );
        for (spec, assignment) in ACTIONS.iter().zip(self.keyboard) {
            use std::fmt::Write;
            match assignment {
                Assignment::Default => {}
                Assignment::Unassigned => {
                    let _ = writeln!(text, "{}=none", spec.id);
                }
                Assignment::Key(chord) => {
                    let _ = writeln!(
                        text,
                        "{}={},{},{}",
                        spec.id, chord.key, chord.control as u8, chord.shift as u8
                    );
                }
            }
        }
        text
    }
}

fn indexed<T: Copy + Default>(values: &[T], text: &str) -> T {
    text.parse::<usize>()
        .ok()
        .and_then(|index| values.get(index).copied())
        .unwrap_or_default()
}

fn decode_assignment(text: &str) -> Assignment {
    if text == "none" {
        return Assignment::Unassigned;
    }
    let mut fields = text.split(',');
    let Some(key) = fields.next().and_then(|part| part.parse::<u32>().ok()) else {
        return Assignment::Default;
    };
    let (Some(control @ ("0" | "1")), Some(shift @ ("0" | "1")), None) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Assignment::Default;
    };
    if !dialog::KEYS.iter().any(|&(code, _)| code == key) {
        return Assignment::Default;
    }
    Assignment::Key(KeyChord {
        key,
        control: control == "1",
        shift: shift == "1",
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct InputBindings {
    configuration: Configuration,
    held_navigation: Option<(u32, isize)>,
    wheel_remainder: i16,
}

impl InputBindings {
    pub(crate) fn load() -> Self {
        let configuration = preferences_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .map_or_else(Configuration::default, |text| Configuration::decode(&text));
        Self {
            configuration,
            ..Self::default()
        }
    }

    pub(super) fn key_action(
        &self,
        key: u32,
        control: bool,
        shift: bool,
        repeat: bool,
    ) -> Option<WindowAction> {
        self.configuration.key_action(
            KeyChord {
                key,
                control,
                shift,
            },
            repeat,
        )
    }

    /// 某动作当前生效的组合键显示串；取消绑定或本来无键时返回 None。
    ///
    /// 右键菜单的绑定列与设置页都从这里取字，好让「菜单写着 Ctrl+Shift+K」与「按下
    /// Ctrl+Shift+K 真能触发该动作」出自同一份数据：解析与格式化只在 `dialog` 里有一对函数。
    pub(crate) fn binding_text(&self, action: &WindowAction) -> Option<String> {
        if let Some(index) = ACTIONS.iter().position(|spec| &spec.action == action) {
            return self
                .configuration
                .effective_chord(index)
                .and_then(dialog::chord_to_label);
        }
        // DeleteImage 这类固定快捷键不在可重绑表里，但菜单同样要显示它占的键。
        FIXED_ACTIONS
            .iter()
            .find(|(fixed, _)| fixed == action)
            .and_then(|(_, chord)| dialog::chord_to_label(*chord))
    }

    pub(super) fn track_key_down(&mut self, key: u32, action: Option<&WindowAction>) {
        let direction = match action {
            Some(WindowAction::Previous) => -1,
            Some(WindowAction::Next) => 1,
            _ => return,
        };
        self.held_navigation = Some((key, direction));
    }

    pub(super) fn release_key(&mut self, key: u32) -> Option<isize> {
        let (held, direction) = self.held_navigation?;
        if held == key {
            self.held_navigation = None;
            Some(direction)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(super) fn has_held_navigation(&self) -> bool {
        self.held_navigation.is_some()
    }

    pub(super) fn clear_navigation_key(&mut self) {
        self.held_navigation = None;
    }

    pub(super) fn wheel(&self) -> Wheel {
        self.configuration.wheel
    }

    pub(super) fn wheel_navigation_delta(&mut self, delta: i16) -> isize {
        let units = i32::from(self.wheel_remainder) + i32::from(delta);
        self.wheel_remainder = (units % 120) as i16;
        -(units / 120) as isize
    }

    pub(super) fn double_click_maximize(&self) -> bool {
        self.configuration.double_click == DoubleClick::ToggleMaximize
    }

    pub(super) fn double_click(
        &self,
        mode: crate::view_transform::ViewMode,
    ) -> Option<WindowAction> {
        use crate::view_transform::ViewMode;
        match self.configuration.double_click {
            DoubleClick::ToggleFit if mode == ViewMode::Fit => Some(WindowAction::NativePixels),
            DoubleClick::ToggleFit => Some(WindowAction::Fit),
            DoubleClick::Previous => Some(WindowAction::NavigateOnce(-1)),
            DoubleClick::Next => Some(WindowAction::NavigateOnce(1)),
            DoubleClick::Disabled | DoubleClick::ToggleMaximize => None,
        }
    }

    pub(super) fn pan_button(&self) -> PanButton {
        self.configuration.pan
    }
}

fn preferences_path() -> Option<PathBuf> {
    user_state_dir().map(|dir| dir.join("input.ini"))
}

pub(crate) fn edit(owner: HWND, input: InputBindings) -> Result<Option<InputBindings>> {
    let Some(configuration) = dialog::show(owner, input.configuration)? else {
        return Ok(None);
    };
    save_configuration(configuration)?;
    Ok(Some(InputBindings {
        configuration,
        ..InputBindings::default()
    }))
}

fn save_configuration(configuration: Configuration) -> Result<()> {
    let english = crate::i18n::current_locale() == crate::i18n::Locale::En;
    let Some(path) = preferences_path() else {
        if cfg!(test) {
            return Ok(());
        }
        anyhow::bail!(
            "{}",
            if english {
                "Could not locate the Pixstride settings folder for the current user."
            } else {
                "无法定位当前用户的 Pixstride 设置目录"
            }
        );
    };
    save_configuration_to(&path, configuration, english)
}

fn save_configuration_to(
    path: &std::path::Path,
    configuration: Configuration,
    english: bool,
) -> Result<()> {
    let directory = path.parent().with_context(|| {
        if english {
            "Could not locate the input settings folder"
        } else {
            "无法定位输入设置目录"
        }
    })?;
    fs::create_dir_all(directory).with_context(|| {
        if english {
            "Could not create the input settings folder"
        } else {
            "无法创建输入设置目录"
        }
    })?;
    let temporary = directory.join(format!("input-{}.tmp", std::process::id()));
    let result =
        fs::write(&temporary, configuration.encode()).and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.with_context(|| {
        if english {
            "Could not save keyboard and mouse settings"
        } else {
            "无法保存键鼠设置"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Locale, formatted, t, with_locale};

    fn index_of(action: WindowAction) -> usize {
        ACTIONS
            .iter()
            .position(|spec| spec.action == action)
            .unwrap_or_else(|| panic!("ACTIONS 表里没有 {action:?}"))
    }

    #[test]
    fn remapped_navigation_uses_the_pressed_key_until_release() {
        let config = Configuration::decode("next=75,1,0\nwheel=1\npan=1\n");
        assert_eq!(Configuration::decode(&config.encode()), config);
        let mut input = InputBindings {
            configuration: config,
            ..InputBindings::default()
        };
        assert_eq!(input.key_action(0x27, false, false, false), None);
        assert_eq!(input.key_action(b'K' as u32, false, false, false), None);
        let remapped = input.key_action(b'K' as u32, true, false, false);
        assert_eq!(remapped, Some(WindowAction::Next));
        input.track_key_down(b'K' as u32, remapped.as_ref());
        assert_eq!(input.release_key(0x27), None);
        assert_eq!(input.release_key(b'K' as u32), Some(1));
        assert_eq!(input.release_key(b'K' as u32), None);
        assert_eq!(input.pan_button(), PanButton::Middle);
        assert_eq!(input.wheel_navigation_delta(40), 0);
        assert_eq!(input.wheel_navigation_delta(80), -1);
        assert_eq!(input.wheel_navigation_delta(-240), 2);
    }

    #[test]
    fn spread_defaults_preserve_older_custom_bindings_and_can_be_remapped() {
        let legacy = Configuration::decode("next=68,0,0\nprevious=68,0,1\n");
        let key = |label| dialog::chord_from_label(label).expect("快捷键必须能从键名解析");
        assert_eq!(legacy.key_action(key("D"), false), Some(WindowAction::Next));
        assert_eq!(
            legacy.key_action(key("Shift+D"), false),
            Some(WindowAction::Previous)
        );
        assert_eq!(
            legacy.effective_chord(index_of(WindowAction::ToggleSpread)),
            None
        );
        assert_eq!(
            legacy.effective_chord(index_of(WindowAction::ToggleSpreadOffset)),
            None
        );
        assert_eq!(
            legacy.key_action(key("Ctrl+Shift+D"), false),
            Some(WindowAction::ToggleSpreadGap)
        );
        assert_eq!(Configuration::decode(&legacy.encode()), legacy);
        let custom = Configuration::decode("spread=75,1,0\nspread_offset=none\n");
        assert_eq!(custom.key_action(key("D"), false), None);
        assert_eq!(custom.key_action(key("Shift+D"), false), None);
        assert_eq!(
            custom.key_action(key("Ctrl+K"), false),
            Some(WindowAction::ToggleSpread)
        );
        assert_eq!(custom.key_action(key("Ctrl+K"), true), None);
    }

    #[test]
    fn conflict_requires_releasing_the_inherited_key_first() {
        let next = KeyChord {
            key: 0x27,
            control: false,
            shift: false,
        };
        let mut config = Configuration::default();
        config.keyboard[1] = Assignment::Key(next);
        let conflict = config.conflicting_actions();
        // 自定义的「上一张」抢了仍走默认键的「下一张」：两项都要点名，且顺序是「抢的人在前」。
        assert_eq!(
            conflict,
            Some((TextKey::ActionPrevious, TextKey::ActionNext)),
            "撞键应报出「上一张」与「下一张」两个动作名"
        );
        with_locale(Locale::ZhCn, || {
            let (first, second) = conflict.expect("上面已断言存在冲突");
            let message = formatted(TextKey::BindingsConflict, &[t(first), t(second)]);
            assert!(
                message.contains("上一张") && message.contains("下一张"),
                "冲突提示要把撞键的两项都写出来：{message}"
            );
        });
        config.keyboard[2] = Assignment::Unassigned;
        assert_eq!(config.conflicting_actions(), None);
        assert_eq!(config.key_action(next, true), Some(WindowAction::Previous));
        assert_eq!(
            Configuration::decode("previous=39,0,0\nnext=39,0,0\n").keyboard,
            Configuration::default().keyboard
        );
    }

    /// 否证用例：把 `ACTIONS` 里任何一条 `default_key` 写错（例如 `"F"` 改成 `"G"`），或把
    /// 显示串写成表里反查不到的名字，这里必须变红。`default_key` 字面量与 `window::key_action`
    /// 的真实映射是两套说法，这是唯一把它们对齐的地方。
    #[test]
    fn default_key_labels_agree_with_the_live_mapping() {
        // `default_key` 以中文键名书写，反格式化要和它逐字相同，只能钉住中文这一档语言。
        with_locale(Locale::ZhCn, || {
            for spec in ACTIONS {
                let Some(chord) = spec.default_chord() else {
                    panic!(
                        "动作 {} 的默认键 {:?} 解析不出组合键（键名不在 dialog::KEYS 里）",
                        spec.id, spec.default_key
                    );
                };
                let mapped =
                    crate::window::key_action(chord.key, chord.control, chord.shift, false);
                assert_eq!(
                    mapped,
                    Some(spec.action.clone()),
                    "动作 {} 的 default_key {:?} 与窗口过程的映射不符：映射给出 {mapped:?}，表里写的是 {:?}",
                    spec.id,
                    spec.default_key,
                    spec.action,
                );
                let rendered = dialog::chord_to_label(chord).expect("默认键要能格式化回显示串");
                assert_eq!(
                    rendered, spec.default_key,
                    "动作 {} 的默认键反格式化不一致：表里 {:?}，格式化得到 {rendered:?}",
                    spec.id, spec.default_key
                );
            }
            for (action, chord) in FIXED_ACTIONS {
                let mapped =
                    crate::window::key_action(chord.key, chord.control, chord.shift, false);
                let rendered = dialog::chord_to_label(*chord).unwrap_or_else(|| {
                    panic!("固定快捷键 {action:?} 的键码 {} 没有显示名", chord.key)
                });
                assert_eq!(
                    mapped,
                    Some(action.clone()),
                    "固定快捷键表里 {action:?} 记作 {rendered:?}，窗口过程却给出 {mapped:?}"
                );
            }
        });
    }

    #[test]
    fn binding_text_prefers_custom_and_honours_unassigned() {
        // 显示名随语言变，两种语言各走一遍，确认自定义优先、取消绑定为 None 这条规则与语言无关。
        for locale in [Locale::ZhCn, Locale::En] {
            with_locale(locale, || {
                let right = match locale {
                    Locale::ZhCn => "右方向键",
                    Locale::En => "Right Arrow",
                };
                let default = InputBindings::default();
                assert_eq!(
                    default.binding_text(&WindowAction::Next).as_deref(),
                    Some(right),
                    "默认档要显示内置默认键"
                );

                let mut configuration = Configuration::default();
                configuration.keyboard[index_of(WindowAction::Next)] = Assignment::Key(KeyChord {
                    key: u32::from(b'K'),
                    control: true,
                    shift: true,
                });
                configuration.keyboard[index_of(WindowAction::Previous)] = Assignment::Unassigned;
                let input = InputBindings {
                    configuration,
                    ..InputBindings::default()
                };
                assert_eq!(
                    input.binding_text(&WindowAction::Next).as_deref(),
                    Some("Ctrl+Shift+K"),
                    "改绑后要显示新键，修饰键一律 `Ctrl+Shift+<键名>`"
                );
                assert_eq!(
                    input.binding_text(&WindowAction::Previous),
                    None,
                    "取消绑定的动作不该有绑定串"
                );
                // DeleteImage 不在 ACTIONS 表内，但固定占着 Delete，菜单照样要显示。
                assert_eq!(
                    input.binding_text(&WindowAction::DeleteImage).as_deref(),
                    Some("Delete"),
                    "固定快捷键也要给出显示串"
                );
                // 表里没有、也没有固定键的动作不编造绑定。
                assert_eq!(input.binding_text(&WindowAction::JumpToImage), None);
            });
        }
    }

    /// §2.6：英文界面下保存键鼠设置失败时错误上下文不得混入中文。
    #[test]
    fn english_save_failure_context_contains_no_chinese() {
        let missing_parent = std::path::Path::new("");
        let err = save_configuration_to(missing_parent, Configuration::default(), true)
            .expect_err("空路径应返回错误");
        let text = format!("{err:#}");
        assert!(
            !text
                .chars()
                .any(|ch| ('\u{4E00}'..='\u{9FFF}').contains(&ch)),
            "英文界面保存错误混入中文：{text:?}"
        );
    }
}
