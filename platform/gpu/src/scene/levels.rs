//! Simpler versions of a model for where it is small in the picture.
//!
//! They are further lists of triangles over the same vertices, so what bends a model bends them
//! too. Each says how far it strays from the model at most. The renderer takes the simplest that
//! strays by less than what [`super::Quality::models`] allows in the picture.
use super::light::View;
use super::model::{Geometry, Model, stretch, unpack_direction};
use adaptive_geom::{Surface, welded};
use std::collections::HashMap;

/// How far each version may stray, as parts of the radius of the model.
const STRAYS: [f32; 9] = [
    0.0005, 0.001, 0.002, 0.004, 0.008, 0.016, 0.032, 0.064, 0.128,
];
/// A version has at most so many percent of the triangles of the one before. Otherwise it is not
/// worth its memory.
const WORTH: usize = 70;
/// Models with fewer triangles have none, and none has fewer.
const FEW: usize = 48;
/// Vertices are in one place when they are closer than this part of the radius.
const SAME: f32 = 2e-5;
/// With more triangles than this, each version is made from the one before.
const MANY: usize = 100_000;
/// What bends may stray more than it did when the triangles were chosen.
const BENDING: f32 = 1.5;

/// One simpler version.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Level {
    /// In the units of the model.
    pub error: f32,
    /// For each part of the model, its first index and how many it has.
    pub parts: Vec<(u32, u32)>,
}

/// Where a picture is taken from, and how closely it is looked at.
#[derive(Clone, Copy)]
pub(super) struct Sight<'a> {
    view: &'a View,
    /// What a metre may stray one metre away.
    allowed: f32,
}

impl<'a> Sight<'a> {
    /// `height` is that of the picture in pixels, and `hundredths` of one of them is how far
    /// something may stray.
    pub(super) fn new(view: &'a View, height: f32, hundredths: u32) -> Self {
        let pixels = 0.5 * height / view.tan[1];
        // What `looks_away` says for a parallel view is its height.
        let pixels = if view.parallel { height } else { pixels };
        Self {
            view,
            allowed: hundredths as f32 / 100.0 / pixels.max(1e-6),
        }
    }

    /// How far something in this sphere may stray, in metres.
    pub(super) fn allows(&self, (center, radius): ([f32; 3], f32)) -> f32 {
        let away = self.view.looks_away(center);
        let nearest = if self.view.parallel {
            away
        } else {
            away - radius
        };
        self.allowed * nearest.max(0.0)
    }
}

/// The simplest of them that strays by less than that.
pub(super) fn choose(levels: &[Level], allowed: f32) -> Option<&Level> {
    levels.iter().rev().find(|level| level.error < allowed)
}

/// The parts of a model that several of them may share, in the order of their triangles.
fn geometries(model: &Model) -> Vec<(&Geometry, f32)> {
    let mut out: Vec<(&Geometry, f32)> = Vec::new();
    for part in &model.parts {
        let shape = &part.geometry;
        let grown = if part.skinned {
            let held = shape.joints.iter();
            held.map(|(joint, ..)| stretch(&model.rest[*joint as usize]))
                .fold(0.0, f32::max)
        } else {
            stretch(&part.transform)
        };
        match (out.iter_mut()).find(|(known, _)| known.first_index == shape.first_index) {
            Some((_, most)) => *most = most.max(grown),
            None => out.push((shape, grown)),
        }
    }
    out.sort_by_key(|(shape, _)| shape.first_index);
    out
}

/// Which vertices are where those of another geometry are too.
fn shared(positions: &[[f32; 3]], all: &[(&Geometry, f32)]) -> Vec<bool> {
    if all.len() < 2 {
        return Vec::new();
    }
    let range = |shape: &Geometry| {
        shape.first_vertex as usize..(shape.first_vertex + shape.vertices) as usize
    };
    let bits = |i: usize| positions[i].map(|v| (v + 0.0).to_bits());
    let mut seen: HashMap<[u32; 3], (u32, bool)> = HashMap::with_capacity(positions.len());
    for (shape, _) in all {
        for i in range(shape) {
            let entry = seen.entry(bits(i)).or_insert((shape.first_vertex, false));
            entry.1 |= entry.0 != shape.first_vertex;
        }
    }
    (0..positions.len())
        .map(|i| seen.get(&bits(i)).is_some_and(|(_, shared)| *shared))
        .collect()
}

/// How far a vertex goes astray that hangs on the wrong joint, as a part of the radius of the model.
const ASTRAY: f32 = 0.2;

