//! JSON sound banks (`.bsbank`): events, containers, parameters, music and mixer snapshots.
//!
//! Parsed and checked against the level's asset table when a level loads, then turned into
//! [`game_audio::EventBank`] and [`game_audio::MusicSystem`] runtime data by [`super::speaker::Speaker`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use foundation::json::{JsonValue, parse_json};
use game_audio::{
    ClipRef, ConcurrencyRule, ContainerNode, DistanceModel, EVENT_FORMAT_VERSION, EventBank,
    EventDef, LayerNode, LoopRegion, MAX_CURVE_POINTS, MarkerPoint, NamedConcurrencyGroup,
    ParamBinding, ParamCurve, ParamDef, ParamTarget, PlaylistMode, SoundCone, SyncPoint,
    TimeSignature, VirtualizeMode,
};
use live_link::level_document::{Asset, AssetKind, LevelDocument};

mod edit;
mod music;
mod play;
mod write;

pub use edit::BankPart;
pub use play::{BUSES, MusicStart};

/// What such a file can say, for scripts and for people.
pub const BANK_DESCRIPTION: &str = include_str!("../../docs/SOUND_BANKS.md");

/// Hard limits guarding untrusted `.bsbank` JSON files.
const MAX_EVENTS: usize = 1_024;
/// Also for what one sound that plays has of its own.
pub(super) const MAX_PARAMS: usize = 256;
const MAX_CONCURRENCY: usize = 64;
const MAX_DEPTH: usize = 8;
const MAX_CHILDREN: usize = 64;
const MAX_SEGMENTS: usize = 256;
const MAX_SNAPSHOTS: usize = 128;

