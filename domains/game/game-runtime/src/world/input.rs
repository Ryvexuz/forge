//! Named input actions and the keys, mouse and gamepad controls behind them.
//!
//! A level folder may hold an `input.toml`:
//!
//! ```toml
//! # A minus sign turns a control around.
//! [actions]
//! move_x = ["d", "right", "-a", "-left", "pad:left_x"]
//! jump = ["space", "pad:south"]
//! ```
//!
//! Actions it names replace the defaults below, others keep them. A second file with the same form
//! in the player's own data folder does the same to the game's, which is how a player changes
//! controls. Several controls of one action add up, and the result stays within -1 and 1.
//!
//! `mouse:x`, `mouse:y` and `mouse:wheel` give movement during a step instead of a position: one
//! per 100 pixels and one per notch, without a limit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use foundation::flat_toml::{self, FlatTomlOptions, FlatTomlValue, SectionPolicy};
use game_script::{ControlName, Device};
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadAxis, GamepadButton, MouseButton};
use window_input::gamepad::GamepadKind;

use crate::win32_game::{
    GAMEPAD_STICK_DEADZONE, GAMEPAD_TRIGGER_DEADZONE, apply_radial_stick_deadzone,
    apply_trigger_deadzone,
};

/// Name of the file beside the levels, and of the player's own in the data folder.
pub const INPUT_FILE: &str = "input.toml";

const DEFAULTS: &str = r#"# Which controls drive which action. A minus sign turns a control around.
[actions]
move_x = ["d", "right", "-a", "-left", "pad:left_x", "pad:dpad_right", "-pad:dpad_left"]
move_z = ["s", "down", "-w", "-up", "pad:left_y", "pad:dpad_down", "-pad:dpad_up"]
look_x = ["mouse:x", "pad:right_x"]
look_y = ["mouse:y", "pad:right_y"]
jump = ["space", "pad:south"]
run = ["shift", "pad:left_stick"]
use = ["e", "pad:west"]
fire = ["mouse:left", "pad:right_trigger"]
aim = ["mouse:right", "pad:left_trigger"]
pause = ["p", "pad:start"]
menu_up = ["up", "w", "pad:dpad_up", "-pad:left_y"]
menu_down = ["down", "s", "pad:dpad_down", "pad:left_y"]
menu_left = ["left", "a", "pad:dpad_left", "-pad:left_x"]
menu_right = ["right", "d", "pad:dpad_right", "pad:left_x"]
menu_accept = ["enter", "space", "pad:south"]
menu_back = ["escape", "pad:east"]
quit = ["escape", "pad:guide"]
"#;

const PIXELS_PER_UNIT: f32 = 100.0;
pub(super) const WHEEL_NOTCH: f32 = 120.0;

const KEYS: [(&str, usize); 25] = [
    ("backspace", 0x08),
    ("tab", 0x09),
    ("enter", 0x0D),
    ("shift", 0x10),
    ("ctrl", 0x11),
    ("alt", 0x12),
    ("escape", 0x1B),
    ("space", 0x20),
    ("page_up", 0x21),
    ("page_down", 0x22),
    ("end", 0x23),
    ("home", 0x24),
    ("left", 0x25),
    ("up", 0x26),
    ("right", 0x27),
    ("down", 0x28),
    ("delete", 0x2E),
    ("keypad_plus", 0x6B),
    ("keypad_minus", 0x6D),
    ("equals", 0xBB),
    ("minus", 0xBD),
    ("left_bracket", 0xDB),
    ("right_bracket", 0xDD),
    // The window layer reports these only on Windows.
    ("comma", 0xBC),
    ("period", 0xBE),
];

const PAD_BUTTONS: [(&str, GamepadButton); 15] = [
    ("south", GamepadButton::South),
    ("east", GamepadButton::East),
    ("west", GamepadButton::West),
    ("north", GamepadButton::North),
    ("back", GamepadButton::Back),
    ("guide", GamepadButton::Guide),
    ("start", GamepadButton::Start),
    ("left_stick", GamepadButton::LeftStick),
    ("right_stick", GamepadButton::RightStick),
    ("left_shoulder", GamepadButton::LeftShoulder),
    ("right_shoulder", GamepadButton::RightShoulder),
    ("dpad_up", GamepadButton::DPadUp),
    ("dpad_down", GamepadButton::DPadDown),
    ("dpad_left", GamepadButton::DPadLeft),
    ("dpad_right", GamepadButton::DPadRight),
];

const PAD_AXES: [(&str, GamepadAxis); 6] = [
    ("left_x", GamepadAxis::LeftX),
    ("left_y", GamepadAxis::LeftY),
    ("right_x", GamepadAxis::RightX),
    ("right_y", GamepadAxis::RightY),
    ("left_trigger", GamepadAxis::LeftTrigger),
    ("right_trigger", GamepadAxis::RightTrigger),
];

const MOUSE: [(&str, Control); 6] = [
    ("left", Control::Mouse(MouseButton::Left)),
    ("right", Control::Mouse(MouseButton::Right)),
    ("middle", Control::Mouse(MouseButton::Middle)),
    ("x", Control::MouseX),
    ("y", Control::MouseY),
    ("wheel", Control::Wheel),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Windows virtual key code, which the window layer uses on every system.
    Key(usize),
    Mouse(MouseButton),
    MouseX,
    MouseY,
    Wheel,
    Pad(GamepadButton),
    PadAxis(GamepadAxis),
}

