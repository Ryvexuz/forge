//! Where a model will break, for an editor to show it before the game runs.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::vec::Vec3;
use live_link::level_document::Components;

use super::super::crew::{Crew, Task};
use super::super::models::Model;
use super::{INSIDE, Recipe, flatten, fracture};

/// More lines than this say no more to an eye.
const MOST: usize = 30_000;

/// The cuts through a model as they show on its surface, turned and moved like the entity but
/// already at its size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cuts {
    pub lines: Vec<CutLine>,
    /// How many of the smallest pieces there are.
    pub pieces: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CutLine {
    pub ends: [Vec3; 2],
    /// Out of the surface that it runs on.
    pub normal: Vec3,
    /// Between two large pieces, and not only between parts of one.
    pub first: bool,
}

type Key = (Recipe, usize);

/// Finds the cuts beside whoever asks. The last answer stays until the next one is there.
#[derive(Debug, Default)]
pub struct CutPreview {
    crew: Option<Crew>,
    /// What the answer is for: the recipe, and the model that it cuts.
    known: Option<(Key, Result<Arc<Cuts>, String>)>,
    making: Option<(Key, Task<Result<Cuts, String>>)>,
}

impl CutPreview {
    /// Asks for the cuts of an entity of this size, or says that nothing is to be shown. Call it
    /// as often as you like: it only works when something changed.
    pub fn update(&mut self, of: Option<(&Components, Vec3, &Arc<Model>)>) {
        if let Some((_, task)) = &self.making
            && let Some(done) = task.poll()
            && let Some((key, _)) = self.making.take()
        {
            self.known = Some((key, done.and_then(|cuts| cuts.map(Arc::new))));
        }
        let wanted = of.and_then(|(parts, scale, model)| {
            let key = (Recipe::of(parts, scale)?, Arc::as_ptr(model) as usize);
            Some((key, model.clone()))
        });
        let Some((key, model)) = wanted else {
            self.known = None;
            return;
        };
        let known = self.known.as_ref().is_some_and(|(k, _)| *k == key);
        // One at a time: what is being made may be old by now, but the next one comes after it.
        if known || self.making.is_some() {
            return;
        }
        let recipe = key.0.clone();
        let crew = self.crew.get_or_insert_with(|| Crew::new(1));
        let task = crew.run(move || cuts(&model, &recipe));
        self.making = Some((key, task));
    }

    pub fn pending(&self) -> bool {
        self.making.is_some()
    }

    /// The cuts, or why the model cannot break.
    pub fn shown(&self) -> Option<&Result<Arc<Cuts>, String>> {
        self.known.as_ref().map(|(_, cuts)| cuts)
    }
}

fn cuts(model: &Model, recipe: &Recipe) -> Result<Cuts, String> {
    let (mesh, _, _) = flatten(&model.document, recipe.scale);
    let made = fracture(&mesh, recipe)?;
    // The parts of a model come before the pieces that cutting makes of them.
    let level = 1 + usize::from(made.several);
    let shape = made.shape;
    let mut out = Cuts {
        lines: Vec::new(),
        pieces: shape.leaves().count(),
    };
    // Both pieces at a cut have its line, and it is enough once.
    let mut there = BTreeMap::new();
    let point = |p: Vec3| p.to_array().map(|v| (f64::from(v) * 1e4).round() as i64);
    let large = shape.pieces.iter().filter(|p| p.level == level);
    let small = shape.leaves().map(|leaf| &shape.pieces[leaf]);
    for (piece, first) in large.map(|p| (p, true)).chain(small.map(|p| (p, false))) {
        let mesh = &piece.mesh;
        // Edges between a face that was cut and one of the surface.
        let mut edges: BTreeMap<_, (Option<Vec3>, bool, [Vec3; 2])> = BTreeMap::new();
        for (triangle, &slot) in mesh.triangles.iter().zip(&mesh.materials) {
            let corners = triangle.map(|i| mesh.positions[i as usize]);
            let normal = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            for i in 0..3 {
                let ends = [corners[i], corners[(i + 1) % 3]];
                let (a, b) = (point(ends[0]), point(ends[1]));
                let edge = edges.entry((a.min(b), a.max(b)));
                let (outside, inside, _) = edge.or_insert((None, false, ends));
                match slot == INSIDE {
                    true => *inside = true,
                    false => *outside = normal.try_normalize_scaled().or(*outside),
                }
            }
        }
        for (key, (outside, inside, ends)) in edges {
            if let (Some(normal), true) = (outside, inside)
                && out.lines.len() < MOST
                && there.insert(key, ()).is_none()
            {
                out.lines.push(CutLine {
                    ends,
                    normal,
                    first,
                });
            }
        }
    }
    Ok(out)
}
