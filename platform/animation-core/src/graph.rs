//! A [`GraphDef`] checked and bound to one skeleton and its clips. Immutable,
//! and shared by every character that plays it.

use crate::AnimError;
use crate::blend_space::BlendGeometry;
use crate::clip::SampledClip;
use crate::dangle::Dangles;
use crate::easing::{CubicBezier, Ease};
use crate::feet::Feet;
use crate::graph_def::{
    ClipDef, CompareOp, EaseDef, GraphDef, LayerMode, MotionDef, NamedTime, ParameterKind,
    TransitionBlend,
};
use crate::math::{Transform, Vec3};
use crate::mirror::{Mirror, other_side};
use crate::motion::{BoundClip, ClipEvent, Keys, RootMotion, Use};
use crate::seek::{Moments, Weights, Wish};
use crate::skeleton::Skeleton;
use crate::spring_damper::SpringParams;
use crate::warp::Warp;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Handle to a parameter of one graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamId(pub(crate) u16);

/// Handle to an event name of one graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct EventId(pub(crate) u16);

#[derive(Debug)]
pub(crate) struct Parameter {
    pub name: String,
    pub kind: ParameterKind,
    pub spring: Option<SpringParams>,
}

#[derive(Debug)]
pub(crate) struct Space {
    pub geometry: BlendGeometry,
    pub axes: [usize; 2],
    pub axis_count: usize,
    /// Clip index per sample.
    pub clips: Vec<usize>,
}

/// Seconds in which most of a turn is made up for.
const STEERS_IN: f64 = 0.25;

/// A [`crate::graph_def::SearchDef`] with its moments.
#[derive(Debug)]
pub(crate) struct Search {
    pub moments: Moments,
    velocity: [usize; 2],
    turn: Option<usize>,
    half_life: f64,
    pub every: f64,
    pub blend: f64,
    /// Radians per second.
    steer: f64,
}

impl Search {
    /// What the parameters ask for. `value` knows them by their place.
    pub fn wish(&self, value: impl Fn(usize) -> f64) -> Wish {
        let [x, z] = self.velocity.map(&value);
        Wish {
            velocity: Vec3::new(x, 0.0, z),
            turn: self.turn.map_or(0.0, value).to_radians(),
            half: self.half_life,
        }
    }

