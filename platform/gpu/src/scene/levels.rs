//! Simpler versions of a model for where it is small in the picture.
//!
//! They are further lists of triangles over the same vertices, so what bends a model bends them
//! too. Each says how far it strays from the model at most. The renderer takes the simplest that
//! strays by less than what [`super::Quality::models`] allows in the picture.
use super::light::View;
use super::model::{Geometry, Model, stretch, unpack_direction};
use adaptive_geom::{Bound, Piece, Pieces, Surface, welded};
use std::collections::HashMap;
use std::ops::Range;

/// How far each version may stray, as parts of the radius of the model.
pub(super) const STRAYS: [f32; 9] = [
    0.0005, 0.001, 0.002, 0.004, 0.008, 0.016, 0.032, 0.064, 0.128,
];
/// A version has at most so many percent of the triangles of the one before. Otherwise it is not
/// worth its memory.
const WORTH: usize = 70;
/// No version of a part has less than this of its surface, unless all of the part is smaller than what may stray:
/// each leaf of a tree may be, and yet nobody would take the bare tree for it.
const LEFT: f32 = 0.7;
/// Models with fewer triangles have none, and none has fewer.
const FEW: usize = 48;
/// Vertices are in one place when they are closer than this part of the radius.
const SAME: f32 = 2e-5;
/// With more triangles than this, each version is made from the one before.
const MANY: usize = 100_000;
/// Those with as many are cut into pieces, which are chosen by how near each is, see
/// [`super::pieces`].
pub(super) const LARGE: usize = 30_000;
/// For how much room such a model needs, as parts of the radius.
pub(super) const STEPS: [f32; 12] = [
    0.000_015, 0.000_03, 0.000_06, 0.000_12, 0.000_25, 0.0005, 0.001, 0.002, 0.004, 0.008, 0.016,
    0.032,
];
/// What bends may stray more than it did when the triangles were chosen.
const BENDING: f32 = 1.5;

