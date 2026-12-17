//! Versioned `InputEvent` model and `wininput 1` text log codec.

use core::fmt;

pub const WININPUT_HEADER: &str = "wininput 1\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GamepadAxis {
    LeftX,
    LeftY,
    RightX,
    RightY,
    LeftTrigger,
    RightTrigger,
}

impl GamepadAxis {
    #[inline]
    pub const fn is_trigger(self) -> bool {
        matches!(self, Self::LeftTrigger | Self::RightTrigger)
    }

    #[inline]
    pub fn normalize(self, raw: i16) -> f32 {
        normalize_gamepad_axis(self, raw)
    }

    const fn log_tag(self) -> &'static str {
        match self {
            Self::LeftX => "lx",
            Self::LeftY => "ly",
            Self::RightX => "rx",
            Self::RightY => "ry",
            Self::LeftTrigger => "lt",
            Self::RightTrigger => "rt",
        }
    }

    fn from_log_tag(tag: &str) -> Option<Self> {
        match tag {
            "lx" => Some(Self::LeftX),
            "ly" => Some(Self::LeftY),
            "rx" => Some(Self::RightX),
            "ry" => Some(Self::RightY),
            "lt" => Some(Self::LeftTrigger),
            "rt" => Some(Self::RightTrigger),
            _ => None,
        }
    }
}

/// Normalize a signed 16-bit gamepad thumbstick axis (`i16::MIN..=i16::MAX`) to `[-1.0, 1.0]`.
#[inline]
pub fn normalize_gamepad_stick(raw: i16) -> f32 {
    if raw < 0 {
        (f32::from(raw) / 32768.0).clamp(-1.0, 1.0)
    } else {
        (f32::from(raw) / 32767.0).clamp(-1.0, 1.0)
    }
}

/// Normalize a signed 16-bit gamepad trigger axis (`0..=i16::MAX`) to `[0.0, 1.0]`.
/// Negative raw values are clamped to `0.0`.
#[inline]
pub fn normalize_gamepad_trigger(raw: i16) -> f32 {
    if raw <= 0 {
        0.0
    } else {
        (f32::from(raw) / 32767.0).clamp(0.0, 1.0)
    }
}

