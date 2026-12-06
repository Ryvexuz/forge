use crate::midi::MidiNote;
use crate::processor::DspError;
use core::fmt::Write as _;

/// Track definition inside a serialized session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionTrack {
    pub id: u32,
    pub name: String,
    pub gain: f32,
    pub pan: f32,
}

/// Bus definition inside a serialized session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBus {
    pub id: u32,
    pub name: String,
}

/// Supported effect parameter blocks in `format=1`.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEffectKind {
    Gain { gain: f32 },
    Delay { samples: usize },
    Biquad { cutoff: f32, q: f32 },
}

/// Effect attachment record inside a serialized session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEffect {
    pub track: u32,
    pub kind: SessionEffectKind,
}

/// Automation point record inside a serialized session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionAutomation {
    pub track: u32,
    pub param: String,
    pub sample: u64,
    pub value: f32,
}

/// Complete offline session document (`format=1`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub tracks: Vec<SessionTrack>,
    pub buses: Vec<SessionBus>,
    pub effects: Vec<SessionEffect>,
    pub automation: Vec<SessionAutomation>,
    pub notes: Vec<MidiNote>,
}

fn validate_ident(s: &str, field: &str, line: usize) -> Result<(), DspError> {
    if s.is_empty() {
        return Err(DspError::FormatError {
            line,
            reason: format!("{field} cannot be empty"),
        });
    }
    if s.chars().any(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
        return Err(DspError::FormatError {
            line,
            reason: format!("{field} cannot contain whitespace or line breaks"),
        });
    }
    Ok(())
}

fn parse_kv_f32(token: &str, expected_key: &str, line: usize) -> Result<f32, DspError> {
    let Some((k, v)) = token.split_once('=') else {
        return Err(DspError::FormatError {
            line,
            reason: format!("expected '{expected_key}=<float>', got '{token}'"),
        });
    };
    if k != expected_key {
        return Err(DspError::FormatError {
            line,
            reason: format!("expected key '{expected_key}', got '{k}'"),
        });
    }
    let val: f32 = v.parse().map_err(|_| DspError::FormatError {
        line,
        reason: format!("invalid float for '{expected_key}': '{v}'"),
    })?;
    if !val.is_finite() {
        return Err(DspError::FormatError {
            line,
            reason: format!("non-finite float for '{expected_key}': '{v}'"),
        });
    }
    Ok(val)
}

fn parse_kv_usize(token: &str, expected_key: &str, line: usize) -> Result<usize, DspError> {
    let Some((k, v)) = token.split_once('=') else {
        return Err(DspError::FormatError {
            line,
            reason: format!("expected '{expected_key}=<uint>', got '{token}'"),
        });
    };
    if k != expected_key {
        return Err(DspError::FormatError {
            line,
            reason: format!("expected key '{expected_key}', got '{k}'"),
        });
    }
    v.parse::<usize>().map_err(|_| DspError::FormatError {
        line,
        reason: format!("invalid unsigned integer for '{expected_key}': '{v}'"),
    })
}

impl Session {
    pub const FORMAT_VERSION: u32 = 1;

