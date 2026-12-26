//! Data-driven sound events, versioned text parser/writer, asset requirements, and live
//! hot-swappable [`EventBank`] / [`EventSystem`].
//!
//! All parsing, container selection, curve evaluation, and bank hot-swapping execute on the
//! game/control thread; the real-time audio callback only consumes lock-free [`crate::Command`]
//! values with zero heap allocations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use crate::concurrency::{ConcurrencyGroupConfig, ConcurrencyGroupId, ConcurrencyRule};
use crate::cue::DeterministicRng;
use crate::decode::SoundData;
use crate::effects::{BusId, db_to_linear};
use crate::engine::AudioEngine;
use crate::error::AudioError;
use crate::limits::AudioLimits;
use crate::resampler::LoopRegion;
use crate::spatial::{DistanceModel, MAX_CURVE_POINTS, SoundCone, Source3D};
use crate::voice::{PlayParams, VirtualizeMode, VoiceId, VoicePriority};

/// Supported text format version for [`EventBank`].
pub const EVENT_FORMAT_VERSION: u32 = 1;

/// Hard parser safety limits for untrusted event bank text files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventParseLimits {
    pub max_bytes: usize,
    pub max_lines: usize,
    pub max_events: usize,
    pub max_params: usize,
    pub max_concurrency_groups: usize,
    pub max_depth: usize,
    pub max_children_per_container: usize,
    pub max_curve_points: usize,
    pub max_bindings_per_event: usize,
}

impl Default for EventParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 1_048_576,
            max_lines: 16_384,
            max_events: 1_024,
            max_params: 256,
            max_concurrency_groups: crate::concurrency::MAX_CONCURRENCY_GROUPS,
            max_depth: 8,
            max_children_per_container: 64,
            max_curve_points: MAX_CURVE_POINTS,
            max_bindings_per_event: 32,
        }
    }
}

/// Structured parse error carrying the exact 1-based line number where parsing failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventParseError {
    pub line: usize,
    pub message: String,
}

impl EventParseError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for EventParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "event bank parse error at line {}: {}",
            self.line, self.message
        )
    }
}

impl std::error::Error for EventParseError {}

/// Named numeric parameter definition declared in an [`EventBank`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    pub name: String,
    pub default: f32,
    pub min: f32,
    pub max: f32,
}

impl ParamDef {
    #[must_use]
    pub fn clamp(&self, value: f32) -> f32 {
        if value.is_finite() {
            value.clamp(self.min, self.max)
        } else {
            self.default
        }
    }
}

/// Piecewise-linear parameter mapping curve `(input_value, output_value)` sorted ascending by `x`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamCurve {
    pub points: Vec<(f32, f32)>,
}

impl ParamCurve {
    /// Evaluates the curve at `x`, clamping outside the first/last control point.
    #[must_use]
    pub fn evaluate(&self, x: f32) -> f32 {
        if self.points.is_empty() {
            return 0.0;
        }
        if !x.is_finite() || x <= self.points[0].0 {
            return self.points[0].1;
        }
        for w in self.points.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            if x <= x1 {
                let span = x1 - x0;
                let t = if span > 1e-7 { (x - x0) / span } else { 0.0 };
                return y0 + (y1 - y0) * t;
            }
        }
        self.points[self.points.len() - 1].1
    }
}

/// Target voice or layer property driven by a named parameter curve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamTarget {
    /// Additive gain offset in dB.
    VolumeDb,
    /// Additive pitch offset in semitones.
    PitchSt,
    /// Per-voice low-pass cutoff frequency in Hz.
    LowPassHz,
    /// Linear gain multiplier (`0.0..=2.0`) for a named layer inside a `Layered` container.
    LayerBlend(String),
}

/// Binds one named parameter through a [`ParamCurve`] to a [`ParamTarget`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParamBinding {
    pub param: String,
    pub target: ParamTarget,
    pub curve: ParamCurve,
}

/// Named concurrency group declaration inside an [`EventBank`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedConcurrencyGroup {
    pub name: String,
    pub max_instances: u16,
    pub rule: ConcurrencyRule,
}

/// Single audio asset reference inside a container tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipRef {
    pub path: String,
    pub weight: f32,
    pub gain_db: f32,
    pub pitch_st: f32,
    pub stream: bool,
}

/// One named layer inside [`ContainerNode::Layered`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayerNode {
    pub name: String,
    pub gain_db: f32,
    pub child: ContainerNode,
}

/// Composable playback container tree inside an [`EventDef`].
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerNode {
    Clip(ClipRef),
    Random {
        avoid_repeat: bool,
        children: Vec<ContainerNode>,
    },
    Sequence {
        children: Vec<ContainerNode>,
    },
    Layered {
        layers: Vec<LayerNode>,
    },
    Switch {
        state_name: String,
        cases: BTreeMap<String, ContainerNode>,
        default: Option<Box<ContainerNode>>,
    },
}

/// Complete immutable definition of one named sound event.
#[derive(Debug, Clone, PartialEq)]
pub struct EventDef {
    pub name: String,
    pub bus_name: String,
    pub priority: u8,
    pub concurrency_group: Option<String>,
    pub virtualize: VirtualizeMode,
    pub volume_db: (f32, f32),
    pub pitch_st: (f32, f32),
    pub delay_ms: (f32, f32),
    pub loop_region: Option<LoopRegion>,
    pub attenuation: Option<DistanceModel>,
    pub cone: Option<SoundCone>,
    pub reverb_send: f32,
    pub bindings: Vec<ParamBinding>,
    pub root: ContainerNode,
}

impl EventDef {
    /// Every file that the event may play, sorted.
    #[must_use]
    pub fn required_paths(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        collect_paths(&self.root, &mut set);
        set
    }
}

/// Asset path and loading mode required by an [`EventBank`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AssetRequirement {
    pub path: String,
    pub stream: bool,
}

/// Parsed, validated, immutable sound event bank that can be serialized back to canonical text
/// and hot-swapped safely while events are playing.
#[derive(Debug, Clone, PartialEq)]
pub struct EventBank {
    pub version: u32,
    pub params: BTreeMap<String, ParamDef>,
    pub concurrency_groups: BTreeMap<String, NamedConcurrencyGroup>,
    pub events: BTreeMap<String, Arc<EventDef>>,
}

impl EventBank {
    /// Parses a versioned event bank text document using [`EventParseLimits::default`].
    pub fn from_text(text: &str) -> Result<Self, EventParseError> {
        Self::from_text_with_limits(text, EventParseLimits::default())
    }

    /// Parses a versioned event bank text document with explicit safety limits.
    pub fn from_text_with_limits(
        text: &str,
        limits: EventParseLimits,
    ) -> Result<Self, EventParseError> {
        if text.len() > limits.max_bytes {
            return Err(EventParseError::new(
                1,
                format!(
                    "input size {} exceeds max_bytes {}",
                    text.len(),
                    limits.max_bytes
                ),
            ));
        }

        let mut lines: Vec<(usize, &str)> = Vec::new();
        for (idx, raw) in text.lines().enumerate() {
            let line_no = idx + 1;
            if line_no > limits.max_lines {
                return Err(EventParseError::new(
                    line_no,
                    format!("line count exceeds max_lines {}", limits.max_lines),
                ));
            }
            let stripped = strip_comment(raw).trim();
            if !stripped.is_empty() {
                lines.push((line_no, stripped));
            }
        }

        let mut parser = Parser {
            lines: &lines,
            pos: 0,
            limits,
        };
        parser.parse_bank()
    }

    /// Serializes this event bank into canonical deterministic text that round-trips cleanly
    /// through [`EventBank::from_text`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "version {}", self.version);

        if !self.params.is_empty() {
            out.push('\n');
            for p in self.params.values() {
                let _ = writeln!(
                    out,
                    "param {} default {} min {} max {}",
                    p.name,
                    fmt_f32(p.default),
                    fmt_f32(p.min),
                    fmt_f32(p.max)
                );
            }
        }

        if !self.concurrency_groups.is_empty() {
            out.push('\n');
            for g in self.concurrency_groups.values() {
                let _ = writeln!(
                    out,
                    "concurrency {} max {} rule {}",
                    g.name,
                    g.max_instances,
                    rule_to_str(g.rule)
                );
            }
        }

