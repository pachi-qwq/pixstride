//! 查看器键鼠绑定及其持久化。系统窗口快捷键仍由窗口过程处理。

mod dialog;

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use windows::Win32::Foundation::HWND;

use crate::{app::WindowAction, settings::user_state_dir};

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
    label: &'static str,
    default_key: &'static str,
    action: WindowAction,
    repeats: bool,
}

const ACTIONS: &[ActionSpec; 20] = &[
    ActionSpec {
        id: "open",
        label: "打开图片",
        default_key: "Ctrl+O",
        action: WindowAction::Open,
        repeats: false,
    },
    ActionSpec {
        id: "previous",
        label: "上一张",
        default_key: "左方向键",
        action: WindowAction::Previous,
        repeats: true,
    },
    ActionSpec {
        id: "next",
        label: "下一张",
        default_key: "右方向键",
        action: WindowAction::Next,
        repeats: true,
    },
    ActionSpec {
        id: "first",
        label: "第一张",
        default_key: "Home",
        action: WindowAction::First,
        repeats: false,
    },
    ActionSpec {
        id: "last",
        label: "最后一张",
        default_key: "End",
        action: WindowAction::Last,
        repeats: false,
    },
    ActionSpec {
        id: "page_previous",
        label: "向前跳十张",
        default_key: "Page Up",
        action: WindowAction::PagePrevious,
        repeats: true,
    },
    ActionSpec {
        id: "page_next",
        label: "向后跳十张",
        default_key: "Page Down",
        action: WindowAction::PageNext,
        repeats: true,
    },
    ActionSpec {
        id: "fit",
        label: "适应窗口",
        default_key: "F",
        action: WindowAction::Fit,
        repeats: false,
    },
    ActionSpec {
        id: "native",
        label: "原始像素 1:1",
        default_key: "1",
        action: WindowAction::NativePixels,
        repeats: false,
    },
    ActionSpec {
        id: "zoom_in",
        label: "放大",
        default_key: "+",
        action: WindowAction::ZoomIn,
        repeats: true,
    },
    ActionSpec {
        id: "zoom_out",
        label: "缩小",
        default_key: "-",
        action: WindowAction::ZoomOut,
        repeats: true,
    },
    ActionSpec {
        id: "reset_view",
        label: "重置视图",
        default_key: "0",
        action: WindowAction::ResetView,
        repeats: false,
    },
    ActionSpec {
        id: "mirror",
        label: "水平镜像",
        default_key: "H",
        action: WindowAction::FlipHorizontal,
        repeats: false,
    },
    ActionSpec {
        id: "rotate_cw",
        label: "顺时针旋转",
        default_key: "R",
        action: WindowAction::RotateClockwise,
        repeats: false,
    },
    ActionSpec {
        id: "rotate_ccw",
        label: "逆时针旋转",
        default_key: "Shift+R",
        action: WindowAction::RotateCounterClockwise,
        repeats: false,
    },
    ActionSpec {
        id: "copy",
        label: "复制图片",
        default_key: "Ctrl+C",
        action: WindowAction::CopyImage,
        repeats: false,
    },
    ActionSpec {
        id: "animation",
        label: "暂停 / 继续播放",
        default_key: "空格",
        action: WindowAction::ToggleAnimation,
        repeats: false,
    },
    ActionSpec {
        id: "frame_previous",
        label: "上一帧",
        default_key: ",",
        action: WindowAction::FrameStepBackward,
        repeats: false,
    },
    ActionSpec {
        id: "sample",
        label: "切换取样",
        default_key: "N",
        action: WindowAction::ToggleSampling,
        repeats: false,
    },
    ActionSpec {
        id: "frame_next",
        label: "下一帧",
        default_key: ".",
        action: WindowAction::FrameStepForward,
        repeats: false,
    },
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
    ToggleFullscreen,
}

impl DoubleClick {
    const VALUES: [Self; 5] = [
        Self::ToggleFit,
        Self::Previous,
        Self::Next,
        Self::Disabled,
        Self::ToggleFullscreen,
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

    fn conflicting_actions(&self) -> Option<(&'static str, &'static str)> {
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
                    return Some((ACTIONS[index].label, "固定快捷键"));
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

    pub(super) fn double_click_fullscreen(&self) -> bool {
        self.configuration.double_click == DoubleClick::ToggleFullscreen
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
            DoubleClick::Disabled | DoubleClick::ToggleFullscreen => None,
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
    if let Some(path) = preferences_path() {
        let directory = path.parent().context("无法定位输入设置目录")?;
        fs::create_dir_all(directory).context("无法创建输入设置目录")?;
        let temporary = directory.join(format!("input-{}.tmp", std::process::id()));
        let result = fs::write(&temporary, configuration.encode())
            .and_then(|()| fs::rename(&temporary, &path));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result.context("无法保存键鼠设置")?;
    } else if !cfg!(test) {
        anyhow::bail!("无法定位当前用户的 Pixstride 设置目录");
    }
    Ok(Some(InputBindings {
        configuration,
        ..InputBindings::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn conflict_requires_releasing_the_inherited_key_first() {
        let next = KeyChord {
            key: 0x27,
            control: false,
            shift: false,
        };
        let mut config = Configuration::default();
        config.keyboard[1] = Assignment::Key(next);
        assert_eq!(config.conflicting_actions(), Some(("上一张", "下一张")));
        config.keyboard[2] = Assignment::Unassigned;
        assert_eq!(config.conflicting_actions(), None);
        assert_eq!(config.key_action(next, true), Some(WindowAction::Previous));
        assert_eq!(
            Configuration::decode("previous=39,0,0\nnext=39,0,0\n").keyboard,
            Configuration::default().keyboard
        );
    }
}