/// Parsed, validated sound bank ready for a [`super::project::LoadedLevel`].
#[derive(Debug, Clone, PartialEq)]
pub struct SoundBank {
    /// Compiled `game-audio` event bank (all `ClipRef.path` entries hold canonical level sound asset names).
    pub events: EventBank,
    /// Events whose `"loop": true` flag requests full-clip looping when no explicit frame region is set.
    pub loop_whole_events: BTreeSet<String>,
    /// Interactive music segments, transitions, playlists and states.
    pub music: MusicBank,
    /// Named mixer snapshots (bus volumes, mutes, low-pass filters, reverb sends).
    pub snapshots: BTreeMap<String, SnapshotDef>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MusicBank {
    pub segments: BTreeMap<String, MusicSegmentDef>,
    pub transitions: Vec<MusicTransitionDef>,
    pub playlists: BTreeMap<String, MusicPlaylistDef>,
    pub states: BTreeMap<String, MusicStateDef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicSegmentDef {
    pub id: String,
    pub bpm: f64,
    pub time_sig: TimeSignature,
    /// Optional explicit length in frames; `None` uses the first layer's clip length.
    pub length_frames: Option<u64>,
    pub layers: Vec<MusicLayerDef>,
    pub markers: Vec<MarkerPoint>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicLayerDef {
    pub name: String,
    /// Canonical sound asset name in the level.
    pub sound: String,
    pub gain: f32,
    pub param_curve: Option<(String, ParamCurve)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicTransitionDef {
    pub from: Option<String>,
    pub to: Option<String>,
    pub sync: SyncPoint,
    pub fade_secs: f32,
    /// Optional canonical sound asset name for a stinger.
    pub stinger: Option<String>,
    /// Optional bridge clip `(sound_asset_name, gain)`.
    pub bridge: Option<(String, f32)>,
    pub match_position: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicPlaylistDef {
    pub mode: PlaylistMode,
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicStateDef {
    pub segment: Option<String>,
    pub playlist: Option<String>,
    pub params: BTreeMap<String, f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotDef {
    pub default_fade_secs: f32,
    pub buses: BTreeMap<String, BusSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BusSnapshot {
    pub volume: Option<f32>,
    pub mute: Option<bool>,
    pub low_pass_hz: Option<Option<f32>>,
    pub reverb_send: Option<f32>,
}

/// Merged view of all sound banks loaded for a single level.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LevelSoundBanks {
    pub banks: BTreeMap<String, Arc<SoundBank>>,
    /// Maps every event name across all banks in the level to the bank that defines it.
    pub event_owner: BTreeMap<String, String>,
    /// Merged `EventBank` across all sound banks of the level.
    pub merged_events: Option<EventBank>,
    /// Events that loop their full clip length.
    pub loop_whole_events: BTreeSet<String>,
    /// Merged music definitions across all sound banks of the level.
    pub music: MusicBank,
    /// Merged mixer snapshots across all sound banks of the level.
    pub snapshots: BTreeMap<String, SnapshotDef>,
}

impl LevelSoundBanks {
    pub fn has_event(&self, name: &str) -> bool {
        self.event_owner.contains_key(name)
    }

    pub fn event_loops(&self, name: &str) -> bool {
        self.loop_whole_events.contains(name)
            || self
                .merged_events
                .as_ref()
                .and_then(|b| b.events.get(name))
                .is_some_and(|e| e.loop_region.is_some())
    }

    pub fn has_music_target(&self, name: &str) -> bool {
        self.music.segments.contains_key(name)
            || self.music.playlists.contains_key(name)
            || self.music.states.contains_key(name)
    }

    /// Merges parsed sound banks for a level, refusing duplicate event/segment/playlist/state/
    /// snapshot names with clear messages.
    pub fn merge(banks: BTreeMap<String, Arc<SoundBank>>) -> Result<Self, String> {
        if banks.is_empty() {
            return Ok(Self::default());
        }
        let mut out = Self {
            banks,
            ..Self::default()
        };
        let mut merged = EventBank {
            version: EVENT_FORMAT_VERSION,
            params: BTreeMap::new(),
            concurrency_groups: BTreeMap::new(),
            events: BTreeMap::new(),
        };
        for (bank_name, bank) in &out.banks {
            for (k, v) in &bank.events.params {
                if let Some(prev) = merged.params.get(k)
                    && prev != v
                {
                    return Err(format!(
                        "sound bank `{bank_name}` redefines parameter `{k}` differently"
                    ));
                }
                merged.params.insert(k.clone(), v.clone());
            }
            for (k, v) in &bank.events.concurrency_groups {
                if let Some(prev) = merged.concurrency_groups.get(k)
                    && prev != v
                {
                    return Err(format!(
                        "sound bank `{bank_name}` redefines concurrency group `{k}` differently"
                    ));
                }
                merged.concurrency_groups.insert(k.clone(), v.clone());
            }
            for (ev_name, ev) in &bank.events.events {
                if let Some(other) = out.event_owner.insert(ev_name.clone(), bank_name.clone()) {
                    return Err(format!(
                        "event `{ev_name}` is defined in both sound bank `{other}` and `{bank_name}`"
                    ));
                }
                merged.events.insert(ev_name.clone(), Arc::clone(ev));
            }
            out.loop_whole_events
                .extend(bank.loop_whole_events.iter().cloned());

            for (seg_name, seg) in &bank.music.segments {
                if out.music.segments.contains_key(seg_name) {
                    return Err(format!(
                        "sound bank `{bank_name}` defines duplicate music segment `{seg_name}`"
                    ));
                }
                out.music.segments.insert(seg_name.clone(), seg.clone());
            }
            out.music
                .transitions
                .extend(bank.music.transitions.iter().cloned());
            for (pl_name, pl) in &bank.music.playlists {
                if out.music.playlists.contains_key(pl_name) {
                    return Err(format!(
                        "sound bank `{bank_name}` defines duplicate music playlist `{pl_name}`"
                    ));
                }
                out.music.playlists.insert(pl_name.clone(), pl.clone());
            }
            for (st_name, st) in &bank.music.states {
                if out.music.states.contains_key(st_name) {
                    return Err(format!(
                        "sound bank `{bank_name}` defines duplicate music state `{st_name}`"
                    ));
                }
                out.music.states.insert(st_name.clone(), st.clone());
            }
            for (snap_name, snap) in &bank.snapshots {
                if out.snapshots.contains_key(snap_name) {
                    return Err(format!(
                        "sound bank `{bank_name}` defines duplicate snapshot `{snap_name}`"
                    ));
                }
                out.snapshots.insert(snap_name.clone(), snap.clone());
            }
        }
        out.merged_events = Some(merged);
        Ok(out)
    }
}

impl SoundBank {
    /// Parses a `.bsbank` JSON document and checks that every sound it references is an
    /// `AssetKind::Sound` asset of `level`. Sounds go by their asset names after that.
    pub fn from_json(
        text: &str,
        bank_asset: &Asset,
        level: &LevelDocument,
    ) -> Result<Self, String> {
        let mut bank = Self::read(text)?;
        let folder = folder_of(&bank_asset.path);
        bank.each_sound(&mut |who, sound| {
            *sound = resolve_sound_asset(level, folder, who, sound)?;
            Ok(())
        })?;
        Ok(bank)
    }

    /// Reads a bank by itself. Sounds stay as they are written, which is an asset name of a level,
    /// a path in the project, or one that starts at the folder of the bank.
    pub fn read(text: &str) -> Result<Self, String> {
        let root = parse_json(text).map_err(|e| format!("invalid JSON: {e}"))?;
        Self::from_value(&root)
    }

    fn from_value(root: &JsonValue) -> Result<Self, String> {
        let obj = root
            .as_object()
            .ok_or_else(|| "sound bank root must be a JSON object".to_owned())?;
        known(
            "sound bank",
            obj,
            &[
                "format",
                "version",
                "params",
                "concurrency",
                "events",
                "music",
                "snapshots",
            ],
        )?;

        if let Some(format) = obj.get("format")
            && format.as_str() != Some("sound-bank")
        {
            return Err(format!(
                "expected \"format\": \"sound-bank\", found {format:?}"
            ));
        }
        let version = match obj.get("version") {
            Some(v) => as_u32(v, "version")?,
            None => 1,
        };
        if version != EVENT_FORMAT_VERSION {
            return Err(format!(
                "unsupported sound bank version {version} (expected {EVENT_FORMAT_VERSION})"
            ));
        }

        let mut params = BTreeMap::new();
        if let Some(val) = obj.get("params") {
            let list = val
                .as_array()
                .ok_or_else(|| "`params` must be an array".to_owned())?;
            if list.len() > MAX_PARAMS {
                return Err(format!(
                    "too many parameters ({}, max {MAX_PARAMS})",
                    list.len()
                ));
            }
            for item in list {
                let p = parse_param_def(item)?;
                if params.insert(p.name.clone(), p.clone()).is_some() {
                    return Err(format!("duplicate parameter `{}`", p.name));
                }
            }
        }

        let mut concurrency_groups = BTreeMap::new();
        if let Some(val) = obj.get("concurrency") {
            let list = val
                .as_array()
                .ok_or_else(|| "`concurrency` must be an array".to_owned())?;
            if list.len() > MAX_CONCURRENCY {
                return Err(format!(
                    "too many concurrency groups ({}, max {MAX_CONCURRENCY})",
                    list.len()
                ));
            }
            for item in list {
                let g = parse_concurrency(item)?;
                if concurrency_groups
                    .insert(g.name.clone(), g.clone())
                    .is_some()
                {
                    return Err(format!("duplicate concurrency group `{}`", g.name));
                }
            }
        }

        let mut events = BTreeMap::new();
        let mut loop_whole_events = BTreeSet::new();
        if let Some(val) = obj.get("events") {
            let map = val
                .as_object()
                .ok_or_else(|| "`events` must be a JSON object".to_owned())?;
            if map.len() > MAX_EVENTS {
                return Err(format!("too many events ({}, max {MAX_EVENTS})", map.len()));
            }
            for (name, ev_val) in map {
                if name.is_empty() {
                    return Err("event name must not be empty".to_owned());
                }
                let (def, loop_whole) = parse_event(name, ev_val, &concurrency_groups)?;
                if loop_whole {
                    loop_whole_events.insert(name.clone());
                }
                events.insert(name.clone(), Arc::new(def));
            }
        }

        let music = match obj.get("music") {
            Some(val) => parse_music(val)?,
            None => MusicBank::default(),
        };

        let mut snapshots = BTreeMap::new();
        if let Some(val) = obj.get("snapshots") {
            let map = val
                .as_object()
                .ok_or_else(|| "`snapshots` must be a JSON object".to_owned())?;
            if map.len() > MAX_SNAPSHOTS {
                return Err(format!(
                    "too many snapshots ({}, max {MAX_SNAPSHOTS})",
                    map.len()
                ));
            }
            for (name, snap_val) in map {
                snapshots.insert(name.clone(), parse_snapshot(name, snap_val)?);
            }
        }

        Ok(Self {
            events: EventBank {
                version,
                params,
                concurrency_groups,
                events,
            },
            loop_whole_events,
            music,
            snapshots,
        })
    }
}

/// Refuses what nobody reads, which is a slip of the pen more often than not.
fn known(who: &str, obj: &BTreeMap<String, JsonValue>, names: &[&str]) -> Result<(), String> {
    match obj.keys().find(|key| !names.contains(&key.as_str())) {
        Some(key) => Err(format!("{who}: unknown field `{key}`")),
        None => Ok(()),
    }
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Resolves a sound name or path inside a sound bank to a canonical `AssetKind::Sound` asset name
/// of `level`.
fn resolve_sound_asset(
    level: &LevelDocument,
    bank_folder: &str,
    who: &str,
    raw: &str,
) -> Result<String, String> {
    if raw.is_empty() {
        return Err(format!("{who}: sound reference must not be empty"));
    }
    // 1. Direct asset name match in level.assets.
    if let Some(asset) = level.assets.get(raw) {
        if asset.kind == AssetKind::Sound {
            return Ok(raw.to_owned());
        }
        return Err(format!(
            "{who}: needs sound `{raw}`, but asset `{raw}` is a {}",
            asset.kind.as_str()
        ));
    }
    // 2. Project-relative path match, or path relative to the sound bank's folder.
    let mut candidates = vec![raw.to_owned()];
    if let Some(resolved) = resolve_uri(bank_folder, raw)
        && resolved != raw
    {
        candidates.push(resolved);
    }
    for cand in &candidates {
        if let Some((asset_name, asset)) = level.assets.iter().find(|(_, a)| a.path == *cand) {
            if asset.kind == AssetKind::Sound {
                return Ok(asset_name.clone());
            }
            return Err(format!(
                "{who}: needs sound `{raw}`, but `{cand}` is a {}",
                asset.kind.as_str()
            ));
        }
    }
    Err(format!(
        "{who}: needs sound `{raw}`, which is not a sound asset of the level"
    ))
}

fn as_f32(v: &JsonValue, what: &str) -> Result<f32, String> {
    let n = v
        .as_f64()
        .ok_or_else(|| format!("`{what}` must be a number"))?;
    let f = n as f32;
    if !f.is_finite() {
        return Err(format!("`{what}` must be finite"));
    }
    Ok(f)
}

fn as_u32(v: &JsonValue, what: &str) -> Result<u32, String> {
    let n = v
        .as_i64()
        .ok_or_else(|| format!("`{what}` must be a whole number"))?;
    u32::try_from(n).map_err(|_| format!("`{what}` ({n}) is out of range"))
}

fn as_u64(v: &JsonValue, what: &str) -> Result<u64, String> {
    let n = v
        .as_i64()
        .ok_or_else(|| format!("`{what}` must be a whole number"))?;
    u64::try_from(n).map_err(|_| format!("`{what}` ({n}) is out of range"))
}

fn as_str<'a>(v: &'a JsonValue, what: &str) -> Result<&'a str, String> {
    v.as_str()
        .ok_or_else(|| format!("`{what}` must be a string"))
}

fn parse_range(v: &JsonValue, what: &str) -> Result<(f32, f32), String> {
    if let Some(n) = v.as_f64() {
        let f = n as f32;
        if !f.is_finite() {
            return Err(format!("`{what}` must be finite"));
        }
        return Ok((f, f));
    }
    let arr = v
        .as_array()
        .ok_or_else(|| format!("`{what}` must be a number or [min, max]"))?;
    if arr.len() != 2 {
        return Err(format!("`{what}` range must have 2 numbers"));
    }
    let lo = as_f32(&arr[0], what)?;
    let hi = as_f32(&arr[1], what)?;
    if lo > hi {
        return Err(format!("`{what}` range min ({lo}) > max ({hi})"));
    }
    Ok((lo, hi))
}

fn parse_curve(v: &JsonValue, what: &str) -> Result<ParamCurve, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("`{what}` curve must be an array of [x, y] points"))?;
    if arr.is_empty() || arr.len() > MAX_CURVE_POINTS {
        return Err(format!(
            "`{what}` curve must have 1..={MAX_CURVE_POINTS} points"
        ));
    }
    let mut points = Vec::with_capacity(arr.len());
    for pt in arr {
        let pair = pt
            .as_array()
            .ok_or_else(|| format!("`{what}` curve point must be [x, y]"))?;
        if pair.len() != 2 {
            return Err(format!("`{what}` curve point must have 2 numbers"));
        }
        let x = as_f32(&pair[0], what)?;
        let y = as_f32(&pair[1], what)?;
        if let Some(&(prev_x, _)) = points.last()
            && x < prev_x
        {
            return Err(format!("`{what}` curve x values must be ascending"));
        }
        points.push((x, y));
    }
    Ok(ParamCurve { points })
}

fn parse_param_def(v: &JsonValue) -> Result<ParamDef, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "parameter entry must be an object".to_owned())?;
    known("parameter", obj, &["name", "min", "max", "default"])?;
    let name = as_str(
        obj.get("name").ok_or("parameter missing `name`")?,
        "param.name",
    )?
    .to_owned();
    let min = obj
        .get("min")
        .map(|x| as_f32(x, "param.min"))
        .transpose()?
        .unwrap_or(0.0);
    let max = obj
        .get("max")
        .map(|x| as_f32(x, "param.max"))
        .transpose()?
        .unwrap_or(1.0);
    if min > max {
        return Err(format!("parameter `{name}` has min ({min}) > max ({max})"));
    }
    let default = obj
        .get("default")
        .map(|x| as_f32(x, "param.default"))
        .transpose()?
        .unwrap_or(min)
        .clamp(min, max);
    Ok(ParamDef {
        name,
        default,
        min,
        max,
    })
}

fn parse_concurrency(v: &JsonValue) -> Result<NamedConcurrencyGroup, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "concurrency entry must be an object".to_owned())?;
    known("concurrency group", obj, &["name", "max", "rule"])?;
    let name = as_str(
        obj.get("name").ok_or("concurrency missing `name`")?,
        "concurrency.name",
    )?
    .to_owned();
    let max = as_u32(
        obj.get("max").ok_or("concurrency missing `max`")?,
        "concurrency.max",
    )?;
    let max_instances = u16::try_from(max)
        .ok()
        .filter(|&m| m >= 1)
        .ok_or_else(|| format!("concurrency `{name}` max must be 1..=65535"))?;
    let rule = match obj.get("rule").map(|r| as_str(r, "concurrency.rule")) {
        Some(Ok("reject_new")) => ConcurrencyRule::RejectNew,
        Some(Ok("stop_oldest")) | None => ConcurrencyRule::StopOldest,
        Some(Ok("stop_quietest")) => ConcurrencyRule::StopQuietest,
        Some(Ok("stop_farthest")) => ConcurrencyRule::StopFarthest,
        Some(Ok("stop_lowest_priority")) => ConcurrencyRule::StopLowestPriority,
        Some(Ok(other)) => return Err(format!("unknown concurrency rule `{other}`")),
        Some(Err(e)) => return Err(e),
    };
    Ok(NamedConcurrencyGroup {
        name,
        max_instances,
        rule,
    })
}