        for ev in self.events.values() {
            out.push('\n');
            let _ = writeln!(out, "event {} {{", ev.name);
            let _ = writeln!(out, "  bus {}", ev.bus_name);
            let _ = writeln!(out, "  priority {}", ev.priority);
            if let Some(ref cg) = ev.concurrency_group {
                let _ = writeln!(out, "  concurrency {cg}");
            }
            let _ = writeln!(out, "  virtual {}", virt_to_str(ev.virtualize));
            let _ = writeln!(
                out,
                "  volume_db {}..{}",
                fmt_f32(ev.volume_db.0),
                fmt_f32(ev.volume_db.1)
            );
            let _ = writeln!(
                out,
                "  pitch_st {}..{}",
                fmt_f32(ev.pitch_st.0),
                fmt_f32(ev.pitch_st.1)
            );
            let _ = writeln!(
                out,
                "  delay_ms {}..{}",
                fmt_f32(ev.delay_ms.0),
                fmt_f32(ev.delay_ms.1)
            );
            if let Some(lr) = ev.loop_region {
                let _ = writeln!(out, "  loop {}..{}", lr.start_frame, lr.end_frame);
            }
            if ev.reverb_send != 0.0 {
                let _ = writeln!(out, "  reverb_send {}", fmt_f32(ev.reverb_send));
            }
            if let Some(att) = ev.attenuation {
                match att {
                    DistanceModel::Inverse {
                        ref_distance,
                        max_distance,
                        rolloff,
                    } => {
                        let _ = writeln!(
                            out,
                            "  attenuation inverse ref {} max {} rolloff {}",
                            fmt_f32(ref_distance),
                            fmt_f32(max_distance),
                            fmt_f32(rolloff)
                        );
                    }
                    DistanceModel::Linear {
                        ref_distance,
                        max_distance,
                    } => {
                        let _ = writeln!(
                            out,
                            "  attenuation linear ref {} max {}",
                            fmt_f32(ref_distance),
                            fmt_f32(max_distance)
                        );
                    }
                    DistanceModel::CustomCurve { points, len } => {
                        out.push_str("  attenuation curve ");
                        write_curve(&mut out, &points[..len.min(MAX_CURVE_POINTS)]);
                        out.push('\n');
                    }
                }
            }
            if let Some(cone) = ev.cone {
                let _ = write!(
                    out,
                    "  cone inner {} outer {} outer_gain {}",
                    fmt_f32(cone.inner_angle_rad.to_degrees()),
                    fmt_f32(cone.outer_angle_rad.to_degrees()),
                    fmt_f32(cone.outer_gain)
                );
                if let Some(hz) = cone.outer_lpf_hz {
                    let _ = write!(out, " outer_lpf {}", fmt_f32(hz));
                }
                out.push('\n');
            }
            for b in &ev.bindings {
                let _ = write!(out, "  mod {} -> ", b.param);
                match &b.target {
                    ParamTarget::VolumeDb => out.push_str("volume_db "),
                    ParamTarget::PitchSt => out.push_str("pitch_st "),
                    ParamTarget::LowPassHz => out.push_str("lpf_hz "),
                    ParamTarget::LayerBlend(layer) => {
                        let _ = write!(out, "layer_blend {} ", quote_str(layer));
                    }
                }
                write_curve(&mut out, &b.curve.points);
                out.push('\n');
            }
            write_container(&mut out, &ev.root, 2);
            out.push_str("}\n");
        }

        out
    }

    /// Returns all unique sorted file paths referenced by events in this bank.
    #[must_use]
    pub fn required_paths(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for ev in self.events.values() {
            collect_paths(&ev.root, &mut set);
        }
        set.into_iter().collect()
    }

    /// Returns all unique sorted asset requirements (`path` + whether streamed from disk).
    #[must_use]
    pub fn required_assets(&self) -> Vec<AssetRequirement> {
        let mut set = BTreeSet::new();
        for ev in self.events.values() {
            collect_reqs(&ev.root, &mut set);
        }
        set.into_iter().collect()
    }
}

fn collect_paths(node: &ContainerNode, out: &mut BTreeSet<String>) {
    match node {
        ContainerNode::Clip(c) => {
            out.insert(c.path.clone());
        }
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            for ch in children {
                collect_paths(ch, out);
            }
        }
        ContainerNode::Layered { layers } => {
            for l in layers {
                collect_paths(&l.child, out);
            }
        }
        ContainerNode::Switch { cases, default, .. } => {
            for ch in cases.values() {
                collect_paths(ch, out);
            }
            if let Some(d) = default {
                collect_paths(d, out);
            }
        }
    }
}

fn collect_reqs(node: &ContainerNode, out: &mut BTreeSet<AssetRequirement>) {
    match node {
        ContainerNode::Clip(c) => {
            out.insert(AssetRequirement {
                path: c.path.clone(),
                stream: c.stream,
            });
        }
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            for ch in children {
                collect_reqs(ch, out);
            }
        }
        ContainerNode::Layered { layers } => {
            for l in layers {
                collect_reqs(&l.child, out);
            }
        }
        ContainerNode::Switch { cases, default, .. } => {
            for ch in cases.values() {
                collect_reqs(ch, out);
            }
            if let Some(d) = default {
                collect_reqs(d, out);
            }
        }
    }
}

fn fmt_f32(v: f32) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    format!("{clean}")
}

fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_curve(out: &mut String, pts: &[(f32, f32)]) {
    out.push('(');
    for (i, &(x, y)) in pts.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{}:{}", fmt_f32(x), fmt_f32(y));
    }
    out.push(')');
}

fn write_container(out: &mut String, node: &ContainerNode, indent: usize) {
    let pad = " ".repeat(indent);
    match node {
        ContainerNode::Clip(c) => {
            let _ = write!(
                out,
                "{pad}clip {} weight {} gain_db {} pitch_st {}",
                quote_str(&c.path),
                fmt_f32(c.weight),
                fmt_f32(c.gain_db),
                fmt_f32(c.pitch_st)
            );
            if c.stream {
                out.push_str(" stream");
            }
            out.push('\n');
        }
        ContainerNode::Random {
            avoid_repeat,
            children,
        } => {
            let mode = if *avoid_repeat { "no_repeat" } else { "any" };
            let _ = writeln!(out, "{pad}random {mode} {{");
            for ch in children {
                write_container(out, ch, indent + 2);
            }
            let _ = writeln!(out, "{pad}}}");
        }
        ContainerNode::Sequence { children } => {
            let _ = writeln!(out, "{pad}sequence {{");
            for ch in children {
                write_container(out, ch, indent + 2);
            }
            let _ = writeln!(out, "{pad}}}");
        }
        ContainerNode::Layered { layers } => {
            let _ = writeln!(out, "{pad}layered {{");
            for l in layers {
                let _ = writeln!(
                    out,
                    "{pad}  layer {} gain_db {} {{",
                    quote_str(&l.name),
                    fmt_f32(l.gain_db)
                );
                write_container(out, &l.child, indent + 4);
                let _ = writeln!(out, "{pad}  }}");
            }
            let _ = writeln!(out, "{pad}}}");
        }
        ContainerNode::Switch {
            state_name,
            cases,
            default,
        } => {
            let _ = writeln!(out, "{pad}switch {state_name} {{");
            for (k, ch) in cases {
                let _ = writeln!(out, "{pad}  case {k} {{");
                write_container(out, ch, indent + 4);
                let _ = writeln!(out, "{pad}  }}");
            }
            if let Some(d) = default {
                let _ = writeln!(out, "{pad}  default {{");
                write_container(out, d, indent + 4);
                let _ = writeln!(out, "{pad}  }}");
            }
            let _ = writeln!(out, "{pad}}}");
        }
    }
}

fn rule_to_str(rule: ConcurrencyRule) -> &'static str {
    match rule {
        ConcurrencyRule::RejectNew => "reject_new",
        ConcurrencyRule::StopOldest => "stop_oldest",
        ConcurrencyRule::StopQuietest => "stop_quietest",
        ConcurrencyRule::StopFarthest => "stop_farthest",
        ConcurrencyRule::StopLowestPriority => "stop_lowest_priority",
    }
}

fn parse_rule(s: &str, line: usize) -> Result<ConcurrencyRule, EventParseError> {
    match s {
        "reject_new" => Ok(ConcurrencyRule::RejectNew),
        "stop_oldest" => Ok(ConcurrencyRule::StopOldest),
        "stop_quietest" => Ok(ConcurrencyRule::StopQuietest),
        "stop_farthest" => Ok(ConcurrencyRule::StopFarthest),
        "stop_lowest_priority" => Ok(ConcurrencyRule::StopLowestPriority),
        _ => Err(EventParseError::new(
            line,
            format!("unknown concurrency rule `{s}`"),
        )),
    }
}

fn virt_to_str(mode: VirtualizeMode) -> &'static str {
    match mode {
        VirtualizeMode::Disabled => "disabled",
        VirtualizeMode::PlayWhenSilent => "play_when_silent",
        VirtualizeMode::RestartOnResume => "restart_on_resume",
    }
}

