//! What a material looks like from far away: one colour and one glow for all of it.
//!
//! Light that goes on from a surface needs no more than that. The nodes are followed here for a few
//! places that chance picks, with other coordinates, directions and times each, and a noise is
//! chance itself. So whatever makes steps of a noise still comes out about right. A picture counts
//! as its own average, and own code as the average of what it takes.

use std::collections::BTreeMap;
use std::f32::consts::TAU;

use crate::compile::{Compiled, Place, gives, port, widths};
use crate::def::{Blend, MaterialDef, Node, Value};
use crate::kinds::{Choice, Usual, Width, inputs_of, kind_of};

/// How many places are looked at.
const PLACES: u32 = 32;
/// The most inputs that a node has.
const MOST: usize = 8;

type Four = [f32; 4];

/// A material, or that of a model, on the whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Average {
    pub color: [f32; 3],
    pub glow: [f32; 3],
    /// How much of the surface is there. The rest is holes.
    pub there: f32,
}

impl Default for Average {
    fn default() -> Self {
        Self {
            color: [0.8; 3],
            glow: [0.0; 3],
            there: 1.0,
        }
    }
}

/// Where a number comes from.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    Fixed(Four),
    Row(Place),
    /// An earlier step, and where in its result: from which number on, and how many.
    Step(usize, usize, usize),
    Own(&'static str),
    Uv,
    Normal,
    World,
    /// The usual picture of a flipbook.
    Frame,
}

/// A node that an output needs. Those that it needs itself come before it.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    word: &'static str,
    /// The first of its options that is a word.
    how: String,
    picture: usize,
    /// Each with how many numbers it wants.
    inputs: Vec<(Source, usize)>,
}

/// The nodes in the order in which they are worked out.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Steps {
    all: Vec<Step>,
    color: Option<Source>,
    alpha: Option<Source>,
    glow: Option<Source>,
    cut: f32,
}

/// What a place is like.
struct At {
    uv: Four,
    world: Four,
    normal: Four,
    view: Four,
    seconds: f32,
    /// More chance, for those who want it.
    chance: u32,
}

/// The same numbers every time, so that nothing flickers.
fn chance(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let v = (*seed ^ (*seed >> 16)).wrapping_mul(0x45d9_f3b5);
    ((v ^ (v >> 15)) >> 8) as f32 / 16_777_216.0
}

fn direction(seed: &mut u32) -> Four {
    let up = chance(seed) * 2.0 - 1.0;
    let (sin, cos) = (chance(seed) * TAU).sin_cos();
    let across = (1.0 - up * up).max(0.0).sqrt();
    [across * cos, up, across * sin, 0.0]
}

fn dot(a: Four, b: Four) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: Four) -> Four {
    let size = dot(v, v).max(1e-20).sqrt();
    [v[0] / size, v[1] / size, v[2] / size, 0.0]
}

fn each(from: impl Fn(usize) -> f32) -> Four {
    std::array::from_fn(from)
}

fn over(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { 1.0 / v }
}

