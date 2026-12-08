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

#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Key { code: u32, down: bool },
    MouseMove { x: i32, y: i32 },
    MouseButton { button: MouseButton, down: bool, x: i32, y: i32 },
    Pen { x: i32, y: i32, pressure: f32, tilt_x: i16, tilt_y: i16, rotation: u16 },
    Resize { width: u32, height: u32 },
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
                out.push_str(&format!("log,{wid},{t0},{t1},key,{code},{}\n", if *down { 1 } else { 0 }));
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
            EventKind::Pen { x, y, pressure, tilt_x, tilt_y, rotation } => {
                out.push_str(&format!(
                    "log,{wid},{t0},{t1},pen,{x},{y},{},{tilt_x},{tilt_y},{rotation}\n",
                    pressure.to_bits()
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
    let rest = text.strip_prefix(WININPUT_HEADER).ok_or(EventLogError::InvalidHeader)?;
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
                let code = parts[5].parse::<u32>().map_err(|_| EventLogError::MalformedLine {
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
                        })
                    }
                };
                EventKind::Key { code, down }
            }
            "move" if parts.len() == 7 => {
                let x = parts[5].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid move x".into(),
                })?;
                let y = parts[6].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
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
                        })
                    }
                };
                let down = match parts[6] {
                    "0" => false,
                    "1" => true,
                    _ => {
                        return Err(EventLogError::MalformedLine {
                            line: lineno,
                            reason: "invalid btn down flag".into(),
                        })
                    }
                };
                let x = parts[7].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid btn x".into(),
                })?;
                let y = parts[8].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid btn y".into(),
                })?;
                EventKind::MouseButton { button, down, x, y }
            }
            "pen" if parts.len() == 11 => {
                let x = parts[5].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid pen x".into(),
                })?;
                let y = parts[6].parse::<i32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid pen y".into(),
                })?;
                let bits = parts[7].parse::<u32>().map_err(|_| EventLogError::MalformedLine {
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
                let tilt_x = parts[8].parse::<i16>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid tilt_x".into(),
                })?;
                let tilt_y = parts[9].parse::<i16>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid tilt_y".into(),
                })?;
                let rotation = parts[10].parse::<u16>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid rotation".into(),
                })?;
                if !(-90..=90).contains(&tilt_x) || !(-90..=90).contains(&tilt_y) || rotation > 359 {
                    return Err(EventLogError::MalformedLine {
                        line: lineno,
                        reason: "pen tilt/rotation out of range".into(),
                    });
                }
                EventKind::Pen { x, y, pressure, tilt_x, tilt_y, rotation }
            }
            "resize" if parts.len() == 7 => {
                let width = parts[5].parse::<u32>().map_err(|_| EventLogError::MalformedLine {
                    line: lineno,
                    reason: "invalid width".into(),
                })?;
                let height = parts[6].parse::<u32>().map_err(|_| EventLogError::MalformedLine {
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
                })
            }
        };

        events.push(InputEvent { window, t0_us, t1_us, kind });
    }
    Ok(events)
}