fn parse_event(
    name: &str,
    v: &JsonValue,
    groups: &BTreeMap<String, NamedConcurrencyGroup>,
) -> Result<(EventDef, bool), String> {
    let who = format!("event `{name}`");
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{who}: must be a JSON object"))?;
    known(
        &who,
        obj,
        &[
            "bus",
            "priority",
            "concurrency",
            "virtual",
            "volume_db",
            "pitch_st",
            "delay_ms",
            "reverb_send",
            "loop",
            "attenuation",
            "cone",
            "bindings",
            "container",
            "sound",
        ],
    )?;

    let bus_name = match obj.get("bus") {
        Some(b) => as_str(b, "bus")?.to_owned(),
        None => "effects".to_owned(),
    };
    let priority = match obj.get("priority") {
        Some(p) => {
            let n = as_u32(p, "priority")?;
            u8::try_from(n).map_err(|_| format!("{who}: priority must be 0..=255"))?
        }
        None => 128,
    };
    let concurrency_group = match obj.get("concurrency") {
        Some(g) => {
            let gname = as_str(g, "concurrency")?.to_owned();
            if !groups.contains_key(&gname) {
                return Err(format!(
                    "{who}: unknown concurrency group `{gname}` (declare it in `concurrency`)"
                ));
            }
            Some(gname)
        }
        None => None,
    };
    let virtualize = match obj.get("virtual") {
        None => VirtualizeMode::Disabled,
        Some(v) => match as_str(v, "virtual")? {
            "disabled" => VirtualizeMode::Disabled,
            "play_when_silent" => VirtualizeMode::PlayWhenSilent,
            "restart_on_resume" => VirtualizeMode::RestartOnResume,
            other => return Err(format!("{who}: unknown virtual mode `{other}`")),
        },
    };
    let volume_db = match obj.get("volume_db") {
        Some(x) => parse_range(x, "volume_db")?,
        None => (0.0, 0.0),
    };
    let pitch_st = match obj.get("pitch_st") {
        Some(x) => parse_range(x, "pitch_st")?,
        None => (0.0, 0.0),
    };
    let delay_ms = match obj.get("delay_ms") {
        Some(x) => {
            let (lo, hi) = parse_range(x, "delay_ms")?;
            if lo < 0.0 {
                return Err(format!("{who}: delay_ms cannot be negative"));
            }
            (lo, hi)
        }
        None => (0.0, 0.0),
    };
    let reverb_send = match obj.get("reverb_send") {
        Some(x) => as_f32(x, "reverb_send")?.clamp(0.0, 1.0),
        None => 0.0,
    };

    let mut loop_region = None;
    let mut loop_whole = false;
    if let Some(lp) = obj.get("loop") {
        match lp {
            JsonValue::Bool(b) => loop_whole = *b,
            JsonValue::Array(arr) if arr.len() == 2 => {
                let start = as_u64(&arr[0], "loop[0]")?;
                let end = as_u64(&arr[1], "loop[1]")?;
                loop_region = Some(LoopRegion::new(start, end).ok_or_else(|| {
                    format!("{who}: loop end ({end}) must exceed start ({start})")
                })?);
            }
            _ => return Err(format!("{who}: `loop` must be a boolean or [start, end]")),
        }
    }

    let attenuation = obj
        .get("attenuation")
        .map(|a| parse_attenuation(&who, a))
        .transpose()?;
    let cone = obj.get("cone").map(|c| parse_cone(&who, c)).transpose()?;

    let mut bindings = Vec::new();
    if let Some(b_val) = obj.get("bindings") {
        let list = b_val
            .as_array()
            .ok_or_else(|| format!("{who}: `bindings` must be an array"))?;
        for item in list {
            bindings.push(parse_binding(&who, item)?);
        }
    }

    let root = if let Some(cont) = obj.get("container") {
        parse_container(&who, cont, 0)?
    } else if let Some(sound) = obj.get("sound") {
        let path = as_str(sound, "sound")?.to_owned();
        ContainerNode::Clip(ClipRef {
            path,
            weight: 1.0,
            gain_db: 0.0,
            pitch_st: 0.0,
            stream: false,
        })
    } else {
        return Err(format!("{who}: needs either `container` or `sound`"));
    };

    Ok((
        EventDef {
            name: name.to_owned(),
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
            root,
        },
        loop_whole,
    ))
}