fn ease(v: f32) -> f32 {
    let t = v.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// As `cast` in compile.rs.
fn cast(v: Four, from: usize, to: usize) -> Four {
    match (from, to) {
        (1, _) => [v[0]; 4],
        (2, 3..) => [v[0], v[1], 0.0, 1.0],
        (3, 4) => [v[0], v[1], v[2], 1.0],
        _ => v,
    }
}

impl At {
    fn new(number: u32) -> Self {
        let mut seed = number.wrapping_mul(0x9e37_79b9) ^ 0x5bd1_e995;
        let mut wide = |size: f32| (chance(&mut seed) - 0.5) * size;
        let uv = [wide(1.0) + 0.5, wide(1.0) + 0.5, 0.0, 0.0];
        let world = [wide(16.0), wide(16.0), wide(16.0), 0.0];
        let seconds = wide(64.0) + 32.0;
        let normal = direction(&mut seed);
        let view = direction(&mut seed);
        // Nobody sees a surface from behind.
        let side = if dot(view, normal) < 0.0 { -1.0 } else { 1.0 };
        Self {
            uv,
            world,
            normal,
            view: [view[0] * side, view[1] * side, view[2] * side, 8.0],
            seconds,
            chance: seed,
        }
    }
}

/// What a node of a kind gives. `i` has its inputs in the order of [`crate::KINDS`].
type Does = fn(i: &[Four; MOST], at: &At, step: &Step, seed: &mut u32) -> Four;

/// Nothing for those that pass on what they get, such as numbers, and for pictures.
fn does(word: &str) -> Option<Does> {
    let does: Does = match word {
        "time" => |i, at, _, _| {
            let s = at.seconds * i[0][0];
            [s, 0.5 + 0.5 * (s * TAU).sin(), s.rem_euclid(1.0), 0.0]
        },
        "coordinates" => |[uv, scale, turn, by, pan, ..], at, _, _| {
            let (s, c) = turn[0].to_radians().sin_cos();
            let [x, y] = [uv[0] - 0.5, uv[1] - 0.5];
            let turned = [c * x - s * y + 0.5, s * x + c * y + 0.5, 0.0, 0.0];
            each(|k| turned[k] * scale[k] + by[k] + (pan[k] * at.seconds).rem_euclid(1.0))
        },
        "position" => |_, at, step, _| match step.how.as_str() {
            // A model is small, and stands somewhere in the world.
            "model" | "thing" => each(|k| at.world[k] / 16.0),
            _ => at.world,
        },
        "thing" => |_, _, _, _| [0.0; 4],
        "chance" => |_, _, _, _| [0.5; 4],
        // Most of a thing is neither at an edge nor at its foot.
        "edges" => |_, _, _, _| [1e3; 4],
        "normal" | "relief" | "triplanar_relief" | "bump" | "add_relief" => |_, at, _, _| at.normal,
        "view" => |_, at, _, _| at.view,
        "vertex_color" | "side" => |_, _, _, _| [1.0; 4],
        "fresnel" => |[normal, power, least, ..], at, _, _| {
            let away = (1.0 - dot(*normal, at.view).abs()).clamp(0.0, 1.0);
            [least[0] + (1.0 - least[0]) * away.powf(power[0].max(0.001)); 4]
        },
        "noise" => |i, _, step, seed| {
            // As far around the middle as those of the shader are, which is less with more layers.
            let layers = if i[2][0] < 2.0 { 1.0 } else { 0.67 };
            let sum = chance(seed) + chance(seed) + chance(seed);
            let sum = 1.5 + (sum - 1.5) * layers;
            match step.how.as_str() {
                "cells" | "flat cells" => {
                    let edge = chance(seed);
                    [sum / 3.0, chance(seed), 0.6 * edge * edge, 0.0]
                }
                _ => [sum / 3.0, 0.0, 0.0, 0.0],
            }
        },
        "checker" => |[uv, count, ..], _, _, _| {
            let sum = (uv[0] * count[0]).floor() + (uv[1] * count[0]).floor();
            [sum.rem_euclid(2.0); 4]
        },
        "lines" => |[x, width, soft, ..], _, _, _| {
            let away = ((x[0] + 0.5).rem_euclid(1.0) - 0.5).abs();
            let from = width[0] * 0.5 - 1e-4;
            let to = width[0] * 0.5 + soft[0].max(1e-4);
            [1.0 - ease((away - from) / (to - from)); 4]
        },
        "add" => |[a, b, ..], _, _, _| each(|k| a[k] + b[k]),
        "subtract" => |[a, b, ..], _, _, _| each(|k| a[k] - b[k]),
        "multiply" => |[a, b, ..], _, _, _| each(|k| a[k] * b[k]),
        "divide" => |[a, b, ..], _, _, _| each(|k| a[k] * over(b[k])),
        "power" => |[a, b, ..], _, _, _| each(|k| a[k].max(0.0).powf(b[k])),
        "least" => |[a, b, ..], _, _, _| each(|k| a[k].min(b[k])),
        "greatest" => |[a, b, ..], _, _, _| each(|k| a[k].max(b[k])),
        "rest" => |[a, b, ..], _, _, _| each(|k| a[k] - b[k] * (a[k] * over(b[k])).floor()),
        "mix" => |[a, b, share, ..], _, _, _| each(|k| a[k] + (b[k] - a[k]) * share[0]),
        "clamp" => |[x, low, high, ..], _, _, _| each(|k| x[k].max(low[k]).min(high[k])),
        "smoothstep" => {
            |[x, low, high, ..], _, _, _| each(|k| ease((x[k] - low[k]) * over(high[k] - low[k])))
        }
        "remap" => |[x, low, high, to_low, to_high, ..], _, _, _| {
            each(|k| {
                to_low[k] + (x[k] - low[k]) * over(high[k] - low[k]) * (to_high[k] - to_low[k])
            })
        },
        "choose" => |[a, b, then, or, ..], _, _, _| if a[0] > b[0] { *then } else { *or },
        "invert" => |[x, ..], _, _, _| x.map(|v| 1.0 - v),
        "saturate" => |[x, ..], _, _, _| x.map(|v| v.clamp(0.0, 1.0)),
        "absolute" => |[x, ..], _, _, _| x.map(f32::abs),
        "negative" => |[x, ..], _, _, _| x.map(|v| -v),
        "sine" => |[x, ..], _, _, _| x.map(f32::sin),
        "cosine" => |[x, ..], _, _, _| x.map(f32::cos),
        "fraction" => |[x, ..], _, _, _| x.map(|v| v.rem_euclid(1.0)),
        "floor" => |[x, ..], _, _, _| x.map(f32::floor),
        "round" => |[x, ..], _, _, _| x.map(f32::round_ties_even),
        "root" => |[x, ..], _, _, _| x.map(|v| v.max(0.0).sqrt()),
        "sign" => |[x, ..], _, _, _| x.map(|v| if v == 0.0 { 0.0 } else { v.signum() }),
        "exponential" => |[x, ..], _, _, _| x.map(|v| v.min(60.0).exp()),
        "dot" => |[a, b, ..], _, _, _| [dot(*a, *b); 4],
        "cross" => |[a, b, ..], _, _, _| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
                0.0,
            ]
        },
        "normalize" => |[x, ..], _, _, _| unit(*x),
        "distance" => |[a, b, ..], _, _, _| {
            let gap = each(|k| a[k] - b[k]);
            [dot(gap, gap).sqrt(); 4]
        },
        "join" => |[x, y, z, w, ..], _, _, _| [x[0], y[0], z[0], w[0]],
        "code" => |i, _, step, _| {
            let count = step.inputs.len();
            match count {
                0 => [0.5; 4],
                _ => each(|k| i[..count].iter().map(|v| v[k]).sum::<f32>() / count as f32),
            }
        },
        "height_blend" => |[a, b, share, soft, ..], _, _, _| {
            let (a, b) = (a[0] + (1.0 - share[0]) * 2.0, b[0] + share[0] * 2.0);
            let edge = a.max(b) - soft[0].max(1e-4);
            let (a, b) = ((a - edge).max(0.0), (b - edge).max(0.0));
            [b / (a + b); 4]
        },
        "on_top" => |[normal, way, amount, soft, uneven, ..], _, _, _| {
            let facing = dot(*normal, unit(*way)) * 0.5 + 0.5 + uneven[0];
            let edge = (1.0 - amount[0]) * (1.0 + soft[0]);
            let soft = soft[0].max(1e-4);
            [ease((facing - edge + soft) / soft); 4]
        },
        "saturation" => |[color, amount, ..], _, _, _| {
            let gray = dot(*color, [0.2126, 0.7152, 0.0722, 0.0]);
            each(|k| gray + (color[k] - gray) * amount[0])
        },
        "hue" => |[color, turn, ..], _, _, _| {
            let (s, c) = (turn[0] * TAU).sin_cos();
            let gray = (color[0] + color[1] + color[2]) * (1.0 - c) / 3.0;
            let turned = each(|k| match k {
                3 => 0.0,
                _ => {
                    let across = color[(k + 2) % 3] - color[(k + 1) % 3];
                    (color[k] * c + across * s * 0.577_350_3 + gray).max(0.0)
                }
            });
            let light = [0.2126, 0.7152, 0.0722, 0.0];
            let kept = dot(*color, light) / dot(turned, light).max(1e-5);
            turned.map(|v| v * kept)
        },
        _ => return None,
    };
    Some(does)
}