impl Control {
    /// Whether it counts how far something moved in a step, instead of being held.
    pub fn is_movement(self) -> bool {
        matches!(self, Self::MouseX | Self::MouseY | Self::Wheel)
    }

    pub fn device(self) -> Device {
        match self {
            Self::Pad(_) | Self::PadAxis(_) => Device::Gamepad,
            _ => Device::Keyboard,
        }
    }

    /// For players to read, on such a gamepad.
    pub fn label(self, gamepad: GamepadKind) -> String {
        let label = match self {
            Self::Key(code) => {
                // `left` alone would not say what it is.
                let name = key_name(code);
                match name.as_str() {
                    "left" | "right" | "up" | "down" => return format!("{} arrow", capital(&name)),
                    _ => return capital(&name.replace('_', " ")),
                }
            }
            Self::Mouse(MouseButton::Left) => "Left mouse button",
            Self::Mouse(MouseButton::Right) => "Right mouse button",
            Self::Mouse(MouseButton::Middle) => "Middle mouse button",
            Self::MouseX | Self::MouseY => "Mouse",
            Self::Wheel => "Mouse wheel",
            Self::Pad(button) => gamepad.button(button),
            Self::PadAxis(axis) => gamepad.axis(axis),
        };
        label.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub control: Control,
    pub reversed: bool,
}

impl Binding {
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        let (reversed, name) = match text.strip_prefix('-') {
            Some(name) => (true, name),
            None => (false, text),
        };
        let find = |list: &[(&str, Control)], name: &str| {
            list.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, control)| *control)
        };
        let control = if let Some(name) = name.strip_prefix("mouse:") {
            find(&MOUSE, name)
        } else if let Some(name) = name.strip_prefix("pad:") {
            let button = PAD_BUTTONS.iter().find(|(n, _)| *n == name);
            let axis = PAD_AXES.iter().find(|(n, _)| *n == name);
            let button = button.map(|(_, button)| Control::Pad(*button));
            button.or(axis.map(|(_, axis)| Control::PadAxis(*axis)))
        } else {
            key_code(name).map(Control::Key)
        };
        let control = control.ok_or_else(|| format!("there is no control `{name}`"))?;
        Ok(Self { control, reversed })
    }

    fn name(&self) -> String {
        fn of<T: PartialEq + Copy>(list: &[(&'static str, T)], wanted: T) -> &'static str {
            // Every control was built from these lists.
            list.iter()
                .find(|(_, v)| *v == wanted)
                .map_or("?", |(n, _)| n)
        }
        let name = match self.control {
            Control::Key(code) => key_name(code),
            Control::Pad(button) => format!("pad:{}", of(&PAD_BUTTONS, button)),
            Control::PadAxis(axis) => format!("pad:{}", of(&PAD_AXES, axis)),
            mouse => format!("mouse:{}", of(&MOUSE, mouse)),
        };
        format!("{}{name}", if self.reversed { "-" } else { "" })
    }
}

fn capital(name: &str) -> String {
    let mut letters = name.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

fn key_code(name: &str) -> Option<usize> {
    if let [letter @ (b'a'..=b'z' | b'0'..=b'9')] = name.as_bytes() {
        return Some(usize::from(letter.to_ascii_uppercase()));
    }
    let number = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok());
    if let Some(number @ 1..=12) = number {
        return Some(0x6F + number);
    }
    KEYS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code)
}

fn key_name(code: usize) -> String {
    match code {
        0x30..=0x39 | 0x41..=0x5A => char::from(code as u8).to_ascii_lowercase().to_string(),
        0x70..=0x7B => format!("f{}", code - 0x6F),
        _ => {
            let known = KEYS.iter().find(|(_, c)| *c == code);
            known.map_or_else(|| format!("key {code}"), |(name, _)| (*name).to_owned())
        }
    }
}

/// Which controls drive which action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputMap {
    actions: BTreeMap<String, Vec<Binding>>,
}

impl Default for InputMap {
    fn default() -> Self {
        let mut map = Self {
            actions: BTreeMap::new(),
        };
        map.apply(DEFAULTS).expect("the defaults are well-formed");
        map
    }
}

impl InputMap {
    /// Replaces the actions that `text` names. Nothing changes if it has a mistake.
    pub fn apply(&mut self, text: &str) -> Result<(), String> {
        let options = FlatTomlOptions {
            sections: SectionPolicy::Only(&["actions"]),
            ..FlatTomlOptions::default()
        };
        let file = flat_toml::parse(text, &options).map_err(|e| e.to_string())?;
        file.root
            .reject_unknown_keys(&[])
            .map_err(|e| e.to_string())?;
        let Some(section) = file.sections.get("actions") else {
            return Err("the section `[actions]` is missing".to_owned());
        };
        let mut changes = BTreeMap::new();
        for (action, entry) in &section.entries {
            let wrong = |reason: String| format!("line {}: `{action}`: {reason}", entry.line);
            let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
            if action.is_empty() || !action.chars().all(plain) {
                return Err(wrong(
                    "use small letters, digits and `_` for actions".into(),
                ));
            }
            let controls = entry.value.as_array();
            let controls = controls.ok_or_else(|| {
                wrong("expected a list such as [\"space\", \"pad:south\"]".into())
            })?;
            let bindings = controls.iter().map(|control| {
                let text = FlatTomlValue::as_str(control);
                Binding::parse(text.ok_or("controls are written in quotes")?)
            });
            let bindings: Result<Vec<_>, String> = bindings.collect();
            changes.insert(action.clone(), bindings.map_err(wrong)?);
        }
        self.actions.extend(changes);
        Ok(())
    }

