//! Hosted `nodegraph` procedural texture pipeline (`Node 1.7`), unified `BSSESSION 1`
//! workspace persistence (`Nodes 4.2`-`4.7`), and tablet latency CSV logging (`Nodes 1.1`/`2.2`).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use live_link::level::LevelBiome;
use nodegraph::eval::Evaluator;
use nodegraph::graph::{Graph, GraphError, NodeId, Position};
use nodegraph::history::{Command, History};
use nodegraph::kind::KindRegistry;
use nodegraph::kinds::register_all;
use nodegraph::value::Value;
use studio_shell::AudioMasterFx;

struct SetParamCmd {
    node: NodeId,
    name: String,
    new_value: Value,
    old_value: Option<Value>,
}

impl Command<Graph, GraphError> for SetParamCmd {
    fn apply(&mut self, target: &mut Graph) -> Result<(), GraphError> {
        let prev = target.set_param(self.node, &self.name, self.new_value.clone())?;
        self.old_value = Some(prev);
        Ok(())
    }

    fn undo(&mut self, target: &mut Graph) -> Result<(), GraphError> {
        let Some(ref prev) = self.old_value else {
            return Err(GraphError::UnknownNode(self.node));
        };
        let _ = target.set_param(self.node, &self.name, prev.clone())?;
        Ok(())
    }
}

/// Live 4-node procedural image graph (`gradient -> blur -> blend <- solid`) backed by `groups/shell/nodegraph`.
pub struct ProceduralTextureGraph {
    registry: KindRegistry,
    graph: Graph,
    evaluator: Evaluator,
    history: History<'static, Graph, GraphError>,
    solid_node: NodeId,
    blend_node: NodeId,
}

impl Default for ProceduralTextureGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl ProceduralTextureGraph {
    pub fn new() -> Self {
        let mut registry = KindRegistry::new();
        register_all(&mut registry).expect("nodegraph built-in kinds register cleanly");

        let mut graph = Graph::new();
        let grad = graph
            .add_node(
                &registry,
                "image.gradient",
                vec![Value::Int(64), Value::Int(64)],
                Position { x: 0.0, y: 0.0 },
            )
            .expect("image.gradient");
        let blur = graph
            .add_node(&registry, "image.blur", vec![], Position { x: 160.0, y: 0.0 })
            .expect("image.blur");
        let solid_node = graph
            .add_node(
                &registry,
                "image.solid",
                vec![Value::Int(64), Value::Int(64), Value::F64(0.72)],
                Position { x: 160.0, y: 90.0 },
            )
            .expect("image.solid");
        let blend_node = graph
            .add_node(
                &registry,
                "image.blend",
                vec![Value::F64(0.35)],
                Position { x: 320.0, y: 40.0 },
            )
            .expect("image.blend");

        graph.connect(grad, "out", blur, "a").expect("grad->blur");
        graph.connect(blur, "out", blend_node, "a").expect("blur->blend.a");
        graph.connect(solid_node, "out", blend_node, "b").expect("solid->blend.b");

        Self {
            registry,
            graph,
            evaluator: Evaluator::new(),
            history: History::new(),
            solid_node,
            blend_node,
        }
    }

    pub fn blend_factor(&self) -> f64 {
        self.graph
            .node(self.blend_node)
            .and_then(|n| n.params.iter().find(|(k, _)| k == "factor"))
            .and_then(|(_, v)| match v {
                Value::F64(f) => Some(*f),
                _ => None,
            })
            .unwrap_or(0.35)
    }

    pub fn set_blend_factor(&mut self, factor: f64) -> Result<(), String> {
        if !factor.is_finite() {
            return Err("nodegraph blend factor must be finite".to_string());
        }
        let clamped = factor.clamp(0.0, 1.0);
        let cmd = Box::new(SetParamCmd {
            node: self.blend_node,
            name: "factor".to_string(),
            new_value: Value::F64(clamped),
            old_value: None,
        });
        self.history
            .run(&mut self.graph, cmd)
            .map_err(|e| format!("nodegraph edit failed: {e}"))
    }