/// Kinds whose result is what a picture has.
fn is_picture(word: &str) -> bool {
    matches!(word, "picture" | "triplanar" | "flipbook" | "surface")
}

/// Puts the nodes in order.
struct Order<'a> {
    def: &'a MaterialDef,
    nodes: BTreeMap<u32, &'a Node>,
    widths: BTreeMap<u32, usize>,
    pictures: &'a BTreeMap<u32, usize>,
    laid: &'a BTreeMap<u32, [usize; 3]>,
    place: &'a dyn Fn(&str) -> Option<Place>,
    known: BTreeMap<u32, usize>,
    all: Vec<Step>,
}

/// `def` has become a shader already, so there are no circles, and every wire ends somewhere.
pub(crate) fn steps(
    def: &MaterialDef,
    pictures: &BTreeMap<u32, usize>,
    laid: &BTreeMap<u32, [usize; 3]>,
    place: &dyn Fn(&str) -> Option<Place>,
) -> Steps {
    let mut order = Order {
        def,
        nodes: def.all().map(|node| (node.id, node)).collect(),
        widths: widths(def),
        pictures,
        laid,
        place,
        known: BTreeMap::new(),
        all: Vec::new(),
    };
    let mut result = |name: &str, count: usize| {
        let output = &def.output;
        let given = output.wires.contains_key(name) || output.set.contains_key(name);
        given.then(|| order.input(output, name, Usual::Nothing, count))
    };
    let color = result("color", 3);
    let glow = result("glow", 3);
    let alpha = match def.blend {
        Blend::Cut => result("alpha", 1),
        Blend::Solid | Blend::Blended | Blend::Own => None,
    };
    Steps {
        color,
        glow,
        alpha,
        cut: def.cut,
        all: order.all,
    }
}