    /// Gives an action new controls, such as `-pad:left_y`.
    pub fn bind(&mut self, action: &str, controls: &[&str]) -> Result<(), String> {
        let bindings = self.actions.get_mut(action);
        let bindings = bindings.ok_or_else(|| format!("there is no input action `{action}`"))?;
        *bindings = controls
            .iter()
            .map(|c| Binding::parse(c))
            .collect::<Result<_, _>>()?;
        Ok(())
    }

    pub fn actions(&self) -> impl Iterator<Item = (&str, &[Binding])> {
        self.actions
            .iter()
            .map(|(name, list)| (name.as_str(), list.as_slice()))
    }

    /// What drives an action on a device, each control once, with the names of such a gamepad.
    fn controls(
        &self,
        action: &str,
        device: Device,
        gamepad: GamepadKind,
    ) -> Option<Vec<ControlName>> {
        let mut out = Vec::<ControlName>::new();
        for binding in self.actions.get(action)? {
            let control = Binding {
                reversed: false,
                ..*binding
            };
            let name = ControlName {
                label: control.control.label(gamepad),
                control: control.name(),
            };
            if control.control.device() == device && !out.contains(&name) {
                out.push(name);
            }
        }
        Some(out)
    }

    /// The whole map in the form that [`Self::apply`] reads.
    pub fn to_text(&self) -> String {
        let mut out = "[actions]\n".to_owned();
        for (action, bindings) in &self.actions {
            let names: Vec<_> = bindings
                .iter()
                .map(|b| format!("\"{}\"", b.name()))
                .collect();
            let _ = writeln!(out, "{action} = [{}]", names.join(", "));
        }
        out
    }
}

/// What a step or frame sees of an action.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionState {
    pub now: f32,
    pub before: f32,
}

impl ActionState {
    pub fn went_down(self) -> bool {
        self.now > 0.5 && self.before <= 0.5
    }
}

/// What the steps since the last frame did to an action. There may be several, or none.
#[derive(Clone, Copy, Debug, Default)]
struct SinceFrame {
    /// Of keys and sticks in the last step.
    position: f32,
    /// Of the mouse and wheel in all steps together.
    movement: f32,
    /// The value with which it went down, even if it is up again.
    down: Option<f32>,
    /// What the last frame saw.
    last: f32,
}

impl SinceFrame {
    fn state(&self) -> ActionState {
        let now = self.position + self.movement;
        match self.down {
            Some(down) => ActionState {
                now: if now > 0.5 { now } else { down },
                before: 0.0,
            },
            None => ActionState {
                now,
                before: self.last,
            },
        }
    }
}

/// Turns window events into action values, one set per step.
#[derive(Debug)]
pub struct Input {
    map: InputMap,
    states: BTreeMap<String, ActionState>,
    /// The same for menus, which also go on while the game stands still. As a rule both agree.
    ticks: BTreeMap<String, ActionState>,
    frames: BTreeMap<String, SinceFrame>,
    held: BTreeSet<Button>,
    /// What was held while a menu had the input. The game does not see it before the player lets go
    /// of it, or the button that closes a menu would make the character jump.
    muted: BTreeSet<Button>,
    /// Whether a menu has the input in this step.
    away: bool,
    /// By gamepad and axis.
    axes: BTreeMap<(u32, u8), f32>,
    pointer: Option<(i32, i32)>,
    /// Since the last tick.
    fresh: Once,
    /// What the next step still has to hear of, from ticks without a step.
    kept: Once,
    device: Device,
    /// The gamepads that are connected, by number. Later ones have higher numbers.
    gamepads: BTreeMap<u32, GamepadKind>,
    /// The one that somebody touched last, until it is gone.
    gamepad: Option<u32>,
}

/// Presses and movements, which count once.
#[derive(Clone, Debug, Default)]
struct Once {
    /// Even if they are let go again by now.
    pressed: BTreeSet<Button>,
    travel: [f32; 2],
    wheel: f32,
}

impl Once {
    fn add(&mut self, later: &Self) {
        self.pressed.extend(&later.pressed);
        self.travel[0] += later.travel[0];
        self.travel[1] += later.travel[1];
        self.wheel += later.wheel;
    }
}

/// Something that is either down or up. The number tells gamepads apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Button {
    Key(usize),
    Mouse(u8),
    Pad(u32, u8),
}

/// Whether an action works while a menu has the input.
fn is_for_menus(action: &str) -> bool {
    action == "quit" || action.starts_with("menu_")
}

fn axis_number(axis: GamepadAxis) -> u8 {
    axis as u8
}

