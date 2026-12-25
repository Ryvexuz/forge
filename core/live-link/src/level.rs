//! Shared portable level interchange format (`BSLEVEL 1`) bridging `desktop-studio`,
//! `game-editor`, and `game-runtime` (`broadsword-game --level <path>`) under ADR 0004.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;

pub mod grid_registration;
pub use grid_registration::{GridRegistration, MappedLevelPoint};

pub const LEVEL_HEADER: &str = "BSLEVEL 1";
pub const MAX_LEVEL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_LEVEL_ENTITIES: usize = 10_000;
pub const MAX_LEVEL_STAMPS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LevelBiome {
    #[default]
    Alpine,
    Forest,
    Volcanic,
}

impl LevelBiome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alpine => "alpine",
            Self::Forest => "forest",
            Self::Volcanic => "volcanic",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, LevelError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "alpine" => Ok(Self::Alpine),
            "forest" => Ok(Self::Forest),
            "volcanic" => Ok(Self::Volcanic),
            _ => Err(LevelError::Malformed(format!("unknown biome '{raw}'"))),
        }
    }
}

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
    /// Unique, nonzero identity with room for the editor's next ID.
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
pub struct TerrainHeightfield {
    pub ncols: usize,
    pub nrows: usize,
    pub heights: Vec<f32>,
}

impl TerrainHeightfield {
    pub fn sample_bilinear(&self, norm_x: f32, norm_z: f32) -> f32 {
        if self.ncols < 2 || self.nrows < 2 || self.heights.len() != self.ncols * self.nrows {
            return 0.0;
        }
        let fx = norm_x.clamp(0.0, 1.0) * (self.ncols - 1) as f32;
        let fz = norm_z.clamp(0.0, 1.0) * (self.nrows - 1) as f32;
        let ix0 = (fx.floor() as usize).min(self.ncols - 1);
        let iz0 = (fz.floor() as usize).min(self.nrows - 1);
        let ix1 = (ix0 + 1).min(self.ncols - 1);
        let iz1 = (iz0 + 1).min(self.nrows - 1);
        let tx = fx - ix0 as f32;
        let tz = fz - iz0 as f32;

        let h00 = self.heights[iz0 * self.ncols + ix0];
        let h10 = self.heights[iz0 * self.ncols + ix1];
        let h01 = self.heights[iz1 * self.ncols + ix0];
        let h11 = self.heights[iz1 * self.ncols + ix1];
        let top = h00 + (h10 - h00) * tx;
        let bot = h01 + (h11 - h01) * tx;
        top + (bot - top) * tz
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayableLevel {
    pub version: u32,
    pub name: String,
    pub biome: LevelBiome,
    pub terrain_world_size: f32,
    /// Optional north-south (Z) terrain span in metres when the terrain is non-square.
    /// `None` means a square field (`terrain_world_size × terrain_world_size`), matching older
    /// `BSLEVEL 1` files.
    pub terrain_world_size_z: Option<f32>,
    pub terrain_height_scale: f32,
    pub player_spawn: [f32; 3],
    pub entities: Vec<LevelEntity>,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub heightfield: Option<TerrainHeightfield>,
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
    /// A file of the asset table is missing, different or not allowed.
    Asset(String),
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
            Self::Asset(s) => write!(f, "level asset refused: {s}"),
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
            biome: LevelBiome::Alpine,
            terrain_world_size: 96.0,
            terrain_world_size_z: None,
            terrain_height_scale: 10.0,
            player_spawn: [0.0, 4.0, 28.0],
            entities: Vec::new(),
            sculpt_stamps: Vec::new(),
            heightfield: None,
        }
    }

