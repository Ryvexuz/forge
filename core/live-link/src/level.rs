//! Shared portable level interchange format (`BSLEVEL 1`) bridging `desktop-studio`,
//! `game-editor`, and `game-runtime` (`broadsword-game --level <path>`) under ADR 0004.

use std::fmt;
use std::fs;
use std::path::Path;

pub const LEVEL_HEADER: &str = "BSLEVEL 1";
pub const MAX_LEVEL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_LEVEL_ENTITIES: usize = 10_000;
pub const MAX_LEVEL_STAMPS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LevelEntityKind {
    PlayerSpawn,
    Crystal,
    PatrolDrone,
    Prop,
}

impl LevelEntityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlayerSpawn => "spawn",
            Self::Crystal => "crystal",
            Self::PatrolDrone => "drone",
            Self::Prop => "prop",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, LevelError> {
        match raw {
            "spawn" => Ok(Self::PlayerSpawn),
            "crystal" => Ok(Self::Crystal),
            "drone" => Ok(Self::PatrolDrone),
            "prop" => Ok(Self::Prop),
            _ => Err(LevelError::Malformed(format!("unknown entity kind '{raw}'"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LevelEntity {
    pub id: u64,
    pub name: String,
    pub kind: LevelEntityKind,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub speed: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SculptStamp {
    pub center: [f32; 3],
    pub radius: f32,
    pub delta_y: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayableLevel {
    pub version: u32,
    pub name: String,
    pub terrain_world_size: f32,
    pub terrain_height_scale: f32,
    pub player_spawn: [f32; 3],
    pub entities: Vec<LevelEntity>,
    pub sculpt_stamps: Vec<SculptStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LevelError {
    InvalidHeader(String),
    UnsupportedVersion(u32),
    InvalidName(String),
    NonFinite(String),
    OutOfRange(String),
    LimitExceeded(String),
    Malformed(String),
    Io(String),
}

impl fmt::Display for LevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader(s) => write!(f, "invalid level header: {s}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported level version: {v}"),
            Self::InvalidName(s) => write!(f, "invalid level/entity name: {s}"),
            Self::NonFinite(s) => write!(f, "non-finite float in {s}"),
            Self::OutOfRange(s) => write!(f, "out-of-range level parameter: {s}"),
            Self::LimitExceeded(s) => write!(f, "level resource limit exceeded: {s}"),
            Self::Malformed(s) => write!(f, "malformed level record: {s}"),
            Self::Io(s) => write!(f, "level I/O error: {s}"),
        }
    }
}

impl std::error::Error for LevelError {}

impl Default for PlayableLevel {
    fn default() -> Self {
        Self::new("untitled")
    }
}

impl PlayableLevel {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: 1,
            name: name.into(),
            terrain_world_size: 96.0,
            terrain_height_scale: 10.0,
            player_spawn: [0.0, 4.0, 28.0],
            entities: Vec::new(),
            sculpt_stamps: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), LevelError> {
        if self.version != 1 {
            return Err(LevelError::UnsupportedVersion(self.version));
        }
        validate_safe_name(&self.name)?;
        if !self.terrain_world_size.is_finite() || self.terrain_world_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "terrain_world_size must be finite and > 0".into(),
            ));
        }
        if !self.terrain_height_scale.is_finite() || self.terrain_height_scale < 0.0 {
            return Err(LevelError::OutOfRange(
                "terrain_height_scale must be finite and >= 0".into(),
            ));
        }
        check_vec3("player_spawn", self.player_spawn)?;
        if self.entities.len() > MAX_LEVEL_ENTITIES {
            return Err(LevelError::LimitExceeded(format!(
                "entities count {} > {MAX_LEVEL_ENTITIES}",
                self.entities.len()
            )));
        }
        if self.sculpt_stamps.len() > MAX_LEVEL_STAMPS {
            return Err(LevelError::LimitExceeded(format!(
                "sculpt_stamps count {} > {MAX_LEVEL_STAMPS}",
                self.sculpt_stamps.len()
            )));
        }
        for (idx, st) in self.sculpt_stamps.iter().enumerate() {
            check_vec3("stamp.center", st.center)?;
            if !st.radius.is_finite() || st.radius <= 0.0 {
                return Err(LevelError::OutOfRange(format!(
                    "stamp[{idx}].radius must be finite and > 0"
                )));
            }
            if !st.delta_y.is_finite() {
                return Err(LevelError::NonFinite(format!("stamp[{idx}].delta_y")));
            }
        }
        for (idx, e) in self.entities.iter().enumerate() {
            validate_safe_name(&e.name)?;
            check_vec3("entity.pos", e.pos)?;
            if !e.yaw.is_finite() {
                return Err(LevelError::NonFinite(format!("entity[{idx}].yaw")));
            }
            if !e.speed.is_finite() || e.speed < 0.0 {
                return Err(LevelError::OutOfRange(format!(
                    "entity[{idx}].speed must be finite and >= 0"
                )));
            }
        }
        Ok(())
    }

    pub fn to_text(&self) -> Result<String, LevelError> {
        self.validate()?;
        let mut out = String::new();
        out.push_str(LEVEL_HEADER);
        out.push('\n');
        out.push_str(&format!(
            "world,{},{:.6},{:.6},{:.6},{:.6},{:.6}\n",
            self.name,
            self.terrain_world_size,
            self.terrain_height_scale,
            self.player_spawn[0],
            self.player_spawn[1],
            self.player_spawn[2],
        ));
        for st in &self.sculpt_stamps {
            out.push_str(&format!(
                "stamp,{:.6},{:.6},{:.6},{:.6},{:.6}\n",
                st.center[0], st.center[1], st.center[2], st.radius, st.delta_y
            ));
        }
        for e in &self.entities {
            out.push_str(&format!(
                "entity,{},{},{},{:.6},{:.6},{:.6},{:.6},{:.6}\n",
                e.id,
                e.kind.as_str(),
                e.name,
                e.pos[0],
                e.pos[1],
                e.pos[2],
                e.yaw,
                e.speed,
            ));
        }
        Ok(out)
    }

    pub fn from_text(input: &str) -> Result<Self, LevelError> {
        if input.len() > MAX_LEVEL_BYTES {
            return Err(LevelError::LimitExceeded(format!(
                "level payload {} bytes exceeds {MAX_LEVEL_BYTES}",
                input.len()
            )));
        }
        let mut lines = input.lines();
        let header = lines
            .next()
            .ok_or_else(|| LevelError::InvalidHeader("empty level file".into()))?
            .trim_end_matches('\r');
        let Some(ver_str) = header.strip_prefix("BSLEVEL ") else {
            return Err(LevelError::InvalidHeader(header.to_string()));
        };
        let version: u32 = ver_str
            .parse()
            .map_err(|_| LevelError::InvalidHeader(header.to_string()))?;
        if version != 1 {
            return Err(LevelError::UnsupportedVersion(version));
        }

        let mut seen_world = false;
        let mut level = PlayableLevel::new("untitled");
        level.version = version;

        for (line_idx, raw_line) in lines.enumerate() {
            let line_no = line_idx + 2;
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split(',').collect();
            match cols.first().copied() {
                Some("world") => {
                    if cols.len() != 7 || seen_world {
                        return Err(LevelError::Malformed(format!("line {line_no}: invalid world")));
                    }
                    seen_world = true;
                    validate_safe_name(cols[1])?;
                    level.name = cols[1].to_string();
                    level.terrain_world_size = parse_f32(cols[2], "terrain_world_size", line_no)?;
                    level.terrain_height_scale =
                        parse_f32(cols[3], "terrain_height_scale", line_no)?;
                    level.player_spawn = [
                        parse_f32(cols[4], "spawn.x", line_no)?,
                        parse_f32(cols[5], "spawn.y", line_no)?,
                        parse_f32(cols[6], "spawn.z", line_no)?,
                    ];
                }
                Some("stamp") => {
                    if cols.len() != 6 {
                        return Err(LevelError::Malformed(format!("line {line_no}: invalid stamp")));
                    }
                    if level.sculpt_stamps.len() >= MAX_LEVEL_STAMPS {
                        return Err(LevelError::LimitExceeded("too many sculpt stamps".into()));
                    }
                    level.sculpt_stamps.push(SculptStamp {
                        center: [
                            parse_f32(cols[1], "stamp.x", line_no)?,
                            parse_f32(cols[2], "stamp.y", line_no)?,
                            parse_f32(cols[3], "stamp.z", line_no)?,
                        ],
                        radius: parse_f32(cols[4], "stamp.radius", line_no)?,
                        delta_y: parse_f32(cols[5], "stamp.delta_y", line_no)?,
                    });
                }
                Some("entity") => {
                    if cols.len() != 9 {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: invalid entity"
                        )));
                    }
                    if level.entities.len() >= MAX_LEVEL_ENTITIES {
                        return Err(LevelError::LimitExceeded("too many entities".into()));
                    }
                    let id: u64 = cols[1].parse().map_err(|_| {
                        LevelError::Malformed(format!("line {line_no}: invalid entity id"))
                    })?;
                    let kind = LevelEntityKind::parse(cols[2])?;
                    validate_safe_name(cols[3])?;
                    level.entities.push(LevelEntity {
                        id,
                        kind,
                        name: cols[3].to_string(),
                        pos: [
                            parse_f32(cols[4], "entity.x", line_no)?,
                            parse_f32(cols[5], "entity.y", line_no)?,
                            parse_f32(cols[6], "entity.z", line_no)?,
                        ],
                        yaw: parse_f32(cols[7], "entity.yaw", line_no)?,
                        speed: parse_f32(cols[8], "entity.speed", line_no)?,
                    });
                }
                _ => {
                    return Err(LevelError::Malformed(format!(
                        "line {line_no}: unknown record `{}`",
                        cols[0]
                    )));
                }
            }
        }
        if !seen_world {
            return Err(LevelError::Malformed("missing `world` record".into()));
        }
        level.validate()?;
        Ok(level)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), LevelError> {
        let text = self.to_text()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| LevelError::Io(e.to_string()))?;
        }
        fs::write(path, text.as_bytes()).map_err(|e| LevelError::Io(e.to_string()))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, LevelError> {
        let meta = fs::metadata(path).map_err(|e| LevelError::Io(e.to_string()))?;
        if meta.len() as usize > MAX_LEVEL_BYTES {
            return Err(LevelError::LimitExceeded(format!(
                "level file {} exceeds {MAX_LEVEL_BYTES} bytes",
                path.display()
            )));
        }
        let text = fs::read_to_string(path).map_err(|e| LevelError::Io(e.to_string()))?;
        Self::from_text(&text)
    }
}

fn validate_safe_name(name: &str) -> Result<(), LevelError> {
    if name.is_empty() || name.len() > 128 {
        return Err(LevelError::InvalidName(
            "name must be 1..=128 characters".into(),
        ));
    }
    if name.contains([',', '\n', '\r', '\0']) {
        return Err(LevelError::InvalidName(format!(
            "forbidden character in name '{name}'"
        )));
    }
    Ok(())
}

fn check_vec3(field: &str, v: [f32; 3]) -> Result<(), LevelError> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return Err(LevelError::NonFinite(field.to_string()));
    }
    Ok(())
}

fn parse_f32(raw: &str, field: &str, line_no: usize) -> Result<f32, LevelError> {
    let val: f32 = raw
        .parse()
        .map_err(|_| LevelError::Malformed(format!("line {line_no}: bad float '{raw}' in {field}")))?;
    if !val.is_finite() {
        return Err(LevelError::NonFinite(format!("line {line_no}: {field}")));
    }
    Ok(val)
}