impl Input {
    pub fn new(map: InputMap) -> Self {
        let names = map.actions.keys();
        let states: BTreeMap<_, _> = names
            .map(|name| (name.clone(), ActionState::default()))
            .collect();
        Self {
            ticks: states.clone(),
            states,
            map,
            frames: BTreeMap::new(),
            held: BTreeSet::new(),
            muted: BTreeSet::new(),
            away: false,
            axes: BTreeMap::new(),
            pointer: None,
            fresh: Once::default(),
            kept: Once::default(),
            device: Device::default(),
            gamepads: BTreeMap::new(),
            gamepad: None,
        }
    }

    /// What the player used last.
    pub fn device(&self) -> Device {
        self.device
    }

    /// The gamepad that was used last, or else the one that was connected last.
    pub fn gamepad(&self) -> Option<GamepadKind> {
        match self.gamepad {
            // Without a word from the window it counts as the usual one.
            Some(used) => Some(self.gamepads.get(&used).copied().unwrap_or_default()),
            None => self.gamepads.values().next_back().copied(),
        }
    }

    /// What drives an action on a device, each control once.
    pub(super) fn controls(&self, action: &str, device: Device) -> Option<Vec<ControlName>> {
        let gamepad = self.gamepad().unwrap_or_default();
        self.map.controls(action, device, gamepad)
    }

    pub fn map(&self) -> &InputMap {
        &self.map
    }

    /// Takes a new map at once, for a controls menu or an edited file.
    pub fn set_map(&mut self, map: InputMap) {
        for states in [&mut self.states, &mut self.ticks] {
            let old = std::mem::take(states);
            let state = |name: &String| old.get(name).copied().unwrap_or_default();
            let names = map.actions.keys();
            *states = names.map(|name| (name.clone(), state(name))).collect();
        }
        self.frames.retain(|name, _| map.actions.contains_key(name));
        self.map = map;
    }

    pub fn state(&self, action: &str) -> Option<ActionState> {
        self.states.get(action).copied()
    }

    /// What menus see, which go on while the time of the game stands still.
    pub(super) fn menu_state(&self, action: &str) -> Option<ActionState> {
        self.ticks.get(action).copied()
    }

    /// What a frame sees: everything since the frame before it, and nothing twice.
    pub fn frame_state(&self, action: &str) -> Option<ActionState> {
        self.states.get(action)?;
        let frame = self.frames.get(action);
        Some(frame.map(SinceFrame::state).unwrap_or_default())
    }

    /// Whether the action went down in this step.
    pub fn pressed(&self, action: &str) -> bool {
        self.state(action).is_some_and(ActionState::went_down)
    }

    pub fn event(&mut self, event: &DesktopEvent) {
        self.notice_device(event);
        match *event {
            DesktopEvent::KeyDown { vk, .. } => self.button(Button::Key(vk), true),
            DesktopEvent::KeyUp { vk } => self.button(Button::Key(vk), false),
            DesktopEvent::MouseButton { button, down, .. } => {
                self.button(Button::Mouse(button as u8), down);
            }
            DesktopEvent::MouseMove { x, y, .. } => {
                if let Some((old_x, old_y)) = self.pointer.replace((x, y)) {
                    self.fresh.travel[0] += (x - old_x) as f32 / PIXELS_PER_UNIT;
                    self.fresh.travel[1] += (y - old_y) as f32 / PIXELS_PER_UNIT;
                }
            }
            DesktopEvent::MouseMotion { dx, dy } => {
                self.pointer = None;
                self.fresh.travel[0] += dx / PIXELS_PER_UNIT;
                self.fresh.travel[1] += dy / PIXELS_PER_UNIT;
            }
            DesktopEvent::MouseWheel { delta } => {
                self.fresh.wheel += f32::from(delta) / WHEEL_NOTCH
            }
            DesktopEvent::GamepadAxis {
                gamepad,
                axis,
                value,
                ..
            } => {
                self.axes
                    .insert((gamepad, axis_number(axis)), axis.normalize(value));
            }
            DesktopEvent::GamepadButton {
                gamepad,
                button,
                down,
                ..
            } => {
                self.button(Button::Pad(gamepad, button as u8), down);
            }
            // Keys let go in another window are never reported.
            DesktopEvent::KillFocus => {
                self.held.clear();
                self.muted.clear();
                self.axes.clear();
                self.pointer = None;
                self.fresh = Once::default();
                self.kept = Once::default();
            }
            _ => {}
        }
    }

    fn button(&mut self, button: Button, down: bool) {
        if !down {
            self.held.remove(&button);
            self.muted.remove(&button);
        } else if self.held.insert(button) {
            self.fresh.pressed.insert(button);
        }
    }