    /// Horizontal terrain extent `(world_size_x, world_size_z)` in metres.
    pub fn terrain_world_extent(&self) -> (f32, f32) {
        (
            self.terrain_world_size,
            self.terrain_world_size_z.unwrap_or(self.terrain_world_size),
        )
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
        if let Some(size_z) = self.terrain_world_size_z
            && (!size_z.is_finite() || size_z <= 0.0)
        {
            return Err(LevelError::OutOfRange(
                "terrain_world_size_z must be finite and > 0".into(),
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
        let mut ids = BTreeSet::new();
        for (idx, e) in self.entities.iter().enumerate() {
            if e.id == 0 || e.id == u64::MAX {
                return Err(LevelError::OutOfRange(format!(
                    "entity[{idx}] has unusable ID {}",
                    e.id
                )));
            }
            if !ids.insert(e.id) {
                return Err(LevelError::Malformed(format!(
                    "duplicate entity ID {}",
                    e.id
                )));
            }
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
        if let Some(ref hf) = self.heightfield {
            if hf.ncols < 2 || hf.nrows < 2 || hf.ncols > 257 || hf.nrows > 257 {
                return Err(LevelError::OutOfRange(format!(
                    "heightfield dimensions {}x{} must be within 2..=257",
                    hf.ncols, hf.nrows
                )));
            }
            if hf.heights.len() != hf.ncols * hf.nrows {
                return Err(LevelError::Malformed(format!(
                    "heightfield length {} != {}x{}",
                    hf.heights.len(),
                    hf.ncols,
                    hf.nrows
                )));
            }
            for (i, &h) in hf.heights.iter().enumerate() {
                if !h.is_finite() {
                    return Err(LevelError::NonFinite(format!("heightfield[{i}]")));
                }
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
            "world,{},{},{:.6},{:.6},{:.6},{:.6}\n",
            self.name,
            positive_decimal(self.terrain_world_size),
            self.terrain_height_scale,
            self.player_spawn[0],
            self.player_spawn[1],
            self.player_spawn[2],
        ));
        if let Some(size_z) = self.terrain_world_size_z
            && size_z != self.terrain_world_size
        {
            out.push_str(&format!("world_size_z,{}\n", positive_decimal(size_z)));
        }
        if self.biome != LevelBiome::Alpine {
            out.push_str(&format!("biome,{}\n", self.biome.as_str()));
        }
        if let Some(ref hf) = self.heightfield {
            out.push_str(&format!("heightfield,{},{}\n", hf.ncols, hf.nrows));
            for r in 0..hf.nrows {
                out.push_str(&format!("hf_row,{r}"));
                for c in 0..hf.ncols {
                    out.push_str(&format!(",{:.6}", hf.heights[r * hf.ncols + c]));
                }
                out.push('\n');
            }
        }
        for st in &self.sculpt_stamps {
            out.push_str(&format!(
                "stamp,{:.6},{:.6},{:.6},{},{:.6}\n",
                st.center[0],
                st.center[1],
                st.center[2],
                positive_decimal(st.radius),
                st.delta_y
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
        let mut seen_world_size_z = false;
        let mut seen_biome = false;
        let mut level = PlayableLevel::new("untitled");
        level.version = version;
        struct PendingHeightfield {
            ncols: usize,
            nrows: usize,
            rows: Vec<Option<Vec<f32>>>,
        }
        let mut pending_hf: Option<PendingHeightfield> = None;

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
                Some("world_size_z") => {
                    if cols.len() != 2 || seen_world_size_z {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: invalid world_size_z"
                        )));
                    }
                    seen_world_size_z = true;
                    level.terrain_world_size_z =
                        Some(parse_f32(cols[1], "terrain_world_size_z", line_no)?);
                }
                Some("biome") => {
                    if cols.len() != 2 || seen_biome {
                        return Err(LevelError::Malformed(format!("line {line_no}: invalid biome")));
                    }
                    seen_biome = true;
                    level.biome = LevelBiome::parse(cols[1])?;
                }
                Some("heightfield") => {
                    if cols.len() != 3 || pending_hf.is_some() {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: invalid heightfield"
                        )));
                    }
                    let ncols: usize = cols[1].parse().map_err(|_| {
                        LevelError::Malformed(format!("line {line_no}: invalid heightfield ncols"))
                    })?;
                    let nrows: usize = cols[2].parse().map_err(|_| {
                        LevelError::Malformed(format!("line {line_no}: invalid heightfield nrows"))
                    })?;
                    if !(2..=257).contains(&ncols) || !(2..=257).contains(&nrows) {
                        return Err(LevelError::OutOfRange(format!(
                            "line {line_no}: heightfield {ncols}x{nrows} outside 2..=257"
                        )));
                    }
                    pending_hf = Some(PendingHeightfield {
                        ncols,
                        nrows,
                        rows: vec![None; nrows],
                    });
                }
                Some("hf_row") => {
                    let Some(ref mut hf_state) = pending_hf else {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: hf_row before heightfield header"
                        )));
                    };
                    if cols.len() != hf_state.ncols + 2 {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: hf_row expected {} values, got {}",
                            hf_state.ncols,
                            cols.len().saturating_sub(2)
                        )));
                    }
                    let row_idx: usize = cols[1].parse().map_err(|_| {
                        LevelError::Malformed(format!("line {line_no}: invalid hf_row index"))
                    })?;
                    if row_idx >= hf_state.nrows || hf_state.rows[row_idx].is_some() {
                        return Err(LevelError::Malformed(format!(
                            "line {line_no}: duplicate or out-of-range hf_row {row_idx}"
                        )));
                    }
                    let mut row_vals = Vec::with_capacity(hf_state.ncols);
                    for (c, tok) in cols[2..].iter().enumerate() {
                        row_vals.push(parse_f32(tok, &format!("hf_row[{row_idx}][{c}]"), line_no)?);
                    }
                    hf_state.rows[row_idx] = Some(row_vals);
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
        if let Some(hf_state) = pending_hf {
            let mut heights = Vec::with_capacity(hf_state.ncols * hf_state.nrows);
            for (r, row_opt) in hf_state.rows.into_iter().enumerate() {
                let row = row_opt.ok_or_else(|| {
                    LevelError::Malformed(format!("missing heightfield hf_row {r}"))
                })?;
                heights.extend(row);
            }
            level.heightfield = Some(TerrainHeightfield {
                ncols: hf_state.ncols,
                nrows: hf_state.nrows,
                heights,
            });
        }
        level.validate()?;
        Ok(level)
    }

    /// Parses an ESRI ASCII Grid (`.asc`) DEM directly into a normalized `PlayableLevel`
    /// with an embedded `TerrainHeightfield` and player spawn placed on the terrain center.
    pub fn from_esri_ascii_dem(
        name: impl Into<String>,
        ascii_grid: &str,
        world_size: f32,
        target_max_height: f32,
    ) -> Result<Self, LevelError> {
        let name = name.into();
        validate_safe_name(&name)?;
        if !world_size.is_finite() || world_size <= 0.0 {
            return Err(LevelError::OutOfRange(
                "world_size must be finite and > 0".into(),
            ));
        }
        if !target_max_height.is_finite() || target_max_height <= 0.0 {
            return Err(LevelError::OutOfRange(
                "target_max_height must be finite and > 0".into(),
            ));
        }

        let mut ncols: Option<usize> = None;
        let mut nrows: Option<usize> = None;
        let mut nodata: f64 = -9999.0;
        let mut raw_values = Vec::new();

        for (line_idx, raw_line) in ascii_grid.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(first) = parts.next() else {
                continue;
            };
            let key = first.to_ascii_lowercase();
            match key.as_str() {
                "ncols" => {
                    let v = parts.next().ok_or_else(|| {
                        LevelError::Malformed(format!("DEM line {}: missing ncols", line_idx + 1))
                    })?;
                    ncols = Some(v.parse().map_err(|_| {
                        LevelError::Malformed(format!("DEM line {}: bad ncols '{v}'", line_idx + 1))
                    })?);
                }
                "nrows" => {
                    let v = parts.next().ok_or_else(|| {
                        LevelError::Malformed(format!("DEM line {}: missing nrows", line_idx + 1))
                    })?;
                    nrows = Some(v.parse().map_err(|_| {
                        LevelError::Malformed(format!("DEM line {}: bad nrows '{v}'", line_idx + 1))
                    })?);
                }
                "xllcorner" | "xllcenter" | "yllcorner" | "yllcenter" | "cellsize" => {
                    let v = parts.next().ok_or_else(|| {
                        LevelError::Malformed(format!("DEM line {}: missing {key}", line_idx + 1))
                    })?;
                    let _: f64 = v.parse().map_err(|_| {
                        LevelError::Malformed(format!("DEM line {}: bad {key} '{v}'", line_idx + 1))
                    })?;
                }
                "nodata_value" => {
                    let v = parts.next().ok_or_else(|| {
                        LevelError::Malformed(format!("DEM line {}: missing nodata", line_idx + 1))
                    })?;
                    nodata = v.parse().map_err(|_| {
                        LevelError::Malformed(format!("DEM line {}: bad nodata '{v}'", line_idx + 1))
                    })?;
                }
                _ => {
                    let v0: f64 = first.parse().map_err(|_| {
                        LevelError::Malformed(format!("DEM line {}: bad token '{first}'", line_idx + 1))
                    })?;
                    raw_values.push(v0);
                    for tok in parts {
                        let v: f64 = tok.parse().map_err(|_| {
                            LevelError::Malformed(format!("DEM line {}: bad cell '{tok}'", line_idx + 1))
                        })?;
                        raw_values.push(v);
                    }
                }
            }
        }

        let src_c = ncols.ok_or_else(|| LevelError::Malformed("DEM missing ncols".into()))?;
        let src_r = nrows.ok_or_else(|| LevelError::Malformed("DEM missing nrows".into()))?;
        if src_c < 2 || src_r < 2 || src_c > 2048 || src_r > 2048 {
            return Err(LevelError::OutOfRange(format!(
                "DEM dimensions {src_c}x{src_r} must be within 2..=2048"
            )));
        }
        if raw_values.len() != src_c * src_r {
            return Err(LevelError::Malformed(format!(
                "DEM expected {} cells ({src_c}x{src_r}), found {}",
                src_c * src_r,
                raw_values.len()
            )));
        }

        build_level_from_dem_cells(
            name,
            src_c,
            src_r,
            nodata,
            raw_values,
            world_size,
            target_max_height,
        )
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