fn parse_virt(s: &str, line: usize) -> Result<VirtualizeMode, EventParseError> {
    match s {
        "disabled" => Ok(VirtualizeMode::Disabled),
        "play_when_silent" => Ok(VirtualizeMode::PlayWhenSilent),
        "restart_on_resume" => Ok(VirtualizeMode::RestartOnResume),
        _ => Err(EventParseError::new(
            line,
            format!("unknown virtual mode `{s}`"),
        )),
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escape = false;
    for (idx, ch) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escape = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn tokenize_line(s: &str, line: usize) -> Result<Vec<String>, EventParseError> {
    let mut tokens = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' {
            i += 1;
            let mut val = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let c = s[i..].chars().next().unwrap();
                i += c.len_utf8();
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    if i >= bytes.len() {
                        return Err(EventParseError::new(line, "unterminated escape in string"));
                    }
                    let esc = s[i..].chars().next().unwrap();
                    i += esc.len_utf8();
                    match esc {
                        '"' => val.push('"'),
                        '\\' => val.push('\\'),
                        other => {
                            return Err(EventParseError::new(
                                line,
                                format!("unsupported escape `\\{other}`"),
                            ));
                        }
                    }
                } else if c == '\0' {
                    return Err(EventParseError::new(line, "NUL byte not allowed in string"));
                } else {
                    val.push(c);
                }
            }
            if !closed {
                return Err(EventParseError::new(line, "unterminated quoted string"));
            }
            tokens.push(format!("\"{val}\""));
        } else if bytes[i] == b'(' {
            // Capture entire curve tuple `(...)` as one token.
            let start = i;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b')' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(EventParseError::new(line, "unterminated curve `(`"));
            }
            tokens.push(s[start..i].to_string());
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tokens.push(s[start..i].to_string());
        }
    }
    Ok(tokens)
}

fn unquote(tok: &str, line: usize) -> Result<String, EventParseError> {
    if tok.len() >= 2 && tok.starts_with('"') && tok.ends_with('"') {
        let inner = &tok[1..tok.len() - 1];
        if inner.is_empty() {
            return Err(EventParseError::new(line, "empty string is not allowed"));
        }
        Ok(inner.to_string())
    } else {
        Err(EventParseError::new(
            line,
            format!("expected quoted string, found `{tok}`"),
        ))
    }
}

fn validate_ident(s: &str, line: usize) -> Result<String, EventParseError> {
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err(EventParseError::new(
            line,
            format!("invalid identifier `{s}`"),
        ));
    }
    Ok(s.to_string())
}

fn parse_f32_finite(tok: &str, line: usize) -> Result<f32, EventParseError> {
    let v: f32 = tok
        .parse()
        .map_err(|_| EventParseError::new(line, format!("expected number, found `{tok}`")))?;
    if !v.is_finite() {
        return Err(EventParseError::new(
            line,
            format!("non-finite number `{tok}`"),
        ));
    }
    Ok(v)
}

fn parse_range_f32(tok: &str, line: usize) -> Result<(f32, f32), EventParseError> {
    if let Some((a, b)) = tok.split_once("..") {
        let min = parse_f32_finite(a, line)?;
        let max = parse_f32_finite(b, line)?;
        if min > max {
            return Err(EventParseError::new(
                line,
                format!("range min {min} exceeds max {max}"),
            ));
        }
        Ok((min, max))
    } else {
        let v = parse_f32_finite(tok, line)?;
        Ok((v, v))
    }
}

fn parse_curve_token(
    tok: &str,
    line: usize,
    max_points: usize,
) -> Result<Vec<(f32, f32)>, EventParseError> {
    if !tok.starts_with('(') || !tok.ends_with(')') {
        return Err(EventParseError::new(
            line,
            format!("expected curve `(x:y, ...)`, found `{tok}`"),
        ));
    }
    let inner = tok[1..tok.len() - 1].trim();
    if inner.is_empty() {
        return Err(EventParseError::new(
            line,
            "curve must have at least 1 point",
        ));
    }
    let mut pts = Vec::new();
    for part in inner.split(',') {
        let p = part.trim();
        let Some((xs, ys)) = p.split_once(':') else {
            return Err(EventParseError::new(
                line,
                format!("invalid curve point `{p}`, expected `x:y`"),
            ));
        };
        let x = parse_f32_finite(xs.trim(), line)?;
        let y = parse_f32_finite(ys.trim(), line)?;
        if let Some(&(prev_x, _)) = pts.last()
            && x < prev_x
        {
            return Err(EventParseError::new(
                line,
                format!("curve x values must be ascending ({x} < {prev_x})"),
            ));
        }
        pts.push((x, y));
        if pts.len() > max_points {
            return Err(EventParseError::new(
                line,
                format!("curve exceeds max_curve_points {max_points}"),
            ));
        }
    }
    Ok(pts)
}