    /// The one that somebody touches, not one that lies there and trembles. Also which gamepads
    /// there are.
    pub(super) fn notice_device(&mut self, event: &DesktopEvent) {
        let touched = match *event {
            DesktopEvent::GamepadConnected { gamepad, kind } => {
                self.gamepads.insert(gamepad, kind);
                return;
            }
            DesktopEvent::GamepadRemoved { gamepad } => return self.remove_gamepad(gamepad),
            DesktopEvent::KeyDown { .. }
            | DesktopEvent::MouseButton { down: true, .. }
            | DesktopEvent::MouseWheel { .. } => Device::Keyboard,
            DesktopEvent::MouseMotion { dx, dy } if dx != 0.0 || dy != 0.0 => Device::Keyboard,
            DesktopEvent::MouseMove { x, y, .. }
                if self.pointer.is_some_and(|old| old != (x, y)) =>
            {
                Device::Keyboard
            }
            DesktopEvent::GamepadButton {
                gamepad,
                down: true,
                ..
            } => {
                self.gamepad = Some(gamepad);
                Device::Gamepad
            }
            DesktopEvent::GamepadAxis {
                gamepad,
                axis,
                value,
                ..
            } if axis.normalize(value).abs() > 0.5 => {
                self.gamepad = Some(gamepad);
                Device::Gamepad
            }
            _ => return,
        };
        self.device = touched;
    }

    /// Nothing on it is held any more. Without another one the player has only the keyboard.
    fn remove_gamepad(&mut self, gamepad: u32) {
        self.gamepads.remove(&gamepad);
        self.held
            .retain(|button| !matches!(button, Button::Pad(pad, _) if *pad == gamepad));
        self.axes.retain(|(pad, _), _| *pad != gamepad);
        if self.gamepad == Some(gamepad) {
            self.gamepad = None;
        }
        if self.gamepad().is_none() {
            self.device = Device::Keyboard;
        }
    }

    /// Fixes the action values for the next step. Movement and short presses count once.
    ///
    /// While a menu has the input (`away`), only the actions for menus and `quit` have values.
    pub fn begin_step(&mut self, away: bool) {
        let fresh = self.tick(away);
        let mut once = std::mem::take(&mut self.kept);
        if away {
            once = Once::default();
        }
        once.add(&fresh);
        let mut states = std::mem::take(&mut self.states);
        for (action, state) in &mut states {
            let (position, movement) = self.value(action, &once);
            state.before = state.now;
            state.now = position + movement;
        }
        self.states = states;
        self.forget_let_go();
    }

    /// The same for menus and frames alone, while the time of the game is slower than usual. The next
    /// step hears of what happens now, unless it is a pause.
    pub fn between_steps(&mut self, away: bool, pause: bool) {
        let fresh = self.tick(away);
        if pause {
            // Whoever goes on with a button held has not just pressed it.
            self.states.clone_from(&self.ticks);
        }
        if pause || away {
            self.kept = Once::default();
        } else {
            self.kept.add(&fresh);
        }
        self.forget_let_go();
    }

    /// Menus and frames see what came since the last tick, which this returns.
    fn tick(&mut self, away: bool) -> Once {
        self.away = away;
        let fresh = std::mem::take(&mut self.fresh);
        if away {
            self.muted.extend(self.held.iter().chain(&fresh.pressed));
        }
        let mut ticks = std::mem::take(&mut self.ticks);
        for (action, state) in &mut ticks {
            let (position, movement) = self.value(action, &fresh);
            state.before = state.now;
            state.now = position + movement;
            let frame = self.frames.entry(action.clone()).or_default();
            frame.position = position;
            frame.movement += movement;
            if state.went_down() {
                frame.down = Some(state.now);
            }
        }
        self.ticks = ticks;
        fresh
    }

    fn forget_let_go(&mut self) {
        let held = &self.held;
        self.muted.retain(|button| held.contains(button));
    }

    /// Later frames without a step in between must not see the same press or movement again.
    pub fn end_frame(&mut self) {
        for frame in self.frames.values_mut() {
            *frame = SinceFrame {
                position: frame.position,
                last: frame.state().now,
                ..SinceFrame::default()
            };
        }
    }

    /// Of keys and sticks, and of the mouse and wheel.
    fn value(&self, action: &str, once: &Once) -> (f32, f32) {
        let menus = is_for_menus(action);
        let (mut position, mut movement) = (0.0, 0.0);
        for binding in self.map.actions.get(action).into_iter().flatten() {
            let sign = if binding.reversed { -1.0 } else { 1.0 };
            let down = |found: bool| if found { sign } else { 0.0 };
            let heard = |button: &&Button| menus || !self.muted.contains(button);
            let active = || self.held.iter().chain(&once.pressed).filter(heard);
            match binding.control {
                Control::Key(code) => {
                    position += down(active().any(|b| *b == Button::Key(code)));
                }
                Control::Mouse(button) => {
                    position += down(active().any(|b| *b == Button::Mouse(button as u8)));
                }
                Control::Pad(button) => {
                    let same = |b: &Button| matches!(b, Button::Pad(_, n) if *n == button as u8);
                    position += down(active().any(same));
                }
                _ if self.away && !menus => {}
                Control::PadAxis(axis) => position += sign * self.axis(axis),
                Control::MouseX => movement += sign * once.travel[0],
                Control::MouseY => movement += sign * once.travel[1],
                Control::Wheel => movement += sign * once.wheel,
            }
        }
        (position.clamp(-1.0, 1.0), movement)
    }