/// Normalize a raw 16-bit gamepad axis value according to whether `axis` is a stick (`[-1.0, 1.0]`)
/// or trigger (`[0.0, 1.0]`).
#[inline]
pub fn normalize_gamepad_axis(axis: GamepadAxis, raw: i16) -> f32 {
    if axis.is_trigger() {
        normalize_gamepad_trigger(raw)
    } else {
        normalize_gamepad_stick(raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GamepadButton {
    South,
    East,
    West,
    North,
    Back,
    Guide,
    Start,
    LeftStick,
    RightStick,
    LeftShoulder,
    RightShoulder,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

impl GamepadButton {
    const fn log_tag(self) -> &'static str {
        match self {
            Self::South => "south",
            Self::East => "east",
            Self::West => "west",
            Self::North => "north",
            Self::Back => "back",
            Self::Guide => "guide",
            Self::Start => "start",
            Self::LeftStick => "ls",
            Self::RightStick => "rs",
            Self::LeftShoulder => "lb",
            Self::RightShoulder => "rb",
            Self::DPadUp => "du",
            Self::DPadDown => "dd",
            Self::DPadLeft => "dl",
            Self::DPadRight => "dr",
        }
    }

    fn from_log_tag(tag: &str) -> Option<Self> {
        match tag {
            "south" => Some(Self::South),
            "east" => Some(Self::East),
            "west" => Some(Self::West),
            "north" => Some(Self::North),
            "back" => Some(Self::Back),
            "guide" => Some(Self::Guide),
            "start" => Some(Self::Start),
            "ls" => Some(Self::LeftStick),
            "rs" => Some(Self::RightStick),
            "lb" => Some(Self::LeftShoulder),
            "rb" => Some(Self::RightShoulder),
            "du" => Some(Self::DPadUp),
            "dd" => Some(Self::DPadDown),
            "dl" => Some(Self::DPadLeft),
            "dr" => Some(Self::DPadRight),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Key {
        code: u32,
        down: bool,
    },
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
        x: i32,
        y: i32,
    },
    Pen {
        x: i32,
        y: i32,
        pressure: f32,
        tilt_x: i16,
        tilt_y: i16,
        rotation: u16,
    },
    GamepadAxis {
        gamepad: u32,
        axis: GamepadAxis,
        value: i16,
    },
    GamepadButton {
        gamepad: u32,
        button: GamepadButton,
        down: bool,
    },
    Resize {
        width: u32,
        height: u32,
    },
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputEvent {
    pub window: WindowId,
    pub t0_us: u64,
    pub t1_us: u64,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventLogError {
    InvalidHeader,
    MalformedLine { line: usize, reason: String },
}

impl fmt::Display for EventLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader => write!(f, "missing or invalid 'wininput 1' header"),
            Self::MalformedLine { line, reason } => write!(f, "line {line}: {reason}"),
        }
    }
}

impl std::error::Error for EventLogError {}

pub fn encode_log(events: &[InputEvent]) -> String {
    let mut out = String::from(WININPUT_HEADER);
    for ev in events {
        let wid = ev.window.0;
        let t0 = ev.t0_us;
        let t1 = ev.t1_us;
        match &ev.kind {
            EventKind::Key { code, down } => {
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},key,{code},{}\n",
                    if *down { 1 } else { 0 }
                ));
            }
            EventKind::MouseMove { x, y } => {
                out.push_str(&format!("log,{wid},{t0},{t1},move,{x},{y}\n"));
            }
            EventKind::MouseButton { button, down, x, y } => {
                let b = match button {
                    MouseButton::Left => "L",
                    MouseButton::Right => "R",
                    MouseButton::Middle => "M",
                };
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},btn,{b},{},{x},{y}\n",
                    if *down { 1 } else { 0 }
                ));
            }
            EventKind::Pen {
                x,
                y,
                pressure,
                tilt_x,
                tilt_y,
                rotation,
            } => {
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},pen,{x},{y},{},{tilt_x},{tilt_y},{rotation}\n",
                    pressure.to_bits()
                ));
            }
            EventKind::GamepadAxis {
                gamepad,
                axis,
                value,
            } => {
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},gaxis,{gamepad},{},{value}\n",
                    axis.log_tag()
                ));
            }
            EventKind::GamepadButton {
                gamepad,
                button,
                down,
            } => {
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},gbtn,{gamepad},{},{}\n",
                    button.log_tag(),
                    if *down { 1 } else { 0 }
                ));
            }
            EventKind::Resize { width, height } => {
                out.push_str(&format!("log,{wid},{t0},{t1},resize,{width},{height}\n"));
            }
            EventKind::Close => {
                out.push_str(&format!("log,{wid},{t0},{t1},close\n"));
            }
        }
    }
    out
}