    pub fn cycle_blend_factor(&mut self) -> Result<f64, String> {
        const STEPS: [f64; 4] = [0.20, 0.45, 0.70, 0.90];
        let cur = self.blend_factor();
        let next = STEPS
            .iter()
            .copied()
            .find(|&s| s > cur + 0.04)
            .unwrap_or(STEPS[0]);
        self.set_blend_factor(next)?;
        Ok(next)
    }

    pub fn solid_luma(&self) -> f64 {
        self.graph
            .node(self.solid_node)
            .and_then(|n| n.params.iter().find(|(k, _)| k == "value"))
            .and_then(|(_, v)| match v {
                Value::F64(f) => Some(*f),
                _ => None,
            })
            .unwrap_or(0.72)
    }

    pub fn set_solid_luma(&mut self, luma: f64) -> Result<(), String> {
        if !luma.is_finite() {
            return Err("nodegraph solid luma must be finite".to_string());
        }
        let clamped = luma.clamp(0.0, 1.0);
        let cmd = Box::new(SetParamCmd {
            node: self.solid_node,
            name: "value".to_string(),
            new_value: Value::F64(clamped),
            old_value: None,
        });
        self.history
            .run(&mut self.graph, cmd)
            .map_err(|e| format!("nodegraph solid edit failed: {e}"))
    }

    pub fn cycle_solid_luma(&mut self) -> Result<f64, String> {
        const STEPS: [f64; 4] = [0.25, 0.50, 0.72, 0.95];
        let cur = self.solid_luma();
        let next = STEPS
            .iter()
            .copied()
            .find(|&s| s > cur + 0.04)
            .unwrap_or(STEPS[0]);
        self.set_solid_luma(next)?;
        Ok(next)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        self.history
            .undo(&mut self.graph)
            .map_err(|e| format!("nodegraph undo failed: {e}"))
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        self.history
            .redo(&mut self.graph)
            .map_err(|e| format!("nodegraph redo failed: {e}"))
    }

    pub fn undo_len(&self) -> usize {
        self.history.undo_len()
    }

    pub fn redo_len(&self) -> usize {
        self.history.redo_len()
    }

    pub fn node_count(&self) -> usize {
        self.graph.nodes().count()
    }

    pub fn eval_calls(&self) -> u64 {
        self.evaluator.stats().calls
    }

    pub fn evaluate_rgba(&mut self, tint: [u8; 4]) -> Result<Vec<[u8; 4]>, String> {
        let out = self
            .evaluator
            .evaluate(&self.graph, &self.registry, (self.blend_node, "out"))
            .map_err(|e| format!("nodegraph evaluation failed: {e}"))?;
        let Value::Image(img) = out else {
            return Err("nodegraph blend node did not produce an image".to_string());
        };
        let tr = f32::from(tint[0]);
        let tg = f32::from(tint[1]);
        let tb = f32::from(tint[2]);
        Ok(img
            .pixels
            .into_iter()
            .map(|luma| {
                let s = luma.clamp(0.0, 1.0);
                let r = (24.0 + s * tr * 0.92).round().clamp(0.0, 255.0) as u8;
                let g = (28.0 + s * tg * 0.92).round().clamp(0.0, 255.0) as u8;
                let b = (36.0 + s * tb * 0.92).round().clamp(0.0, 255.0) as u8;
                [r, g, b, 255]
            })
            .collect())
    }
}

pub const SESSION_HEADER: &str = "BSSESSION 1";

/// Unified cross-studio workspace snapshot (`BSSESSION 1`) persisted cleanly with zero external deps.
#[derive(Clone, Debug, PartialEq)]
pub struct StudioSessionData {
    pub active_studio_idx: usize,
    pub biome: LevelBiome,
    pub sun_angle_idx: usize,
    pub cad_solid_idx: usize,
    pub cad_fillet_r_m: f32,
    pub geo_preset_idx: usize,
    pub geo_elev_scale: f32,
    pub audio_bpm: f32,
    pub audio_stereo: bool,
    pub audio_steps: [[bool; 16]; 4],
    pub audio_muted: [bool; 4],
    pub audio_gain: [f32; 4],
    pub audio_fx: AudioMasterFx,
    pub media_playhead_sec: f32,
    pub nodegraph_blend: f64,
    pub nodegraph_solid: f64,
}