fn parse_attenuation(who: &str, v: &JsonValue) -> Result<DistanceModel, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{who}: attenuation must be an object"))?;
    known(who, obj, &["type", "ref", "max", "rolloff", "points"])?;
    let kind = obj
        .get("type")
        .map(|t| as_str(t, "attenuation.type"))
        .transpose()?
        .unwrap_or("inverse");
    match kind {
        "linear" => {
            let ref_distance = obj
                .get("ref")
                .map(|x| as_f32(x, "attenuation.ref"))
                .transpose()?
                .unwrap_or(1.0)
                .max(0.01);
            let max_distance = obj
                .get("max")
                .map(|x| as_f32(x, "attenuation.max"))
                .transpose()?
                .unwrap_or(30.0)
                .max(ref_distance + 0.01);
            Ok(DistanceModel::Linear {
                ref_distance,
                max_distance,
            })
        }
        "inverse" => {
            let ref_distance = obj
                .get("ref")
                .map(|x| as_f32(x, "attenuation.ref"))
                .transpose()?
                .unwrap_or(1.0)
                .max(0.01);
            let max_distance = obj
                .get("max")
                .map(|x| as_f32(x, "attenuation.max"))
                .transpose()?
                .unwrap_or(100.0)
                .max(ref_distance);
            let rolloff = obj
                .get("rolloff")
                .map(|x| as_f32(x, "attenuation.rolloff"))
                .transpose()?
                .unwrap_or(1.0)
                .max(0.0);
            Ok(DistanceModel::Inverse {
                ref_distance,
                max_distance,
                rolloff,
            })
        }
        "curve" => {
            let curve = parse_curve(
                obj.get("points")
                    .ok_or_else(|| format!("{who}: curve attenuation missing `points`"))?,
                "attenuation.points",
            )?;
            Ok(DistanceModel::custom_curve(&curve.points))
        }
        other => Err(format!("{who}: unknown attenuation type `{other}`")),
    }
}

