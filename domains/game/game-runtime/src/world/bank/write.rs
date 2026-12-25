//! Writes a bank the way [`SoundBank::read`] reads it. What is as usual is left out.

use std::collections::BTreeMap;

use foundation::json::{JsonValue, to_json_pretty};
use game_audio::{
    ConcurrencyRule, ContainerNode, DistanceModel, EVENT_FORMAT_VERSION, EventDef,
    NamedConcurrencyGroup, ParamCurve, ParamDef, ParamTarget, PlaylistMode, SoundCone, SyncPoint,
    TimeSignature, VirtualizeMode,
};

use super::{
    MusicBank, MusicPlaylistDef, MusicSegmentDef, MusicStateDef, MusicTransitionDef, SnapshotDef,
    SoundBank,
};

impl SoundBank {
    pub fn to_json(&self) -> Result<String, String> {
        // Never a file that nobody can open.
        let value = self.to_value();
        Self::from_value(&value)?;
        let mut text = to_json_pretty(&value).map_err(|e| e.0)?;
        text.push('\n');
        Ok(text)
    }

    /// What is wrong with the bank by itself, if anything is.
    pub fn check(&self) -> Result<(), String> {
        Self::from_value(&self.to_value()).map(|_| ())
    }

    fn to_value(&self) -> JsonValue {
        let mut all = Fields::new();
        all.text("format", "sound-bank");
        all.put("version", JsonValue::Int(i64::from(EVENT_FORMAT_VERSION)));
        let events = &self.events;
        all.list("params", events.params.values().map(parameter));
        all.list("concurrency", events.concurrency_groups.values().map(limit));
        let written = events.events.iter().map(|(name, def)| {
            let whole = self.loop_whole_events.contains(name);
            (name.clone(), event(def, whole))
        });
        all.map("events", written);
        if self.music != MusicBank::default() {
            all.put("music", music(&self.music));
        }
        let snapshots = self.snapshots.iter();
        all.map(
            "snapshots",
            snapshots.map(|(name, def)| (name.clone(), snapshot(def))),
        );
        all.done()
    }
}

/// The shortest decimal that reads back as the same number.
fn number(value: f32) -> JsonValue {
    if value.fract() == 0.0 && value.abs() < 1e9 {
        return JsonValue::Int(value as i64);
    }
    let text = value.to_string();
    JsonValue::Float(text.parse().unwrap_or(f64::from(value)))
}

/// Degrees that read back as the same angle, with as few decimals as possible.
fn degrees(radians: f32) -> JsonValue {
    let exact = radians.to_degrees();
    let rounded = (0..5).map(|decimals| {
        let scale = 10_f32.powi(decimals);
        (exact * scale).round() / scale
    });
    let mut close = rounded.filter(|degrees| degrees.to_radians() == radians);
    number(close.next().unwrap_or(exact))
}

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