    /// The gamepad that is pushed furthest counts.
    fn axis(&self, axis: GamepadAxis) -> f32 {
        let pads: BTreeSet<u32> = self.axes.keys().map(|(pad, _)| *pad).collect();
        let read = |pad, axis| {
            self.axes
                .get(&(pad, axis_number(axis)))
                .copied()
                .unwrap_or(0.0)
        };
        let stick = |pad, x, y| {
            apply_radial_stick_deadzone(read(pad, x), read(pad, y), GAMEPAD_STICK_DEADZONE)
        };
        let value = |pad| match axis {
            GamepadAxis::LeftX => stick(pad, GamepadAxis::LeftX, GamepadAxis::LeftY).0,
            GamepadAxis::LeftY => stick(pad, GamepadAxis::LeftX, GamepadAxis::LeftY).1,
            GamepadAxis::RightX => stick(pad, GamepadAxis::RightX, GamepadAxis::RightY).0,
            GamepadAxis::RightY => stick(pad, GamepadAxis::RightX, GamepadAxis::RightY).1,
            trigger => apply_trigger_deadzone(read(pad, trigger), GAMEPAD_TRIGGER_DEADZONE),
        };
        let values = pads.into_iter().map(value);
        values.fold(
            0.0,
            |best, v| if v.abs() > f32::abs(best) { v } else { best },
        )
    }
}

#[cfg(test)]
mod tests {
    use window_input::gamepad::GamepadModel;

    use super::*;

    fn key(vk: usize, down: bool) -> DesktopEvent {
        if down {
            DesktopEvent::KeyDown {
                vk,
                is_repeat: false,
                ctrl: false,
                shift: false,
                t0_us: 0,
            }
        } else {
            DesktopEvent::KeyUp { vk }
        }
    }

    fn axis(axis: GamepadAxis, value: i16) -> DesktopEvent {
        DesktopEvent::GamepadAxis {
            gamepad: 1,
            axis,
            value,
            normalized: axis.normalize(value),
            t0_us: 0,
        }
    }

    fn mouse(x: i32, y: i32) -> DesktopEvent {
        DesktopEvent::MouseMove {
            x,
            y,
            lbutton: false,
            rbutton: false,
            mbutton: false,
            shift: false,
            t0_us: 0,
        }
    }

    fn step(input: &mut Input, events: &[DesktopEvent]) {
        events.iter().for_each(|event| input.event(event));
        input.begin_step(false);
    }

    #[test]
    fn a_menu_keeps_what_is_pressed_from_the_game() {
        let mut input = Input::new(InputMap::default());
        let space = |down| key(0x20, down);
        step(&mut input, &[key(0x44, true)]);
        input.event(&space(true));
        input.begin_step(true);
        assert_eq!((now(&input, "move_x"), now(&input, "jump")), (0.0, 0.0));
        assert!(input.pressed("menu_accept"));
        // The menu is gone, and the button is still down.
        step(&mut input, &[]);
        assert_eq!((now(&input, "move_x"), now(&input, "jump")), (0.0, 0.0));
        step(&mut input, &[space(false)]);
        step(&mut input, &[space(true)]);
        assert!(input.pressed("jump"));
        // One that came and went meanwhile counts at once.
        input.event(&key(0x45, true));
        input.event(&key(0x45, false));
        input.begin_step(true);
        step(&mut input, &[key(0x45, true)]);
        assert!(input.pressed("use"));
    }

    fn now(input: &Input, action: &str) -> f32 {
        input.state(action).unwrap().now
    }

    #[test]
    fn opposite_keys_cancel_and_short_presses_are_not_lost() {
        let mut input = Input::new(InputMap::default());
        step(&mut input, &[key(0x44, true)]);
        assert_eq!(now(&input, "move_x"), 1.0);
        step(&mut input, &[key(0x25, true)]);
        assert_eq!(now(&input, "move_x"), 0.0);
        step(&mut input, &[key(0x44, false)]);
        assert_eq!(now(&input, "move_x"), -1.0);

        step(&mut input, &[key(0x20, true), key(0x20, false)]);
        assert!(input.pressed("jump"));
        step(&mut input, &[]);
        assert_eq!(
            input.state("jump"),
            Some(ActionState {
                now: 0.0,
                before: 1.0
            })
        );

        step(&mut input, &[key(0x44, true), DesktopEvent::KillFocus]);
        assert_eq!(now(&input, "move_x"), 0.0);
        assert_eq!(input.state("jmup"), None);
    }

    #[test]
    fn a_frame_sees_everything_since_the_last_one_and_nothing_twice() {
        let mut input = Input::new(InputMap::default());
        let frame = |input: &mut Input, action: &str| {
            let state = input.frame_state(action).unwrap();
            input.end_frame();
            (state.now, state.before)
        };
        assert_eq!(frame(&mut input, "jump"), (0.0, 0.0));
        // A tap in the first of two steps.
        step(&mut input, &[key(0x20, true), key(0x20, false)]);
        step(&mut input, &[]);
        assert_eq!(frame(&mut input, "jump"), (1.0, 0.0));
        assert_eq!(frame(&mut input, "jump"), (0.0, 1.0));
        assert_eq!(frame(&mut input, "jump"), (0.0, 0.0));
        // Held for some frames, and let go and pressed again between two of them.
        step(&mut input, &[key(0x20, true)]);
        assert_eq!(frame(&mut input, "jump"), (1.0, 0.0));
        assert_eq!(frame(&mut input, "jump"), (1.0, 1.0));
        step(&mut input, &[key(0x20, false)]);
        step(&mut input, &[key(0x20, true)]);
        assert_eq!(frame(&mut input, "jump"), (1.0, 0.0));

        step(&mut input, &[mouse(10, 10), mouse(260, 10)]);
        step(&mut input, &[mouse(360, 10)]);
        assert_eq!(frame(&mut input, "look_x").0, 3.5);
        assert_eq!(frame(&mut input, "look_x").0, 0.0);
        assert_eq!(input.frame_state("jmup"), None);
    }