struct Parser<'a> {
    lines: &'a [(usize, &'a str)],
    pos: usize,
    limits: EventParseLimits,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<(usize, &'a str)> {
        self.lines.get(self.pos).copied()
    }

    fn next_line(&mut self) -> Option<(usize, &'a str)> {
        let item = self.lines.get(self.pos).copied()?;
        self.pos += 1;
        Some(item)
    }

    fn parse_bank(&mut self) -> Result<EventBank, EventParseError> {
        let Some((ver_line, ver_src)) = self.next_line() else {
            return Err(EventParseError::new(
                1,
                "empty event bank (expected `version 1`)",
            ));
        };
        let ver_toks = tokenize_line(ver_src, ver_line)?;
        if ver_toks.len() != 2 || ver_toks[0] != "version" {
            return Err(EventParseError::new(
                ver_line,
                "first directive must be `version <N>`",
            ));
        }
        let version: u32 = ver_toks[1].parse().map_err(|_| {
            EventParseError::new(ver_line, format!("invalid version `{}`", ver_toks[1]))
        })?;
        if version != EVENT_FORMAT_VERSION {
            return Err(EventParseError::new(
                ver_line,
                format!(
                    "unsupported event bank version {version} (expected {EVENT_FORMAT_VERSION})"
                ),
            ));
        }

        let mut params = BTreeMap::new();
        let mut concurrency_groups = BTreeMap::new();
        let mut events = BTreeMap::new();

        while let Some((line_no, src)) = self.next_line() {
            let toks = tokenize_line(src, line_no)?;
            match toks[0].as_str() {
                "param" => {
                    if params.len() >= self.limits.max_params {
                        return Err(EventParseError::new(
                            line_no,
                            format!("param count exceeds max_params {}", self.limits.max_params),
                        ));
                    }
                    let p = self.parse_param_decl(&toks, line_no)?;
                    if params.contains_key(&p.name) {
                        return Err(EventParseError::new(
                            line_no,
                            format!("duplicate param `{}`", p.name),
                        ));
                    }
                    params.insert(p.name.clone(), p);
                }
                "concurrency" => {
                    if concurrency_groups.len() >= self.limits.max_concurrency_groups {
                        return Err(EventParseError::new(
                            line_no,
                            format!(
                                "concurrency group count exceeds max {}",
                                self.limits.max_concurrency_groups
                            ),
                        ));
                    }
                    let g = self.parse_concurrency_decl(&toks, line_no)?;
                    if concurrency_groups.contains_key(&g.name) {
                        return Err(EventParseError::new(
                            line_no,
                            format!("duplicate concurrency group `{}`", g.name),
                        ));
                    }
                    concurrency_groups.insert(g.name.clone(), g);
                }
                "event" => {
                    if events.len() >= self.limits.max_events {
                        return Err(EventParseError::new(
                            line_no,
                            format!("event count exceeds max_events {}", self.limits.max_events),
                        ));
                    }
                    let ev = self.parse_event_block(&toks, line_no, &concurrency_groups)?;
                    if events.contains_key(&ev.name) {
                        return Err(EventParseError::new(
                            line_no,
                            format!("duplicate event `{}`", ev.name),
                        ));
                    }
                    events.insert(ev.name.clone(), Arc::new(ev));
                }
                other => {
                    return Err(EventParseError::new(
                        line_no,
                        format!("unexpected top-level directive `{other}`"),
                    ));
                }
            }
        }

        Ok(EventBank {
            version,
            params,
            concurrency_groups,
            events,
        })
    }

    fn parse_param_decl(&self, toks: &[String], line: usize) -> Result<ParamDef, EventParseError> {
        if toks.len() != 8 || toks[2] != "default" || toks[4] != "min" || toks[6] != "max" {
            return Err(EventParseError::new(
                line,
                "expected `param <name> default <v> min <v> max <v>`",
            ));
        }
        let name = validate_ident(&toks[1], line)?;
        let default = parse_f32_finite(&toks[3], line)?;
        let min = parse_f32_finite(&toks[5], line)?;
        let max = parse_f32_finite(&toks[7], line)?;
        if min > max {
            return Err(EventParseError::new(
                line,
                format!("param `{name}` min {min} exceeds max {max}"),
            ));
        }
        if default < min || default > max {
            return Err(EventParseError::new(
                line,
                format!("param `{name}` default {default} outside [{min}, {max}]"),
            ));
        }
        Ok(ParamDef {
            name,
            default,
            min,
            max,
        })
    }

    fn parse_concurrency_decl(
        &self,
        toks: &[String],
        line: usize,
    ) -> Result<NamedConcurrencyGroup, EventParseError> {
        if toks.len() != 6 || toks[2] != "max" || toks[4] != "rule" {
            return Err(EventParseError::new(
                line,
                "expected `concurrency <name> max <u16> rule <rule>`",
            ));
        }
        let name = validate_ident(&toks[1], line)?;
        let max_instances: u16 = toks[3].parse().map_err(|_| {
            EventParseError::new(line, format!("invalid max_instances `{}`", toks[3]))
        })?;
        let rule = parse_rule(&toks[5], line)?;
        Ok(NamedConcurrencyGroup {
            name,
            max_instances,
            rule,
        })
    }

    fn parse_event_block(
        &mut self,
        header: &[String],
        header_line: usize,
        groups: &BTreeMap<String, NamedConcurrencyGroup>,
    ) -> Result<EventDef, EventParseError> {
        if header.len() != 3 || header[2] != "{" {
            return Err(EventParseError::new(
                header_line,
                "expected `event <name> {`",
            ));
        }
        let name = validate_ident(&header[1], header_line)?;

        let mut bus_name = "effects".to_string();
        let mut priority = 128u8;
        let mut concurrency_group = None;
        let mut virtualize = VirtualizeMode::Disabled;
        let mut volume_db = (0.0_f32, 0.0_f32);
        let mut pitch_st = (0.0_f32, 0.0_f32);
        let mut delay_ms = (0.0_f32, 0.0_f32);
        let mut loop_region = None;
        let mut attenuation = None;
        let mut cone = None;
        let mut reverb_send = 0.0_f32;
        let mut bindings = Vec::new();
        let mut root: Option<ContainerNode> = None;

        while let Some((line_no, src)) = self.next_line() {
            if src == "}" {
                let Some(root_node) = root else {
                    return Err(EventParseError::new(
                        line_no,
                        format!("event `{name}` has no playable clip or container"),
                    ));
                };
                return Ok(EventDef {
                    name,
                    bus_name,
                    priority,
                    concurrency_group,
                    virtualize,
                    volume_db,
                    pitch_st,
                    delay_ms,
                    loop_region,
                    attenuation,
                    cone,
                    reverb_send,
                    bindings,
                    root: root_node,
                });
            }
            let toks = tokenize_line(src, line_no)?;
            match toks[0].as_str() {
                "bus" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(line_no, "expected `bus <name>`"));
                    }
                    bus_name = validate_ident(&toks[1], line_no)?;
                }
                "priority" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `priority <0..255>`",
                        ));
                    }
                    priority = toks[1].parse().map_err(|_| {
                        EventParseError::new(line_no, format!("invalid priority `{}`", toks[1]))
                    })?;
                }
                "concurrency" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `concurrency <group>`",
                        ));
                    }
                    let g = validate_ident(&toks[1], line_no)?;
                    if !groups.contains_key(&g) {
                        return Err(EventParseError::new(
                            line_no,
                            format!("unknown concurrency group `{g}`"),
                        ));
                    }
                    concurrency_group = Some(g);
                }
                "virtual" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(line_no, "expected `virtual <mode>`"));
                    }
                    virtualize = parse_virt(&toks[1], line_no)?;
                }
                "volume_db" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `volume_db <min..max>`",
                        ));
                    }
                    volume_db = parse_range_f32(&toks[1], line_no)?;
                }
                "pitch_st" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `pitch_st <min..max>`",
                        ));
                    }
                    pitch_st = parse_range_f32(&toks[1], line_no)?;
                }
                "delay_ms" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `delay_ms <min..max>`",
                        ));
                    }
                    let r = parse_range_f32(&toks[1], line_no)?;
                    if r.0 < 0.0 {
                        return Err(EventParseError::new(line_no, "delay_ms must be >= 0"));
                    }
                    delay_ms = r;
                }
                "loop" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `loop <start..end>`",
                        ));
                    }
                    let Some((a, b)) = toks[1].split_once("..") else {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `loop <start..end>`",
                        ));
                    };
                    let s: u64 = a.parse().map_err(|_| {
                        EventParseError::new(line_no, format!("invalid loop start `{a}`"))
                    })?;
                    let e: u64 = b.parse().map_err(|_| {
                        EventParseError::new(line_no, format!("invalid loop end `{b}`"))
                    })?;
                    loop_region = LoopRegion::new(s, e)
                        .ok_or_else(|| {
                            EventParseError::new(line_no, "loop end must be > loop start")
                        })?
                        .into();
                }
                "reverb_send" => {
                    if toks.len() != 2 {
                        return Err(EventParseError::new(
                            line_no,
                            "expected `reverb_send <0..1>`",
                        ));
                    }
                    reverb_send = parse_f32_finite(&toks[1], line_no)?.clamp(0.0, 1.0);
                }
                "attenuation" => {
                    attenuation = Some(self.parse_attenuation(&toks, line_no)?);
                }
                "cone" => {
                    cone = Some(self.parse_cone(&toks, line_no)?);
                }
                "mod" => {
                    if bindings.len() >= self.limits.max_bindings_per_event {
                        return Err(EventParseError::new(
                            line_no,
                            format!(
                                "mod bindings exceed max_bindings_per_event {}",
                                self.limits.max_bindings_per_event
                            ),
                        ));
                    }
                    bindings.push(self.parse_binding(&toks, line_no)?);
                }
                "clip" | "random" | "sequence" | "layered" | "switch" => {
                    if root.is_some() {
                        return Err(EventParseError::new(
                            line_no,
                            format!("event `{name}` may only have one root container/clip"),
                        ));
                    }
                    root = Some(self.parse_container(&toks, line_no, 1)?);
                }
                other => {
                    return Err(EventParseError::new(
                        line_no,
                        format!("unexpected directive `{other}` in event `{name}`"),
                    ));
                }
            }
        }

        Err(EventParseError::new(
            header_line,
            format!("unclosed `event {name} {{` block"),
        ))
    }

    fn parse_attenuation(
        &self,
        toks: &[String],
        line: usize,
    ) -> Result<DistanceModel, EventParseError> {
        if toks.len() < 2 {
            return Err(EventParseError::new(
                line,
                "incomplete `attenuation` directive",
            ));
        }
        match toks[1].as_str() {
            "inverse" => {
                if toks.len() != 8 || toks[2] != "ref" || toks[4] != "max" || toks[6] != "rolloff" {
                    return Err(EventParseError::new(
                        line,
                        "expected `attenuation inverse ref <v> max <v> rolloff <v>`",
                    ));
                }
                Ok(DistanceModel::Inverse {
                    ref_distance: parse_f32_finite(&toks[3], line)?.max(1e-4),
                    max_distance: parse_f32_finite(&toks[5], line)?.max(1e-4),
                    rolloff: parse_f32_finite(&toks[7], line)?.max(0.0),
                })
            }
            "linear" => {
                if toks.len() != 6 || toks[2] != "ref" || toks[4] != "max" {
                    return Err(EventParseError::new(
                        line,
                        "expected `attenuation linear ref <v> max <v>`",
                    ));
                }
                Ok(DistanceModel::Linear {
                    ref_distance: parse_f32_finite(&toks[3], line)?.max(0.0),
                    max_distance: parse_f32_finite(&toks[5], line)?.max(1e-4),
                })
            }
            "curve" => {
                if toks.len() != 3 {
                    return Err(EventParseError::new(
                        line,
                        "expected `attenuation curve (d:g, ...)`",
                    ));
                }
                let pts = parse_curve_token(
                    &toks[2],
                    line,
                    self.limits.max_curve_points.min(MAX_CURVE_POINTS),
                )?;
                Ok(DistanceModel::custom_curve(&pts))
            }
            other => Err(EventParseError::new(
                line,
                format!("unknown attenuation model `{other}`"),
            )),
        }
    }

    fn parse_cone(&self, toks: &[String], line: usize) -> Result<SoundCone, EventParseError> {
        if !(toks.len() == 7 || toks.len() == 9)
            || toks[1] != "inner"
            || toks[3] != "outer"
            || toks[5] != "outer_gain"
        {
            return Err(EventParseError::new(
                line,
                "expected `cone inner <deg> outer <deg> outer_gain <g> [outer_lpf <hz>]`",
            ));
        }
        let inner_deg = parse_f32_finite(&toks[2], line)?.clamp(0.0, 360.0);
        let outer_deg = parse_f32_finite(&toks[4], line)?.clamp(inner_deg, 360.0);
        let outer_gain = parse_f32_finite(&toks[6], line)?.clamp(0.0, 1.0);
        let outer_lpf_hz = if toks.len() == 9 {
            if toks[7] != "outer_lpf" {
                return Err(EventParseError::new(
                    line,
                    "expected `outer_lpf <hz>` at end of cone",
                ));
            }
            Some(parse_f32_finite(&toks[8], line)?.clamp(60.0, 20_000.0))
        } else {
            None
        };
        Ok(SoundCone {
            inner_angle_rad: inner_deg.to_radians(),
            outer_angle_rad: outer_deg.to_radians(),
            outer_gain,
            outer_lpf_hz,
        })
    }

    fn parse_binding(&self, toks: &[String], line: usize) -> Result<ParamBinding, EventParseError> {
        if toks.len() < 5 || toks[2] != "->" {
            return Err(EventParseError::new(
                line,
                "expected `mod <param> -> <target> (x:y, ...)`",
            ));
        }
        let param = validate_ident(&toks[1], line)?;
        let (target, curve_tok) = match toks[3].as_str() {
            "volume_db" if toks.len() == 5 => (ParamTarget::VolumeDb, &toks[4]),
            "pitch_st" if toks.len() == 5 => (ParamTarget::PitchSt, &toks[4]),
            "lpf_hz" if toks.len() == 5 => (ParamTarget::LowPassHz, &toks[4]),
            "layer_blend" if toks.len() == 6 => {
                let layer = unquote(&toks[4], line)?;
                (ParamTarget::LayerBlend(layer), &toks[5])
            }
            _ => {
                return Err(EventParseError::new(
                    line,
                    format!("invalid mod target `{}`", toks[3]),
                ));
            }
        };
        let points = parse_curve_token(curve_tok, line, self.limits.max_curve_points)?;
        Ok(ParamBinding {
            param,
            target,
            curve: ParamCurve { points },
        })
    }

    fn parse_container(
        &mut self,
        toks: &[String],
        line: usize,
        depth: usize,
    ) -> Result<ContainerNode, EventParseError> {
        if depth > self.limits.max_depth {
            return Err(EventParseError::new(
                line,
                format!(
                    "container nesting exceeds max_depth {}",
                    self.limits.max_depth
                ),
            ));
        }
        match toks[0].as_str() {
            "clip" => self.parse_clip(toks, line),
            "random" => {
                let avoid_repeat = match toks {
                    [_, brace] if brace == "{" => true,
                    [_, mode, brace] if mode == "no_repeat" && brace == "{" => true,
                    [_, mode, brace] if mode == "any" && brace == "{" => false,
                    _ => {
                        return Err(EventParseError::new(
                            line,
                            "expected `random [no_repeat|any] {`",
                        ));
                    }
                };
                let children = self.parse_child_list(line, depth + 1)?;
                if children.is_empty() {
                    return Err(EventParseError::new(
                        line,
                        "random container must have at least 1 child",
                    ));
                }
                Ok(ContainerNode::Random {
                    avoid_repeat,
                    children,
                })
            }
            "sequence" => {
                if toks.len() != 2 || toks[1] != "{" {
                    return Err(EventParseError::new(line, "expected `sequence {`"));
                }
                let children = self.parse_child_list(line, depth + 1)?;
                if children.is_empty() {
                    return Err(EventParseError::new(
                        line,
                        "sequence container must have at least 1 child",
                    ));
                }
                Ok(ContainerNode::Sequence { children })
            }
            "layered" => {
                if toks.len() != 2 || toks[1] != "{" {
                    return Err(EventParseError::new(line, "expected `layered {`"));
                }
                let mut layers = Vec::new();
                while let Some((ln, src)) = self.next_line() {
                    if src == "}" {
                        if layers.is_empty() {
                            return Err(EventParseError::new(
                                ln,
                                "layered container must have at least 1 layer",
                            ));
                        }
                        return Ok(ContainerNode::Layered { layers });
                    }
                    if layers.len() >= self.limits.max_children_per_container {
                        return Err(EventParseError::new(
                            ln,
                            format!(
                                "layered container exceeds max_children {}",
                                self.limits.max_children_per_container
                            ),
                        ));
                    }
                    let lt = tokenize_line(src, ln)?;
                    if lt.is_empty()
                        || lt[0] != "layer"
                        || lt.last().map(String::as_str) != Some("{")
                    {
                        return Err(EventParseError::new(
                            ln,
                            "expected `layer \"<name>\" [gain_db <v>] {`",
                        ));
                    }
                    let layer_name = unquote(&lt[1], ln)?;
                    let mut gain_db = 0.0_f32;
                    let mut idx = 2;
                    while idx + 1 < lt.len() {
                        if lt[idx] == "gain_db" && idx + 2 < lt.len() {
                            gain_db = parse_f32_finite(&lt[idx + 1], ln)?;
                            idx += 2;
                        } else {
                            return Err(EventParseError::new(
                                ln,
                                format!("unexpected layer attribute `{}`", lt[idx]),
                            ));
                        }
                    }
                    let child_nodes = self.parse_child_list(ln, depth + 1)?;
                    if child_nodes.len() != 1 {
                        return Err(EventParseError::new(
                            ln,
                            format!("layer `{layer_name}` must contain exactly 1 child node"),
                        ));
                    }
                    layers.push(LayerNode {
                        name: layer_name,
                        gain_db,
                        child: child_nodes.into_iter().next().unwrap(),
                    });
                }
                Err(EventParseError::new(line, "unclosed `layered {` block"))
            }
            "switch" => {
                if toks.len() != 3 || toks[2] != "{" {
                    return Err(EventParseError::new(line, "expected `switch <state> {`"));
                }
                let state_name = validate_ident(&toks[1], line)?;
                let mut cases = BTreeMap::new();
                let mut default = None;
                while let Some((ln, src)) = self.next_line() {
                    if src == "}" {
                        if cases.is_empty() && default.is_none() {
                            return Err(EventParseError::new(
                                ln,
                                "switch container must define at least one case or default",
                            ));
                        }
                        return Ok(ContainerNode::Switch {
                            state_name,
                            cases,
                            default,
                        });
                    }
                    let ct = tokenize_line(src, ln)?;
                    if ct.len() == 3 && ct[0] == "case" && ct[2] == "{" {
                        if cases.len() >= self.limits.max_children_per_container {
                            return Err(EventParseError::new(
                                ln,
                                "switch exceeds max_children_per_container",
                            ));
                        }
                        let case_name = validate_ident(&ct[1], ln)?;
                        if cases.contains_key(&case_name) {
                            return Err(EventParseError::new(
                                ln,
                                format!("duplicate switch case `{case_name}`"),
                            ));
                        }
                        let children = self.parse_child_list(ln, depth + 1)?;
                        if children.len() != 1 {
                            return Err(EventParseError::new(
                                ln,
                                format!("case `{case_name}` must contain exactly 1 child node"),
                            ));
                        }
                        cases.insert(case_name, children.into_iter().next().unwrap());
                    } else if ct.len() == 2 && ct[0] == "default" && ct[1] == "{" {
                        if default.is_some() {
                            return Err(EventParseError::new(ln, "duplicate `default` in switch"));
                        }
                        let children = self.parse_child_list(ln, depth + 1)?;
                        if children.len() != 1 {
                            return Err(EventParseError::new(
                                ln,
                                "switch `default` must contain exactly 1 child node",
                            ));
                        }
                        default = Some(Box::new(children.into_iter().next().unwrap()));
                    } else {
                        return Err(EventParseError::new(
                            ln,
                            "expected `case <value> {` or `default {` inside switch",
                        ));
                    }
                }
                Err(EventParseError::new(line, "unclosed `switch {` block"))
            }
            other => Err(EventParseError::new(
                line,
                format!("unexpected container keyword `{other}`"),
            )),
        }
    }

    fn parse_child_list(
        &mut self,
        open_line: usize,
        depth: usize,
    ) -> Result<Vec<ContainerNode>, EventParseError> {
        let mut children = Vec::new();
        while let Some((ln, src)) = self.next_line() {
            if src == "}" {
                return Ok(children);
            }
            if children.len() >= self.limits.max_children_per_container {
                return Err(EventParseError::new(
                    ln,
                    format!(
                        "container exceeds max_children_per_container {}",
                        self.limits.max_children_per_container
                    ),
                ));
            }
            let toks = tokenize_line(src, ln)?;
            children.push(self.parse_container(&toks, ln, depth)?);
        }
        let _ = self.peek();
        Err(EventParseError::new(open_line, "unclosed `{` block"))
    }

    fn parse_clip(&self, toks: &[String], line: usize) -> Result<ContainerNode, EventParseError> {
        if toks.len() < 2 {
            return Err(EventParseError::new(line, "expected `clip \"<path>\" ...`"));
        }
        let path = unquote(&toks[1], line)?;
        let mut weight = 1.0_f32;
        let mut gain_db = 0.0_f32;
        let mut pitch_st = 0.0_f32;
        let mut stream = false;
        let mut i = 2;
        while i < toks.len() {
            match toks[i].as_str() {
                "weight" if i + 1 < toks.len() => {
                    weight = parse_f32_finite(&toks[i + 1], line)?;
                    if weight <= 0.0 {
                        return Err(EventParseError::new(line, "clip weight must be > 0"));
                    }
                    i += 2;
                }
                "gain_db" if i + 1 < toks.len() => {
                    gain_db = parse_f32_finite(&toks[i + 1], line)?;
                    i += 2;
                }
                "pitch_st" if i + 1 < toks.len() => {
                    pitch_st = parse_f32_finite(&toks[i + 1], line)?;
                    i += 2;
                }
                "stream" => {
                    stream = true;
                    i += 1;
                }
                other => {
                    return Err(EventParseError::new(
                        line,
                        format!("unexpected clip attribute `{other}`"),
                    ));
                }
            }
        }
        Ok(ContainerNode::Clip(ClipRef {
            path,
            weight,
            gain_db,
            pitch_st,
            stream,
        }))
    }
}