fn parse_cone(who: &str, v: &JsonValue) -> Result<SoundCone, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{who}: cone must be an object"))?;
    known(who, obj, &["inner", "outer", "outer_gain", "outer_lpf"])?;
    let inner_angle_deg = obj
        .get("inner")
        .map(|x| as_f32(x, "cone.inner"))
        .transpose()?
        .unwrap_or(360.0);
    let outer_angle_deg = obj
        .get("outer")
        .map(|x| as_f32(x, "cone.outer"))
        .transpose()?
        .unwrap_or(360.0);
    let outer_gain = obj
        .get("outer_gain")
        .map(|x| as_f32(x, "cone.outer_gain"))
        .transpose()?
        .unwrap_or(1.0);
    let outer_lpf_hz = obj
        .get("outer_lpf")
        .map(|x| as_f32(x, "cone.outer_lpf"))
        .transpose()?;
    Ok(SoundCone {
        inner_angle_rad: inner_angle_deg.to_radians(),
        outer_angle_rad: outer_angle_deg.to_radians(),
        outer_gain,
        outer_lpf_hz,
    })
}

fn parse_binding(who: &str, v: &JsonValue) -> Result<ParamBinding, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{who}: binding must be an object"))?;
    known(who, obj, &["param", "target", "layer", "curve"])?;
    let param = as_str(
        obj.get("param")
            .ok_or_else(|| format!("{who}: binding missing `param`"))?,
        "binding.param",
    )?
    .to_owned();
    let target = match as_str(
        obj.get("target")
            .ok_or_else(|| format!("{who}: binding missing `target`"))?,
        "binding.target",
    )? {
        "volume_db" => ParamTarget::VolumeDb,
        "pitch_st" => ParamTarget::PitchSt,
        "low_pass_hz" => ParamTarget::LowPassHz,
        "layer_blend" => {
            let layer = as_str(
                obj.get("layer")
                    .ok_or_else(|| format!("{who}: layer_blend binding missing `layer`"))?,
                "binding.layer",
            )?
            .to_owned();
            ParamTarget::LayerBlend(layer)
        }
        other => return Err(format!("{who}: unknown binding target `{other}`")),
    };
    let curve = parse_curve(
        obj.get("curve")
            .ok_or_else(|| format!("{who}: binding missing `curve`"))?,
        "binding.curve",
    )?;
    Ok(ParamBinding {
        param,
        target,
        curve,
    })
}