impl Order<'_> {
    fn input(&mut self, node: &Node, name: &str, usual: Usual, want: usize) -> Source {
        let nothing = Source::Fixed([0.0; 4]);
        if let Some(wire) = node.wires.get(name) {
            let Some(from) = self.nodes.get(&wire.node).copied() else {
                return nothing;
            };
            let Some(port) = port(from, &wire.output) else {
                return nothing;
            };
            if from.kind == "own" {
                return Source::Own(port.name);
            }
            if let Some([color, _, data]) = self.laid.get(&from.id).copied() {
                let (picture, first, count) = match port.name {
                    "normal" => return Source::Normal,
                    "color" => (color, 0, 3),
                    "occlusion" => (data, 0, 1),
                    "roughness" => (data, 1, 1),
                    "height" => (data, 2, 1),
                    _ => return Source::Fixed([0.5; 4]),
                };
                self.all.push(Step {
                    word: "surface",
                    how: String::new(),
                    picture,
                    inputs: Vec::new(),
                });
                return Source::Step(self.all.len() - 1, first, count);
            }
            let whole = self.widths.get(&from.id).copied().unwrap_or(1);
            let have = gives(self.def, from, port, whole);
            let first = match port.part.as_bytes() {
                [b'.', letter, ..] => b"xyzw".iter().position(|l| l == letter).unwrap_or(0),
                _ => 0,
            };
            return Source::Step(self.node(from), first, have);
        }
        let numbers = match (node.set.get(name).map(Value::numbers), usual) {
            (Some(numbers), _) => numbers,
            (None, Usual::Numbers(numbers)) => numbers,
            (None, Usual::Surface(text, _)) => {
                return match text {
                    "at.world" => Source::World,
                    "at.normal" => Source::Normal,
                    "(at.seconds * 12.0)" => Source::Frame,
                    _ => Source::Uv,
                };
            }
            (None, Usual::Nothing) => return nothing,
        };
        let mut four = [0.0; 4];
        let count = numbers.len().min(4);
        four[..count].copy_from_slice(&numbers[..count]);
        Source::Fixed(cast(four, count.max(1), want))
    }

    fn node(&mut self, node: &Node) -> usize {
        if let Some(at) = self.known.get(&node.id) {
            return *at;
        }
        let kind = kind_of(&node.kind);
        let whole = self.widths.get(&node.id).copied().unwrap_or(1);
        let inputs = match node.kind.as_str() {
            "parameter" => {
                let place = (self.place)(node.text("name"));
                vec![(place.map_or(Source::Fixed([0.0; 4]), Source::Row), whole)]
            }
            _ => {
                let all = inputs_of(node).into_iter().take(MOST);
                all.map(|(name, input)| {
                    let want = match input.width {
                        Width::Any => whole,
                        Width::One => 1,
                        Width::Two => 2,
                        Width::Three => 3,
                        Width::Four => 4,
                    };
                    (self.input(node, &name, input.usual, want), want)
                })
                .collect()
            }
        };
        let options = kind.map_or(&[][..], |kind| kind.options);
        let how = options
            .iter()
            .find(|o| matches!(o.choice, Choice::Words(_)));
        self.all.push(Step {
            word: kind.map_or("", |kind| kind.word),
            how: how.map_or_else(String::new, |o| node.text(o.name).to_owned()),
            picture: self.pictures.get(&node.id).copied().unwrap_or(usize::MAX),
            inputs,
        });
        let at = self.all.len() - 1;
        self.known.insert(node.id, at);
        at
    }
}