/// Identifier of one running event instance managed by [`EventSystem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventInstanceId(pub u64);

/// Caller-supplied asset payload mapped to a path requested by [`EventBank::required_assets`].
#[derive(Debug, Clone)]
pub enum EventAsset {
    /// Decoded short/medium audio clip held in memory.
    Memory(Arc<SoundData>),
    /// Filesystem path opened on the background streaming worker thread.
    Stream { path: PathBuf, limits: AudioLimits },
}

struct InstanceVoice {
    voice_id: VoiceId,
    path: String,
    /// Its place among all files of the event.
    file: Option<usize>,
    start_frame: u64,
    layer_name: Option<String>,
    base_gain_linear: f32,
    base_pitch: f32,
    spatial: Option<Source3D>,
}

/// Optional per-call overrides for [`EventSystem::play_with_options`].
#[derive(Debug, Clone)]
pub struct EventPlayOptions<'a> {
    pub volume_scale: f32,
    pub pitch_scale: f32,
    pub loop_override: bool,
    pub range_override: Option<f32>,
    pub local_params: &'a [(String, f32)],
    pub local_states: &'a [(String, String)],
    /// Optional per-play deterministic seed overriding the system RNG for this trigger.
    pub seed_override: Option<u64>,
    /// Where the front of the source points. The cone of the event belongs to that.
    pub direction: [f32; 3],
    /// How many seconds into its files it begins. One that loops begins in the round that it would
    /// be in by then, and one that is over by then is not heard.
    pub start: f64,
}