fn build_level_from_dem_cells(
    name: String,
    src_c: usize,
    src_r: usize,
    nodata: f64,
    raw_values: Vec<f64>,
    world_size: f32,
    target_max_height: f32,
) -> Result<PlayableLevel, LevelError> {
    let mut valid_sum = 0.0_f64;
    let mut valid_cnt = 0usize;
    for &v in &raw_values {
        if v.is_finite() && (v - nodata).abs() >= 1e-9 {
            valid_sum += v;
            valid_cnt += 1;
        }
    }
    if valid_cnt == 0 {
        return Err(LevelError::Malformed(
            "DEM contains no valid elevation cells".into(),
        ));
    }
    let mean_v = valid_sum / valid_cnt as f64;
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let clean: Vec<f64> = raw_values
        .into_iter()
        .map(|v| {
            let c = if v.is_finite() && (v - nodata).abs() >= 1e-9 {
                v
            } else {
                mean_v
            };
            min_v = min_v.min(c);
            max_v = max_v.max(c);
            c
        })
        .collect();

    let span = (max_v - min_v).max(1e-6);
    let dst_c = src_c.min(129);
    let dst_r = src_r.min(129);
    let mut heights = Vec::with_capacity(dst_c * dst_r);
    for dz in 0..dst_r {
        let fz = (dz as f64 / (dst_r - 1) as f64) * (src_r - 1) as f64;
        let r0 = (fz.floor() as usize).min(src_r - 1);
        let r1 = (r0 + 1).min(src_r - 1);
        let tz = fz - r0 as f64;
        for dx in 0..dst_c {
            let fx = (dx as f64 / (dst_c - 1) as f64) * (src_c - 1) as f64;
            let c0 = (fx.floor() as usize).min(src_c - 1);
            let c1 = (c0 + 1).min(src_c - 1);
            let tx = fx - c0 as f64;
            let z00 = clean[r0 * src_c + c0];
            let z10 = clean[r0 * src_c + c1];
            let z01 = clean[r1 * src_c + c0];
            let z11 = clean[r1 * src_c + c1];
            let top = z00 + (z10 - z00) * tx;
            let bot = z01 + (z11 - z01) * tx;
            let interp = top + (bot - top) * tz;
            let norm = ((interp - min_v) / span) as f32;
            heights.push(norm * target_max_height);
        }
    }

    let hf = TerrainHeightfield {
        ncols: dst_c,
        nrows: dst_r,
        heights,
    };
    let spawn_y = hf.sample_bilinear(0.5, 0.5);
    let mut level = PlayableLevel::new(name);
    level.terrain_world_size = world_size;
    level.terrain_height_scale = target_max_height;
    level.player_spawn = [0.0, spawn_y, 0.0];
    level.heightfield = Some(hf);
    level.validate()?;
    Ok(level)
}

/// Preserve the six-decimal format except when a strictly positive dimension
/// would be serialized as zero and rejected on the next load.
fn positive_decimal(value: f32) -> String {
    let fixed = format!("{value:.6}");
    if fixed == "0.000000" {
        value.to_string()
    } else {
        fixed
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
