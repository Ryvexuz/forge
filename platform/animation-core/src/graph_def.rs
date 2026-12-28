//! The plain data form of an animation graph, saved as versioned JSON.
//!
//! Clips are referred to by name; their keys stay in the imported files.

use crate::AnimError;
use crate::motion::RootMotionDef;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use std::collections::BTreeMap;

/// Value of `format` in a saved graph.
pub const GRAPH_FORMAT: &str = "animation-graph";
/// Version written by [`GraphDef::to_json`] and accepted by [`GraphDef::from_json`].
pub const GRAPH_VERSION: u32 = 1;
/// What such a file can say, for scripts and for people.
pub const DESCRIPTION: &str = include_str!("../docs/GRAPHS.md");

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphDef {
    pub parameters: Vec<ParameterDef>,
    pub clips: Vec<ClipDef>,
    pub blend_spaces: Vec<BlendSpaceDef>,
    pub searches: Vec<SearchDef>,
    pub warps: Vec<WarpDef>,
    pub machines: Vec<MachineDef>,
    /// The first layer is the base; later layers go on top of it in order.
    pub layers: Vec<LayerDef>,
    pub root_motion: Option<RootMotionDef>,
    /// Joints that are to stand on the ground where it is not level, see [`crate::feet`].
    pub feet: Vec<FootDef>,
    /// Hair, tails and capes that swing by themselves, see [`crate::dangle`].
    pub dangle: Vec<DangleDef>,
    /// For clips from other files: names of their joints and the joints of the
    /// figure that move like them. Names that differ only in capitals, spaces,
    /// `_`, `-`, `.` or a part before `:` need no entry.
    pub joints: BTreeMap<String, String>,
    /// For what is mirrored: joints and their other sides. Those with names like `hand_l` and
    /// `hand_r`, or `LeftFoot` and `RightFoot`, need no entry.
    pub sides: BTreeMap<String, String>,
}

/// A foot. The two joints above it are its knee and its leg.
#[derive(Debug, Clone, PartialEq)]
pub struct FootDef {
    pub joint: String,
    /// How far up and down it goes, in metres of the figure.
    pub reach: f64,
}

/// A strand: a joint and all that hang on it, which nobody moves on purpose.
#[derive(Debug, Clone, PartialEq)]
pub struct DangleDef {
    pub joint: String,
    /// How often in a second it would swing about its place without gravity. 0 is loose like a
    /// rope, and higher is stiffer.
    pub hertz: f64,
    /// How quickly that calms down. At 1 it does not swing at all.
    pub damping: f64,
    /// How much it feels its weight. 1 is as in the world.
    pub gravity: f64,
    /// How much the air holds it: the part of the wind, or of its own speed, per second.
    pub air: f64,
    /// How thick it is, in metres. It stays that far out of the body.
    pub radius: f64,
}