impl StudioSessionData {
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(SESSION_HEADER);
        out.push('\n');
        out.push_str(&format!("studio={}\n", self.active_studio_idx));
        out.push_str(&format!("biome={}\n", self.biome.as_str()));
        out.push_str(&format!("sun={}\n", self.sun_angle_idx));
        out.push_str(&format!("cad_solid={}\n", self.cad_solid_idx));
        out.push_str(&format!("cad_fillet={:.6}\n", self.cad_fillet_r_m));
        out.push_str(&format!("geo_preset={}\n", self.geo_preset_idx));
        out.push_str(&format!("geo_elev={:.6}\n", self.geo_elev_scale));
        out.push_str(&format!("audio_bpm={:.4}\n", self.audio_bpm));
        out.push_str(&format!("audio_stereo={}\n", if self.audio_stereo { 1 } else { 0 }));
        out.push_str(&format!(
            "audio_muted={},{},{},{}\n",
            u8::from(self.audio_muted[0]),
            u8::from(self.audio_muted[1]),
            u8::from(self.audio_muted[2]),
            u8::from(self.audio_muted[3])
        ));
        out.push_str(&format!(
            "audio_gain={:.4},{:.4},{:.4},{:.4}\n",
            self.audio_gain[0], self.audio_gain[1], self.audio_gain[2], self.audio_gain[3]
        ));
        out.push_str(&format!("audio_fx={}\n", self.audio_fx.as_str()));
        for (t, row) in self.audio_steps.iter().enumerate() {
            let bits: String = row.iter().map(|&on| if on { '1' } else { '0' }).collect();
            out.push_str(&format!("audio_step_{t}={bits}\n"));
        }
        out.push_str(&format!("media_playhead={:.6}\n", self.media_playhead_sec));
        out.push_str(&format!("nodegraph_blend={:.6}\n", self.nodegraph_blend));
        out.push_str(&format!("nodegraph_solid={:.6}\n", self.nodegraph_solid));
        out
    }

    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let Some(first) = lines.next() else {
            return Err("empty session file".to_string());
        };
        if first != SESSION_HEADER {
            return Err(format!("invalid session header '{first}' (expected '{SESSION_HEADER}')"));
        }

        let mut data = Self {
            active_studio_idx: 0,
            biome: LevelBiome::Alpine,
            sun_angle_idx: 0,
            cad_solid_idx: 0,
            cad_fillet_r_m: 0.012,
            geo_preset_idx: 0,
            geo_elev_scale: 18.0,
            audio_bpm: 120.0,
            audio_stereo: true,
            audio_steps: [[false; 16]; 4],
            audio_muted: [false; 4],
            audio_gain: [1.0; 4],
            audio_fx: AudioMasterFx::Clean,
            media_playhead_sec: 2.0,
            nodegraph_blend: 0.35,
            nodegraph_solid: 0.72,
        };

        for line in lines {
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!("malformed session line '{line}'"));
            };
            match k {
                "studio" => {
                    let idx: usize = v.parse().map_err(|_| format!("bad studio '{v}'"))?;
                    if idx >= 9 {
                        return Err(format!("studio index {idx} out of range"));
                    }
                    data.active_studio_idx = idx;
                }
                "biome" => {
                    data.biome = LevelBiome::parse(v)
                        .map_err(|e| format!("unknown session biome '{v}': {e}"))?;
                }
                "sun" => {
                    data.sun_angle_idx = v.parse().map_err(|_| format!("bad sun '{v}'"))?;
                }
                "cad_solid" => {
                    data.cad_solid_idx = v.parse().map_err(|_| format!("bad cad_solid '{v}'"))?;
                }
                "cad_fillet" => {
                    data.cad_fillet_r_m = parse_finite_f32(v, k)?;
                }
                "geo_preset" => {
                    data.geo_preset_idx = v.parse().map_err(|_| format!("bad geo_preset '{v}'"))?;
                }
                "geo_elev" => {
                    data.geo_elev_scale = parse_finite_f32(v, k)?;
                }
                "audio_bpm" => {
                    data.audio_bpm = parse_finite_f32(v, k)?.clamp(40.0, 240.0);
                }
                "audio_stereo" => {
                    data.audio_stereo = match v {
                        "1" => true,
                        "0" => false,
                        _ => return Err(format!("invalid audio_stereo '{v}'")),
                    };
                }
                "audio_muted" => {
                    let parts: Vec<&str> = v.split(',').collect();
                    if parts.len() != 4 {
                        return Err("audio_muted must have 4 entries".to_string());
                    }
                    for (i, p) in parts.iter().enumerate() {
                        data.audio_muted[i] = match *p {
                            "1" => true,
                            "0" => false,
                            _ => return Err(format!("invalid mute flag '{p}'")),
                        };
                    }
                }
                "audio_gain" => {
                    let parts: Vec<&str> = v.split(',').collect();
                    if parts.len() != 4 {
                        return Err("audio_gain must have 4 entries".to_string());
                    }
                    for (i, p) in parts.iter().enumerate() {
                        data.audio_gain[i] = parse_finite_f32(p, "audio_gain")?.clamp(0.0, 1.5);
                    }
                }
                "audio_step_0" | "audio_step_1" | "audio_step_2" | "audio_step_3" => {
                    let t: usize = k["audio_step_".len()..]
                        .parse()
                        .map_err(|_| format!("bad step key '{k}'"))?;
                    if v.len() != 16 || !v.bytes().all(|b| b == b'0' || b == b'1') {
                        return Err(format!("invalid 16-step bitstring '{v}'"));
                    }
                    for (s, ch) in v.bytes().enumerate() {
                        data.audio_steps[t][s] = ch == b'1';
                    }
                }
                "audio_fx" => {
                    data.audio_fx = AudioMasterFx::parse(v)?;
                }
                "media_playhead" => {
                    data.media_playhead_sec = parse_finite_f32(v, k)?.max(0.0);
                }
                "nodegraph_blend" => {
                    let f: f64 = v.parse().map_err(|_| format!("bad float '{v}'"))?;
                    if !f.is_finite() {
                        return Err("non-finite nodegraph_blend".to_string());
                    }
                    data.nodegraph_blend = f.clamp(0.0, 1.0);
                }
                "nodegraph_solid" => {
                    let f: f64 = v.parse().map_err(|_| format!("bad float '{v}'"))?;
                    if !f.is_finite() {
                        return Err("non-finite nodegraph_solid".to_string());
                    }
                    data.nodegraph_solid = f.clamp(0.0, 1.0);
                }
                other => return Err(format!("unknown session key '{other}'")),
            }
        }
        Ok(data)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create session dir: {e}"))?;
        }
        std::fs::write(path, self.to_text().as_bytes())
            .map_err(|e| format!("failed to save session {}: {e}", path.display()))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read session {}: {e}", path.display()))?;
        Self::from_text(&text)
    }
}