/// One simpler version.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Level {
    /// In the units of the model.
    pub error: f32,
    /// How many indices it has in all.
    pub count: usize,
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
        Self {
            view,
            allowed: hundredths as f32 / 100.0 / Self::pixels(view, height),
        }
    }

    /// How many pixels a metre has one metre away.
    pub(super) fn pixels(view: &View, height: f32) -> f32 {
        let pixels = 0.5 * height / view.tan[1];
        // What `looks_away` says for a parallel view is its height.
        let pixels = if view.parallel { height } else { pixels };
        pixels.max(1e-6)
    }

    pub(super) const fn eye(&self) -> [f32; 3] {
        self.view.eye
    }

    /// What a metre may stray one metre away. `None` where that is the same anywhere.
    pub(super) fn slope(&self) -> Option<f32> {
        (!self.view.parallel && self.allowed > 0.0).then_some(self.allowed)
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

/// What a model is made of, ready to be made simpler.
struct Shapes<'a> {
    all: Vec<(&'a Geometry, f32)>,
    positions: Vec<[f32; 3]>,
    shared: Vec<bool>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    /// For each of them, see [`moves`].
    moves: Vec<Vec<f32>>,
    /// Its own triangles.
    indices: Vec<Vec<u32>>,
}

impl<'a> Shapes<'a> {
    fn new(model: &'a Model, radius: f32) -> Self {
        let all = geometries(model);
        let widest = (all.iter())
            .map(|(shape, _)| shape.radius)
            .fold(0.0, f32::max);
        let positions = welded(&model.positions, widest * SAME);
        let frames = model.frames.iter();
        let own = |(shape, _): &(&Geometry, f32)| {
            let range = shape.first_index as usize..(shape.first_index + shape.indices) as usize;
            let own = model.indices[range].iter();
            own.map(|i| i - shape.first_vertex).collect()
        };
        let moves = |(shape, grown): &(&Geometry, f32)| {
            let astray = ASTRAY * radius / grown.max(1e-9);
            moves(model, shape, astray)
        };
        Self {
            shared: shared(&positions, &all),
            positions,
            normals: frames.map(|[n, _]| unpack_direction(*n)).collect(),
            uvs: model.looks.iter().map(|l| [l.uv[0], l.uv[1]]).collect(),
            moves: all.iter().map(moves).collect(),
            indices: all.iter().map(own).collect(),
            all,
        }
    }

    fn surface<'b>(&'b self, i: usize, indices: &'b [u32]) -> Surface<'b> {
        let shape = self.all[i].0;
        let of = shape.first_vertex as usize..(shape.first_vertex + shape.vertices) as usize;
        Surface {
            indices,
            positions: &self.positions[of.clone()],
            normals: &self.normals[of.clone()],
            uvs: &self.uvs[of.clone()],
            more: &self.moves[i],
            held: self.shared.get(of).unwrap_or(&[]),
        }
    }

    /// Whether so much is left of a geometry with these triangles that they may stand for it where something may
    /// stray that far.
    fn stands_for(&self, i: usize, indices: &[u32], error: f32) -> bool {
        self.all[i].0.radius < error || self.surface(i, &self.indices[i]).left(indices) >= LEFT
    }

    /// Adds a version to the others, if it is worth it. Says whether simpler ones may be.
    fn keep(
        &self,
        model: &Model,
        (error, version): (f32, &[Vec<u32>]),
        out: &mut Vec<Level>,
        indices: &mut Vec<u32>,
    ) -> bool {
        let of = |version: &[Vec<u32>]| version.iter().map(Vec::len).sum::<usize>();
        let count = of(version);
        let least = out.last().map_or(of(&self.indices), |level| level.count);
        if count < 3 * FEW {
            return false;
        }
        if count * 100 > least * WORTH {
            return true;
        }
        let mut places = Vec::new();
        for ((shape, _), own) in self.all.iter().zip(version) {
            places.push((shape.first_index, (indices.len() as u32, own.len() as u32)));
            indices.extend(own.iter().map(|i| i + shape.first_vertex));
        }
        let place = |first: u32| {
            let at = places.binary_search_by_key(&first, |(first, _)| *first);
            at.map_or((0, 0), |at| places[at].1)
        };
        let parts = model.parts.iter();
        out.push(Level {
            error,
            count,
            parts: parts.map(|p| place(p.geometry.first_index)).collect(),
        });
        true
    }
}

/// Whether a model can have any.
pub(super) fn worthwhile(model: &Model) -> bool {
    let radius = model.bounds().1;
    !model.flat && model.indices.len() >= 3 * FEW && radius.is_finite() && radius > 0.0
}

/// Makes them, and adds their triangles after those of the model in `indices`. Large models come in
/// pieces too. The triangles of the model itself may change places then.
pub(super) fn make(model: &Model, indices: &mut Vec<u32>) -> (Vec<Level>, Option<Cut>) {
    let mut out: Vec<Level> = Vec::new();
    if !worthwhile(model) {
        return (out, None);
    }
    let radius = model.bounds().1;
    let shapes = Shapes::new(model, radius);
    let bends = !model.skin.is_empty() || !model.deltas.is_empty();
    if model.indices.len() >= 3 * LARGE && !bends {
        let cut = cut(model, radius, &shapes, &mut out, indices);
        return (out, Some(cut));
    }
    // Making each version from the model itself gives the best ones. From the one before it is faster.
    let chained = model.indices.len() > 3 * MANY;
    let mut last = shapes.indices.clone();
    let mut before = 0.0;
    for part in STRAYS {
        let error = part * radius;
        for (i, (_, grown)) in shapes.all.iter().enumerate() {
            let from = if chained {
                &last[i]
            } else {
                &shapes.indices[i]
            };
            if *grown > 0.0 {
                let left = if chained { error - before } else { error };
                let next = shapes.surface(i, from).coarser(left / grown);
                if shapes.stands_for(i, &next, error / grown) {
                    last[i] = next;
                }
            }
        }
        before = error;
        let strays = error * if bends { BENDING } else { 1.0 };
        if !shapes.keep(model, (strays, &last), &mut out, indices) {
            break;
        }
    }
    (out, None)
}

/// A large model in pieces of several sizes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Cut {
    pub pieces: Vec<Piece>,
    /// For each part of the model.
    pub parts: Vec<CutPart>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CutPart {
    /// Which of the pieces are its own.
    pub pieces: Range<u32>,
    /// How many indices it takes when nothing may stray further than some lengths, in the units of the
    /// part, from the shortest on.
    pub most: Vec<(f32, u32)>,
}

impl CutPart {
    /// How many indices it takes at most when it may stray as far as this where it is nearest.
    pub(super) fn most(&self, allowed: f32) -> u32 {
        let fits = |(error, _): &&(f32, u32)| *error <= allowed;
        let fitting = self.most.iter().rev().find(fits);
        fitting.map_or(self.most[0].1, |(_, count)| *count)
    }
}

/// The indices of what stands for all of it when it may stray that far.
fn standing<'a>(pieces: &'a Pieces, error: f32) -> impl Iterator<Item = &'a [u32]> {
    let own = move |piece: &&Piece| piece.stands(|bound: &Bound| bound.error <= error);
    let range = |piece: &'a Piece| {
        let first = piece.first as usize;
        &pieces.indices[first..first + piece.count as usize]
    };
    pieces.all.iter().filter(own).map(range)
}