impl Default for EventPlayOptions<'_> {
    fn default() -> Self {
        Self {
            volume_scale: 1.0,
            pitch_scale: 1.0,
            loop_override: false,
            range_override: None,
            local_params: &[],
            local_states: &[],
            seed_override: None,
            direction: Source3D::default().direction,
            start: 0.0,
        }
    }
}

struct ActiveEventInstance {
    def: Arc<EventDef>,
    bank_params: Arc<BTreeMap<String, ParamDef>>,
    local_params: BTreeMap<String, f32>,
    /// What its pitch was multiplied with, see [`EventPlayOptions::pitch_scale`].
    pitch_scale: f32,
    voices: Vec<InstanceVoice>,
}

/// Runtime manager driving data-defined events from a hot-swappable [`EventBank`].
///
/// Running instances hold a snapshot `Arc<EventDef>` of the definition they started with, so
/// calling [`EventSystem::swap_bank`] while sounds are playing never disrupts active instances
/// while newly triggered events immediately use the new bank.
pub struct EventSystem {
    bank: Arc<EventBank>,
    bank_params: Arc<BTreeMap<String, ParamDef>>,
    concurrency_ids: BTreeMap<String, ConcurrencyGroupId>,
    assets: BTreeMap<String, EventAsset>,
    global_params: BTreeMap<String, f32>,
    states: BTreeMap<String, String>,
    rng: DeterministicRng,
    container_state: BTreeMap<u64, usize>,
    next_instance_id: u64,
    instances: BTreeMap<EventInstanceId, ActiveEventInstance>,
}

impl EventSystem {
    /// Creates a new event system from `bank` with a deterministic RNG `seed`, registering all
    /// concurrency groups declared in `bank` onto `engine`.
    pub fn new(bank: EventBank, seed: u64, engine: &mut AudioEngine) -> Result<Self, AudioError> {
        let bank_params = Arc::new(bank.params.clone());
        let mut sys = Self {
            bank: Arc::new(bank),
            bank_params,
            concurrency_ids: BTreeMap::new(),
            assets: BTreeMap::new(),
            global_params: BTreeMap::new(),
            states: BTreeMap::new(),
            rng: DeterministicRng::seeded(seed),
            container_state: BTreeMap::new(),
            next_instance_id: 1,
            instances: BTreeMap::new(),
        };
        sys.sync_concurrency_groups(engine)?;
        Ok(sys)
    }

    /// Hot-swaps the active [`EventBank`] while audio is playing.
    ///
    /// Existing running instances retain their original `Arc<EventDef>` and parameter definitions;
    /// all subsequent [`Self::play`] calls resolve against `new_bank`.
    pub fn swap_bank(
        &mut self,
        new_bank: EventBank,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        self.bank_params = Arc::new(new_bank.params.clone());
        self.bank = Arc::new(new_bank);
        self.sync_concurrency_groups(engine)?;
        Ok(())
    }

    /// Lets what plays follow a bank that was swapped in, for editors: volume, pitch, distance,
    /// direction and curves change at once, for the event and for each of its files. An event
    /// whose files are others now goes on as it was, and so does one that is gone.
    pub fn follow_bank(&mut self, engine: &mut AudioEngine) -> Result<(), AudioError> {
        let middle = |(low, high): (f32, f32)| (low + high) / 2.0;
        let mut followed = Vec::new();
        for (&id, inst) in &mut self.instances {
            let Some(new) = self.bank.events.get(&inst.def.name) else {
                continue;
            };
            let (mut was, mut now) = (Vec::new(), Vec::new());
            files_of(&inst.def.root, None, 0.0, &mut was);
            files_of(&new.root, None, 0.0, &mut now);
            let paths = |files: &[File<'_>]| -> Vec<_> {
                files.iter().map(|file| file.clip.path.clone()).collect()
            };
            if paths(&was) != paths(&now) {
                continue;
            }
            let louder = middle(new.volume_db) - middle(inst.def.volume_db);
            let higher = middle(new.pitch_st) - middle(inst.def.pitch_st);
            for voice in &mut inst.voices {
                let (mut louder, mut higher) = (louder, higher);
                if let Some(at) = voice.file {
                    louder += now[at].volume_db - was[at].volume_db;
                    higher += now[at].clip.pitch_st - was[at].clip.pitch_st;
                    voice.layer_name = now[at].layer.map(str::to_owned);
                }
                voice.base_gain_linear *= db_to_linear(louder);
                voice.base_pitch *= 2.0_f32.powf(higher / 12.0);
                if let Some(source) = &mut voice.spatial {
                    source.distance_model = new.attenuation.unwrap_or_default();
                    source.cone = new.cone.unwrap_or_default();
                    engine.set_voice_spatial(voice.voice_id, *source)?;
                }
                engine.set_voice_reverb_send(voice.voice_id, new.reverb_send)?;
            }
            inst.def = Arc::clone(new);
            inst.bank_params = Arc::clone(&self.bank_params);
            followed.push(id);
        }
        for id in followed {
            self.apply_instance_params(id, engine)?;
        }
        Ok(())
    }

    #[must_use]
    pub fn bank(&self) -> &EventBank {
        &self.bank
    }

    /// Supplies a decoded in-memory clip for `path`.
    pub fn register_memory(&mut self, path: impl Into<String>, clip: Arc<SoundData>) {
        self.assets.insert(path.into(), EventAsset::Memory(clip));
    }

    /// Forgets the clip of `path`. What plays goes on.
    pub fn unregister(&mut self, path: &str) {
        self.assets.remove(path);
    }

    /// Supplies a disk-streamed file path for `path`.
    pub fn register_stream(
        &mut self,
        path: impl Into<String>,
        file_path: PathBuf,
        limits: AudioLimits,
    ) {
        self.assets.insert(
            path.into(),
            EventAsset::Stream {
                path: file_path,
                limits,
            },
        );
    }

    /// Sets a named switch state (used by `switch <state>` containers).
    pub fn set_state(&mut self, state_name: impl Into<String>, value: impl Into<String>) {
        self.states.insert(state_name.into(), value.into());
    }

    /// Sets a global parameter value and live-updates all running event instances whose bindings
    /// reference `param` (unless overridden locally on that instance).
    pub fn set_global_param(
        &mut self,
        param: impl Into<String>,
        value: f32,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let name = param.into();
        let clamped = self
            .bank
            .params
            .get(&name)
            .map_or(value, |def| def.clamp(value));
        self.global_params.insert(name.clone(), clamped);

        let ids: Vec<EventInstanceId> = self.instances.keys().copied().collect();
        for inst_id in ids {
            let needs_update = self.instances.get(&inst_id).is_some_and(|inst| {
                !inst.local_params.contains_key(&name)
                    && inst.def.bindings.iter().any(|b| b.param == name)
            });
            if needs_update {
                self.apply_instance_params(inst_id, engine)?;
            }
        }
        Ok(())
    }

    /// Sets a per-instance parameter override and live-updates the running instance's voices.
    pub fn set_instance_param(
        &mut self,
        instance_id: EventInstanceId,
        param: impl Into<String>,
        value: f32,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let name = param.into();
        let Some(inst) = self.instances.get_mut(&instance_id) else {
            return Err(AudioError::InvalidConfig(format!(
                "unknown event instance {instance_id:?}"
            )));
        };
        let clamped = inst
            .bank_params
            .get(&name)
            .map_or(value, |def| def.clamp(value));
        inst.local_params.insert(name, clamped);
        self.apply_instance_params(instance_id, engine)
    }

    /// Plays a named event at `base_start_frame` (optional 3D `position`), resolving containers
    /// deterministically from the system's seeded RNG.
    pub fn play(
        &mut self,
        event_name: &str,
        base_start_frame: u64,
        position: Option<[f32; 3]>,
        engine: &mut AudioEngine,
    ) -> Result<EventInstanceId, AudioError> {
        self.play_with_options(
            event_name,
            base_start_frame,
            position,
            &EventPlayOptions::default(),
            engine,
        )
    }