impl DangleDef {
    /// As usual hair and cloth hang.
    pub fn new(joint: &str) -> Self {
        Self {
            joint: joint.to_owned(),
            hertz: 1.0,
            damping: 0.2,
            gravity: 1.0,
            air: 1.0,
            radius: 0.02,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParameterKind {
    /// `smoothing_hz` follows changes with a critically damped spring, for
    /// blend spaces and layer weights. Conditions see the set value.
    Float {
        default: f64,
        smoothing_hz: Option<f64>,
    },
    Bool {
        default: bool,
    },
    /// Stays set until a transition that tests it is taken.
    Trigger,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParameterDef {
    pub name: String,
    pub kind: ParameterKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NamedTime {
    pub name: String,
    /// Seconds from the start of the clip.
    pub time: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClipDef {
    /// The name in the graph, and in the file unless `clip` says otherwise.
    pub name: String,
    /// A model file with the clip, by its path from the folder of the graph.
    /// `None` is the file of the figure itself.
    pub file: Option<String>,
    pub clip: Option<String>,
    pub looping: bool,
    /// Left and right are exchanged. Events and markers are as they are here.
    pub mirror: bool,
    pub events: Vec<NamedTime>,
    /// Clips with the same marker names, in the same cyclic order, are kept in
    /// step segment by segment; without markers, by normalised time.
    pub sync_markers: Vec<NamedTime>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlendSampleDef {
    pub clip: String,
    /// One value per axis.
    pub at: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlendSpaceDef {
    pub name: String,
    /// One or two float parameters.
    pub axes: Vec<String>,
    pub samples: Vec<BlendSampleDef>,
}

/// Recorded movement in which a figure finds by itself what fits best to how it stands and to where
/// it is to go (motion matching). It needs root motion.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchDef {
    pub name: String,
    pub clips: Vec<String>,
    /// Looks through each clip also with left and right exchanged. Then what is recorded to one side
    /// is there for both. Events with names for a side have that of the other.
    pub mirrored: bool,
    /// What has to fit when it goes from one moment to another, such as the feet.
    pub joints: Vec<String>,
    /// Float parameters: where it is to go, along x and z of the figure, in metres per second.
    pub velocity: [String; 2],
    /// A float parameter: how many degrees it is to turn about y from where it looks now. Without
    /// one it goes on looking where it does.
    pub turn: Option<String>,
    /// How much the way counts against how well the pose fits.
    pub path: f64,
    /// Seconds in which it is half way to a new speed.
    pub half_life: f64,
    /// Seconds from one look to the next.
    pub every: f64,
    /// Seconds in which the old movement fades after a jump.
    pub blend: f64,
    /// No clip turns by exactly what is wanted. So many degrees in a second are added at most while
    /// it moves.
    pub steer: f64,
}

/// A stretch of a clip at whose end the figure is to be where the game says. It needs root motion.
/// Stretches of several clips can have the same name.
#[derive(Debug, Clone, PartialEq)]
pub struct WarpDef {
    pub name: String,
    pub clip: String,
    /// Seconds into the clip.
    pub from: f64,
    pub to: f64,
    /// What is to be there, such as a hand. Without one it is the figure itself.
    pub joint: Option<String>,
}

impl SearchDef {
    pub fn new(name: &str, velocity: [&str; 2]) -> Self {
        Self {
            name: name.to_owned(),
            clips: Vec::new(),
            mirrored: false,
            joints: Vec::new(),
            velocity: velocity.map(str::to_owned),
            turn: None,
            path: 1.0,
            half_life: 0.15,
            every: 0.1,
            blend: 0.25,
            steer: 25.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MotionDef {
    /// By the name of a [`SearchDef`].
    Search(String),
    Clip(String),
    BlendSpace(String),
    Machine(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateDef {
    pub name: String,
    pub motion: MotionDef,
    /// Play rate, zero or more.
    pub speed: f64,
    /// Float parameter multiplying `speed`; negative values count as zero.
    pub speed_param: Option<String>,
    /// Where an editor draws it. It has no other meaning.
    pub at: Option<[f64; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    Equal,
    NotEqual,
    IsTrue,
    IsFalse,
    Triggered,
}

const OPS: [(CompareOp, &str); 9] = [
    (CompareOp::Greater, ">"),
    (CompareOp::GreaterEqual, ">="),
    (CompareOp::Less, "<"),
    (CompareOp::LessEqual, "<="),
    (CompareOp::Equal, "=="),
    (CompareOp::NotEqual, "!="),
    (CompareOp::IsTrue, "is_true"),
    (CompareOp::IsFalse, "is_false"),
    (CompareOp::Triggered, "triggered"),
];

impl CompareOp {
    pub(crate) fn compares_floats(self) -> bool {
        !matches!(self, Self::IsTrue | Self::IsFalse | Self::Triggered)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConditionDef {
    pub param: String,
    pub op: CompareOp,
    /// Compared against by the float operators, unused otherwise.
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionBlend {
    CrossFade,
    /// Switch at once and decay the difference from the old motion.
    Inertial,
}

/// Cross-fade weight curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EaseDef {
    Linear,
    QuadIn,
    QuadOut,
    QuadInOut,
    CubicIn,
    CubicOut,
    CubicInOut,
    SineIn,
    SineOut,
    SineInOut,
    /// CSS-style control points `[x1, y1, x2, y2]`, each in `[0, 1]`.
    Bezier([f64; 4]),
}

const EASES: [(EaseDef, &str); 10] = [
    (EaseDef::Linear, "linear"),
    (EaseDef::QuadIn, "quad_in"),
    (EaseDef::QuadOut, "quad_out"),
    (EaseDef::QuadInOut, "quad_in_out"),
    (EaseDef::CubicIn, "cubic_in"),
    (EaseDef::CubicOut, "cubic_out"),
    (EaseDef::CubicInOut, "cubic_in_out"),
    (EaseDef::SineIn, "sine_in"),
    (EaseDef::SineOut, "sine_out"),
    (EaseDef::SineInOut, "sine_in_out"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionDef {
    /// `None` leaves from any state (`"*"` in JSON).
    pub from: Option<String>,
    pub to: String,
    /// All must hold.
    pub when: Vec<ConditionDef>,
    /// Phase of the source cycle that has to be reached.
    pub exit_time: Option<f64>,
    /// Lower numbers are tried first; ties keep declaration order.
    pub priority: i64,
    /// Blend length in seconds.
    pub duration: f64,
    pub blend: TransitionBlend,
    pub ease: EaseDef,
    /// Whether another transition may start while this one is blending.
    pub interruptible: bool,
    /// The target continues at the source's cycle phase.
    pub sync: bool,
}

impl TransitionDef {
    /// A 0.2 s ease-in-out cross-fade with no condition yet.
    pub fn new(from: Option<&str>, to: &str) -> Self {
        Self {
            from: from.map(str::to_owned),
            to: to.to_owned(),
            when: Vec::new(),
            exit_time: None,
            priority: 0,
            duration: 0.2,
            blend: TransitionBlend::CrossFade,
            ease: EaseDef::SineInOut,
            interruptible: true,
            sync: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MachineDef {
    pub name: String,
    pub entry: String,
    pub states: Vec<StateDef>,
    pub transitions: Vec<TransitionDef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerMode {
    Override,
    /// Adds each clip's difference from a reference pose.
    Additive(AdditiveReference),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdditiveReference {
    RestPose,
    /// The first frame of the clip being played.
    ClipStart,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaskDef {
    pub joint: String,
    pub weight: f64,
    /// Also apply to every joint below this one.
    pub descendants: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayerDef {
    pub name: String,
    pub machine: String,
    pub mode: LayerMode,
    pub weight: f64,
    /// Float parameter multiplying `weight`, clamped to `[0, 1]`.
    pub weight_param: Option<String>,
    /// Applied in order. Empty means every joint at full weight.
    pub mask: Vec<MaskDef>,
}

fn bad(path: &str, message: impl std::fmt::Display) -> AnimError {
    AnimError::MalformedFormat(format!("{path}: {message}"))
}

/// A JSON object whose unknown keys have already been refused.
struct Object<'a> {
    path: String,
    map: &'a BTreeMap<String, JsonValue>,
}

impl<'a> Object<'a> {
    fn new(value: &'a JsonValue, path: String, keys: &[&str]) -> Result<Self, AnimError> {
        let map = value
            .as_object()
            .ok_or_else(|| bad(&path, "expected an object"))?;
        if let Some(key) = map.keys().find(|k| !keys.contains(&k.as_str())) {
            return Err(bad(&path, format!("unknown key \"{key}\"")));
        }
        Ok(Self { path, map })
    }

    fn at(&self, key: &str) -> String {
        format!("{}.{key}", self.path)
    }

    fn required(&self, key: &str) -> Result<&'a JsonValue, AnimError> {
        self.map
            .get(key)
            .ok_or_else(|| bad(&self.path, format!("missing \"{key}\"")))
    }

    fn string(&self, key: &str) -> Result<String, AnimError> {
        string(self.required(key)?, &self.at(key))
    }

    fn optional_string(&self, key: &str) -> Result<Option<String>, AnimError> {
        self.map
            .get(key)
            .map(|v| string(v, &self.at(key)))
            .transpose()
    }

    fn number_or(&self, key: &str, default: f64) -> Result<f64, AnimError> {
        self.map
            .get(key)
            .map_or(Ok(default), |v| number(v, &self.at(key)))
    }

    fn flag_or(&self, key: &str, default: bool) -> Result<bool, AnimError> {
        self.map.get(key).map_or(Ok(default), |v| {
            v.as_bool()
                .ok_or_else(|| bad(&self.at(key), "expected true or false"))
        })
    }

    /// Items of an array, each with its path; a missing key is an empty list.
    fn list(&self, key: &str) -> Result<Vec<(String, &'a JsonValue)>, AnimError> {
        let Some(value) = self.map.get(key) else {
            return Ok(Vec::new());
        };
        let items = value
            .as_array()
            .ok_or_else(|| bad(&self.at(key), "expected an array"))?;
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("{}[{i}]", self.at(key)), v))
            .collect())
    }
}

fn string(value: &JsonValue, path: &str) -> Result<String, AnimError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| bad(path, "expected a string"))
}

fn number(value: &JsonValue, path: &str) -> Result<f64, AnimError> {
    value
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| bad(path, "expected a finite number"))
}

fn parse_parameter(path: String, value: &JsonValue) -> Result<ParameterDef, AnimError> {
    let o = Object::new(value, path, &["name", "type", "default", "smoothing_hz"])?;
    let kind = o.string("type")?;
    if kind != "float" && o.map.contains_key("smoothing_hz") {
        return Err(bad(&o.path, "only float parameters are smoothed"));
    }
    let kind = match kind.as_str() {
        "float" => ParameterKind::Float {
            default: o.number_or("default", 0.0)?,
            smoothing_hz: o
                .map
                .get("smoothing_hz")
                .map(|v| number(v, &o.at("smoothing_hz")))
                .transpose()?,
        },
        "bool" => ParameterKind::Bool {
            default: o.flag_or("default", false)?,
        },
        "trigger" if !o.map.contains_key("default") => ParameterKind::Trigger,
        "trigger" => return Err(bad(&o.path, "a trigger has no default")),
        other => return Err(bad(&o.at("type"), format!("unknown type \"{other}\""))),
    };
    Ok(ParameterDef {
        name: o.string("name")?,
        kind,
    })
}

fn parse_named_time(path: String, value: &JsonValue) -> Result<NamedTime, AnimError> {
    let o = Object::new(value, path, &["name", "time"])?;
    Ok(NamedTime {
        name: o.string("name")?,
        time: number(o.required("time")?, &o.at("time"))?,
    })
}

fn parse_clip_def(path: String, value: &JsonValue) -> Result<ClipDef, AnimError> {
    let o = Object::new(
        value,
        path,
        &[
            "name",
            "file",
            "clip",
            "looping",
            "mirror",
            "events",
            "sync_markers",
        ],
    )?;
    let times = |key| -> Result<Vec<NamedTime>, AnimError> {
        o.list(key)?
            .into_iter()
            .map(|(p, v)| parse_named_time(p, v))
            .collect()
    };
    Ok(ClipDef {
        name: o.string("name")?,
        file: o.optional_string("file")?,
        clip: o.optional_string("clip")?,
        looping: o.flag_or("looping", true)?,
        mirror: o.flag_or("mirror", false)?,
        events: times("events")?,
        sync_markers: times("sync_markers")?,
    })
}

fn parse_blend_space(path: String, value: &JsonValue) -> Result<BlendSpaceDef, AnimError> {
    let o = Object::new(value, path, &["name", "axes", "samples"])?;
    let mut samples = Vec::new();
    for (p, v) in o.list("samples")? {
        let s = Object::new(v, p, &["clip", "at"])?;
        samples.push(BlendSampleDef {
            clip: s.string("clip")?,
            at: s
                .list("at")?
                .into_iter()
                .map(|(p, v)| number(v, &p))
                .collect::<Result<_, _>>()?,
        });
    }
    Ok(BlendSpaceDef {
        name: o.string("name")?,
        axes: o
            .list("axes")?
            .into_iter()
            .map(|(p, v)| string(v, &p))
            .collect::<Result<_, _>>()?,
        samples,
    })
}

fn parse_state(path: String, value: &JsonValue) -> Result<StateDef, AnimError> {
    let o = Object::new(
        value,
        path,
        &[
            "name",
            "clip",
            "blend_space",
            "search",
            "machine",
            "speed",
            "speed_param",
            "at",
        ],
    )?;
    let motions = [
        o.optional_string("clip")?.map(MotionDef::Clip),
        o.optional_string("blend_space")?.map(MotionDef::BlendSpace),
        o.optional_string("search")?.map(MotionDef::Search),
        o.optional_string("machine")?.map(MotionDef::Machine),
    ];
    let mut motions = motions.into_iter().flatten();
    let (Some(motion), None) = (motions.next(), motions.next()) else {
        return Err(bad(
            &o.path,
            "give exactly one of \"clip\", \"blend_space\", \"search\" or \"machine\"",
        ));
    };
    let mut at = None;
    if let Some(place) = o.map.get("at") {
        let path = o.at("at");
        let [x, y] = place.as_array().unwrap_or_default() else {
            return Err(bad(&path, "expected [x, y]"));
        };
        at = Some([number(x, &path)?, number(y, &path)?]);
    }
    Ok(StateDef {
        name: o.string("name")?,
        motion,
        at,
        speed: o.number_or("speed", 1.0)?,
        speed_param: o.optional_string("speed_param")?,
    })
}

fn parse_ease(value: &JsonValue, path: &str) -> Result<EaseDef, AnimError> {
    if let Some(name) = value.as_str() {
        return EASES
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(e, _)| *e)
            .ok_or_else(|| bad(path, format!("unknown easing \"{name}\"")));
    }
    let points = value
        .as_array()
        .filter(|a| a.len() == 4)
        .ok_or_else(|| bad(path, "expected an easing name or [x1, y1, x2, y2]"))?;
    let mut out = [0.0; 4];
    for (slot, v) in out.iter_mut().zip(points) {
        *slot = number(v, path)?;
    }
    Ok(EaseDef::Bezier(out))
}

fn parse_transition(path: String, value: &JsonValue) -> Result<TransitionDef, AnimError> {
    let o = Object::new(
        value,
        path,
        &[
            "from",
            "to",
            "when",
            "exit_time",
            "priority",
            "duration",
            "blend",
            "ease",
            "interruptible",
            "sync",
        ],
    )?;
    let from = o.string("from")?;
    let mut out = TransitionDef::new((from != "*").then_some(from.as_str()), &o.string("to")?);
    for (p, v) in o.list("when")? {
        let c = Object::new(v, p, &["param", "op", "value"])?;
        let name = c.string("op")?;
        let op = OPS
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(op, _)| *op)
            .ok_or_else(|| bad(&c.at("op"), format!("unknown operator \"{name}\"")))?;
        if op.compares_floats() != c.map.contains_key("value") {
            return Err(bad(
                &c.path,
                format!("\"value\" goes with a comparison and only with one (op \"{name}\")"),
            ));
        }
        out.when.push(ConditionDef {
            param: c.string("param")?,
            op,
            value: c.number_or("value", 0.0)?,
        });
    }
    out.exit_time = o
        .map
        .get("exit_time")
        .map(|v| number(v, &o.at("exit_time")))
        .transpose()?;
    if let Some(v) = o.map.get("priority") {
        out.priority = v
            .as_i64()
            .ok_or_else(|| bad(&o.at("priority"), "expected a whole number"))?;
    }
    out.duration = o.number_or("duration", out.duration)?;
    out.blend = match o.optional_string("blend")?.as_deref() {
        None | Some("crossfade") => TransitionBlend::CrossFade,
        Some("inertial") => TransitionBlend::Inertial,
        Some(other) => return Err(bad(&o.at("blend"), format!("unknown blend \"{other}\""))),
    };
    if let Some(v) = o.map.get("ease") {
        out.ease = parse_ease(v, &o.at("ease"))?;
    }
    out.interruptible = o.flag_or("interruptible", out.interruptible)?;
    out.sync = o.flag_or("sync", out.sync)?;
    Ok(out)
}

fn parse_machine(path: String, value: &JsonValue) -> Result<MachineDef, AnimError> {
    let o = Object::new(value, path, &["name", "entry", "states", "transitions"])?;
    Ok(MachineDef {
        name: o.string("name")?,
        entry: o.string("entry")?,
        states: o
            .list("states")?
            .into_iter()
            .map(|(p, v)| parse_state(p, v))
            .collect::<Result<_, _>>()?,
        transitions: o
            .list("transitions")?
            .into_iter()
            .map(|(p, v)| parse_transition(p, v))
            .collect::<Result<_, _>>()?,
    })
}

fn parse_layer(path: String, value: &JsonValue) -> Result<LayerDef, AnimError> {
    let o = Object::new(
        value,
        path,
        &[
            "name",
            "machine",
            "mode",
            "reference",
            "weight",
            "weight_param",
            "mask",
        ],
    )?;
    let reference = o.optional_string("reference")?;
    let mode = match o.optional_string("mode")?.as_deref() {
        None | Some("override") => {
            if reference.is_some() {
                return Err(bad(&o.path, "\"reference\" is only for additive layers"));
            }
            LayerMode::Override
        }
        Some("additive") => LayerMode::Additive(match reference.as_deref() {
            None | Some("clip_start") => AdditiveReference::ClipStart,
            Some("rest_pose") => AdditiveReference::RestPose,
            Some(other) => {
                return Err(bad(
                    &o.at("reference"),
                    format!("unknown reference \"{other}\""),
                ));
            }
        }),
        Some(other) => return Err(bad(&o.at("mode"), format!("unknown mode \"{other}\""))),
    };
    let mut mask = Vec::new();
    for (p, v) in o.list("mask")? {
        let m = Object::new(v, p, &["joint", "weight", "descendants"])?;
        mask.push(MaskDef {
            joint: m.string("joint")?,
            weight: m.number_or("weight", 1.0)?,
            descendants: m.flag_or("descendants", true)?,
        });
    }
    Ok(LayerDef {
        name: o.string("name")?,
        machine: o.string("machine")?,
        mode,
        weight: o.number_or("weight", 1.0)?,
        weight_param: o.optional_string("weight_param")?,
        mask,
    })
}

fn parse_search(path: String, value: &JsonValue) -> Result<SearchDef, AnimError> {
    let known = [
        "name",
        "clips",
        "mirrored",
        "joints",
        "velocity",
        "turn",
        "path",
        "half_life",
        "every",
        "blend",
        "steer",
    ];
    let o = Object::new(value, path, &known)?;
    let names = |key: &str| {
        let list = o.list(key)?.into_iter();
        list.map(|(p, v)| string(v, &p))
            .collect::<Result<Vec<_>, _>>()
    };
    let velocity: [String; 2] = names("velocity")?
        .try_into()
        .map_err(|_| bad(&o.at("velocity"), "expected two parameters, for x and z"))?;
    let usual = SearchDef::new(&o.string("name")?, ["", ""]);
    Ok(SearchDef {
        clips: names("clips")?,
        mirrored: o.flag_or("mirrored", false)?,
        joints: names("joints")?,
        velocity,
        turn: o.optional_string("turn")?,
        path: o.number_or("path", usual.path)?,
        half_life: o.number_or("half_life", usual.half_life)?,
        every: o.number_or("every", usual.every)?,
        blend: o.number_or("blend", usual.blend)?,
        steer: o.number_or("steer", usual.steer)?,
        ..usual
    })
}

fn parse_warp(path: String, value: &JsonValue) -> Result<WarpDef, AnimError> {
    let o = Object::new(value, path, &["name", "clip", "from", "to", "joint"])?;
    Ok(WarpDef {
        name: o.string("name")?,
        clip: o.string("clip")?,
        from: number(o.required("from")?, &o.at("from"))?,
        to: number(o.required("to")?, &o.at("to"))?,
        joint: o.optional_string("joint")?,
    })
}

fn parse_foot(path: String, value: &JsonValue) -> Result<FootDef, AnimError> {
    let o = Object::new(value, path, &["joint", "reach"])?;
    Ok(FootDef {
        joint: o.string("joint")?,
        reach: o.number_or("reach", 0.4)?,
    })
}

fn parse_dangle(path: String, value: &JsonValue) -> Result<DangleDef, AnimError> {
    let known = ["joint", "hertz", "damping", "gravity", "air", "radius"];
    let o = Object::new(value, path, &known)?;
    let usual = DangleDef::new(&o.string("joint")?);
    Ok(DangleDef {
        hertz: o.number_or("hertz", usual.hertz)?,
        damping: o.number_or("damping", usual.damping)?,
        gravity: o.number_or("gravity", usual.gravity)?,
        air: o.number_or("air", usual.air)?,
        radius: o.number_or("radius", usual.radius)?,
        ..usual
    })
}

fn object<const N: usize>(entries: [(&str, JsonValue); N]) -> BTreeMap<String, JsonValue> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn num(v: f64) -> JsonValue {
    JsonValue::Float(v)
}

fn flag(v: bool) -> JsonValue {
    JsonValue::Bool(v)
}

fn array<T>(items: &[T], each: impl Fn(&T) -> JsonValue) -> JsonValue {
    JsonValue::Array(items.iter().map(each).collect())
}

fn write_parameter(p: &ParameterDef) -> JsonValue {
    let mut o = object([("name", text(&p.name))]);
    match p.kind {
        ParameterKind::Float {
            default,
            smoothing_hz,
        } => {
            o.insert("type".into(), text("float"));
            o.insert("default".into(), num(default));
            if let Some(hz) = smoothing_hz {
                o.insert("smoothing_hz".into(), num(hz));
            }
        }
        ParameterKind::Bool { default } => {
            o.insert("type".into(), text("bool"));
            o.insert("default".into(), flag(default));
        }
        ParameterKind::Trigger => {
            o.insert("type".into(), text("trigger"));
        }
    }
    JsonValue::Object(o)
}

fn write_clip_def(c: &ClipDef) -> JsonValue {
    let time =
        |t: &NamedTime| JsonValue::Object(object([("name", text(&t.name)), ("time", num(t.time))]));
    let mut o = object([
        ("name", text(&c.name)),
        ("looping", flag(c.looping)),
        ("events", array(&c.events, time)),
        ("sync_markers", array(&c.sync_markers, time)),
    ]);
    for (key, value) in [("file", &c.file), ("clip", &c.clip)] {
        if let Some(value) = value {
            o.insert(key.into(), text(value));
        }
    }
    if c.mirror {
        o.insert("mirror".into(), flag(true));
    }
    JsonValue::Object(o)
}

fn write_blend_space(b: &BlendSpaceDef) -> JsonValue {
    let sample = |s: &BlendSampleDef| {
        JsonValue::Object(object([
            ("clip", text(&s.clip)),
            ("at", array(&s.at, |&v| num(v))),
        ]))
    };
    JsonValue::Object(object([
        ("name", text(&b.name)),
        ("axes", array(&b.axes, |a| text(a))),
        ("samples", array(&b.samples, sample)),
    ]))
}

fn write_search(s: &SearchDef) -> JsonValue {
    let mut o = object([
        ("name", text(&s.name)),
        ("clips", array(&s.clips, |c| text(c))),
        ("joints", array(&s.joints, |j| text(j))),
        ("velocity", array(&s.velocity, |v| text(v))),
        ("path", num(s.path)),
        ("half_life", num(s.half_life)),
        ("every", num(s.every)),
        ("blend", num(s.blend)),
        ("steer", num(s.steer)),
    ]);
    if let Some(turn) = &s.turn {
        o.insert("turn".into(), text(turn));
    }
    if s.mirrored {
        o.insert("mirrored".into(), flag(true));
    }
    JsonValue::Object(o)
}

fn write_warp(w: &WarpDef) -> JsonValue {
    let mut o = object([
        ("name", text(&w.name)),
        ("clip", text(&w.clip)),
        ("from", num(w.from)),
        ("to", num(w.to)),
    ]);
    if let Some(joint) = &w.joint {
        o.insert("joint".into(), text(joint));
    }
    JsonValue::Object(o)
}

fn write_state(s: &StateDef) -> JsonValue {
    let (key, motion) = match &s.motion {
        MotionDef::Search(name) => ("search", name),
        MotionDef::Clip(name) => ("clip", name),
        MotionDef::BlendSpace(name) => ("blend_space", name),
        MotionDef::Machine(name) => ("machine", name),
    };
    let mut o = object([
        ("name", text(&s.name)),
        (key, text(motion)),
        ("speed", num(s.speed)),
    ]);
    if let Some(p) = &s.speed_param {
        o.insert("speed_param".into(), text(p));
    }
    if let Some(at) = &s.at {
        o.insert("at".into(), array(at, |v| num(*v)));
    }
    JsonValue::Object(o)
}

fn write_transition(t: &TransitionDef) -> JsonValue {
    let condition = |c: &ConditionDef| {
        let name = OPS.iter().find(|(op, _)| *op == c.op).map_or("", |p| p.1);
        let mut o = object([("param", text(&c.param)), ("op", text(name))]);
        if c.op.compares_floats() {
            o.insert("value".into(), num(c.value));
        }
        JsonValue::Object(o)
    };
    let ease = match t.ease {
        EaseDef::Bezier(points) => array(&points, |&v| num(v)),
        named => text(EASES.iter().find(|(e, _)| *e == named).map_or("", |p| p.1)),
    };
    let blend = match t.blend {
        TransitionBlend::CrossFade => "crossfade",
        TransitionBlend::Inertial => "inertial",
    };
    let mut o = object([
        ("from", text(t.from.as_deref().unwrap_or("*"))),
        ("to", text(&t.to)),
        ("when", array(&t.when, condition)),
        ("priority", JsonValue::Int(t.priority)),
        ("duration", num(t.duration)),
        ("blend", text(blend)),
        ("ease", ease),
        ("interruptible", flag(t.interruptible)),
        ("sync", flag(t.sync)),
    ]);
    if let Some(e) = t.exit_time {
        o.insert("exit_time".into(), num(e));
    }
    JsonValue::Object(o)
}

fn write_machine(m: &MachineDef) -> JsonValue {
    JsonValue::Object(object([
        ("name", text(&m.name)),
        ("entry", text(&m.entry)),
        ("states", array(&m.states, write_state)),
        ("transitions", array(&m.transitions, write_transition)),
    ]))
}

fn write_layer(l: &LayerDef) -> JsonValue {
    let mask = |m: &MaskDef| {
        JsonValue::Object(object([
            ("joint", text(&m.joint)),
            ("weight", num(m.weight)),
            ("descendants", flag(m.descendants)),
        ]))
    };
    let mut o = object([
        ("name", text(&l.name)),
        ("machine", text(&l.machine)),
        ("weight", num(l.weight)),
        ("mask", array(&l.mask, mask)),
    ]);
    match l.mode {
        LayerMode::Override => {
            o.insert("mode".into(), text("override"));
        }
        LayerMode::Additive(reference) => {
            o.insert("mode".into(), text("additive"));
            let reference = match reference {
                AdditiveReference::RestPose => "rest_pose",
                AdditiveReference::ClipStart => "clip_start",
            };
            o.insert("reference".into(), text(reference));
        }
    }
    if let Some(p) = &l.weight_param {
        o.insert("weight_param".into(), text(p));
    }
    JsonValue::Object(o)
}

impl GraphDef {
    /// Reads a saved graph. This checks the shape of the data; references and
    /// ranges are checked by [`crate::graph::AnimGraph::compile`].
    pub fn from_json(source: &str) -> Result<Self, AnimError> {
        let root = parse_json_with_options(source, JsonOptions::strict(16 << 20, 16))
            .map_err(|e| AnimError::MalformedFormat(e.0))?;
        let map = root
            .as_object()
            .ok_or_else(|| bad("graph", "expected an object"))?;
        // Check the header first so a newer file is named as such.
        if map.get("format").and_then(JsonValue::as_str) != Some(GRAPH_FORMAT) {
            return Err(bad(
                "graph",
                format!("\"format\" must be \"{GRAPH_FORMAT}\""),
            ));
        }
        let version = map
            .get("version")
            .and_then(JsonValue::as_u32)
            .ok_or_else(|| bad("graph", "\"version\" must be a whole number"))?;
        if version != GRAPH_VERSION {
            return Err(AnimError::UnsupportedVersion(version));
        }
        let o = Object::new(
            &root,
            "graph".into(),
            &[
                "format",
                "version",
                "parameters",
                "clips",
                "blend_spaces",
                "searches",
                "warps",
                "machines",
                "layers",
                "root_motion",
                "feet",
                "dangle",
                "joints",
                "sides",
            ],
        )?;
        macro_rules! items {
            ($key:literal, $parse:ident) => {
                o.list($key)?
                    .into_iter()
                    .map(|(p, v)| $parse(p, v))
                    .collect::<Result<Vec<_>, _>>()?
            };
        }
        let names = |key: &str| match o.map.get(key) {
            None | Some(JsonValue::Null) => Ok(BTreeMap::new()),
            Some(value) => {
                let path = o.at(key);
                let names = value
                    .as_object()
                    .ok_or_else(|| bad(&path, "expected an object"))?;
                let names = names
                    .iter()
                    .map(|(from, to)| Ok((from.clone(), string(to, &format!("{path}.{from}"))?)));
                names.collect::<Result<_, AnimError>>()
            }
        };
        let root_motion = match o.map.get("root_motion") {
            None | Some(JsonValue::Null) => None,
            Some(value) => {
                let r = Object::new(
                    value,
                    o.at("root_motion"),
                    &["joint", "vertical", "rotation"],
                )?;
                Some(RootMotionDef {
                    joint: r.string("joint")?,
                    vertical: r.flag_or("vertical", false)?,
                    rotation: r.flag_or("rotation", true)?,
                })
            }
        };
        Ok(Self {
            parameters: items!("parameters", parse_parameter),
            clips: items!("clips", parse_clip_def),
            blend_spaces: items!("blend_spaces", parse_blend_space),
            searches: items!("searches", parse_search),
            warps: items!("warps", parse_warp),
            machines: items!("machines", parse_machine),
            layers: items!("layers", parse_layer),
            root_motion,
            feet: items!("feet", parse_foot),
            dangle: items!("dangle", parse_dangle),
            joints: names("joints")?,
            sides: names("sides")?,
        })
    }

    /// Writes the graph as JSON with a fixed key order.
    pub fn to_json(&self) -> Result<String, AnimError> {
        let mut o = object([
            ("format", text(GRAPH_FORMAT)),
            ("version", JsonValue::Int(i64::from(GRAPH_VERSION))),
            ("parameters", array(&self.parameters, write_parameter)),
            ("clips", array(&self.clips, write_clip_def)),
            ("blend_spaces", array(&self.blend_spaces, write_blend_space)),
            ("machines", array(&self.machines, write_machine)),
            ("layers", array(&self.layers, write_layer)),
        ]);
        if let Some(r) = &self.root_motion {
            let root = object([
                ("joint", text(&r.joint)),
                ("vertical", flag(r.vertical)),
                ("rotation", flag(r.rotation)),
            ]);
            o.insert("root_motion".into(), JsonValue::Object(root));
        }
        if !self.searches.is_empty() {
            o.insert("searches".into(), array(&self.searches, write_search));
        }
        if !self.warps.is_empty() {
            o.insert("warps".into(), array(&self.warps, write_warp));
        }
        if !self.feet.is_empty() {
            let foot = |f: &FootDef| {
                JsonValue::Object(object([("joint", text(&f.joint)), ("reach", num(f.reach))]))
            };
            o.insert("feet".into(), array(&self.feet, foot));
        }
        if !self.dangle.is_empty() {
            let strand = |d: &DangleDef| {
                JsonValue::Object(object([
                    ("joint", text(&d.joint)),
                    ("hertz", num(d.hertz)),
                    ("damping", num(d.damping)),
                    ("gravity", num(d.gravity)),
                    ("air", num(d.air)),
                    ("radius", num(d.radius)),
                ]))
            };
            o.insert("dangle".into(), array(&self.dangle, strand));
        }
        for (key, names) in [("joints", &self.joints), ("sides", &self.sides)] {
            if !names.is_empty() {
                let names = names.iter().map(|(k, v)| (k.clone(), text(v)));
                o.insert(key.into(), JsonValue::Object(names.collect()));
            }
        }
        to_json_pretty(&JsonValue::Object(o)).map_err(|e| AnimError::MalformedFormat(e.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(value: &JsonValue, into: &mut Vec<String>) {
        match value {
            JsonValue::Object(map) => {
                for (key, value) in map {
                    into.push(key.clone());
                    keys(value, into);
                }
            }
            JsonValue::Array(items) => items.iter().for_each(|item| keys(item, into)),
            _ => {}
        }
    }

    #[test]
    fn the_example_in_the_document_has_every_field() {
        let example = DESCRIPTION.split("```json").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let graph = GraphDef::from_json(example).unwrap();
        let mut used = Vec::new();
        keys(&foundation::json::parse_json(example).unwrap(), &mut used);
        // The lists of names that the reader knows are all in this file.
        let code = include_str!("graph_def.rs");
        let code = code.split("#[cfg(test)]").next().unwrap();
        let reader =
            &code[code.find("fn parse_parameter").unwrap()..code.find("fn object<").unwrap()];
        let mut lists = reader
            .split("&[")
            .skip(1)
            .map(|rest| rest.split(']').next().unwrap());
        let mut known = 0;
        while let Some(list) = lists.next() {
            for name in list.split('"').skip(1).step_by(2) {
                assert!(
                    used.iter().any(|key| key == name),
                    "the example has no `{name}`"
                );
                known += 1;
            }
        }
        assert!(known > 50, "{known}");
        // All of it is more than words: what is written again says the same.
        let again = GraphDef::from_json(&graph.to_json().unwrap()).unwrap();
        assert_eq!(again, graph);
    }
}