    #[test]
    fn a_held_mouse_tells_ways_and_does_not_jump_afterwards() {
        let mut input = Input::new(InputMap::default());
        let way = |dx, dy| DesktopEvent::MouseMotion { dx, dy };
        step(
            &mut input,
            &[mouse(10, 10), way(150.0, -50.0), way(50.0, 0.5)],
        );
        assert_eq!(
            (now(&input, "look_x"), now(&input, "look_y")),
            (2.0, -0.495)
        );
        // It comes back somewhere else.
        step(&mut input, &[mouse(900, 500), mouse(910, 500)]);
        assert_eq!(now(&input, "look_x"), 0.1);
    }

    #[test]
    fn sticks_have_a_round_dead_zone_and_mouse_movement_counts_once() {
        let mut input = Input::new(InputMap::default());
        step(
            &mut input,
            &[
                axis(GamepadAxis::LeftX, 3000),
                axis(GamepadAxis::LeftY, -3000),
            ],
        );
        assert_eq!(now(&input, "move_x"), 0.0);
        step(
            &mut input,
            &[
                axis(GamepadAxis::LeftX, 0),
                axis(GamepadAxis::LeftY, i16::MIN),
            ],
        );
        assert_eq!((now(&input, "move_x"), now(&input, "move_z")), (0.0, -1.0));
        assert_eq!(now(&input, "menu_up"), 1.0);

        step(&mut input, &[mouse(10, 10), mouse(260, 10)]);
        assert_eq!(now(&input, "look_x"), 2.5);
        step(&mut input, &[DesktopEvent::MouseWheel { delta: 120 }]);
        assert_eq!(now(&input, "look_x"), 0.0);
    }

    #[test]
    fn a_file_replaces_the_actions_it_names() {
        let mut map = InputMap::default();
        map.apply("[actions]\njump = [\"j\", \"-mouse:wheel\"]\ndive = [\"f5\"]\nfire = []\n")
            .unwrap();
        let mut input = Input::new(map.clone());
        step(
            &mut input,
            &[key(0x4A, true), key(0x20, true), key(0x74, true)],
        );
        assert_eq!(now(&input, "jump"), 1.0);
        assert_eq!(now(&input, "dive"), 1.0);
        step(&mut input, &[key(0x4A, false)]);
        assert_eq!(now(&input, "jump"), 0.0);

        // Rebinding while a game runs, and the way back through a file.
        map.bind("jump", &["pad:left_trigger", "-comma"]).unwrap();
        input.set_map(map.clone());
        step(&mut input, &[axis(GamepadAxis::LeftTrigger, i16::MAX)]);
        assert_eq!(now(&input, "jump"), 1.0);
        let mut again = InputMap::default();
        again.apply(&map.to_text()).unwrap();
        assert_eq!(again, map);
        assert!(map.bind("jupm", &["j"]).unwrap_err().contains("jupm"));
    }

    #[test]
    fn slow_time_loses_and_repeats_nothing() {
        let mut input = Input::new(InputMap::default());
        input.event(&key(0x20, true));
        input.event(&key(0x20, false));
        input.event(&mouse(10, 10));
        input.event(&mouse(110, 10));
        input.between_steps(false, false);
        assert_eq!(input.frame_state("look_x").unwrap().now, 1.0);
        input.end_frame();
        assert!(!input.pressed("jump"));
        step(&mut input, &[mouse(160, 10)]);
        assert!(input.pressed("jump"));
        assert_eq!(now(&input, "look_x"), 1.5);
        assert_eq!(input.frame_state("look_x").unwrap().now, 0.5);
        step(&mut input, &[]);
        assert_eq!((now(&input, "look_x"), now(&input, "jump")), (0.0, 0.0));

        // The game does not make up for what was pressed in a pause.
        input.event(&key(0x20, true));
        input.between_steps(false, true);
        input.event(&key(0x45, true));
        input.event(&key(0x45, false));
        input.between_steps(false, true);
        input.between_steps(false, true);
        step(&mut input, &[]);
        assert!(!input.pressed("jump") && !input.pressed("use"));
        assert_eq!(now(&input, "jump"), 1.0);
        // Nor for what a menu got in slow motion.
        input.event(&key(0x45, true));
        input.event(&key(0x45, false));
        input.between_steps(true, false);
        assert!(input.menu_state("menu_accept").unwrap().now > 0.0);
        step(&mut input, &[]);
        assert!(!input.pressed("use"));
    }