    /// How much more it has to turn in a step in which it does `root`.
    pub fn steer(&self, value: impl Fn(usize) -> f64, root: RootMotion, seconds: f64) -> f64 {
        let Some(turn) = self.turn.map(value).filter(|_| seconds > 0.0) else {
            return 0.0;
        };
        let speed = root.translation.length() / seconds;
        let most = self.steer * speed.min(1.0);
        let left = turn.to_radians() - root.yaw;
        (left / STEERS_IN).clamp(-most, most) * seconds
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Motion {
    Search(usize),
    Clip(usize),
    Space(usize),
    Machine(usize),
}

#[derive(Debug)]
pub(crate) struct State {
    pub name: String,
    pub motion: Motion,
    pub speed: f64,
    pub speed_param: Option<usize>,
    pub looping: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Easing {
    Named(Ease),
    Bezier(CubicBezier),
}

impl Easing {
    /// `t` in `[0, 1]`; validated at compile time, so evaluation cannot fail
    /// and falls back to linear only to stay total.
    pub fn eval(self, t: f64) -> f64 {
        match self {
            Self::Named(e) => e.eval(t).unwrap_or(t),
            Self::Bezier(b) => b.eval(t).unwrap_or(t),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Condition {
    pub param: usize,
    pub op: CompareOp,
    pub value: f64,
}

#[derive(Debug)]
pub(crate) struct Transition {
    pub from: Option<usize>,
    pub to: usize,
    pub when: Vec<Condition>,
    pub exit_time: Option<f64>,
    pub duration: f64,
    pub blend: TransitionBlend,
    pub ease: Easing,
    pub interruptible: bool,
    pub sync: bool,
}

#[derive(Debug)]
pub(crate) struct Machine {
    pub name: String,
    pub entry: usize,
    pub states: Vec<State>,
    /// In the order they are tried.
    pub transitions: Vec<Transition>,
}

#[derive(Debug)]
pub(crate) struct Layer {
    pub machine: usize,
    pub mode: LayerMode,
    pub weight: f64,
    pub weight_param: Option<usize>,
    pub mask: Vec<f64>,
    /// The joints whose movement in this layer shows. `None` if all do.
    pub needed: Option<Vec<bool>>,
}

/// A validated animation graph for one skeleton.
#[derive(Debug)]
pub struct AnimGraph {
    pub(crate) joints: usize,
    pub(crate) rest: Vec<Transform>,
    pub(crate) parameters: Vec<Parameter>,
    pub(crate) clips: Vec<BoundClip>,
    pub(crate) spaces: Vec<Space>,
    pub(crate) searches: Vec<Search>,
    pub(crate) warps: Vec<Warp>,
    pub(crate) machines: Vec<Machine>,
    pub(crate) layers: Vec<Layer>,
    pub(crate) events: Vec<String>,
    pub(crate) event_keys: usize,
    feet: Option<Feet>,
    dangles: Option<Dangles>,
}

fn invalid(path: impl std::fmt::Display, message: impl std::fmt::Display) -> AnimError {
    AnimError::InvalidInput(format!("{path}: {message}"))
}

fn unique<'a>(what: &str, names: impl Iterator<Item = &'a str>) -> Result<(), AnimError> {
    let mut seen: Vec<&str> = Vec::new();
    for name in names {
        if name.is_empty() {
            return Err(invalid(what, "a name is empty"));
        }
        if seen.contains(&name) {
            return Err(invalid(what, format!("\"{name}\" is defined twice")));
        }
        seen.push(name);
    }
    Ok(())
}

fn find<'a>(
    names: impl Iterator<Item = &'a str>,
    name: &str,
    path: &str,
    what: &str,
) -> Result<usize, AnimError> {
    let mut names = names;
    names
        .position(|n| n == name)
        .ok_or_else(|| invalid(path, format!("unknown {what} \"{name}\"")))
}

/// Events as `(name, phase)` become keys shared between clips: the same name
/// at the nearest phase is the same moment of the cycle.
fn assign_keys(
    clip: &[(u16, f64)],
    keys: &mut Vec<(u16, f64)>,
    looping: bool,
) -> Result<Vec<ClipEvent>, AnimError> {
    let mut used: Vec<usize> = Vec::new();
    let mut out = Vec::with_capacity(clip.len());
    for &(name, phase) in clip {
        let wrap = |reference: f64| {
            let d = phase - reference;
            if looping { d - d.round() } else { d }
        };
        let nearest = keys
            .iter()
            .enumerate()
            .filter(|(i, k)| k.0 == name && !used.contains(i))
            .min_by(|a, b| wrap(a.1.1).abs().total_cmp(&wrap(b.1.1).abs()))
            .map(|(i, _)| i);
        let key = nearest.unwrap_or_else(|| {
            keys.push((name, phase));
            keys.len() - 1
        });
        used.push(key);
        let reference = keys[key].1;
        out.push(ClipEvent {
            key: u16::try_from(key).map_err(|_| invalid("clips", "too many events"))?,
            name,
            offset: if looping {
                reference + wrap(reference)
            } else {
                phase
            },
        });
    }
    Ok(out)
}

impl AnimGraph {
    /// Checks `def` and binds it to `skeleton`, taking keys from `sources` by
    /// clip name. The first problem found is reported with where it is.
    pub fn compile(
        def: &GraphDef,
        skeleton: &Skeleton,
        sources: &[SampledClip],
    ) -> Result<Arc<Self>, AnimError> {
        let joints = skeleton.joints.len();
        if joints == 0 {
            return Err(invalid("skeleton", "has no joints"));
        }
        // Keeps every index below inside `u16`.
        if [
            def.parameters.len(),
            def.clips.len(),
            def.blend_spaces.len(),
            def.searches.len(),
            def.warps.len(),
            def.machines.len(),
        ]
        .iter()
        .any(|&n| n > usize::from(u16::MAX))
        {
            return Err(invalid("graph", "too many entries"));
        }
        let parameters = compile_parameters(def)?;
        let (clips, events, event_keys) = compile_clips(def, skeleton, sources)?;
        let float = |name: &str, path: &str| -> Result<usize, AnimError> {
            let i = find(
                def.parameters.iter().map(|p| p.name.as_str()),
                name,
                path,
                "parameter",
            )?;
            if !matches!(def.parameters[i].kind, ParameterKind::Float { .. }) {
                return Err(invalid(
                    path,
                    format!("parameter \"{name}\" is not a float"),
                ));
            }
            Ok(i)
        };
        let spaces = compile_spaces(def, &clips, &float)?;
        let searches = compile_searches(def, skeleton, &clips, &float)?;
        let warps = compile_warps(def, skeleton, &clips)?;
        let machines = compile_machines(def, &clips, &spaces, &float)?;
        let mut layers = compile_layers(def, skeleton, &float)?;
        // A search looks at the whole pose.
        for layer in layers.iter_mut().filter(|_| searches.is_empty()) {
            layer.needed = needed(&layer.mask, &clips);
        }
        check_tree(&machines, &layers)?;
        Ok(Arc::new(Self {
            joints,
            rest: skeleton.joints.iter().map(|j| j.rest).collect(),
            parameters,
            clips,
            spaces,
            searches,
            warps,
            machines,
            layers,
            events,
            event_keys,
            feet: Feet::new(skeleton, &def.feet)?,
            dangles: Dangles::new(skeleton, &def.dangle)?,
        }))
    }

    pub fn joint_count(&self) -> usize {
        self.joints
    }

    pub fn param(&self, name: &str) -> Option<ParamId> {
        self.parameters
            .iter()
            .position(|p| p.name == name)
            .map(|i| ParamId(i as u16))
    }

    pub fn event(&self, name: &str) -> Option<EventId> {
        self.events
            .iter()
            .position(|e| e == name)
            .map(|i| EventId(i as u16))
    }

    /// The stretches of clips that can end where the game wants, by name.
    pub fn warps(&self) -> impl Iterator<Item = &str> {
        self.warps.iter().map(|warp| warp.name.as_str())
    }

    /// The feet that are to stand on uneven ground, if there are any.
    pub fn feet(&self) -> Option<&Feet> {
        self.feet.as_ref()
    }

    /// What hangs loose on the figure, if anything does.
    pub fn dangles(&self) -> Option<&Dangles> {
        self.dangles.as_ref()
    }

    pub fn event_name(&self, id: EventId) -> &str {
        &self.events[usize::from(id.0)]
    }

    pub fn clip_name(&self, index: u16) -> &str {
        &self.clips[usize::from(index)].name
    }
}

fn compile_parameters(def: &GraphDef) -> Result<Vec<Parameter>, AnimError> {
    unique("parameters", def.parameters.iter().map(|p| p.name.as_str()))?;
    def.parameters
        .iter()
        .map(|p| {
            let path = format!("parameters.{}", p.name);
            let spring = match p.kind {
                ParameterKind::Float {
                    default,
                    smoothing_hz,
                } => {
                    if !default.is_finite() {
                        return Err(invalid(&path, "default is not finite"));
                    }
                    smoothing_hz
                        .map(|hz| {
                            SpringParams::from_frequency(hz, 1.0)
                                .map_err(|e| invalid(&path, format!("smoothing_hz: {e}")))
                        })
                        .transpose()?
                }
                _ => None,
            };
            Ok(Parameter {
                name: p.name.clone(),
                kind: p.kind,
                spring,
            })
        })
        .collect()
}

type CompiledClips = (Vec<BoundClip>, Vec<String>, usize);

/// What a clip that a search mirrors is called.
fn mirrored_name(name: &str) -> String {
    format!("{name} (mirrored)")
}

/// The clips that searches look through mirrored, with the place of the one that each is made of.
fn mirrored_clips(def: &GraphDef) -> Vec<(usize, ClipDef)> {
    let searches = def.searches.iter().filter(|search| search.mirrored);
    let wanted: Vec<&String> = searches.flat_map(|search| &search.clips).collect();
    let events = def.clips.iter().flat_map(|clip| &clip.events);
    let markers = def.clips.iter().flat_map(|clip| &clip.sync_markers);
    let names: BTreeSet<&str> = events.chain(markers).map(|at| at.name.as_str()).collect();
    let exchanged = |all: &[NamedTime]| -> Vec<NamedTime> {
        let other = |at: &NamedTime| {
            let other = other_side(&at.name, |name| names.contains(name));
            NamedTime {
                name: other.unwrap_or_else(|| at.name.clone()),
                time: at.time,
            }
        };
        all.iter().map(other).collect()
    };
    let clips = def.clips.iter().enumerate();
    clips
        .filter(|(_, clip)| wanted.contains(&&clip.name))
        .map(|(place, clip)| {
            let other = ClipDef {
                name: mirrored_name(&clip.name),
                mirror: !clip.mirror,
                events: exchanged(&clip.events),
                sync_markers: exchanged(&clip.sync_markers),
                ..clip.clone()
            };
            (place, other)
        })
        .collect()
}

fn compile_clips(
    def: &GraphDef,
    skeleton: &Skeleton,
    sources: &[SampledClip],
) -> Result<CompiledClips, AnimError> {
    let mirrored = mirrored_clips(def);
    let own = def.clips.iter().enumerate();
    let all = own.chain(mirrored.iter().map(|(place, clip)| (*place, clip)));
    let count = def.clips.len() + mirrored.len();
    if count > usize::from(u16::MAX) {
        return Err(invalid("clips", "too many entries"));
    }
    unique("clips", all.clone().map(|(_, clip)| clip.name.as_str()))?;
    let mirror = if all.clone().any(|(_, clip)| clip.mirror) {
        let mirror = Mirror::new(skeleton, &def.sides);
        Some(Arc::new(mirror.map_err(|e| invalid("clips", e))?))
    } else {
        None
    };
    // Those of the clips as they are written, for the ones that are made of them.
    let mut known: Vec<Arc<Keys>> = Vec::with_capacity(def.clips.len());
    let mut clips = Vec::with_capacity(count);
    let mut names: Vec<String> = Vec::new();
    let mut keys: Vec<(u16, f64)> = Vec::new();
    for (place, c) in all {
        let path = format!("clips.{}", c.name);
        let source = sources
            .iter()
            .find(|s| s.name == def.clips[place].name)
            .ok_or_else(|| invalid(&path, "no imported clip has this name"))?;
        if !c.looping && !c.sync_markers.is_empty() {
            return Err(invalid(&path, "sync markers need a looping clip"));
        }
        let inside = |t: f64| {
            t.is_finite()
                && t >= 0.0
                && (t < source.duration || (!c.looping && t <= source.duration))
        };
        for t in c.events.iter().chain(&c.sync_markers) {
            if !inside(t.time) {
                return Err(invalid(
                    &path,
                    format!(
                        "\"{}\" at {} s is outside the clip's {} s{}",
                        t.name,
                        t.time,
                        source.duration,
                        if c.looping {
                            " (the end of a loop is time 0)"
                        } else {
                            ""
                        }
                    ),
                ));
            }
        }
        let mut markers: Vec<(String, f64)> = c
            .sync_markers
            .iter()
            .map(|m| (m.name.clone(), m.time))
            .collect();
        markers.sort_by(|a, b| a.1.total_cmp(&b.1));
        if markers.windows(2).any(|w| w[0].1 == w[1].1) {
            return Err(invalid(&path, "two sync markers share a time"));
        }
        if place == known.len() {
            known.push(Keys::new(source, skeleton, def.root_motion.as_ref())?);
        }
        let usage = Use {
            name: &c.name,
            duration: source.duration,
            looping: c.looping,
            markers: &markers,
            root: def.root_motion.as_ref(),
            mirror: mirror.as_ref().filter(|_| c.mirror),
        };
        let mut clip = BoundClip::new(&known[place], skeleton, &usage)?;
        let mut events: Vec<(u16, f64)> = Vec::with_capacity(c.events.len());
        for e in &c.events {
            let name = names.iter().position(|n| *n == e.name).unwrap_or_else(|| {
                names.push(e.name.clone());
                names.len() - 1
            });
            let name = u16::try_from(name).map_err(|_| invalid(&path, "too many events"))?;
            events.push((name, clip.map.phase_of(e.time)));
        }
        events.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        clip.events = assign_keys(&events, &mut keys, c.looping)?;
        clip.events.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        clips.push(clip);
    }
    Ok((clips, names, keys.len()))
}

/// The markers a set of clips is kept in step by; unmarked clips fit any.
fn shared_signature(clips: &[BoundClip], members: &[usize], path: &str) -> Result<(), AnimError> {
    let mut first: Option<&BoundClip> = None;
    for &i in members {
        let clip = &clips[i];
        if clip.signature.is_empty() {
            continue;
        }
        match first {
            Some(f) if f.signature != clip.signature => {
                return Err(invalid(
                    path,
                    format!(
                        "clips \"{}\" {:?} and \"{}\" {:?} have different sync markers",
                        f.name, f.signature, clip.name, clip.signature
                    ),
                ));
            }
            Some(_) => {}
            None => first = Some(clip),
        }
    }
    Ok(())
}

fn compile_spaces(
    def: &GraphDef,
    clips: &[BoundClip],
    float: &impl Fn(&str, &str) -> Result<usize, AnimError>,
) -> Result<Vec<Space>, AnimError> {
    unique(
        "blend_spaces",
        def.blend_spaces.iter().map(|b| b.name.as_str()),
    )?;
    let mut out = Vec::new();
    for b in &def.blend_spaces {
        let path = format!("blend_spaces.{}", b.name);
        if b.axes.len() != 1 && b.axes.len() != 2 {
            return Err(invalid(&path, "needs one or two axes"));
        }
        let mut axes = [0; 2];
        for (slot, name) in axes.iter_mut().zip(&b.axes) {
            *slot = float(name, &path)?;
        }
        let mut members = Vec::new();
        let mut line = Vec::new();
        let mut plane = Vec::new();
        for s in &b.samples {
            let i = find(
                clips.iter().map(|c| c.name.as_str()),
                &s.clip,
                &path,
                "clip",
            )?;
            if s.at.len() != b.axes.len() {
                return Err(invalid(
                    &path,
                    format!(
                        "sample \"{}\" has {} coordinates for {} axes",
                        s.clip,
                        s.at.len(),
                        b.axes.len()
                    ),
                ));
            }
            members.push(i);
            line.push(s.at[0]);
            plane.push([s.at[0], *s.at.get(1).unwrap_or(&0.0)]);
        }
        let geometry = if b.axes.len() == 1 {
            BlendGeometry::line(&line)
        } else {
            BlendGeometry::plane(&plane)
        }
        .map_err(|e| invalid(&path, e))?;
        if members
            .iter()
            .any(|&i| clips[i].map.looping != clips[members[0]].map.looping)
        {
            return Err(invalid(&path, "mixes looping and non-looping clips"));
        }
        shared_signature(clips, &members, &path)?;
        out.push(Space {
            geometry,
            axes,
            axis_count: b.axes.len(),
            clips: members,
        });
    }
    Ok(out)
}

fn compile_searches(
    def: &GraphDef,
    skeleton: &Skeleton,
    clips: &[BoundClip],
    float: &impl Fn(&str, &str) -> Result<usize, AnimError>,
) -> Result<Vec<Search>, AnimError> {
    unique("searches", def.searches.iter().map(|s| s.name.as_str()))?;
    let mut out = Vec::new();
    for s in &def.searches {
        let path = format!("searches.{}", s.name);
        if def.root_motion.is_none() {
            return Err(invalid(
                &path,
                "needs \"root_motion\" to know where clips go",
            ));
        }
        let mirrored = s.clips.iter().filter(|_| s.mirrored);
        let mirrored: Vec<String> = mirrored.map(|name| mirrored_name(name)).collect();
        let count = s.clips.len() + mirrored.len();
        if count == 0 || count > usize::from(u16::MAX) {
            return Err(invalid(&path, "needs at least one clip"));
        }
        let names = clips.iter().map(|c| c.name.as_str());
        // The clips as they are come first, so what is missing has the name that was written.
        let members = s.clips.iter().chain(&mirrored);
        let members = members.map(|name| find(names.clone(), name, &path, "clip"));
        let members = members.collect::<Result<Vec<_>, _>>()?;
        let joint = |name: &String| {
            let joint = skeleton.joint_index(name);
            joint.ok_or_else(|| invalid(&path, format!("unknown joint \"{name}\"")))
        };
        let joints = s.joints.iter().map(joint).collect::<Result<Vec<_>, _>>()?;
        for (value, name) in [
            (s.path, "path"),
            (s.half_life, "half_life"),
            (s.every, "every"),
            (s.blend, "blend"),
            (s.steer, "steer"),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(invalid(&path, format!("{name} must be zero or more")));
            }
        }
        let weights = Weights { way: s.path };
        let moments = Moments::new(skeleton, clips, &members, joints, weights);
        out.push(Search {
            moments: moments.map_err(|e| invalid(&path, e))?,
            velocity: [float(&s.velocity[0], &path)?, float(&s.velocity[1], &path)?],
            turn: s.turn.as_deref().map(|p| float(p, &path)).transpose()?,
            half_life: s.half_life,
            every: s.every,
            blend: s.blend,
            steer: s.steer.to_radians(),
        });
    }
    Ok(out)
}

fn compile_warps(
    def: &GraphDef,
    skeleton: &Skeleton,
    clips: &[BoundClip],
) -> Result<Vec<Warp>, AnimError> {
    let mut out: Vec<Warp> = Vec::new();
    for w in &def.warps {
        let path = format!("warps.{}", w.name);
        if w.name.is_empty() {
            return Err(invalid("warps", "a name is empty"));
        }
        if def.root_motion.is_none() {
            return Err(invalid(
                &path,
                "needs \"root_motion\" to know where the clip goes",
            ));
        }
        let clip = find(
            clips.iter().map(|c| c.name.as_str()),
            &w.clip,
            &path,
            "clip",
        )?;
        let joint = w.joint.as_ref().map(|name| {
            let joint = skeleton.joint_index(name);
            joint.ok_or_else(|| invalid(&path, format!("unknown joint \"{name}\"")))
        });
        let warp = Warp::new(
            &w.name,
            (clip, &clips[clip]),
            [w.from, w.to],
            joint.transpose()?,
            skeleton,
        );
        let warp = warp.map_err(|e| invalid(&path, e))?;
        let same = |other: &&Warp| other.clip == clip && other.meets(&warp);
        if let Some(other) = out.iter().find(same) {
            return Err(invalid(
                &path,
                format!("overlaps \"{}\" in the same clip", other.name),
            ));
        }
        out.push(warp);
    }
    Ok(out)
}

fn compile_easing(ease: EaseDef, path: &str) -> Result<Easing, AnimError> {
    Ok(Easing::Named(match ease {
        EaseDef::Linear => Ease::Linear,
        EaseDef::QuadIn => Ease::QuadIn,
        EaseDef::QuadOut => Ease::QuadOut,
        EaseDef::QuadInOut => Ease::QuadInOut,
        EaseDef::CubicIn => Ease::CubicIn,
        EaseDef::CubicOut => Ease::CubicOut,
        EaseDef::CubicInOut => Ease::CubicInOut,
        EaseDef::SineIn => Ease::SineIn,
        EaseDef::SineOut => Ease::SineOut,
        EaseDef::SineInOut => Ease::SineInOut,
        EaseDef::Bezier([x1, y1, x2, y2]) => {
            // A weight outside [0, 1] would extrapolate the poses.
            if !(0.0..=1.0).contains(&y1) || !(0.0..=1.0).contains(&y2) {
                return Err(invalid(path, "bezier y values must be in [0, 1]"));
            }
            return CubicBezier::new(x1, y1, x2, y2)
                .map(Easing::Bezier)
                .map_err(|e| invalid(path, e));
        }
    }))
}

fn compile_machines(
    def: &GraphDef,
    clips: &[BoundClip],
    spaces: &[Space],
    float: &impl Fn(&str, &str) -> Result<usize, AnimError>,
) -> Result<Vec<Machine>, AnimError> {
    unique("machines", def.machines.iter().map(|m| m.name.as_str()))?;
    let mut out = Vec::new();
    for m in &def.machines {
        let path = format!("machines.{}", m.name);
        unique(&path, m.states.iter().map(|s| s.name.as_str()))?;
        if m.states.is_empty() || m.states.len() > usize::from(u16::MAX) {
            return Err(invalid(&path, "needs at least one state"));
        }
        let mut states = Vec::new();
        for s in &m.states {
            let at = format!("{path}.states.{}", s.name);
            let motion = match &s.motion {
                MotionDef::Search(name) => Motion::Search(find(
                    def.searches.iter().map(|s| s.name.as_str()),
                    name,
                    &at,
                    "search",
                )?),
                MotionDef::Clip(name) => Motion::Clip(find(
                    clips.iter().map(|c| c.name.as_str()),
                    name,
                    &at,
                    "clip",
                )?),
                MotionDef::BlendSpace(name) => Motion::Space(find(
                    def.blend_spaces.iter().map(|b| b.name.as_str()),
                    name,
                    &at,
                    "blend space",
                )?),
                MotionDef::Machine(name) => Motion::Machine(find(
                    def.machines.iter().map(|m| m.name.as_str()),
                    name,
                    &at,
                    "machine",
                )?),
            };
            if !s.speed.is_finite() || s.speed < 0.0 {
                return Err(invalid(&at, "speed must be zero or more"));
            }
            states.push(State {
                name: s.name.clone(),
                motion,
                speed: s.speed,
                speed_param: s
                    .speed_param
                    .as_deref()
                    .map(|p| float(p, &at))
                    .transpose()?,
                looping: match motion {
                    Motion::Clip(c) => clips[c].map.looping,
                    Motion::Space(b) => clips[spaces[b].clips[0]].map.looping,
                    Motion::Machine(_) | Motion::Search(_) => false,
                },
            });
        }
        let state =
            |name: &str, at: &str| find(states.iter().map(|s| s.name.as_str()), name, at, "state");
        let entry = state(&m.entry, &format!("{path}.entry"))?;
        let mut order: Vec<usize> = (0..m.transitions.len()).collect();
        order.sort_by_key(|&i| m.transitions[i].priority);
        let mut transitions = Vec::new();
        for i in order {
            let t = &m.transitions[i];
            let at = format!("{path}.transitions[{i}]");
            let from = t.from.as_deref().map(|n| state(n, &at)).transpose()?;
            let to = state(&t.to, &at)?;
            if !t.duration.is_finite() || t.duration < 0.0 {
                return Err(invalid(&at, "duration must be zero or more"));
            }
            if t.when.is_empty() && t.exit_time.is_none() {
                return Err(invalid(
                    &at,
                    "needs a condition or an exit time, or it would fire at once",
                ));
            }
            if let Some(e) = t.exit_time {
                if !(0.0..=1.0).contains(&e) {
                    return Err(invalid(&at, "exit_time is a phase from 0 to 1"));
                }
                let phased =
                    |f: usize| matches!(states[f].motion, Motion::Clip(_) | Motion::Space(_));
                if !from.is_some_and(phased) {
                    return Err(invalid(
                        &at,
                        "exit_time needs a named source state that plays a clip or blend space",
                    ));
                }
            }
            let mut when = Vec::new();
            for c in &t.when {
                let p = find(
                    def.parameters.iter().map(|p| p.name.as_str()),
                    &c.param,
                    &at,
                    "parameter",
                )?;
                let kind = def.parameters[p].kind;
                let fits = match c.op {
                    CompareOp::IsTrue | CompareOp::IsFalse => {
                        matches!(kind, ParameterKind::Bool { .. })
                    }
                    CompareOp::Triggered => matches!(kind, ParameterKind::Trigger),
                    _ => matches!(kind, ParameterKind::Float { .. }),
                };
                if !fits {
                    return Err(invalid(
                        &at,
                        format!("operator does not fit the type of \"{}\"", c.param),
                    ));
                }
                if !c.value.is_finite() {
                    return Err(invalid(&at, "condition value is not finite"));
                }
                when.push(Condition {
                    param: p,
                    op: c.op,
                    value: c.value,
                });
            }
            if t.sync {
                let mut members = Vec::new();
                // From "*" every state is a possible source.
                let sources = match from {
                    Some(f) => f..f + 1,
                    None => 0..states.len(),
                };
                for s in sources.chain([to]) {
                    match states[s].motion {
                        Motion::Clip(c) => members.push(c),
                        Motion::Space(b) => members.extend(&spaces[b].clips),
                        Motion::Machine(_) => {
                            return Err(invalid(&at, "a machine state cannot be synced"));
                        }
                        Motion::Search(_) => {
                            return Err(invalid(&at, "a search finds its own phase"));
                        }
                    }
                    if !states[s].looping {
                        return Err(invalid(&at, "sync needs looping states"));
                    }
                }
                shared_signature(clips, &members, &at)?;
            }
            transitions.push(Transition {
                from,
                to,
                when,
                exit_time: t.exit_time,
                duration: t.duration,
                blend: t.blend,
                ease: compile_easing(t.ease, &at)?,
                interruptible: t.interruptible,
                sync: t.sync,
            });
        }
        out.push(Machine {
            name: m.name.clone(),
            entry,
            states,
            transitions,
        });
    }
    Ok(out)
}

fn compile_layers(
    def: &GraphDef,
    skeleton: &Skeleton,
    float: &impl Fn(&str, &str) -> Result<usize, AnimError>,
) -> Result<Vec<Layer>, AnimError> {
    unique("layers", def.layers.iter().map(|l| l.name.as_str()))?;
    if def.layers.is_empty() || def.layers.len() > usize::from(u8::MAX) {
        return Err(invalid("layers", "needs between 1 and 255 layers"));
    }
    let mut out = Vec::new();
    for (i, l) in def.layers.iter().enumerate() {
        let path = format!("layers.{}", l.name);
        if i == 0
            && (l.mode != LayerMode::Override
                || l.weight != 1.0
                || l.weight_param.is_some()
                || !l.mask.is_empty())
        {
            return Err(invalid(
                &path,
                "the base layer is an override at full weight with no mask",
            ));
        }
        let machine = find(
            def.machines.iter().map(|m| m.name.as_str()),
            &l.machine,
            &path,
            "machine",
        )?;
        if !(0.0..=1.0).contains(&l.weight) {
            return Err(invalid(&path, "weight must be from 0 to 1"));
        }
        let mut mask = vec![if l.mask.is_empty() { 1.0 } else { 0.0 }; skeleton.joints.len()];
        for m in &l.mask {
            let joint = skeleton
                .joint_index(&m.joint)
                .ok_or_else(|| invalid(&path, format!("unknown joint \"{}\"", m.joint)))?;
            if !(0.0..=1.0).contains(&m.weight) {
                return Err(invalid(&path, "mask weights are from 0 to 1"));
            }
            // Parents come before children, so one pass finds the subtree.
            let mut below = vec![false; mask.len()];
            below[joint] = true;
            mask[joint] = m.weight;
            for j in joint + 1..mask.len() {
                if m.descendants && skeleton.joints[j].parent.is_some_and(|p| below[p]) {
                    below[j] = true;
                    mask[j] = m.weight;
                }
            }
        }
        out.push(Layer {
            machine,
            mode: l.mode,
            weight: l.weight,
            weight_param: l
                .weight_param
                .as_deref()
                .map(|p| float(p, &path))
                .transpose()?,
            mask,
            needed: None,
        });
    }
    Ok(out)
}

/// The joints that count for a layer with a mask: those that it moves, and what these move like in
/// mirrored clips.
fn needed(mask: &[f64], clips: &[BoundClip]) -> Option<Vec<bool>> {
    if mask.iter().all(|weight| *weight > 0.0) {
        return None;
    }
    let mut out: Vec<bool> = mask.iter().map(|weight| *weight > 0.0).collect();
    for (joint, weight) in mask.iter().enumerate() {
        if *weight > 0.0 {
            clips
                .iter()
                .for_each(|clip| out[clip.other_side(joint)] = true);
        }
    }
    Some(out)
}

/// Every machine belongs to exactly one layer or state, which also rules out
/// cycles: a character then keeps one run state per machine.
fn check_tree(machines: &[Machine], layers: &[Layer]) -> Result<(), AnimError> {
    let mut uses = vec![0usize; machines.len()];
    let mut queue: Vec<usize> = layers.iter().map(|l| l.machine).collect();
    for &m in &queue {
        uses[m] += 1;
    }
    let mut next = 0;
    while next < queue.len() {
        let m = queue[next];
        next += 1;
        for s in &machines[m].states {
            if let Motion::Machine(child) = s.motion {
                uses[child] += 1;
                if uses[child] == 1 {
                    queue.push(child);
                }
            }
        }
    }
    for (machine, &n) in machines.iter().zip(&uses) {
        let problem = match n {
            1 => continue,
            0 => "is not reached from any layer",
            _ => "is used more than once (or contains itself)",
        };
        return Err(invalid(format!("machines.{}", machine.name), problem));
    }
    Ok(())
}