/// What the material of the model has, for nodes that ask for it.
struct Own {
    color: [f32; 3],
    glow: [f32; 3],
    alpha: f32,
}

/// Works a material out for one place after another.
pub struct Places<'a> {
    of: &'a Compiled,
    rows: &'a [Four],
    all: Vec<(Does, &'a Step)>,
    done: Vec<Four>,
}

/// What one of the pictures has, by its number, and at some coordinates if the node has any.
type Looked<'a> = &'a dyn Fn(usize, Option<[f32; 2]>) -> Four;

impl Places<'_> {
    /// Its colour and its glow, or `None` in a hole.
    fn at(&mut self, at: &At, own: &Own, picture: Looked<'_>) -> Option<(Four, Four)> {
        let steps = &self.of.steps;
        let rows = self.rows;
        let read = |from: &Source, want: usize, done: &[Four]| -> Four {
            match from {
                Source::Fixed(numbers) => *numbers,
                Source::Row(place) => {
                    let row = rows.get(place.row).copied().unwrap_or_default();
                    let part = each(|k| row.get(place.first + k).copied().unwrap_or(0.0));
                    cast(part, place.count, want)
                }
                Source::Step(step, first, count) => {
                    let all = done[*step];
                    let part = each(|k| all.get(first + k).copied().unwrap_or(0.0));
                    cast(part, *count, want)
                }
                Source::Own(what) => match *what {
                    "color" => [own.color[0], own.color[1], own.color[2], 1.0],
                    "glow" => [own.glow[0], own.glow[1], own.glow[2], 1.0],
                    "alpha" => [own.alpha; 4],
                    "normal" => at.normal,
                    "metallic" => [0.0; 4],
                    "roughness" => [0.5; 4],
                    _ => [1.0; 4],
                },
                Source::Uv => at.uv,
                Source::Normal => at.normal,
                Source::World => at.world,
                Source::Frame => [at.seconds * 12.0; 4],
            }
        };
        let mut seed = at.chance;
        for (which, (does, step)) in self.all.iter().enumerate() {
            let mut inputs = [[0.0; 4]; MOST];
            for (to, (from, want)) in inputs.iter_mut().zip(&step.inputs) {
                *to = read(from, *want, &self.done);
            }
            self.done[which] = if is_picture(step.word) {
                let [u, v, ..] = inputs[0];
                picture(step.picture, (step.word == "picture").then_some([u, v]))
            } else {
                does(&inputs, at, step, &mut seed)
            };
        }
        let alpha = (steps.alpha.as_ref()).map(|from| read(from, 1, &self.done)[0]);
        if alpha.is_some_and(|alpha| alpha < steps.cut) {
            return None;
        }
        let usual = [0.8, 0.8, 0.8, 1.0];
        let color = (steps.color.as_ref()).map_or(usual, |from| read(from, 3, &self.done));
        let glow = (steps.glow.as_ref()).map_or([0.0; 4], |from| read(from, 3, &self.done));
        // `max` takes away what is not a number.
        Some((
            color.map(|v| v.max(0.0).clamp(0.0, 1.0)),
            glow.map(|v| v.max(0.0).clamp(0.0, 65408.0)),
        ))
    }

    /// The colour at some coordinates, or `None` in a hole. Nothing is known there of directions, places in
    /// the world and time, so chance says them. `own` is what the material of the model has there, with how much
    /// of it is there, and `picture` what a picture has, on the whole if there are no coordinates.
    pub fn color(
        &mut self,
        uv: [f32; 2],
        own: [f32; 4],
        picture: &dyn Fn(usize, Option<[f32; 2]>) -> [f32; 4],
    ) -> Option<[f32; 3]> {
        let number = uv[0].to_bits().rotate_left(13) ^ uv[1].to_bits();
        let mut at = At::new(number);
        at.uv = [uv[0], uv[1], 0.0, 0.0];
        let own = Own {
            color: [own[0], own[1], own[2]],
            glow: [0.0; 3],
            alpha: own[3],
        };
        let (color, _) = self.at(&at, &own, picture)?;
        Some([color[0], color[1], color[2]])
    }
}