    /// Parses a `format=1` LF-delimited text session.
    pub fn parse(text: &str) -> Result<Self, DspError> {
        if text.contains('\r') {
            return Err(DspError::FormatError {
                line: 1,
                reason: "carriage return '\\r' is not permitted; use LF '\\n'".into(),
            });
        }
        let body = text.strip_suffix('\n').unwrap_or(text);
        if body.is_empty() {
            return Err(DspError::FormatError {
                line: 1,
                reason: "empty session text; expected 'format=1'".into(),
            });
        }

        let mut lines = body.split('\n').enumerate();
        let (_, first) = lines.next().ok_or_else(|| DspError::FormatError {
            line: 1,
            reason: "missing format header".into(),
        })?;
        let Some(ver_str) = first.strip_prefix("format=") else {
            return Err(DspError::FormatError {
                line: 1,
                reason: format!("expected 'format=1' header, got '{first}'"),
            });
        };
        let version: u32 = ver_str.parse().map_err(|_| DspError::FormatError {
            line: 1,
            reason: format!("invalid format version '{ver_str}'"),
        })?;
        if version != Self::FORMAT_VERSION {
            return Err(DspError::UnsupportedFormatVersion(version));
        }

        let mut session = Self::default();
        for (idx, line) in lines {
            let line_no = idx + 1;
            if line.is_empty() {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "unexpected empty line".into(),
                });
            }
            if line.contains('\t') {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "tab characters are not permitted".into(),
                });
            }
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.iter().any(|p| p.is_empty()) {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "extra or consecutive spaces are not permitted".into(),
                });
            }
            match parts[0] {
                "track" => {
                    if parts.len() != 5 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "track requires 5 fields: track <id> <name> gain=<f> pan=<f>".into(),
                        });
                    }
                    let id = parts[1].parse::<u32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid track id '{}'", parts[1]),
                    })?;
                    validate_ident(parts[2], "track name", line_no)?;
                    let gain = parse_kv_f32(parts[3], "gain", line_no)?;
                    let pan = parse_kv_f32(parts[4], "pan", line_no)?;
                    if !(-1.0..=1.0).contains(&pan) {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: format!("track pan {pan} out of [-1.0, 1.0]"),
                        });
                    }
                    session.tracks.push(SessionTrack {
                        id,
                        name: parts[2].to_string(),
                        gain,
                        pan,
                    });
                }
                "bus" => {
                    if parts.len() != 3 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "bus requires 3 fields: bus <id> <name>".into(),
                        });
                    }
                    let id = parts[1].parse::<u32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid bus id '{}'", parts[1]),
                    })?;
                    validate_ident(parts[2], "bus name", line_no)?;
                    session.buses.push(SessionBus {
                        id,
                        name: parts[2].to_string(),
                    });
                }
                "effect" => {
                    if parts.len() < 4 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "effect requires at least 4 fields".into(),
                        });
                    }
                    let track = parts[1].parse::<u32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid effect track id '{}'", parts[1]),
                    })?;
                    let kind = match parts[2] {
                        "gain" => {
                            if parts.len() != 4 {
                                return Err(DspError::FormatError {
                                    line: line_no,
                                    reason: "effect gain requires: effect <track> gain gain=<f>"
                                        .into(),
                                });
                            }
                            let gain = parse_kv_f32(parts[3], "gain", line_no)?;
                            SessionEffectKind::Gain { gain }
                        }
                        "delay" => {
                            if parts.len() != 4 {
                                return Err(DspError::FormatError {
                                    line: line_no,
                                    reason:
                                        "effect delay requires: effect <track> delay samples=<u32>"
                                            .into(),
                                });
                            }
                            let samples = parse_kv_usize(parts[3], "samples", line_no)?;
                            SessionEffectKind::Delay { samples }
                        }
                        "biquad" => {
                            if parts.len() != 5 {
                                return Err(DspError::FormatError {
                                    line: line_no,
                                    reason: "effect biquad requires: effect <track> biquad cutoff=<f> q=<f>".into(),
                                });
                            }
                            let cutoff = parse_kv_f32(parts[3], "cutoff", line_no)?;
                            let q = parse_kv_f32(parts[4], "q", line_no)?;
                            if cutoff <= 0.0 || q <= 0.0 {
                                return Err(DspError::FormatError {
                                    line: line_no,
                                    reason: "biquad cutoff and q must be > 0".into(),
                                });
                            }
                            SessionEffectKind::Biquad { cutoff, q }
                        }
                        other => {
                            return Err(DspError::FormatError {
                                line: line_no,
                                reason: format!("unknown effect kind '{other}'"),
                            });
                        }
                    };
                    session.effects.push(SessionEffect { track, kind });
                }
                "auto" => {
                    if parts.len() != 5 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "auto requires 5 fields: auto <track> <param> <sample> <value>"
                                .into(),
                        });
                    }
                    let track = parts[1].parse::<u32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid auto track id '{}'", parts[1]),
                    })?;
                    validate_ident(parts[2], "auto param", line_no)?;
                    let sample = parts[3].parse::<u64>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid auto sample '{}'", parts[3]),
                    })?;
                    let value = parts[4].parse::<f32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid auto value '{}'", parts[4]),
                    })?;
                    if !value.is_finite() {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "auto value must be finite".into(),
                        });
                    }
                    session.automation.push(SessionAutomation {
                        track,
                        param: parts[2].to_string(),
                        sample,
                        value,
                    });
                }
                "note" => {
                    if parts.len() != 6 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason:
                                "note requires 6 fields: note <track> <tick> <length> <key> <velocity>"
                                    .into(),
                        });
                    }
                    let track = parts[1].parse::<u32>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid note track id '{}'", parts[1]),
                    })?;
                    let tick = parts[2].parse::<u64>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid note tick '{}'", parts[2]),
                    })?;
                    let length = parts[3].parse::<u64>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid note length '{}'", parts[3]),
                    })?;
                    let key = parts[4].parse::<u8>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid note key '{}'", parts[4]),
                    })?;
                    let velocity = parts[5].parse::<u8>().map_err(|_| DspError::FormatError {
                        line: line_no,
                        reason: format!("invalid note velocity '{}'", parts[5]),
                    })?;
                    if key > 127 || velocity > 127 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "MIDI key and velocity must be <= 127".into(),
                        });
                    }
                    session.notes.push(MidiNote {
                        track,
                        tick,
                        length,
                        key,
                        velocity,
                    });
                }
                other => {
                    return Err(DspError::FormatError {
                        line: line_no,
                        reason: format!("unknown record keyword '{other}'"),
                    });
                }
            }
        }
        Ok(session)
    }

    /// Serializes the session to canonical `format=1` LF-delimited text.
    pub fn serialize(&self) -> Result<String, DspError> {
        let mut out = String::from("format=1\n");
        let mut line_no = 1usize;

        for t in &self.tracks {
            line_no += 1;
            validate_ident(&t.name, "track name", line_no)?;
            if !t.gain.is_finite() || !t.pan.is_finite() || !(-1.0..=1.0).contains(&t.pan) {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "invalid track gain or pan".into(),
                });
            }
            let _ = writeln!(
                out,
                "track {} {} gain={:.6} pan={:.6}",
                t.id, t.name, t.gain, t.pan
            );
        }

        for b in &self.buses {
            line_no += 1;
            validate_ident(&b.name, "bus name", line_no)?;
            let _ = writeln!(out, "bus {} {}", b.id, b.name);
        }

        for e in &self.effects {
            line_no += 1;
            match e.kind {
                SessionEffectKind::Gain { gain } => {
                    if !gain.is_finite() {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "non-finite gain effect".into(),
                        });
                    }
                    let _ = writeln!(out, "effect {} gain gain={:.6}", e.track, gain);
                }
                SessionEffectKind::Delay { samples } => {
                    let _ = writeln!(out, "effect {} delay samples={samples}", e.track);
                }
                SessionEffectKind::Biquad { cutoff, q } => {
                    if !cutoff.is_finite() || !q.is_finite() || cutoff <= 0.0 || q <= 0.0 {
                        return Err(DspError::FormatError {
                            line: line_no,
                            reason: "invalid biquad effect parameters".into(),
                        });
                    }
                    let _ = writeln!(
                        out,
                        "effect {} biquad cutoff={:.6} q={:.6}",
                        e.track, cutoff, q
                    );
                }
            }
        }

        for a in &self.automation {
            line_no += 1;
            validate_ident(&a.param, "auto param", line_no)?;
            if !a.value.is_finite() {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "non-finite automation value".into(),
                });
            }
            let _ = writeln!(
                out,
                "auto {} {} {} {:.6}",
                a.track, a.param, a.sample, a.value
            );
        }

        for n in &self.notes {
            line_no += 1;
            if n.key > 127 || n.velocity > 127 {
                return Err(DspError::FormatError {
                    line: line_no,
                    reason: "MIDI key and velocity must be <= 127".into(),
                });
            }
            let _ = writeln!(
                out,
                "note {} {} {} {} {}",
                n.track, n.tick, n.length, n.key, n.velocity
            );
        }

        Ok(out)
    }
}