    /// Plays a named event with optional per-call gain/pitch/loop/range/parameter/state/seed
    /// overrides (used by level components, scripts, and multiplayer replication).
    pub fn play_with_options(
        &mut self,
        event_name: &str,
        base_start_frame: u64,
        position: Option<[f32; 3]>,
        options: &EventPlayOptions<'_>,
        engine: &mut AudioEngine,
    ) -> Result<EventInstanceId, AudioError> {
        let def = self.bank.events.get(event_name).cloned().ok_or_else(|| {
            AudioError::InvalidConfig(format!("unknown sound event `{event_name}`"))
        })?;
        let bank_params = Arc::clone(&self.bank_params);

        let mut local_rng = options.seed_override.map(DeterministicRng::seeded);
        let rand_vol_db = match local_rng.as_mut() {
            Some(r) => r.range_f32(def.volume_db.0, def.volume_db.1),
            None => self.rng.range_f32(def.volume_db.0, def.volume_db.1),
        };
        let rand_pitch_st = match local_rng.as_mut() {
            Some(r) => r.range_f32(def.pitch_st.0, def.pitch_st.1),
            None => self.rng.range_f32(def.pitch_st.0, def.pitch_st.1),
        };
        let rand_delay_ms = match local_rng.as_mut() {
            Some(r) => r.range_f32(def.delay_ms.0, def.delay_ms.1),
            None => self.rng.range_f32(def.delay_ms.0, def.delay_ms.1),
        };
        let delay_frames = ((f64::from(rand_delay_ms.max(0.0)) * 1e-3)
            * f64::from(engine.sample_rate()))
        .round() as u64;
        let start_frame = base_start_frame.saturating_add(delay_frames);

        // Temporarily overlay per-call switch states if provided.
        let mut saved_states = Vec::new();
        for (k, v) in options.local_states {
            let prev = self.states.insert(k.clone(), v.clone());
            saved_states.push((k.clone(), prev));
        }
        let mut leaves = Vec::new();
        let root_hash = fnv1a_str(0xcbf2_9ce4_8422_2325, &def.name);
        if let Some(mut r) = local_rng {
            std::mem::swap(&mut self.rng, &mut r);
            self.resolve_container(&def.root, root_hash, None, 0.0, &mut leaves);
            std::mem::swap(&mut self.rng, &mut r);
        } else {
            self.resolve_container(&def.root, root_hash, None, 0.0, &mut leaves);
        }
        for (k, prev) in saved_states.into_iter().rev() {
            match prev {
                Some(old) => {
                    self.states.insert(k, old);
                }
                None => {
                    self.states.remove(&k);
                }
            }
        }
        if leaves.is_empty() {
            return Err(AudioError::InvalidConfig(format!(
                "event `{event_name}` resolved to no clips (check switch state)"
            )));
        }

        let bus = resolve_bus(&def.bus_name, engine)?;
        let concurrency_group = def
            .concurrency_group
            .as_deref()
            .and_then(|g| self.concurrency_ids.get(g).copied());

        let distance_model = if let Some(max_dist) = options.range_override.filter(|r| *r > 0.0) {
            def.attenuation.unwrap_or(DistanceModel::Linear {
                ref_distance: 1.0_f32.min(max_dist * 0.5),
                max_distance: max_dist,
            })
        } else {
            def.attenuation.unwrap_or_default()
        };
        let spatial = position.map(|pos| Source3D {
            position: pos,
            distance_model,
            cone: def.cone.unwrap_or_default(),
            direction: options.direction,
            ..Source3D::default()
        });

        let mut local_params = BTreeMap::new();
        for (k, v) in options.local_params {
            let clamped = bank_params.get(k).map_or(*v, |p| p.clamp(*v));
            local_params.insert(k.clone(), clamped);
        }

        let eval = evaluate_bindings(&def, &bank_params, &self.global_params, &local_params);
        let mut voices = Vec::with_capacity(leaves.len());
        let mut files = Vec::new();
        files_of(&def.root, None, 0.0, &mut files);

        let pitch_scale = options.pitch_scale.max(0.01);
        for leaf in leaves {
            let asset = self.assets.get(&leaf.clip.path).cloned().ok_or_else(|| {
                AudioError::InvalidConfig(format!(
                    "event `{event_name}` references unloaded asset `{}`",
                    leaf.clip.path
                ))
            })?;

            let base_gain = db_to_linear(rand_vol_db + leaf.layer_gain_db + leaf.clip.gain_db)
                * options.volume_scale.max(0.0);
            let base_pitch =
                2.0_f32.powf((rand_pitch_st + leaf.clip.pitch_st) / 12.0) * pitch_scale;
            let layer_mult = leaf
                .layer_name
                .as_deref()
                .and_then(|n| eval.layer_blends.get(n).copied())
                .unwrap_or(1.0);
            let final_gain =
                (base_gain * db_to_linear(eval.volume_db) * layer_mult).clamp(0.0, 8.0);
            let final_pitch = (base_pitch * 2.0_f32.powf(eval.pitch_st / 12.0)).clamp(0.0625, 16.0);

            let vid = engine.alloc_voice_id();
            let mut params = PlayParams::new(vid);
            params.bus = bus;
            params.priority = VoicePriority(def.priority);
            params.gain = final_gain;
            params.pitch = final_pitch;
            params.start_frame = start_frame;
            params.spatial = spatial;
            params.low_pass_hz = eval.low_pass_hz;
            params.reverb_send = def.reverb_send;
            params.concurrency_group = concurrency_group;
            params.virtualize = Some(def.virtualize);

            match asset {
                EventAsset::Memory(clip) => {
                    params.loop_region = def.loop_region.or_else(|| {
                        options
                            .loop_override
                            .then(|| LoopRegion::new(0, clip.frames() as u64))
                            .flatten()
                    });
                    params.start_offset_frames = clip.frame_at(options.start, params.loop_region);
                    if params.start_offset_frames >= clip.frames() as u64 {
                        // It is over by then.
                        continue;
                    }
                    params.copy_markers_from(&clip);
                    engine.play_memory_with_params(clip, params)?;
                }
                EventAsset::Stream { path, limits } => {
                    params.loop_region = def.loop_region;
                    if options.start > 0.0 {
                        let rate = crate::stream::rate_of(&path, &limits)?;
                        params.start_offset_frames = (options.start * f64::from(rate)) as u64;
                    }
                    engine.play_stream(&path, &limits, def.loop_region, params)?;
                }
            }

            let volume_db = leaf.layer_gain_db + leaf.clip.gain_db;
            let same = |file: &File<'_>| {
                let layer = leaf.layer_name.as_deref();
                *file.clip == leaf.clip && file.layer == layer && file.volume_db == volume_db
            };
            voices.push(InstanceVoice {
                voice_id: vid,
                file: files.iter().position(same),
                path: leaf.clip.path,
                start_frame,
                layer_name: leaf.layer_name,
                base_gain_linear: base_gain,
                base_pitch,
                spatial,
            });
        }