fn parse_finite_f32(raw: &str, name: &str) -> Result<f32, String> {
    let v: f32 = raw
        .parse()
        .map_err(|_| format!("invalid float for {name}: '{raw}'"))?;
    if !v.is_finite() {
        return Err(format!("non-finite float for {name}: '{raw}'"));
    }
    Ok(v)
}

/// Versioned CSV logger for Win32 input-to-present latency and stylus pressure (`Nodes 1.1`/`2.2`).
pub struct LatencyCsvLogger {
    writer: BufWriter<File>,
}

impl LatencyCsvLogger {
    pub fn create(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create latency log dir: {e}"))?;
        }
        let file = File::create(path)
            .map_err(|e| format!("failed to create latency log {}: {e}", path.display()))?;
        let mut writer = BufWriter::new(file);
        writeln!(writer, "version,sample_idx,latency_ms,pen_pressure,pen_active")
            .map_err(|e| format!("failed to write CSV header: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("failed to flush CSV header: {e}"))?;
        Ok(Self { writer })
    }

    pub fn log_sample(
        &mut self,
        sample_idx: u64,
        latency_ms: f32,
        pen_pressure: f32,
        pen_active: bool,
    ) -> Result<(), String> {
        let lat = if latency_ms.is_finite() {
            latency_ms.max(0.0)
        } else {
            0.0
        };
        let pres = if pen_pressure.is_finite() {
            pen_pressure.clamp(0.0, 1.0)
        } else {
            1.0
        };
        writeln!(
            self.writer,
            "1,{sample_idx},{lat:.3},{pres:.3},{}",
            u8::from(pen_active)
        )
        .map_err(|e| format!("failed to write latency CSV sample: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("failed to flush latency CSV sample: {e}"))
    }
}

pub const GAME_PKG_HEADER: &str = "BSGAMEPKG 1";
pub const EXPORT_MANIFEST_SCHEMA_VERSION: u64 = 1;

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    asset_db::fnv1a_64(bytes)
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn as_obj(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn field(&self, key: &str) -> Option<&JsonValue> {
        self.as_obj()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) if *n >= 0.0 && n.fract() == 0.0 && *n <= u64::MAX as f64 => {
                Some(*n as u64)
            }
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("unexpected end of JSON".to_string());
        };
        match b {
            b'n' => self.parse_lit(b"null", JsonValue::Null),
            b't' => self.parse_lit(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_lit(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected JSON byte '{}'", other as char)),
        }
    }

    fn parse_lit(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid JSON literal".to_string())
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("expected '\"'".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err("unterminated escape in JSON string".to_string());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = self
                            .bytes
                            .get(self.pos..self.pos + 4)
                            .ok_or("incomplete \\u escape")?;
                        let hex_str = std::str::from_utf8(hex).map_err(|_| "bad utf8")?;
                        let code = u32::from_str_radix(hex_str, 16)
                            .map_err(|_| "invalid \\u hex escape")?;
                        let ch = char::from_u32(code).ok_or("invalid unicode scalar")?;
                        out.push(ch);
                        self.pos += 4;
                    }
                    _ => return Err("invalid JSON escape sequence".to_string()),
                }
            } else {
                let start = self.pos - 1;
                let s = std::str::from_utf8(&self.bytes[start..])
                    .map_err(|_| "invalid UTF-8 in JSON string")?;
                let ch = s.chars().next().ok_or("empty char")?;
                self.pos = start + ch.len_utf8();
                out.push(ch);
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number utf8")?;
        let n: f64 = s.parse().map_err(|_| format!("invalid JSON number '{s}'"))?;
        if !n.is_finite() {
            return Err("non-finite JSON number".to_string());
        }
        Ok(JsonValue::Number(n))
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err("expected ',' or ']' in JSON array".to_string()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut fields = Vec::new();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("expected ':' in JSON object".to_string());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            fields.push((key, val));
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(fields));
                }
                _ => return Err("expected ',' or '}' in JSON object".to_string()),
            }
        }
    }
}