fn parse_container(who: &str, v: &JsonValue, depth: usize) -> Result<ContainerNode, String> {
    if depth > MAX_DEPTH {
        return Err(format!("{who}: container nesting exceeds {MAX_DEPTH}"));
    }
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{who}: container must be a JSON object"))?;
    let kind = as_str(
        obj.get("type")
            .ok_or_else(|| format!("{who}: container missing `type`"))?,
        "container.type",
    )?;
    match kind {
        "clip" => {
            known(
                who,
                obj,
                &[
                    "type", "sound", "path", "weight", "gain_db", "pitch_st", "stream",
                ],
            )?;
            let raw = as_str(
                obj.get("sound")
                    .or_else(|| obj.get("path"))
                    .ok_or_else(|| format!("{who}: clip missing `sound`"))?,
                "clip.sound",
            )?;
            let path = raw.to_owned();
            let weight = obj
                .get("weight")
                .map(|x| as_f32(x, "clip.weight"))
                .transpose()?
                .unwrap_or(1.0)
                .max(0.0);
            let gain_db = obj
                .get("gain_db")
                .map(|x| as_f32(x, "clip.gain_db"))
                .transpose()?
                .unwrap_or(0.0);
            let pitch_st = obj
                .get("pitch_st")
                .map(|x| as_f32(x, "clip.pitch_st"))
                .transpose()?
                .unwrap_or(0.0);
            let stream = obj
                .get("stream")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            Ok(ContainerNode::Clip(ClipRef {
                path,
                weight,
                gain_db,
                pitch_st,
                stream,
            }))
        }
        "random" => {
            known(who, obj, &["type", "avoid_repeat", "children"])?;
            let avoid_repeat = obj
                .get("avoid_repeat")
                .and_then(JsonValue::as_bool)
                .unwrap_or(true);
            let arr = obj
                .get("children")
                .and_then(JsonValue::as_array)
                .ok_or_else(|| format!("{who}: random container missing `children`"))?;
            if arr.is_empty() || arr.len() > MAX_CHILDREN {
                return Err(format!(
                    "{who}: random container needs 1..={MAX_CHILDREN} children"
                ));
            }
            let children = arr
                .iter()
                .map(|ch| parse_container(who, ch, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ContainerNode::Random {
                avoid_repeat,
                children,
            })
        }
        "sequence" => {
            known(who, obj, &["type", "children"])?;
            let arr = obj
                .get("children")
                .and_then(JsonValue::as_array)
                .ok_or_else(|| format!("{who}: sequence container missing `children`"))?;
            if arr.is_empty() || arr.len() > MAX_CHILDREN {
                return Err(format!(
                    "{who}: sequence container needs 1..={MAX_CHILDREN} children"
                ));
            }
            let children = arr
                .iter()
                .map(|ch| parse_container(who, ch, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ContainerNode::Sequence { children })
        }
        "layered" => {
            known(who, obj, &["type", "layers"])?;
            let arr = obj
                .get("layers")
                .and_then(JsonValue::as_array)
                .ok_or_else(|| format!("{who}: layered container missing `layers`"))?;
            if arr.is_empty() || arr.len() > MAX_CHILDREN {
                return Err(format!(
                    "{who}: layered container needs 1..={MAX_CHILDREN} layers"
                ));
            }
            let mut layers = Vec::with_capacity(arr.len());
            for item in arr {
                let lobj = item
                    .as_object()
                    .ok_or_else(|| format!("{who}: layer entry must be an object"))?;
                known(who, lobj, &["name", "gain_db", "child", "sound"])?;
                let name = as_str(
                    lobj.get("name")
                        .ok_or_else(|| format!("{who}: layer missing `name`"))?,
                    "layer.name",
                )?
                .to_owned();
                let gain_db = lobj
                    .get("gain_db")
                    .map(|x| as_f32(x, "layer.gain_db"))
                    .transpose()?
                    .unwrap_or(0.0);
                let child = if let Some(c) = lobj.get("child") {
                    parse_container(who, c, depth + 1)?
                } else if let Some(s) = lobj.get("sound") {
                    ContainerNode::Clip(ClipRef {
                        path: as_str(s, "layer.sound")?.to_owned(),
                        weight: 1.0,
                        gain_db: 0.0,
                        pitch_st: 0.0,
                        stream: false,
                    })
                } else {
                    return Err(format!("{who}: layer `{name}` needs `child` or `sound`"));
                };
                layers.push(LayerNode {
                    name,
                    gain_db,
                    child,
                });
            }
            Ok(ContainerNode::Layered { layers })
        }
        "switch" => {
            known(who, obj, &["type", "state", "cases", "default"])?;
            let state_name = as_str(
                obj.get("state")
                    .ok_or_else(|| format!("{who}: switch container missing `state`"))?,
                "switch.state",
            )?
            .to_owned();
            let cases_obj = obj
                .get("cases")
                .and_then(JsonValue::as_object)
                .ok_or_else(|| format!("{who}: switch container missing `cases`"))?;
            let mut cases = BTreeMap::new();
            for (k, cval) in cases_obj {
                cases.insert(k.clone(), parse_container(who, cval, depth + 1)?);
            }
            let default = obj
                .get("default")
                .map(|d| parse_container(who, d, depth + 1).map(Box::new))
                .transpose()?;
            Ok(ContainerNode::Switch {
                state_name,
                cases,
                default,
            })
        }
        other => Err(format!("{who}: unknown container type `{other}`")),
    }
}

fn parse_sync_str(s: &str, grid: Option<u32>, marker: Option<u32>) -> Result<SyncPoint, String> {
    if let Some(id) = marker {
        return Ok(SyncPoint::NextMarker(id));
    }
    match s {
        "immediate" => Ok(SyncPoint::Immediate),
        "beat" => Ok(SyncPoint::NextBeat),
        "bar" => Ok(SyncPoint::NextBar),
        "grid" => Ok(SyncPoint::NextGrid {
            subdivisions_per_beat: grid.unwrap_or(4).max(1),
        }),
        other => Err(format!(
            "unknown music sync `{other}` (use immediate, beat, bar or grid)"
        )),
    }
}

fn parse_music(v: &JsonValue) -> Result<MusicBank, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "`music` must be a JSON object".to_owned())?;
    known(
        "music",
        obj,
        &["segments", "transitions", "playlists", "states"],
    )?;
    let mut out = MusicBank::default();

    if let Some(segs) = obj.get("segments") {
        let map = segs
            .as_object()
            .ok_or_else(|| "`music.segments` must be an object".to_owned())?;
        if map.len() > MAX_SEGMENTS {
            return Err(format!(
                "too many music segments ({}, max {MAX_SEGMENTS})",
                map.len()
            ));
        }
        for (id, sval) in map {
            let who = format!("music segment `{id}`");
            let sobj = sval
                .as_object()
                .ok_or_else(|| format!("{who}: must be an object"))?;
            known(
                &who,
                sobj,
                &[
                    "bpm",
                    "time_signature",
                    "length_frames",
                    "layers",
                    "sound",
                    "markers",
                ],
            )?;
            let bpm = sobj
                .get("bpm")
                .map(|x| as_f32(x, "bpm").map(f64::from))
                .transpose()?
                .unwrap_or(120.0);
            if bpm <= 0.0 {
                return Err(format!("{who}: bpm must be positive"));
            }
            let time_sig = match sobj.get("time_signature") {
                Some(ts) => {
                    let arr = ts
                        .as_array()
                        .ok_or_else(|| format!("{who}: time_signature must be [num, den]"))?;
                    if arr.len() != 2 {
                        return Err(format!("{who}: time_signature needs 2 numbers"));
                    }
                    TimeSignature::new(
                        as_u32(&arr[0], "time_signature[0]")?.max(1),
                        as_u32(&arr[1], "time_signature[1]")?.max(1),
                    )
                }
                None => TimeSignature::FOUR_FOUR,
            };
            let length_frames = sobj
                .get("length_frames")
                .map(|x| as_u64(x, "length_frames"))
                .transpose()?;
            let mut layers = Vec::new();
            if let Some(larr) = sobj.get("layers") {
                let list = larr
                    .as_array()
                    .ok_or_else(|| format!("{who}: `layers` must be an array"))?;
                for litem in list {
                    let lobj = litem
                        .as_object()
                        .ok_or_else(|| format!("{who}: layer must be an object"))?;
                    known(&who, lobj, &["name", "sound", "gain", "param", "curve"])?;
                    let lname = as_str(
                        lobj.get("name")
                            .ok_or_else(|| format!("{who}: layer missing `name`"))?,
                        "layer.name",
                    )?
                    .to_owned();
                    let raw_sound = as_str(
                        lobj.get("sound")
                            .ok_or_else(|| format!("{who}: layer `{lname}` missing `sound`"))?,
                        "layer.sound",
                    )?;
                    let sound = raw_sound.to_owned();
                    let gain = lobj
                        .get("gain")
                        .map(|x| as_f32(x, "layer.gain"))
                        .transpose()?
                        .unwrap_or(1.0)
                        .clamp(0.0, 2.0);
                    let param_curve = match (lobj.get("param"), lobj.get("curve")) {
                        (Some(p), Some(c)) => {
                            Some((as_str(p, "layer.param")?.to_owned(), parse_curve(c, &who)?))
                        }
                        (None, None) => None,
                        _ => {
                            return Err(format!(
                                "{who}: layer `{lname}` needs both `param` and `curve`"
                            ));
                        }
                    };
                    layers.push(MusicLayerDef {
                        name: lname,
                        sound,
                        gain,
                        param_curve,
                    });
                }
            } else if let Some(s) = sobj.get("sound") {
                layers.push(MusicLayerDef {
                    name: "main".to_owned(),
                    sound: as_str(s, "sound")?.to_owned(),
                    gain: 1.0,
                    param_curve: None,
                });
            }
            if layers.is_empty() {
                return Err(format!("{who}: needs at least one layer or `sound`"));
            }
            let mut markers = Vec::new();
            if let Some(mval) = sobj.get("markers") {
                let list = mval
                    .as_array()
                    .ok_or_else(|| format!("{who}: `markers` must be an array"))?;
                for m in list {
                    let mobj = m
                        .as_object()
                        .ok_or_else(|| format!("{who}: marker must be an object"))?;
                    known(&who, mobj, &["id", "frame"])?;
                    let mid = as_u32(
                        mobj.get("id")
                            .ok_or_else(|| format!("{who}: marker missing `id`"))?,
                        "marker.id",
                    )?;
                    let frame = as_u64(
                        mobj.get("frame")
                            .ok_or_else(|| format!("{who}: marker missing `frame`"))?,
                        "marker.frame",
                    )?;
                    markers.push(MarkerPoint { id: mid, frame });
                }
            }
            out.segments.insert(
                id.clone(),
                MusicSegmentDef {
                    id: id.clone(),
                    bpm,
                    time_sig,
                    length_frames,
                    layers,
                    markers,
                },
            );
        }
    }

    if let Some(trans) = obj.get("transitions") {
        let list = trans
            .as_array()
            .ok_or_else(|| "`music.transitions` must be an array".to_owned())?;
        for t in list {
            let tobj = t
                .as_object()
                .ok_or_else(|| "music transition must be an object".to_owned())?;
            known(
                "music transition",
                tobj,
                &[
                    "from",
                    "to",
                    "grid",
                    "marker",
                    "sync",
                    "fade",
                    "stinger",
                    "bridge",
                    "match_position",
                ],
            )?;
            let from = tobj
                .get("from")
                .map(|x| as_str(x, "transition.from").map(str::to_owned))
                .transpose()?;
            let to = tobj
                .get("to")
                .map(|x| as_str(x, "transition.to").map(str::to_owned))
                .transpose()?;
            let grid = tobj
                .get("grid")
                .map(|x| as_u32(x, "transition.grid"))
                .transpose()?;
            let marker = tobj
                .get("marker")
                .map(|x| as_u32(x, "transition.marker"))
                .transpose()?;
            let sync = match tobj.get("sync") {
                Some(s) => parse_sync_str(as_str(s, "transition.sync")?, grid, marker)?,
                None if marker.is_some() => SyncPoint::NextMarker(marker.unwrap()),
                None => SyncPoint::NextBar,
            };
            let fade_secs = tobj
                .get("fade")
                .map(|x| as_f32(x, "transition.fade"))
                .transpose()?
                .unwrap_or(0.0)
                .max(0.0);
            let stinger = tobj
                .get("stinger")
                .map(|x| as_str(x, "stinger").map(str::to_owned))
                .transpose()?;
            let bridge = match tobj.get("bridge") {
                Some(b) => {
                    let bobj = b
                        .as_object()
                        .ok_or_else(|| "transition `bridge` must be an object".to_owned())?;
                    known("bridge", bobj, &["sound", "gain"])?;
                    let sound = as_str(
                        bobj.get("sound").ok_or("bridge missing `sound`")?,
                        "bridge.sound",
                    )?
                    .to_owned();
                    let gain = bobj
                        .get("gain")
                        .map(|x| as_f32(x, "bridge.gain"))
                        .transpose()?
                        .unwrap_or(1.0);
                    Some((sound, gain))
                }
                None => None,
            };
            let match_position = tobj
                .get("match_position")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            out.transitions.push(MusicTransitionDef {
                from,
                to,
                sync,
                fade_secs,
                stinger,
                bridge,
                match_position,
            });
        }
    }

    if let Some(pls) = obj.get("playlists") {
        let map = pls
            .as_object()
            .ok_or_else(|| "`music.playlists` must be an object".to_owned())?;
        for (name, pval) in map {
            let pobj = pval
                .as_object()
                .ok_or_else(|| format!("music playlist `{name}` must be an object"))?;
            known("music playlist", pobj, &["mode", "segments"])?;
            let mode = match pobj
                .get("mode")
                .map(|x| as_str(x, "playlist.mode"))
                .transpose()?
            {
                Some("sequential") => PlaylistMode::Sequential,
                Some("loop") | None => PlaylistMode::Loop,
                Some("random") | Some("random_no_repeat") => PlaylistMode::RandomNoRepeat,
                Some(other) => {
                    return Err(format!("music playlist `{name}`: unknown mode `{other}`"));
                }
            };
            let segs = pobj
                .get("segments")
                .and_then(JsonValue::as_array)
                .ok_or_else(|| format!("music playlist `{name}` missing `segments`"))?;
            let mut entries = Vec::with_capacity(segs.len());
            for s in segs {
                let seg_id = as_str(s, "playlist.segments[]")?.to_owned();
                if !out.segments.contains_key(&seg_id) {
                    return Err(format!(
                        "music playlist `{name}` names unknown segment `{seg_id}`"
                    ));
                }
                entries.push(seg_id);
            }
            if entries.is_empty() {
                return Err(format!("music playlist `{name}` must not be empty"));
            }
            out.playlists.insert(
                name.clone(),
                MusicPlaylistDef {
                    mode,
                    segments: entries,
                },
            );
        }
    }

    if let Some(states) = obj.get("states") {
        let map = states
            .as_object()
            .ok_or_else(|| "`music.states` must be an object".to_owned())?;
        for (name, sval) in map {
            let sobj = sval
                .as_object()
                .ok_or_else(|| format!("music state `{name}` must be an object"))?;
            known("music state", sobj, &["segment", "playlist", "params"])?;
            let segment = sobj
                .get("segment")
                .map(|x| as_str(x, "state.segment").map(str::to_owned))
                .transpose()?;
            if let Some(ref seg) = segment
                && !out.segments.contains_key(seg)
            {
                return Err(format!(
                    "music state `{name}` names unknown segment `{seg}`"
                ));
            }
            let playlist = sobj
                .get("playlist")
                .map(|x| as_str(x, "state.playlist").map(str::to_owned))
                .transpose()?;
            if let Some(ref pl) = playlist
                && !out.playlists.contains_key(pl)
            {
                return Err(format!(
                    "music state `{name}` names unknown playlist `{pl}`"
                ));
            }
            let mut params = BTreeMap::new();
            if let Some(pmap) = sobj.get("params") {
                let pobj = pmap
                    .as_object()
                    .ok_or_else(|| format!("music state `{name}` `params` must be an object"))?;
                for (k, v) in pobj {
                    params.insert(k.clone(), as_f32(v, k)?);
                }
            }
            out.states.insert(
                name.clone(),
                MusicStateDef {
                    segment,
                    playlist,
                    params,
                },
            );
        }
    }

    Ok(out)
}