impl Compiled {
    /// To work out what it looks like at some places. `rows` are its values as [`Self::put`] changed them.
    pub fn places<'a>(&'a self, rows: &'a [[f32; 4]]) -> Places<'a> {
        let all: Vec<(Does, &Step)> = (self.steps.all.iter())
            .map(|step| (does(step.word).unwrap_or(|i, _, _, _| i[0]), step))
            .collect();
        Places {
            of: self,
            rows,
            done: vec![[0.0; 4]; all.len()],
            all,
        }
    }

    /// What it looks like on the whole. `rows` are its values as [`Self::put`] changed them,
    /// `pictures` the averages of its pictures, white if there is none, and `own` is what the
    /// material of the model looks like.
    pub fn average(&self, rows: &[Four], pictures: &[Four], own: &Average) -> Average {
        let mut places = self.places(rows);
        let own = Own {
            color: own.color,
            glow: own.glow,
            alpha: 1.0,
        };
        let picture = |which: usize, _| pictures.get(which).copied().unwrap_or([1.0; 4]);
        let (mut color, mut glow, mut there) = ([0.0; 3], [0.0; 3], 0.0);
        for number in 0..PLACES {
            let Some((own, shine)) = places.at(&At::new(number), &own, &picture) else {
                continue;
            };
            there += 1.0;
            for k in 0..3 {
                color[k] += own[k];
                glow[k] += shine[k];
            }
        }
        let share = over(there);
        Average {
            color: color.map(|v| v * share),
            glow: glow.map(|v| v * share),
            there: there / PLACES as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KINDS, MaterialFile, OUTPUT, READY_MADE, compile};

    fn ready(name: &str) -> MaterialDef {
        let ready = READY_MADE.iter().find(|ready| ready.name == name).unwrap();
        match MaterialFile::from_json(ready.text).unwrap() {
            MaterialFile::Nodes(def) => *def,
            MaterialFile::Instance(_) => panic!("{name} has no nodes"),
        }
    }

    fn of(json: &str) -> Compiled {
        let text = format!("{{\"format\": \"material\", \"version\": 1, {json}}}");
        match MaterialFile::from_json(&text).unwrap() {
            MaterialFile::Nodes(def) => compile(&def, false).unwrap(),
            MaterialFile::Instance(_) => panic!("no nodes"),
        }
    }

    fn close(a: [f32; 3], b: [f32; 3], far: f32) {
        let apart = a.iter().zip(b).any(|(a, b)| (a - b).abs() > far);
        assert!(!apart, "{a:?} instead of {b:?}");
    }

    #[test]
    fn numbers_come_out_as_they_are_and_parameters_as_they_are_now() {
        let made = of(r#"
            "parameters": [
                {"name": "shine", "type": "color", "value": [0, 1, 0, 1]},
                {"name": "power", "type": "number", "value": 2}
            ],
            "nodes": [
                {"id": 1, "kind": "parameter", "set": {"name": "shine"}},
                {"id": 2, "kind": "parameter", "set": {"name": "power"}},
                {"id": 3, "kind": "multiply", "in": {"a": "1", "b": "2"}}
            ],
            "output": {"in": {"glow": "3"}, "set": {"color": [0.7, 0.3, 0.1]}}"#);
        let own = Average::default();
        let usual = made.average(&made.rows, &[], &own);
        close(usual.color, [0.7, 0.3, 0.1], 1e-4);
        close(usual.glow, [0.0, 2.0, 0.0], 1e-4);
        let mut rows = made.rows.clone();
        assert!(made.put(&mut rows, "power", &[0.5]));
        assert!(made.put(&mut rows, "shine", &[1.0, 0.0, 0.0]));
        close(made.average(&rows, &[], &own).glow, [0.5, 0.0, 0.0], 1e-4);
    }

    #[test]
    fn hues_turn_and_stay_as_bright() {
        let turned = |turn: f32| {
            let made = of(&format!(
                r#"
            "nodes": [
                {{"id": 1, "kind": "hue", "set": {{"color": [0.4, 0.2, 0.1], "turn": {turn}}}}}
            ],
            "output": {{"in": {{"color": "1"}}}}"#
            ));
            made.average(&made.rows, &[], &Average::default()).color
        };
        let light = |c: [f32; 3]| c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
        close(turned(0.0), [0.4, 0.2, 0.1], 1e-4);
        close(turned(1.0), [0.4, 0.2, 0.1], 1e-3);
        // A third further red is green, and green is blue.
        let third = turned(1.0 / 3.0);
        assert!(third[1] > third[2] && third[2] > third[0], "{third:?}");
        for turn in [0.02, 0.3, 0.5, 0.8] {
            let apart = light(turned(turn)) - light(turned(0.0));
            assert!(apart.abs() < 1e-3, "{turn}: {apart}");
        }
    }

    #[test]
    fn half_of_a_pattern_is_half_of_its_colours() {
        let made = of(r#"
            "nodes": [
                {"id": 1, "kind": "checker"},
                {"id": 2, "kind": "mix", "in": {"share": "1"},
                 "set": {"a": [1, 0, 0], "b": [0, 0, 1]}}
            ],
            "output": {"in": {"color": "2"}}"#);
        let own = Average::default();
        let average = made.average(&made.rows, &[], &own);
        close(average.color, [0.5, 0.0, 0.5], 0.2);
        assert_eq!(average, made.average(&made.rows, &[], &own));
    }

    #[test]
    fn pictures_and_the_models_own_material_count_as_their_averages() {
        let made = of(r#"
            "nodes": [
                {"id": 1, "kind": "own"},
                {"id": 2, "kind": "picture", "set": {"picture": "a.png"}},
                {"id": 3, "kind": "multiply", "in": {"a": "1.color", "b": "2.color"}}
            ],
            "output": {"in": {"color": "3", "glow": "1.glow"}}"#);
        let own = Average {
            color: [0.5, 1.0, 1.0],
            glow: [3.0, 0.0, 0.0],
            there: 1.0,
        };
        let average = made.average(&made.rows, &[[0.5, 0.25, 1.0, 1.0]], &own);
        close(average.color, [0.25, 0.25, 1.0], 1e-4);
        close(average.glow, own.glow, 1e-4);
    }

    #[test]
    fn a_place_has_what_its_pictures_have_there() {
        let made = of(r#"
            "blend": "cut",
            "nodes": [
                {"id": 1, "kind": "own"},
                {"id": 2, "kind": "coordinates", "set": {"scale": [2, 2]}},
                {"id": 3, "kind": "picture", "set": {"picture": "a.png"}, "in": {"uv": "2"}},
                {"id": 4, "kind": "multiply", "in": {"a": "1.color", "b": "3.color"}}
            ],
            "output": {"in": {"color": "4", "alpha": "1.alpha"}}"#);
        let mut places = made.places(&made.rows);
        // Red to the right, and green downwards.
        let picture = |which: usize, uv: Option<[f32; 2]>| {
            assert_eq!(which, 0);
            let [u, v] = uv.unwrap();
            [u.rem_euclid(1.0), v.rem_euclid(1.0), 1.0, 1.0]
        };
        let own = [0.5, 0.5, 0.25, 1.0];
        let there = places.color([0.125, 0.75], own, &picture).unwrap();
        close(there, [0.125, 0.25, 0.25], 1e-4);
        let hole = places.color([0.125, 0.75], [0.5, 0.5, 0.25, 0.1], &picture);
        assert_eq!(hole, None);
    }

    #[test]
    fn a_thing_that_dissolves_goes_away() {
        let def = ready("dissolve");
        let made = compile(&def, false).unwrap();
        let there = |share: f32| {
            let mut rows = made.rows.clone();
            assert!(made.put(&mut rows, "gone", &[share]));
            made.average(&rows, &[], &Average::default()).there
        };
        assert!(there(0.0) > 0.95, "{}", there(0.0));
        assert!(there(1.0) < 0.05, "{}", there(1.0));
        let half = there(0.5);
        assert!((0.2..0.8).contains(&half), "{half}");
    }

    #[test]
    fn every_ready_made_material_has_an_average() {
        for ready_made in READY_MADE {
            let made = compile(&ready(ready_made.name), false).unwrap();
            let average = made.average(&made.rows, &[], &Average::default());
            let all = average.color.iter().chain(&average.glow);
            assert!(all.clone().all(|v| v.is_finite()), "{average:?}");
            assert!(all.sum::<f32>() > 0.0, "{}", ready_made.name);
        }
        let lava = compile(&ready("lava"), false).unwrap();
        let glow = lava.average(&lava.rows, &[], &Average::default()).glow;
        assert!(glow[0] > 2.0 * glow[2], "{glow:?}");
    }

    /// Whoever adds a kind says what it is on the whole, or that it only passes on what it gets.
    #[test]
    fn every_kind_is_known() {
        let passes = ["number", "color", "vector", "parameter", "split", "own"];
        for kind in KINDS.iter().filter(|kind| kind.word != OUTPUT) {
            let known = does(kind.word).is_some();
            let expected = !passes.contains(&kind.word) && !is_picture(kind.word);
            assert_eq!(known, expected, "{}", kind.word);
        }
    }
}