pub fn decode_log(text: &str) -> Result<Vec<InputEvent>, EventLogError> {
    let rest = text
        .strip_prefix(WININPUT_HEADER)
        .ok_or(EventLogError::InvalidHeader)?;
    let mut events = Vec::new();
    for (idx, line) in rest.lines().enumerate() {
        let lineno = idx + 2;
        if line.is_empty() {
            return Err(EventLogError::MalformedLine {
                line: lineno,
                reason: "empty row".into(),
            });
        }
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() < 5 || parts[0] != "log" {
            return Err(EventLogError::MalformedLine {
                line: lineno,
                reason: "expected 'log,<wid>,<t0>,<t1>,<kind>,...'".into(),
            });
        }
        let parse_u64 = |s: &str, what: &str| -> Result<u64, EventLogError> {
            s.parse::<u64>().map_err(|_| EventLogError::MalformedLine {
                line: lineno,
                reason: format!("invalid {what}"),
            })
        };
        let window = WindowId(parse_u64(parts[1], "window id")?);
        let t0_us = parse_u64(parts[2], "t0_us")?;
        let t1_us = parse_u64(parts[3], "t1_us")?;
        if t1_us < t0_us {
            return Err(EventLogError::MalformedLine {
                line: lineno,
                reason: "t1_us < t0_us".into(),
            });
        }

        let kind = match parts[4] {
            "key" if parts.len() == 7 => {
                let code = parts[5]
                    .parse::<u32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid key code".into(),
                    })?;
                let down = match parts[6] {
                    "0" => false,
                    "1" => true,
                    _ => {
                        return Err(EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid key down flag".into(),
                        });
                    }
                };
                EventKind::Key { code, down }
            }
            "move" if parts.len() == 7 => {
                let x = parts[5]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid move x".into(),
                    })?;
                let y = parts[6]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid move y".into(),
                    })?;
                EventKind::MouseMove { x, y }
            }
            "btn" if parts.len() == 9 => {
                let button = match parts[5] {
                    "L" => MouseButton::Left,
                    "R" => MouseButton::Right,
                    "M" => MouseButton::Middle,
                    _ => {
                        return Err(EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid mouse button".into(),
                        });
                    }
                };
                let down = match parts[6] {
                    "0" => false,
                    "1" => true,
                    _ => {
                        return Err(EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid btn down flag".into(),
                        });
                    }
                };
                let x = parts[7]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid btn x".into(),
                    })?;
                let y = parts[8]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid btn y".into(),
                    })?;
                EventKind::MouseButton { button, down, x, y }
            }
            "pen" if parts.len() == 11 => {
                let x = parts[5]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid pen x".into(),
                    })?;
                let y = parts[6]
                    .parse::<i32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid pen y".into(),
                    })?;
                let bits = parts[7]
                    .parse::<u32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid pressure bits".into(),
                    })?;
                let pressure = f32::from_bits(bits);
                if !pressure.is_finite() || !(0.0..=1.0).contains(&pressure) {
                    return Err(EventLogError::MalformedLine {
                        line: lineno,
                        reason: "pressure out of range".into(),
                    });
                }
                let tilt_x = parts[8]
                    .parse::<i16>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid tilt_x".into(),
                    })?;
                let tilt_y = parts[9]
                    .parse::<i16>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid tilt_y".into(),
                    })?;
                let rotation =
                    parts[10]
                        .parse::<u16>()
                        .map_err(|_| EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid rotation".into(),
                        })?;
                if !(-90..=90).contains(&tilt_x) || !(-90..=90).contains(&tilt_y) || rotation > 359
                {
                    return Err(EventLogError::MalformedLine {
                        line: lineno,
                        reason: "pen tilt/rotation out of range".into(),
                    });
                }
                EventKind::Pen {
                    x,
                    y,
                    pressure,
                    tilt_x,
                    tilt_y,
                    rotation,
                }
            }
            "gaxis" if parts.len() == 8 => {
                let gamepad =
                    parts[5]
                        .parse::<u32>()
                        .map_err(|_| EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid gamepad id".into(),
                        })?;
                let axis = GamepadAxis::from_log_tag(parts[6]).ok_or_else(|| {
                    EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid gamepad axis".into(),
                    }
                })?;
                let value = parts[7]
                    .parse::<i16>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid gamepad axis value".into(),
                    })?;
                EventKind::GamepadAxis {
                    gamepad,
                    axis,
                    value,
                }
            }
            "gbtn" if parts.len() == 8 => {
                let gamepad =
                    parts[5]
                        .parse::<u32>()
                        .map_err(|_| EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid gamepad id".into(),
                        })?;
                let button = GamepadButton::from_log_tag(parts[6]).ok_or_else(|| {
                    EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid gamepad button".into(),
                    }
                })?;
                let down = match parts[7] {
                    "0" => false,
                    "1" => true,
                    _ => {
                        return Err(EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid gamepad button down flag".into(),
                        });
                    }
                };
                EventKind::GamepadButton {
                    gamepad,
                    button,
                    down,
                }
            }
            "resize" if parts.len() == 7 => {
                let width = parts[5]
                    .parse::<u32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid width".into(),
                    })?;
                let height = parts[6]
                    .parse::<u32>()
                    .map_err(|_| EventLogError::MalformedLine {
                        line: lineno,
                        reason: "invalid height".into(),
                    })?;
                EventKind::Resize { width, height }
            }
            "close" if parts.len() == 5 => EventKind::Close,
            _ => {
                return Err(EventLogError::MalformedLine {
                    line: lineno,
                    reason: "unknown kind or wrong field count".into(),
                });
            }
        };

        events.push(InputEvent {
            window,
            t0_us,
            t1_us,
            kind,
        });
    }
    Ok(events)
}