fn parse_snapshot(name: &str, v: &JsonValue) -> Result<SnapshotDef, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("snapshot `{name}` must be a JSON object"))?;
    known("snapshot", obj, &["fade", "buses"])?;
    let default_fade_secs = obj
        .get("fade")
        .map(|x| as_f32(x, "snapshot.fade"))
        .transpose()?
        .unwrap_or(0.25)
        .max(0.0);
    let buses_obj = obj
        .get("buses")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| format!("snapshot `{name}` missing `buses` object"))?;
    let mut buses = BTreeMap::new();
    for (bus_name, bval) in buses_obj {
        let bobj = bval
            .as_object()
            .ok_or_else(|| format!("snapshot `{name}` bus `{bus_name}` must be an object"))?;
        known("bus", bobj, &["volume", "mute", "low_pass", "reverb_send"])?;
        let volume = bobj
            .get("volume")
            .map(|x| as_f32(x, "bus.volume").map(|v| v.max(0.0)))
            .transpose()?;
        let mute = bobj.get("mute").and_then(JsonValue::as_bool);
        let low_pass_hz = match bobj.get("low_pass") {
            Some(JsonValue::Null) => Some(None),
            Some(x) => Some(Some(as_f32(x, "bus.low_pass")?.clamp(60.0, 20_000.0))),
            None => None,
        };
        let reverb_send = bobj
            .get("reverb_send")
            .map(|x| as_f32(x, "bus.reverb_send").map(|v| v.clamp(0.0, 1.0)))
            .transpose()?;
        buses.insert(
            bus_name.clone(),
            BusSnapshot {
                volume,
                mute,
                low_pass_hz,
                reverb_send,
            },
        );
    }
    Ok(SnapshotDef {
        default_fade_secs,
        buses,
    })
}