fn whole(value: u64) -> JsonValue {
    JsonValue::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

struct Fields(BTreeMap<String, JsonValue>);

impl Fields {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn put(&mut self, name: &str, value: JsonValue) {
        self.0.insert(name.to_owned(), value);
    }

    fn text(&mut self, name: &str, value: &str) {
        self.put(name, text(value));
    }

    fn number(&mut self, name: &str, value: f32, usual: f32) {
        if value != usual {
            self.put(name, number(value));
        }
    }

    fn flag(&mut self, name: &str, value: bool, usual: bool) {
        if value != usual {
            self.put(name, JsonValue::Bool(value));
        }
    }

    /// One number, or the lowest and the highest.
    fn range(&mut self, name: &str, (low, high): (f32, f32)) {
        if low != high {
            self.put(name, JsonValue::Array(vec![number(low), number(high)]));
        } else {
            self.number(name, low, 0.0);
        }
    }

    fn list(&mut self, name: &str, values: impl Iterator<Item = JsonValue>) {
        let values: Vec<JsonValue> = values.collect();
        if !values.is_empty() {
            self.put(name, JsonValue::Array(values));
        }
    }

    fn map(&mut self, name: &str, values: impl Iterator<Item = (String, JsonValue)>) {
        let values: BTreeMap<String, JsonValue> = values.collect();
        if !values.is_empty() {
            self.put(name, JsonValue::Object(values));
        }
    }

    fn done(self) -> JsonValue {
        JsonValue::Object(self.0)
    }
}

fn parameter(def: &ParamDef) -> JsonValue {
    let mut all = Fields::new();
    all.text("name", &def.name);
    all.number("min", def.min, 0.0);
    all.number("max", def.max, 1.0);
    all.number("default", def.default, def.min);
    all.done()
}

fn limit(def: &NamedConcurrencyGroup) -> JsonValue {
    let mut all = Fields::new();
    all.text("name", &def.name);
    all.put("max", JsonValue::Int(i64::from(def.max_instances)));
    let rule = match def.rule {
        ConcurrencyRule::RejectNew => "reject_new",
        ConcurrencyRule::StopOldest => "stop_oldest",
        ConcurrencyRule::StopQuietest => "stop_quietest",
        ConcurrencyRule::StopFarthest => "stop_farthest",
        ConcurrencyRule::StopLowestPriority => "stop_lowest_priority",
    };
    all.text("rule", rule);
    all.done()
}

fn points(points: &[(f32, f32)]) -> JsonValue {
    let pair = |&(x, y): &(f32, f32)| JsonValue::Array(vec![number(x), number(y)]);
    JsonValue::Array(points.iter().map(pair).collect())
}

fn curve(curve: &ParamCurve) -> JsonValue {
    points(&curve.points)
}

fn event(def: &EventDef, loops_whole: bool) -> JsonValue {
    let mut all = Fields::new();
    if def.bus_name != "effects" {
        all.text("bus", &def.bus_name);
    }
    all.number("priority", f32::from(def.priority), 128.0);
    if let Some(group) = &def.concurrency_group {
        all.text("concurrency", group);
    }
    match def.virtualize {
        VirtualizeMode::Disabled => {}
        VirtualizeMode::PlayWhenSilent => all.text("virtual", "play_when_silent"),
        VirtualizeMode::RestartOnResume => all.text("virtual", "restart_on_resume"),
    }
    all.range("volume_db", def.volume_db);
    all.range("pitch_st", def.pitch_st);
    all.range("delay_ms", def.delay_ms);
    all.number("reverb_send", def.reverb_send, 0.0);
    match def.loop_region {
        Some(region) => {
            let ends = [region.start_frame, region.end_frame].map(whole);
            all.put("loop", JsonValue::Array(ends.to_vec()));
        }
        None => all.flag("loop", loops_whole, false),
    }
    if let Some(model) = &def.attenuation {
        all.put("attenuation", attenuation(model));
    }
    if let Some(def) = &def.cone {
        all.put("cone", cone(def));
    }
    let bindings = def.bindings.iter().map(|binding| {
        let mut all = Fields::new();
        all.text("param", &binding.param);
        let target = match &binding.target {
            ParamTarget::VolumeDb => "volume_db",
            ParamTarget::PitchSt => "pitch_st",
            ParamTarget::LowPassHz => "low_pass_hz",
            ParamTarget::LayerBlend(layer) => {
                all.text("layer", layer);
                "layer_blend"
            }
        };
        all.text("target", target);
        all.put("curve", curve(&binding.curve));
        all.done()
    });
    all.list("bindings", bindings);
    match plain(&def.root) {
        Some(sound) => all.text("sound", sound),
        None => all.put("container", container(&def.root)),
    }
    all.done()
}

/// The sound of a clip that is as usual in everything else.
fn plain(node: &ContainerNode) -> Option<&str> {
    match node {
        ContainerNode::Clip(clip) => {
            let usual = clip.weight == 1.0 && clip.gain_db == 0.0 && clip.pitch_st == 0.0;
            (usual && !clip.stream).then_some(clip.path.as_str())
        }
        _ => None,
    }
}

fn attenuation(model: &DistanceModel) -> JsonValue {
    let mut all = Fields::new();
    match model {
        DistanceModel::Inverse {
            ref_distance,
            max_distance,
            rolloff,
        } => {
            all.text("type", "inverse");
            all.put("ref", number(*ref_distance));
            all.put("max", number(*max_distance));
            all.put("rolloff", number(*rolloff));
        }
        DistanceModel::Linear {
            ref_distance,
            max_distance,
        } => {
            all.text("type", "linear");
            all.put("ref", number(*ref_distance));
            all.put("max", number(*max_distance));
        }
        DistanceModel::CustomCurve {
            points: all_points,
            len,
        } => {
            all.text("type", "curve");
            all.put("points", points(&all_points[..*len]));
        }
    }
    all.done()
}

fn cone(cone: &SoundCone) -> JsonValue {
    let mut all = Fields::new();
    all.put("inner", degrees(cone.inner_angle_rad));
    all.put("outer", degrees(cone.outer_angle_rad));
    all.number("outer_gain", cone.outer_gain, 1.0);
    if let Some(cutoff) = cone.outer_lpf_hz {
        all.put("outer_lpf", number(cutoff));
    }
    all.done()
}

fn container(node: &ContainerNode) -> JsonValue {
    let mut all = Fields::new();
    match node {
        ContainerNode::Clip(clip) => {
            all.text("type", "clip");
            all.text("sound", &clip.path);
            all.number("weight", clip.weight, 1.0);
            all.number("gain_db", clip.gain_db, 0.0);
            all.number("pitch_st", clip.pitch_st, 0.0);
            all.flag("stream", clip.stream, false);
        }
        ContainerNode::Random {
            avoid_repeat,
            children,
        } => {
            all.text("type", "random");
            all.flag("avoid_repeat", *avoid_repeat, true);
            all.list("children", children.iter().map(container));
        }
        ContainerNode::Sequence { children } => {
            all.text("type", "sequence");
            all.list("children", children.iter().map(container));
        }
        ContainerNode::Layered { layers } => {
            all.text("type", "layered");
            let layers = layers.iter().map(|layer| {
                let mut all = Fields::new();
                all.text("name", &layer.name);
                all.number("gain_db", layer.gain_db, 0.0);
                match plain(&layer.child) {
                    Some(sound) => all.text("sound", sound),
                    None => all.put("child", container(&layer.child)),
                }
                all.done()
            });
            all.list("layers", layers);
        }
        ContainerNode::Switch {
            state_name,
            cases,
            default,
        } => {
            all.text("type", "switch");
            all.text("state", state_name);
            let cases = cases
                .iter()
                .map(|(name, case)| (name.clone(), container(case)));
            all.put("cases", JsonValue::Object(cases.collect()));
            if let Some(default) = default {
                all.put("default", container(default));
            }
        }
    }
    all.done()
}

fn music(bank: &MusicBank) -> JsonValue {
    let mut all = Fields::new();
    let segments = bank.segments.iter();
    all.map(
        "segments",
        segments.map(|(name, def)| (name.clone(), segment(def))),
    );
    all.list("transitions", bank.transitions.iter().map(transition));
    let playlists = bank.playlists.iter();
    all.map(
        "playlists",
        playlists.map(|(name, def)| (name.clone(), playlist(def))),
    );
    let states = bank.states.iter();
    all.map(
        "states",
        states.map(|(name, def)| (name.clone(), state(def))),
    );
    all.done()
}

fn segment(def: &MusicSegmentDef) -> JsonValue {
    let mut all = Fields::new();
    let bpm = def.bpm as f32;
    all.put("bpm", number(bpm));
    if def.time_sig != TimeSignature::FOUR_FOUR {
        let signature = [def.time_sig.numerator, def.time_sig.denominator];
        let signature = signature.map(|n| whole(u64::from(n)));
        all.put("time_signature", JsonValue::Array(signature.to_vec()));
    }
    if let Some(length) = def.length_frames {
        all.put("length_frames", whole(length));
    }
    let layers = def.layers.iter().map(|layer| {
        let mut all = Fields::new();
        all.text("name", &layer.name);
        all.text("sound", &layer.sound);
        all.number("gain", layer.gain, 1.0);
        if let Some((param, shape)) = &layer.param_curve {
            all.text("param", param);
            all.put("curve", curve(shape));
        }
        all.done()
    });
    all.list("layers", layers);
    let markers = def.markers.iter().map(|marker| {
        let mut all = Fields::new();
        all.put("id", whole(u64::from(marker.id)));
        all.put("frame", whole(marker.frame));
        all.done()
    });
    all.list("markers", markers);
    all.done()
}

fn transition(def: &MusicTransitionDef) -> JsonValue {
    let mut all = Fields::new();
    for (name, value) in [
        ("from", &def.from),
        ("to", &def.to),
        ("stinger", &def.stinger),
    ] {
        if let Some(value) = value {
            all.text(name, value);
        }
    }
    match def.sync {
        SyncPoint::Immediate => all.text("sync", "immediate"),
        SyncPoint::NextBeat => all.text("sync", "beat"),
        SyncPoint::NextBar => all.text("sync", "bar"),
        SyncPoint::NextGrid {
            subdivisions_per_beat,
        } => {
            all.text("sync", "grid");
            all.put("grid", whole(u64::from(subdivisions_per_beat)));
        }
        SyncPoint::NextMarker(id) => all.put("marker", whole(u64::from(id))),
    }
    all.number("fade", def.fade_secs, 0.0);
    if let Some((sound, gain)) = &def.bridge {
        let mut bridge = Fields::new();
        bridge.text("sound", sound);
        bridge.number("gain", *gain, 1.0);
        all.put("bridge", bridge.done());
    }
    all.flag("match_position", def.match_position, false);
    all.done()
}

fn playlist(def: &MusicPlaylistDef) -> JsonValue {
    let mut all = Fields::new();
    let mode = match def.mode {
        PlaylistMode::Sequential => "sequential",
        PlaylistMode::Loop => "loop",
        PlaylistMode::RandomNoRepeat => "random",
    };
    all.text("mode", mode);
    let segments = def.segments.iter().map(|name| text(name));
    all.put("segments", JsonValue::Array(segments.collect()));
    all.done()
}

fn state(def: &MusicStateDef) -> JsonValue {
    let mut all = Fields::new();
    for (name, value) in [("segment", &def.segment), ("playlist", &def.playlist)] {
        if let Some(value) = value {
            all.text(name, value);
        }
    }
    let params = def.params.iter();
    all.map(
        "params",
        params.map(|(name, value)| (name.clone(), number(*value))),
    );
    all.done()
}

fn snapshot(def: &SnapshotDef) -> JsonValue {
    let mut all = Fields::new();
    all.number("fade", def.default_fade_secs, 0.25);
    let buses = def.buses.iter().map(|(name, bus)| {
        let mut all = Fields::new();
        if let Some(volume) = bus.volume {
            all.put("volume", number(volume));
        }
        if let Some(mute) = bus.mute {
            all.put("mute", JsonValue::Bool(mute));
        }
        if let Some(cutoff) = bus.low_pass_hz {
            all.put("low_pass", cutoff.map_or(JsonValue::Null, number));
        }
        if let Some(send) = bus.reverb_send {
            all.put("reverb_send", number(send));
        }
        (name.clone(), all.done())
    });
    all.put("buses", JsonValue::Object(buses.collect()));
    all.done()
}