/// Cuts it up. Its simpler versions are of the same pieces.
fn cut(
    model: &Model,
    radius: f32,
    shapes: &Shapes,
    out: &mut Vec<Level>,
    indices: &mut Vec<u32>,
) -> Cut {
    let cut = (0..shapes.all.len()).map(|i| shapes.surface(i, &shapes.indices[i]).pieces());
    let cut: Vec<Pieces> = cut.collect();
    let mut version = shapes.indices.clone();
    for part in STRAYS {
        let error = part * radius;
        for (i, (pieces, (_, grown))) in cut.iter().zip(&shapes.all).enumerate() {
            let own = error / grown.max(1e-9);
            let next: Vec<u32> = standing(pieces, own).flatten().copied().collect();
            if shapes.stands_for(i, &next, own) {
                version[i] = next;
            }
        }
        if !shapes.keep(model, (error, &version), out, indices) {
            break;
        }
    }
    let mut all = Vec::new();
    let mut ranges = HashMap::new();
    for (pieces, (shape, _)) in cut.iter().zip(&shapes.all) {
        let (finest, coarser) = pieces.indices.split_at(pieces.finest);
        let moved = |i: &u32| i + shape.first_vertex;
        // Those of the model itself are there already, in another order. What has no surface was left
        // out.
        let own = &mut indices[shape.first_index as usize..][..finest.len()];
        own.iter_mut()
            .zip(finest)
            .for_each(|(to, i)| *to = moved(i));
        let coarse = indices.len() as u32;
        indices.extend(coarser.iter().map(moved));
        let first = all.len() as u32;
        all.extend(pieces.all.iter().map(|piece| {
            let own = (piece.first as usize) < pieces.finest;
            let from = if own {
                shape.first_index
            } else {
                coarse - pieces.finest as u32
            };
            Piece {
                first: from + piece.first,
                ..*piece
            }
        }));
        let count = |error| standing(pieces, error).map(<[u32]>::len).sum::<usize>() as u32;
        let mut most = vec![(0.0, count(0.0))];
        most.extend(STEPS.map(|part| part * shape.radius).map(|e| (e, count(e))));
        for i in (1..most.len()).rev() {
            most[i - 1].1 = most[i - 1].1.max(most[i].1);
        }
        let part = CutPart {
            pieces: first..all.len() as u32,
            most,
        };
        ranges.insert(shape.first_index, part);
    }
    let parts = (model.parts.iter()).map(|p| ranges[&p.geometry.first_index].clone());
    Cut {
        pieces: all,
        parts: parts.collect(),
    }
}