pub fn parse_json_str(src: &str) -> Result<JsonValue, String> {
    let mut p = JsonParser::new(src);
    let v = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err("trailing characters after JSON value".to_string());
    }
    Ok(v)
}

fn validate_pkg_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains(':')
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("unsafe relative path in manifest: '{rel}'"));
    }
    let mut target = PathBuf::new();
    for seg in rel.split('/') {
        target.push(seg);
    }
    Ok(target)
}

/// Verifies a self-contained portable game package created by `export_portable_game_package`
/// (`PACKAGE_MANIFEST.txt` header `BSGAMEPKG 1`, exact byte lengths, `fnv1a64` hashes, relative paths,
/// relocatable `launch_playtest.bat`, and `export_manifest.json` SHA-256 inventory).
pub fn verify_portable_game_package(pkg_dir: &Path) -> Result<usize, String> {
    let manifest_path = pkg_dir.join("PACKAGE_MANIFEST.txt");
    let manifest_txt = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let mut lines = manifest_txt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return Err("empty PACKAGE_MANIFEST.txt".to_string());
    };
    if header != GAME_PKG_HEADER {
        return Err(format!(
            "invalid package manifest header '{header}' (expected '{GAME_PKG_HEADER}')"
        ));
    }

    let mut verified_count = 0usize;
    for line in lines {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 3 {
            return Err(format!("malformed package manifest entry '{line}'"));
        }
        let rel = parts[0];
        let rel_pb = validate_pkg_rel_path(rel)?;
        let expected_size: usize = parts[1]
            .parse()
            .map_err(|_| format!("bad size '{}' for '{rel}'", parts[1]))?;
        let expected_hash = parts[2];

        let target = pkg_dir.join(rel_pb);
        let bytes = std::fs::read(&target)
            .map_err(|e| format!("missing package file '{}': {e}", target.display()))?;
        if bytes.len() != expected_size {
            return Err(format!(
                "size mismatch for '{rel}': expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let got_hash = format!("{:016x}", fnv1a64(&bytes));
        if got_hash != expected_hash {
            return Err(format!(
                "checksum mismatch for '{rel}': expected {expected_hash}, got {got_hash}"
            ));
        }
        verified_count += 1;
    }

    if verified_count < 5 {
        return Err(format!(
            "incomplete portable game package: only {verified_count} verified files (expected >= 5)"
        ));
    }

    let bat_path = pkg_dir.join("launch_playtest.bat");
    let bat = std::fs::read_to_string(&bat_path)
        .map_err(|e| format!("missing launcher script {}: {e}", bat_path.display()))?;
    if !bat.contains("%~dp0") {
        return Err("launch_playtest.bat must use relocatable %~dp0 paths".to_string());
    }
    if !bat.contains("broadsword-game.exe") || bat.contains("broadsword-studio.exe") {
        return Err("launch_playtest.bat must launch broadsword-game.exe (not broadsword-studio.exe)".to_string());
    }
    let has_drive_path = bat.as_bytes().windows(2).any(|w| {
        w[0].is_ascii_alphabetic() && w[1] == b':'
    });
    if has_drive_path {
        return Err("launch_playtest.bat must not contain hardcoded drive letters".to_string());
    }
    if pkg_dir.join("broadsword-studio.exe").exists() {
        return Err("portable game package must not bundle broadsword-studio.exe".to_string());
    }

    let json_path = pkg_dir.join("export_manifest.json");
    let json_txt = std::fs::read_to_string(&json_path)
        .map_err(|e| format!("missing {}: {e}", json_path.display()))?;
    let json = parse_json_str(&json_txt)
        .map_err(|e| format!("invalid export_manifest.json: {e}"))?;
    let schema = json
        .field("schema_version")
        .and_then(JsonValue::as_u64)
        .ok_or("export_manifest.json missing integer schema_version")?;
    if schema != EXPORT_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported export_manifest.json schema_version {schema}"
        ));
    }
    let exe_obj = json
        .field("executable")
        .ok_or("export_manifest.json missing executable object")?;
    if exe_obj.field("present").and_then(JsonValue::as_bool) != Some(true) {
        return Err("export_manifest.json executable.present must be true".to_string());
    }
    if exe_obj.field("package_path").and_then(JsonValue::as_str) != Some("broadsword-game.exe") {
        return Err("export_manifest.json executable.package_path must be broadsword-game.exe".to_string());
    }
    let is_authored = json
        .field("is_authored_scene")
        .and_then(JsonValue::as_bool)
        .ok_or("export_manifest.json missing boolean is_authored_scene")?;
    let is_demo = json
        .field("is_demo_fallback")
        .and_then(JsonValue::as_bool)
        .ok_or("export_manifest.json missing boolean is_demo_fallback")?;
    if is_authored == is_demo {
        return Err("export_manifest.json is_authored_scene must be !is_demo_fallback".to_string());
    }
    let assets = json
        .field("assets")
        .and_then(JsonValue::as_array)
        .ok_or("export_manifest.json missing assets array")?;
    if assets.len() < 5 {
        return Err("export_manifest.json assets inventory incomplete".to_string());
    }
    for entry in assets {
        let rel = entry
            .field("path")
            .and_then(JsonValue::as_str)
            .ok_or("export_manifest.json asset missing path")?;
        let expected_sha = entry
            .field("sha256")
            .and_then(JsonValue::as_str)
            .ok_or("export_manifest.json asset missing sha256")?;
        let expected_size = entry
            .field("size_bytes")
            .and_then(JsonValue::as_u64)
            .ok_or("export_manifest.json asset missing size_bytes")? as usize;
        let rel_pb = validate_pkg_rel_path(rel)?;
        let bytes = std::fs::read(pkg_dir.join(rel_pb))
            .map_err(|e| format!("missing manifest asset '{rel}': {e}"))?;
        if bytes.len() != expected_size {
            return Err(format!(
                "export_manifest.json size mismatch for '{rel}': expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let actual_sha = asset_db::sha256_hex(&bytes);
        if actual_sha != expected_sha {
            return Err(format!(
                "export_manifest.json sha256 mismatch for '{rel}': expected {expected_sha}, got {actual_sha}"
            ));
        }
    }

    Ok(verified_count)
}

pub const LATENCY_CSV_HEADER: &str = "version,sample_idx,latency_ms,pen_pressure,pen_active";

/// Summary statistics from a `--log-latency` CSV capture (`Nodes 1.1`/`2.2`).
#[derive(Clone, Debug, PartialEq)]
pub struct LatencyCsvReport {
    pub sample_count: usize,
    pub pen_active_count: usize,
    pub min_pressure: f32,
    pub max_pressure: f32,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub within_budget_16ms: bool,
}

impl LatencyCsvReport {
    pub fn summary_line(&self) -> String {
        format!(
            "latency_ok samples={} pen_active={} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} budget_16ms={}",
            self.sample_count,
            self.pen_active_count,
            self.p50_ms,
            self.p95_ms,
            self.p99_ms,
            self.max_ms,
            self.within_budget_16ms
        )
    }
}

pub fn analyze_latency_csv_text(text: &str) -> Result<LatencyCsvReport, String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return Err("empty latency CSV".to_string());
    };
    if header != LATENCY_CSV_HEADER {
        return Err(format!(
            "invalid latency CSV header '{header}' (expected '{LATENCY_CSV_HEADER}')"
        ));
    }

    let mut latencies: Vec<f32> = Vec::new();
    let mut pen_active_count = 0usize;
    let mut min_pressure = f32::INFINITY;
    let mut max_pressure = f32::NEG_INFINITY;

    for (row_idx, line) in lines.enumerate() {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() != 5 {
            return Err(format!("malformed CSV row {}: '{line}'", row_idx + 1));
        }
        if cols[0] != "1" {
            return Err(format!("unsupported latency CSV version '{}'", cols[0]));
        }
        let _: u64 = cols[1]
            .parse()
            .map_err(|_| format!("invalid sample_idx '{}' at row {}", cols[1], row_idx + 1))?;
        let lat: f32 = cols[2]
            .parse()
            .map_err(|_| format!("invalid latency_ms '{}' at row {}", cols[2], row_idx + 1))?;
        if !lat.is_finite() || lat < 0.0 {
            return Err(format!("invalid negative/non-finite latency_ms '{lat}'"));
        }
        let pres: f32 = cols[3]
            .parse()
            .map_err(|_| format!("invalid pen_pressure '{}' at row {}", cols[3], row_idx + 1))?;
        if !pres.is_finite() || !(0.0..=1.0).contains(&pres) {
            return Err(format!("pen_pressure '{pres}' out of 0.0..=1.0 range"));
        }
        let pen_active = match cols[4] {
            "1" => true,
            "0" => false,
            other => return Err(format!("invalid pen_active flag '{other}'")),
        };

        if pen_active {
            pen_active_count += 1;
        }
        min_pressure = min_pressure.min(pres);
        max_pressure = max_pressure.max(pres);
        latencies.push(lat);
    }

    if latencies.is_empty() {
        return Err("latency CSV contains zero data samples".to_string());
    }

    latencies.sort_by(f32::total_cmp);
    let n = latencies.len();
    let pct = |p: f64| -> f32 {
        let idx = ((p * (n - 1) as f64).ceil() as usize).min(n - 1);
        latencies[idx]
    };
    let p50_ms = pct(0.50);
    let p95_ms = pct(0.95);
    let p99_ms = pct(0.99);
    let max_ms = latencies[n - 1];

    Ok(LatencyCsvReport {
        sample_count: n,
        pen_active_count,
        min_pressure,
        max_pressure,
        p50_ms,
        p95_ms,
        p99_ms,
        max_ms,
        within_budget_16ms: p99_ms <= 16.67,
    })
}

pub fn analyze_latency_csv_path(path: &Path) -> Result<LatencyCsvReport, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read latency CSV {}: {e}", path.display()))?;
    analyze_latency_csv_text(&text)
}