    #[test]
    fn controls_have_names_to_read_on_the_device_in_use() {
        let mut input = Input::new(InputMap::default());
        assert_eq!(input.device(), Device::Keyboard);
        let named = |input: &Input, action: &str| -> Vec<(String, String)> {
            let list = input.controls(action, input.device()).unwrap();
            list.into_iter().map(|c| (c.label, c.control)).collect()
        };
        let pair = |label: &str, control: &str| (label.to_owned(), control.to_owned());
        assert_eq!(named(&input, "use"), [pair("E", "e")]);
        assert_eq!(
            named(&input, "fire"),
            [pair("Left mouse button", "mouse:left")]
        );
        assert_eq!(named(&input, "look_x"), [pair("Mouse", "mouse:x")]);
        assert_eq!(named(&input, "menu_up")[0], pair("Up arrow", "up"));
        // A stick that trembles is not in use.
        input.event(&axis(GamepadAxis::LeftX, 4000));
        assert_eq!(input.device(), Device::Keyboard);
        input.event(&axis(GamepadAxis::LeftX, 30000));
        assert_eq!(input.device(), Device::Gamepad);
        assert_eq!(named(&input, "use"), [pair("X", "pad:west")]);
        let up = [
            pair("D-pad up", "pad:dpad_up"),
            pair("Left stick", "pad:left_y"),
        ];
        assert_eq!(named(&input, "menu_up"), up);
        // Nor is a mouse that says where it has been all the time.
        input.event(&mouse(10, 10));
        input.event(&mouse(10, 10));
        assert_eq!(input.device(), Device::Gamepad);
        input.event(&mouse(11, 10));
        assert_eq!(input.device(), Device::Keyboard);
        assert_eq!(input.controls("jmup", Device::Keyboard), None);
    }

    #[test]
    fn names_follow_the_gamepad_that_is_used() {
        let mut input = Input::new(InputMap::default());
        let connect = |gamepad, model: GamepadModel| DesktopEvent::GamepadConnected {
            gamepad,
            kind: model.into(),
        };
        let press = |gamepad, down| DesktopEvent::GamepadButton {
            gamepad,
            button: GamepadButton::South,
            down,
            t0_us: 0,
        };
        let jump = |input: &Input| -> String {
            let list = input.controls("jump", Device::Gamepad).unwrap();
            assert_eq!(list[0].control, "pad:south");
            list[0].label.clone()
        };
        let brand = |input: &Input| input.gamepad().map(|kind| kind.brand().as_str());
        assert_eq!((brand(&input), jump(&input)), (None, "A".to_owned()));

        // The last one that came, until another one is used.
        input.event(&connect(3, GamepadModel::PlayStation5));
        input.event(&connect(4, GamepadModel::Switch));
        assert_eq!(input.device(), Device::Keyboard);
        assert_eq!(
            (brand(&input), jump(&input)),
            (Some("nintendo"), "B".to_owned())
        );
        step(&mut input, &[press(3, true)]);
        assert_eq!(
            (brand(&input), jump(&input)),
            (Some("playstation"), "Cross".to_owned())
        );
        assert_eq!(now(&input, "jump"), 1.0);

        // It goes while the button is down.
        step(&mut input, &[DesktopEvent::GamepadRemoved { gamepad: 3 }]);
        assert_eq!(now(&input, "jump"), 0.0);
        assert_eq!(
            (input.device(), jump(&input)),
            (Device::Gamepad, "B".to_owned())
        );
        input.event(&DesktopEvent::GamepadRemoved { gamepad: 4 });
        assert_eq!((input.device(), brand(&input)), (Device::Keyboard, None));

        input.event(&connect(5, GamepadModel::Other));
        assert_eq!(
            (brand(&input), jump(&input)),
            (Some("other"), "Bottom button".to_owned())
        );
        // One that the window never spoke of.
        step(&mut input, &[press(9, true)]);
        assert_eq!(
            (brand(&input), jump(&input)),
            (Some("xbox"), "A".to_owned())
        );
    }

    #[test]
    fn mistakes_in_a_file_are_named_and_change_nothing() {
        for (text, part) in [
            ("jump = [\"j\"]\n", "jump"),
            ("[action]\n", "action"),
            ("", "[actions]"),
            (
                "[actions]\nmove_x = [\"d\"]\njump = [\"spcae\"]\n",
                "line 3: `jump`: there is no control `spcae`",
            ),
            ("[actions]\njump = \"space\"\n", "expected a list"),
            ("[actions]\njump = [1]\n", "in quotes"),
            ("[actions]\nJump = []\n", "small letters"),
        ] {
            let mut map = InputMap::default();
            let error = map.apply(text).unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
            assert_eq!(map, InputMap::default());
        }
    }

    #[test]
    fn the_document_lists_every_control() {
        let document = include_str!("../../docs/WORLD.md");
        let input = document.split("\n## Input\n").nth(1).unwrap();
        let input = input.split("\n## ").next().unwrap();
        let of = |start: &str, names: Vec<&str>| -> Vec<String> {
            names
                .iter()
                .map(|name| format!("`{start}{name}`"))
                .collect()
        };
        let mut names = of("", KEYS.iter().map(|(name, _)| *name).collect());
        names.extend(of("pad:", PAD_BUTTONS.iter().map(|b| b.0).collect()));
        names.extend(of("pad:", PAD_AXES.iter().map(|a| a.0).collect()));
        names.extend(of("mouse:", MOUSE.iter().map(|m| m.0).collect()));
        for name in names {
            assert!(input.contains(&name), "{name} is not in WORLD.md");
        }
    }
}