        let inst_id = EventInstanceId(self.next_instance_id);
        self.next_instance_id = self.next_instance_id.wrapping_add(1).max(1);
        if !voices.is_empty() {
            let instance = ActiveEventInstance {
                def,
                bank_params,
                local_params,
                pitch_scale,
                voices,
            };
            self.instances.insert(inst_id, instance);
        }
        Ok(inst_id)
    }

    /// Moves every spatial voice owned by `instance_id` to `position`, with its front towards
    /// `direction`. The cone of the event belongs to that.
    pub fn set_instance_place(
        &mut self,
        instance_id: EventInstanceId,
        position: [f32; 3],
        direction: [f32; 3],
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let Some(inst) = self.instances.get_mut(&instance_id) else {
            return Ok(());
        };
        for v in &mut inst.voices {
            if let Some(ref mut src) = v.spatial {
                src.position = position;
                src.direction = direction;
                engine.set_voice_spatial(v.voice_id, *src)?;
            }
        }
        Ok(())
    }

    /// Plays a running event faster and higher, or slower and lower, as
    /// [`EventPlayOptions::pitch_scale`] does from the start.
    pub fn set_instance_pitch(
        &mut self,
        instance_id: EventInstanceId,
        pitch_scale: f32,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let Some(inst) = self.instances.get_mut(&instance_id) else {
            return Ok(());
        };
        let pitch_scale = pitch_scale.max(0.01);
        let change = pitch_scale / std::mem::replace(&mut inst.pitch_scale, pitch_scale);
        for v in &mut inst.voices {
            v.base_pitch *= change;
        }
        self.apply_instance_params(instance_id, engine)
    }

    /// Removes a finished voice ID from tracked instances to keep memory bounded.
    pub fn remove_finished_voice(&mut self, voice_id: VoiceId) {
        self.instances.retain(|_, inst| {
            inst.voices.retain(|v| v.voice_id != voice_id);
            !inst.voices.is_empty()
        });
    }

    /// Stops all voices belonging to a running event instance smoothly.
    pub fn stop_instance(
        &mut self,
        instance_id: EventInstanceId,
        fade_frames: Option<u32>,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        if let Some(inst) = self.instances.remove(&instance_id) {
            for v in inst.voices {
                engine.stop_voice(v.voice_id, fade_frames)?;
            }
        }
        Ok(())
    }

    /// Returns the voice IDs currently owned by `instance_id`.
    #[must_use]
    pub fn instance_voices(&self, instance_id: EventInstanceId) -> Vec<VoiceId> {
        self.instances
            .get(&instance_id)
            .map(|inst| inst.voices.iter().map(|v| v.voice_id).collect())
            .unwrap_or_default()
    }

    /// The files that a running instance plays, and the frames they start at.
    pub fn instance_sounds(
        &self,
        instance_id: EventInstanceId,
    ) -> impl Iterator<Item = (&str, u64)> {
        let voices = self.instances.get(&instance_id).into_iter();
        let voices = voices.flat_map(|instance| &instance.voices);
        voices.map(|voice| (voice.path.as_str(), voice.start_frame))
    }

    fn sync_concurrency_groups(&mut self, engine: &mut AudioEngine) -> Result<(), AudioError> {
        for (idx, (name, cfg)) in self.bank.concurrency_groups.iter().enumerate() {
            if idx >= crate::concurrency::MAX_CONCURRENCY_GROUPS {
                break;
            }
            let gid = *self
                .concurrency_ids
                .entry(name.clone())
                .or_insert_with(|| ConcurrencyGroupId(idx as u16));
            engine.set_concurrency_group(
                gid,
                ConcurrencyGroupConfig::new(cfg.max_instances, cfg.rule),
            )?;
        }
        Ok(())
    }

    fn apply_instance_params(
        &self,
        instance_id: EventInstanceId,
        engine: &mut AudioEngine,
    ) -> Result<(), AudioError> {
        let Some(inst) = self.instances.get(&instance_id) else {
            return Ok(());
        };
        let eval = evaluate_bindings(
            &inst.def,
            &inst.bank_params,
            &self.global_params,
            &inst.local_params,
        );
        let vol_mult = db_to_linear(eval.volume_db);
        let pitch_mult = 2.0_f32.powf(eval.pitch_st / 12.0);

        for v in &inst.voices {
            let layer_mult = v
                .layer_name
                .as_deref()
                .and_then(|n| eval.layer_blends.get(n).copied())
                .unwrap_or(1.0);
            engine.set_voice_gain(
                v.voice_id,
                (v.base_gain_linear * vol_mult * layer_mult).clamp(0.0, 8.0),
                None,
            )?;
            engine.set_voice_pitch(v.voice_id, (v.base_pitch * pitch_mult).clamp(0.0625, 16.0))?;
            engine.set_voice_low_pass(v.voice_id, eval.low_pass_hz)?;
        }
        Ok(())
    }

    fn resolve_container(
        &mut self,
        node: &ContainerNode,
        node_key: u64,
        layer_name: Option<String>,
        layer_gain_db: f32,
        out: &mut Vec<ResolvedLeaf>,
    ) {
        match node {
            ContainerNode::Clip(c) => {
                out.push(ResolvedLeaf {
                    clip: c.clone(),
                    layer_name,
                    layer_gain_db,
                });
            }
            ContainerNode::Random {
                avoid_repeat,
                children,
            } => {
                if children.is_empty() {
                    return;
                }
                let skip = if *avoid_repeat && children.len() > 1 {
                    self.container_state.get(&node_key).copied()
                } else {
                    None
                };
                let mut total_w = 0.0_f32;
                for (i, ch) in children.iter().enumerate() {
                    if Some(i) == skip {
                        continue;
                    }
                    total_w += node_weight(ch);
                }
                let chosen = if total_w <= 0.0 {
                    0
                } else {
                    let mut r = self.rng.next_f32() * total_w;
                    let mut pick = 0;
                    for (i, ch) in children.iter().enumerate() {
                        if Some(i) == skip {
                            continue;
                        }
                        let w = node_weight(ch);
                        if r < w {
                            pick = i;
                            break;
                        }
                        r -= w;
                        pick = i;
                    }
                    pick
                };
                self.container_state.insert(node_key, chosen);
                let child_key = fnv1a_u64(node_key, chosen as u64);
                self.resolve_container(
                    &children[chosen],
                    child_key,
                    layer_name,
                    layer_gain_db,
                    out,
                );
            }
            ContainerNode::Sequence { children } => {
                if children.is_empty() {
                    return;
                }
                let idx =
                    self.container_state.get(&node_key).copied().unwrap_or(0) % children.len();
                self.container_state
                    .insert(node_key, (idx + 1) % children.len());
                let child_key = fnv1a_u64(node_key, idx as u64);
                self.resolve_container(&children[idx], child_key, layer_name, layer_gain_db, out);
            }
            ContainerNode::Layered { layers } => {
                for (i, layer) in layers.iter().enumerate() {
                    let child_key = fnv1a_u64(node_key, i as u64);
                    self.resolve_container(
                        &layer.child,
                        child_key,
                        Some(layer.name.clone()),
                        layer_gain_db + layer.gain_db,
                        out,
                    );
                }
            }
            ContainerNode::Switch {
                state_name,
                cases,
                default,
            } => {
                let target = self
                    .states
                    .get(state_name)
                    .and_then(|val| cases.get(val))
                    .or(default.as_deref());
                if let Some(child) = target {
                    let child_key = fnv1a_str(node_key, state_name);
                    self.resolve_container(child, child_key, layer_name, layer_gain_db, out);
                }
            }
        }
    }
}

/// A file in the tree of an event, with the layer it is in and all that makes it louder.
struct File<'a> {
    clip: &'a ClipRef,
    layer: Option<&'a str>,
    volume_db: f32,
}

/// All files of an event, whether they are chosen or not, in the order they are written.
fn files_of<'a>(
    node: &'a ContainerNode,
    layer: Option<&'a str>,
    volume_db: f32,
    out: &mut Vec<File<'a>>,
) {
    match node {
        ContainerNode::Clip(clip) => out.push(File {
            clip,
            layer,
            volume_db: volume_db + clip.gain_db,
        }),
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            for child in children {
                files_of(child, layer, volume_db, out);
            }
        }
        ContainerNode::Layered { layers } => {
            for part in layers {
                let volume_db = volume_db + part.gain_db;
                files_of(&part.child, Some(&part.name), volume_db, out);
            }
        }
        ContainerNode::Switch { cases, default, .. } => {
            for child in cases.values().chain(default.as_deref()) {
                files_of(child, layer, volume_db, out);
            }
        }
    }
}

struct ResolvedLeaf {
    clip: ClipRef,
    layer_name: Option<String>,
    layer_gain_db: f32,
}

struct EvaluatedBindings {
    volume_db: f32,
    pitch_st: f32,
    low_pass_hz: Option<f32>,
    layer_blends: BTreeMap<String, f32>,
}

fn evaluate_bindings(
    def: &EventDef,
    bank_params: &BTreeMap<String, ParamDef>,
    globals: &BTreeMap<String, f32>,
    locals: &BTreeMap<String, f32>,
) -> EvaluatedBindings {
    let mut volume_db = 0.0_f32;
    let mut pitch_st = 0.0_f32;
    let mut low_pass_hz: Option<f32> = None;
    let mut layer_blends: BTreeMap<String, f32> = BTreeMap::new();

    for b in &def.bindings {
        let raw = locals
            .get(&b.param)
            .copied()
            .or_else(|| globals.get(&b.param).copied())
            .or_else(|| bank_params.get(&b.param).map(|p| p.default))
            .unwrap_or(0.0);
        let x = bank_params.get(&b.param).map_or(raw, |p| p.clamp(raw));
        let y = b.curve.evaluate(x);
        match &b.target {
            ParamTarget::VolumeDb => volume_db += y,
            ParamTarget::PitchSt => pitch_st += y,
            ParamTarget::LowPassHz => {
                let hz = y.clamp(60.0, 20_000.0);
                low_pass_hz = Some(match low_pass_hz {
                    Some(cur) => cur.min(hz),
                    None => hz,
                });
            }
            ParamTarget::LayerBlend(layer) => {
                let entry = layer_blends.entry(layer.clone()).or_insert(1.0);
                *entry *= y.clamp(0.0, 2.0);
            }
        }
    }

    EvaluatedBindings {
        volume_db,
        pitch_st,
        low_pass_hz,
        layer_blends,
    }
}

fn node_weight(node: &ContainerNode) -> f32 {
    match node {
        ContainerNode::Clip(c) => c.weight.max(0.0),
        _ => 1.0,
    }
}

fn resolve_bus(name: &str, engine: &AudioEngine) -> Result<BusId, AudioError> {
    if let Some(bus) = engine.bus_id_by_name(name) {
        return Ok(bus);
    }
    Err(AudioError::InvalidConfig(format!("unknown bus `{name}`")))
}

fn fnv1a_str(mut hash: u64, s: &str) -> u64 {
    for &b in s.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn fnv1a_u64(mut hash: u64, v: u64) -> u64 {
    for b in v.to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}