/// What tells vertices apart that a pose moves differently: four numbers for the joints that hold
/// each, and three for its morph targets. Joints and targets have a sign of their own in each, so
/// that two seldom look alike in all.
fn moves(model: &Model, shape: &Geometry, astray: f32) -> Vec<f32> {
    let count = shape.vertices as usize;
    let sign = |of: usize, k: usize| {
        let mixed = ((of * 7 + k + 1) as u32).wrapping_mul(0x9e37_79b9);
        if (mixed ^ mixed >> 15).count_ones().is_multiple_of(2) {
            1.0
        } else {
            -1.0
        }
    };
    let skinned = !shape.joints.is_empty();
    let width = if skinned { 4 } else { 0 } + if shape.targets > 0 { 3 } else { 0 };
    let mut out = Vec::with_capacity(count * width);
    for i in 0..count {
        if skinned {
            let held = model.skin[shape.first_vertex as usize + i];
            let (joints, weights) = held.split_at(4);
            for k in 0..4 {
                let all = joints.iter().zip(weights);
                let sum = all.map(|(joint, weight)| {
                    sign(usize::from(*joint), k) * f32::from(*weight) / 65535.0
                });
                out.push(sum.sum::<f32>() * 0.5 * astray);
            }
        }
        if shape.targets > 0 {
            for k in 0..3 {
                let sum = (0..shape.targets as usize).map(|target| {
                    let at = shape.deltas as usize + (target * count + i) * 9 + k;
                    sign(target, 5) * model.deltas[at]
                });
                out.push(sum.sum());
            }
        }
    }
    out
}

/// Makes them, and adds their triangles after those of the model in `indices`.
pub(super) fn make(model: &Model, indices: &mut Vec<u32>) -> Vec<Level> {
    let mut out: Vec<Level> = Vec::new();
    let radius = model.bounds().1;
    if model.flat || model.indices.len() < 3 * FEW || !radius.is_finite() || radius <= 0.0 {
        return out;
    }
    let all = geometries(model);
    let widest = (all.iter())
        .map(|(shape, _)| shape.radius)
        .fold(0.0, f32::max);
    let positions = welded(&model.positions, widest * SAME);
    let shared = shared(&positions, &all);
    let frames = model.frames.iter();
    let normals: Vec<_> = frames.map(|[n, _]| unpack_direction(*n)).collect();
    let uvs: Vec<_> = model.looks.iter().map(|l| [l.uv[0], l.uv[1]]).collect();
    let mut last: Vec<Vec<u32>> = Vec::new();
    for (shape, _) in &all {
        let range = shape.first_index as usize..(shape.first_index + shape.indices) as usize;
        let own = model.indices[range].iter();
        last.push(own.map(|i| i - shape.first_vertex).collect());
    }
    let moves = all.iter().map(|(shape, grown)| {
        let astray = ASTRAY * radius / grown.max(1e-9);
        moves(model, shape, astray)
    });
    let moves: Vec<_> = moves.collect();
    let bends = !model.skin.is_empty() || !model.deltas.is_empty();
    // Making each version from the model itself gives the best ones. From the one before it is faster.
    let chained = model.indices.len() > 3 * MANY;
    let whole = last.clone();
    let mut before = 0.0;
    let mut least = last.iter().map(Vec::len).sum::<usize>();
    for part in STRAYS {
        let error = part * radius;
        for (i, (shape, grown)) in all.iter().enumerate() {
            let of = shape.first_vertex as usize..(shape.first_vertex + shape.vertices) as usize;
            let surface = Surface {
                indices: if chained { &last[i] } else { &whole[i] },
                positions: &positions[of.clone()],
                normals: &normals[of.clone()],
                uvs: &uvs[of.clone()],
                more: &moves[i],
                held: shared.get(of).unwrap_or(&[]),
            };
            if *grown > 0.0 {
                let left = if chained { error - before } else { error };
                last[i] = surface.coarser(left / grown);
            }
        }
        before = error;
        let count = last.iter().map(Vec::len).sum::<usize>();
        if count < 3 * FEW {
            break;
        }
        if count * 100 > least * WORTH {
            continue;
        }
        least = count;
        let mut places = Vec::new();
        for ((shape, _), last) in all.iter().zip(&last) {
            places.push((shape.first_index, (indices.len() as u32, last.len() as u32)));
            indices.extend(last.iter().map(|i| i + shape.first_vertex));
        }
        let place = |first: u32| {
            let at = places.binary_search_by_key(&first, |(first, _)| *first);
            at.map_or((0, 0), |at| places[at].1)
        };
        let parts = model.parts.iter();
        out.push(Level {
            error: error * if bends { BENDING } else { 1.0 },
            parts: parts.map(|p| place(p.geometry.first_index)).collect(),
        });
    }
    out
}
