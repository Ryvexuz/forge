//! Shows what grows on the ground of a level: patches of it that come and go around the eye.
//!
//! [`super::plants`] says where everything stands. This works it out beside the game, for squares of
//! the ground in reach of the eye, and makes simpler versions of each model for the distance.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

use foundation::vec::Vec3;
use gpu::scene::{
    Blade, LoadedModel, Meadow, ModelId, SceneRenderer, Stand, StandCopy, StandLevel, StandPatch,
};
use live_link::level_document::{Plant, Terrain};

use super::crew::{Crew, Task};
use super::models::Model;
use super::plants::{Area, Cleared, Grown, Soil, grow};
use super::project::LoadedLevel;

/// So many patches of a kind lie between the eye and the end of its reach.
const ACROSS: f64 = 8.0;
/// Sides of a patch in metres, at least and at most.
const SIDES: [f64; 2] = [8.0, 128.0];
/// Copies of a model that are at least so many pixels high are drawn in full, before what it is made
/// of counts.
const FULL: f32 = 520.0;
/// The same for the last of the simpler versions. Beyond that stands a flat picture.
const LIGHTER: f32 = 130.0;
/// Triangles of a model that is worth making simpler, and of a version that is worth making simpler again.
const HEAVY: f32 = 2_000.0;
const STILL_HEAVY: u32 = 12_000;
/// So many simpler versions at most, unless the file of the model has more. Each has two thirds of the leaves' surface
/// of the one before.
const VERSIONS: usize = 2;

type Cell = [i32; 2];

/// What grows in one square of the ground. Nothing does in many.
enum Crop {
    Bare,
    Stand(StandPatch),
    Meadow(Meadow),
}

#[derive(Default)]
struct Patch {
    shown: Option<Crop>,
    coming: Option<Task<Result<Crop, String>>>,
    /// The ground has changed since it was asked for.
    stale: bool,
}

/// Simpler versions of a model, made beside the game.
struct Simpler {
    bounds: ([f32; 3], f32),
    triangles: u32,
    /// From the finest to the simplest. They leave once the renderer has them.
    lighter: VecDeque<LoadedModel>,
    flat: LoadedModel,
}

/// What a kind is drawn with.
enum Form {
    Blades,
    /// Its model is not there yet.
    Waiting,
    Coming(Task<Result<Simpler, String>>),
    Landing(Box<Simpler>, Ready),
    Ready(Ready),
    /// It cannot be drawn.
    Broken,
}

struct Ready {
    bounds: ([f32; 3], f32),
    /// The first is the model itself.
    levels: Vec<StandLevel>,
    flat: Option<ModelId>,
}

impl Ready {
    /// Says how large copies are that each version is drawn for, of a model with so many triangles.
    fn share_out(&mut self, triangles: u32) {
        let last = self.levels.len() - 1;
        // Each has half the size of the one before at least, so with more of them the first takes over earlier.
        let full = FULL.max(LIGHTER * (1 << last.min(4)) as f32);
        for (i, level) in self.levels.iter_mut().enumerate() {
            let along = i as f32 / last.max(1) as f32;
            let from = if last == 0 {
                LIGHTER
            } else {
                full * (LIGHTER / full).powf(along)
            };
            level.from = worth(from, triangles);
        }
    }

    fn remove(&self, renderer: &mut SceneRenderer) {
        // The first one belongs to somebody else.
        let own = self.levels.iter().skip(1).map(|level| level.model);
        for id in own.chain(self.flat) {
            renderer.remove_model(id);
        }
    }
}

struct Kind {
    plant: Arc<Plant>,
    form: Form,
    /// The model that `form` was made from.
    model: Option<Arc<Model>>,
    /// Side of a patch.
    side: f64,
    patches: BTreeMap<Cell, Patch>,
}

/// All that grows, as the renderer has it.
#[derive(Default)]
pub struct Greenery {
    soil: Option<Soil>,
    kinds: Vec<Kind>,
    crew: Crew,
    /// Nothing has been shown of it yet.
    begins: bool,
    /// Its first picture does not wait for it.
    later: bool,
    /// From where the eye looked when all was there. As long as it stays about there and nothing changes, there is
    /// nothing to do.
    settled: Option<[f64; 2]>,
}

/// Metres that the eye may go before somebody looks again what has come into reach. Plants at the end of their reach
/// are still too small to be seen.
const STEP: f64 = 0.5;

/// The number of pixels from which on a model with so many triangles is worth it.
fn worth(pixels: f32, triangles: u32) -> f32 {
    // Something simple costs little, wherever it stands.
    pixels * (triangles as f32 / HEAVY).sqrt().clamp(0.2, 1.0)
}

/// What stands for a model from farther and farther away: the versions that its file has, and then ones with fewer
/// leaves while that is worth it.
fn versions(
    document: &scene::gltf::GlbDocument,
    whole: &gpu::scene::Model,
) -> Result<Vec<gpu::scene::Model>, String> {
    // Who made the model knows best what it looks like from there.
    let mut all = gpu::scene::Model::simpler_from_document(document)?;
    while all.len() < VERSIONS {
        let last = all.last().unwrap_or(whole);
        let most = if all.is_empty() {
            HEAVY as u32
        } else {
            STILL_HEAVY
        };
        let heavy = last.triangles() > most;
        let Some(next) = heavy.then(|| last.lighter()).flatten() else {
            break;
        };
        all.push(next);
    }
    Ok(all)
}

/// With `waits` the next picture is not drawn before they are there.
fn simplify(
    model: &Model,
    loader: &gpu::scene::ModelLoader,
    waits: bool,
) -> Result<Simpler, String> {
    let whole = gpu::scene::Model::from_document(&model.document)?;
    let load = |model: &gpu::scene::Model| {
        let loaded = if waits {
            loader.load_now(model)
        } else {
            loader.load(model)
        };
        loaded.map_err(|e| e.to_string())
    };
    Ok(Simpler {
        bounds: whole.bounds(),
        triangles: whole.triangles(),
        lighter: (versions(&model.document, &whole)?.iter())
            .map(load)
            .collect::<Result<_, _>>()?,
        flat: load(&whole.impostor())?,
    })
}

/// Makes the simpler forms of all models that grow in a level, so that `loader` keeps what it needs for
/// them from now on. What is wrong with one shows when somebody plays.
pub(super) fn prepare(level: &LoadedLevel, loader: &gpu::scene::ModelLoader) {
    let plants = level.document.terrain.iter().flat_map(|t| &t.plants);
    let names: BTreeSet<&String> = plants.filter_map(|plant| plant.model.as_ref()).collect();
    for model in names.into_iter().filter_map(|name| level.models.get(name)) {
        let _ = simplify(model, loader, true);
    }
}

/// How a plant stands, from its model to the world.
fn place(grown: &Grown) -> [[f32; 4]; 3] {
    let (sin, cos) = (grown.turn * TAU).sin_cos();
    let up = grown.up;
    let along = Vec3::new(cos, 0.0, -sin);
    let right = along - up * along.dot(up);
    let right = right * (1.0 / right.dot(right).sqrt());
    let back = right.cross(up);
    let axes = [right, up, back].map(|axis| (axis * grown.size).to_array());
    let at = grown.at.to_array();
    std::array::from_fn(|r| [axes[0][r], axes[1][r], axes[2][r], at[r]])
}

fn crop(
    plant: &Plant,
    soil: &Soil,
    area: &Area,
    bounds: Option<([f32; 3], f32)>,
) -> Result<Crop, String> {
    let all = grow(plant, soil, area)?;
    if all.is_empty() {
        return Ok(Crop::Bare);
    }
    let color = |grown: &Grown| plant.color.map(|v| v * grown.shade);
    let Some(bounds) = bounds else {
        let blades: Vec<Blade> = (all.iter())
            .map(|grown| Blade {
                root: grown.at.to_array(),
                yaw: grown.turn * TAU,
                height: grown.size,
                // Any number that has nothing to do with the others.
                lean: (grown.luck * 61.7).fract() * 2.0 - 1.0,
                color: color(grown),
            })
            .collect();
        return Meadow::new(&blades, plant.reach, plant.sway).map(Crop::Meadow);
    };
    let copies: Vec<StandCopy> = (all.iter())
        .map(|grown| StandCopy {
            place: place(grown),
            tint: color(grown),
            sway: plant.sway,
            luck: grown.luck,
        })
        .collect();
    StandPatch::new(&copies, bounds).map(Crop::Stand)
}

impl Kind {
    fn new(plant: Plant) -> Self {
        Self {
            form: match plant.model {
                Some(_) => Form::Waiting,
                None => Form::Blades,
            },
            model: None,
            side: (f64::from(plant.reach) / ACROSS).clamp(SIDES[0], SIDES[1]),
            patches: BTreeMap::new(),
            plant: Arc::new(plant),
        }
    }

    /// Only once this is known can anything of it be planted.
    fn bounds(&self) -> Option<Option<([f32; 3], f32)>> {
        match &self.form {
            Form::Blades => Some(None),
            Form::Landing(_, ready) | Form::Ready(ready) => Some(Some(ready.bounds)),
            _ => None,
        }
    }

    fn remove(&mut self, renderer: &mut SceneRenderer) {
        if let Form::Landing(_, ready) | Form::Ready(ready) = &self.form {
            ready.remove(renderer);
        }
        self.form = Form::Waiting;
        self.patches.clear();
    }

    fn area(&self, [i, j]: Cell) -> Area {
        let ends = |n: i32| [f64::from(n) * self.side, f64::from(n + 1) * self.side];
        Area {
            x: ends(i),
            z: ends(j),
        }
    }

    /// How far a patch is from the eye, across the ground.
    fn away(&self, cell: Cell, eye: [f64; 2]) -> f64 {
        let gap = |n: i32, eye: f64| {
            let [low, high] = [f64::from(n) * self.side, f64::from(n + 1) * self.side];
            (low - eye).max(eye - high).max(0.0)
        };
        gap(cell[0], eye[0]).hypot(gap(cell[1], eye[1]))
    }

    /// Has the forms made of the model that the renderer has now, beside the game.
    fn ask(
        &mut self,
        model: Option<(&Arc<Model>, Option<ModelId>)>,
        crew: &Crew,
        renderer: &mut SceneRenderer,
        waits: bool,
    ) {
        if matches!(self.form, Form::Blades) {
            return;
        }
        let Some((model, Some(_))) = model else {
            // It comes later, or cannot be drawn, which others say.
            if self.model.take().is_some() {
                self.remove(renderer);
            }
            return;
        };
        if !(self.model.as_ref()).is_some_and(|known| Arc::ptr_eq(known, model)) {
            self.remove(renderer);
            self.model = Some(model.clone());
            let (model, loader) = (model.clone(), renderer.loader());
            self.form = Form::Coming(crew.run(move || simplify(&model, &loader, waits)));
        }
    }

    /// Takes what is there of the forms of model `id`. Returns whether something is still on its way.
    fn follow_model(
        &mut self,
        id: Option<ModelId>,
        renderer: &mut SceneRenderer,
        budget: &mut u64,
        waits: bool,
    ) -> Result<bool, String> {
        let Some(id) = id.filter(|_| !matches!(self.form, Form::Blades)) else {
            return Ok(false);
        };
        let form = std::mem::replace(&mut self.form, Form::Broken);
        self.form = match form {
            Form::Coming(task) if waits => landing(task.wait()??, id),
            Form::Coming(task) => match task.poll() {
                None => Form::Coming(task),
                Some(done) => landing(done??, id),
            },
            other => other,
        };
        let form = std::mem::replace(&mut self.form, Form::Broken);
        self.form = match form {
            Form::Landing(mut simpler, mut ready) => {
                let mut all = u64::MAX;
                let most = if waits { &mut all } else { budget };
                let mut take = |model: &mut LoadedModel| {
                    renderer.take_model(model, most).map_err(|e| e.to_string())
                };
                while let Some(lighter) = simpler.lighter.front_mut()
                    && let Some(id) = take(lighter)?
                {
                    simpler.lighter.pop_front();
                    ready.levels.push(StandLevel {
                        model: id,
                        from: 0.0,
                    });
                    ready.share_out(simpler.triangles);
                }
                if simpler.lighter.is_empty() && ready.flat.is_none() {
                    ready.flat = take(&mut simpler.flat)?;
                }
                if ready.flat.is_some() {
                    Form::Ready(ready)
                } else {
                    Form::Landing(simpler, ready)
                }
            }
            other => other,
        };
        if let Form::Landing(_, ready) | Form::Ready(ready) = &mut self.form {
            ready.levels[0].model = id;
        }
        Ok(matches!(self.form, Form::Coming(_) | Form::Landing(..)))
    }
}

fn landing(simpler: Simpler, id: ModelId) -> Form {
    let mut ready = Ready {
        bounds: simpler.bounds,
        levels: vec![StandLevel {
            model: id,
            from: 0.0,
        }],
        flat: None,
    };
    ready.share_out(simpler.triangles);
    Form::Landing(Box::new(simpler), ready)
}

impl Greenery {
    /// From now on no picture waits for what grows, not even the first one of a level.
    pub const fn come_later(&mut self) {
        self.later = true;
    }

    /// For a new renderer.
    pub fn forget(&mut self) {
        self.soil = None;
        self.settled = None;
        self.kinds.clear();
    }

    /// Grows what this ground has from now on. What is there stays in the picture until something
    /// else has grown in its place.
    pub fn set(&mut self, terrain: Option<&Terrain>, renderer: &mut SceneRenderer) {
        self.settled = None;
        let grows = terrain.filter(|terrain| !terrain.plants.is_empty());
        let soil = grows.and_then(|terrain| Soil::new(terrain, None));
        let (Some(terrain), Some(soil)) = (grows, soil) else {
            for mut kind in self.kinds.drain(..) {
                kind.remove(renderer);
            }
            self.soil = None;
            return;
        };
        let changes = self.soil.as_ref().and_then(|old| old.changes(&soil));
        self.begins = self.soil.is_none();
        self.soil = Some(soil);
        let mut old = std::mem::take(&mut self.kinds);
        for plant in &terrain.plants {
            let known = old
                .iter()
                .position(|kind| kind.plant.name == plant.name && kind.plant.model == plant.model);
            let Some(known) = known else {
                self.kinds.push(Kind::new(plant.clone()));
                continue;
            };
            let mut kind = old.swap_remove(known);
            let same = *kind.plant == *plant;
            let new = Kind::new(plant.clone());
            if kind.side != new.side {
                // Its patches are others now.
                kind.patches.clear();
            }
            (kind.side, kind.plant) = (new.side, new.plant);
            let cells: Vec<Cell> = kind.patches.keys().copied().collect();
            for cell in cells {
                let area = kind.area(cell);
                let changed = match &changes {
                    Some(changes) => changes.iter().any(|change| change.meets(&area)),
                    None => true,
                };
                if (!same || changed)
                    && let Some(patch) = kind.patches.get_mut(&cell)
                {
                    patch.stale = true;
                }
            }
            self.kinds.push(kind);
        }
        for mut kind in old {
            kind.remove(renderer);
        }
    }

    /// Lets nothing grow in other places than before. Few trees that are gone are not seen any more
    /// at once, because something else may lie there now.
    pub fn clear(&mut self, cleared: &Arc<Cleared>, notes: &mut Vec<String>) {
        /// So many places are looked at for this, for each kind of plant.
        const AT_ONCE: f64 = 10_000.0;
        let Some(old) = &self.soil else {
            return;
        };
        if Arc::ptr_eq(old.cleared(), cleared) {
            return;
        }
        self.settled = None;
        let soil = old.with(cleared.clone());
        let changes = old.changes(&soil);
        for kind in &mut self.kinds {
            let mut patches = std::mem::take(&mut kind.patches);
            let bounds = kind.bounds().flatten();
            let mut left = AT_ONCE;
            for (cell, patch) in &mut patches {
                let area = kind.area(*cell);
                let same = |all: &Vec<Area>| !all.iter().any(|change| change.meets(&area));
                if changes.as_ref().is_some_and(same) {
                    continue;
                }
                left -= (kind.side / f64::from(kind.plant.every)).powi(2);
                patch.stale = true;
                if left >= 0.0 && bounds.is_some() && patch.shown.is_some() {
                    let done = Ok(crop(&kind.plant, &soil, &area, bounds));
                    patch.shown = Some(take(done, kind, notes));
                    (patch.coming, patch.stale) = (None, false);
                }
            }
            kind.patches = patches;
        }
        self.soil = Some(soil);
    }

    /// Goes on around `eye`, a little in each frame. `model` finds a model of the level and what the
    /// renderer calls it. Returns whether the next picture will be another one. An error is said
    /// once.
    pub fn follow<'a>(
        &mut self,
        eye: Vec3,
        model: impl Fn(&str) -> Option<(&'a Arc<Model>, Option<ModelId>)>,
        renderer: &mut SceneRenderer,
        budget: &mut u64,
        notes: &mut Vec<String>,
    ) -> bool {
        let Some(soil) = &self.soil else {
            return false;
        };
        // The first picture has all of it, unless nobody wants to wait.
        let begins = std::mem::take(&mut self.begins) && !self.later;
        let mut goes_on = false;
        let mut ids = Vec::with_capacity(self.kinds.len());
        for kind in &mut self.kinds {
            let known = kind.plant.model.as_ref().and_then(|name| model(name));
            kind.ask(known, &self.crew, renderer, begins);
            ids.push(known.and_then(|(_, id)| id));
        }
        for (kind, id) in self.kinds.iter_mut().zip(ids) {
            let done = kind.follow_model(id, renderer, budget, begins);
            goes_on |= done.unwrap_or_else(|error| {
                notes.push(format!("plant `{}`: {error}", kind.plant.name));
                kind.form = Form::Broken;
                false
            });
        }
        let half = soil.size() * 0.5;
        let eye = [f64::from(eye.x), f64::from(eye.z)];
        let stays = |at: [f64; 2]| (at[0] - eye[0]).hypot(at[1] - eye[1]) < STEP;
        if !goes_on && self.settled.is_some_and(stays) {
            return false;
        }
        let mut busy = 0;
        // What is missing, by how much of the way to where the kind ends lies between.
        let mut missing: Vec<(f64, usize, Cell)> = Vec::new();
        for (n, kind) in self.kinds.iter_mut().enumerate() {
            let reach = f64::from(kind.plant.reach);
            let mut patches = std::mem::take(&mut kind.patches);
            patches.retain(|cell, _| kind.away(*cell, eye) < reach + kind.side);
            for patch in patches.values_mut() {
                let Some(task) = patch.coming.take() else {
                    continue;
                };
                match task.poll() {
                    None => {
                        patch.coming = Some(task);
                        busy += 1;
                    }
                    Some(done) => {
                        goes_on = true;
                        patch.shown = Some(take(done, kind, notes));
                    }
                }
            }
            kind.patches = patches;
            if kind.bounds().is_none() {
                continue;
            }
            let cells = eye.map(|eye| {
                let (low, high) = ((eye - reach).max(-half), (eye + reach).min(half));
                (low / kind.side).floor() as i32..(high / kind.side).ceil() as i32
            });
            for j in cells[1].clone() {
                for i in cells[0].clone() {
                    let away = kind.away([i, j], eye);
                    let known = kind.patches.get(&[i, j]);
                    let done = known.is_some_and(|patch| !patch.stale || patch.coming.is_some());
                    if away < reach && !done {
                        missing.push((away / reach, n, [i, j]));
                    }
                }
            }
        }
        missing.sort_by(|a, b| a.0.total_cmp(&b.0));
        let most = if begins {
            usize::MAX
        } else {
            self.crew.size() * 3
        };
        goes_on |= busy > 0 || !missing.is_empty();
        for (_, n, cell) in missing.into_iter().take(most.saturating_sub(busy)) {
            let kind = &mut self.kinds[n];
            let Some(bounds) = kind.bounds() else {
                continue;
            };
            let (plant, soil, area) = (kind.plant.clone(), soil.clone(), kind.area(cell));
            let task = self.crew.run(move || crop(&plant, &soil, &area, bounds));
            let patch = kind.patches.entry(cell).or_default();
            (patch.coming, patch.stale) = (Some(task), false);
        }
        if begins {
            for kind in &mut self.kinds {
                let mut patches = std::mem::take(&mut kind.patches);
                for patch in patches.values_mut() {
                    if let Some(task) = patch.coming.take() {
                        patch.shown = Some(take(task.wait(), kind, notes));
                    }
                }
                kind.patches = patches;
            }
        }
        self.settled = (!goes_on).then_some(eye);
        goes_on
    }

    /// Everything that can be drawn by now.
    pub fn stands(&self) -> Vec<Stand<'_>> {
        let mut out = Vec::new();
        for kind in &self.kinds {
            let (Form::Landing(_, ready) | Form::Ready(ready)) = &kind.form else {
                continue;
            };
            out.extend(
                kind.patches
                    .values()
                    .filter_map(|patch| match &patch.shown {
                        Some(Crop::Stand(stand)) => Some(Stand {
                            patch: stand,
                            levels: &ready.levels,
                            flat: ready.flat,
                            reach: kind.plant.reach,
                            shadows: kind.plant.shadows,
                        }),
                        _ => None,
                    }),
            );
        }
        out
    }

    pub fn meadows(&self) -> Vec<&Meadow> {
        let patches = self.kinds.iter().flat_map(|kind| kind.patches.values());
        let meadows = patches.filter_map(|patch| match &patch.shown {
            Some(Crop::Meadow(meadow)) => Some(meadow),
            _ => None,
        });
        meadows.collect()
    }
}

/// A patch that has grown, or nothing where it could not.
fn take(done: Result<Result<Crop, String>, String>, kind: &Kind, notes: &mut Vec<String>) -> Crop {
    done.and_then(|done| done).unwrap_or_else(|error| {
        let note = format!("plant `{}`: {error}", kind.plant.name);
        if !notes.contains(&note) {
            notes.push(note);
        }
        Crop::Bare
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plant_from_far_away_is_what_its_file_says() {
        let text = |versions: &str| {
            format!(
                r#"{{ "asset": {{ "version": "2.0" }}, "scenes": [{{ "nodes": [0] }}],
                "nodes": [{{ "mesh": 0 {versions} }}, {{ "mesh": 1 }}, {{ "mesh": 2 }}, {{ "mesh": 2 }}],
                "buffers": [{{ "uri": "all.bin", "byteLength": 48 }}],
                "bufferViews": [{{ "buffer": 0, "byteLength": 48 }}],
                "accessors": [
                    {{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }},
                    {{ "bufferView": 0, "byteOffset": 36, "componentType": 5121, "count": 9, "type": "SCALAR" }},
                    {{ "bufferView": 0, "byteOffset": 36, "componentType": 5121, "count": 6, "type": "SCALAR" }},
                    {{ "bufferView": 0, "byteOffset": 36, "componentType": 5121, "count": 3, "type": "SCALAR" }}],
                "meshes": [
                    {{ "primitives": [{{ "attributes": {{ "POSITION": 0 }}, "indices": 1 }}] }},
                    {{ "primitives": [{{ "attributes": {{ "POSITION": 0 }}, "indices": 2 }}] }},
                    {{ "primitives": [{{ "attributes": {{ "POSITION": 0 }}, "indices": 3 }}] }}] }}"#
            )
        };
        let read = |_: &str| {
            let places = [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
            let mut bytes: Vec<u8> = places.iter().flat_map(|v| v.to_le_bytes()).collect();
            bytes.extend([0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 0, 0]);
            Ok(bytes)
        };
        let triangles = |versions_of: &str| -> Vec<u32> {
            let text = text(versions_of);
            let document = scene::gltf::import_gltf_file(text.as_bytes(), read).unwrap();
            let whole = gpu::scene::Model::from_document(&document).unwrap();
            assert_eq!(whole.triangles(), 3);
            let all = versions(&document, &whole).unwrap();
            all.iter().map(gpu::scene::Model::triangles).collect()
        };
        let own = |ids: &str| {
            triangles(&format!(
                r#", "extensions": {{ "MSFT_lod": {{ "ids": {ids} }} }}"#
            ))
        };
        assert_eq!(own("[1]"), [2]);
        assert_eq!(own("[1, 2, 3]"), [2, 1, 1]);
        // So simple a plant needs none.
        assert!(triangles("").is_empty());
    }

    #[test]
    fn a_plant_stands_upright_on_its_ground_whichever_way_it_is_turned() {
        for (turn, up) in [
            (0.0, Vec3::new(0.0, 1.0, 0.0)),
            (0.3, Vec3::new(0.6, 0.8, 0.0)),
            (0.8, Vec3::new(0.0, 0.8, -0.6)),
        ] {
            let rows = place(&Grown {
                spot: [0, 0],
                at: Vec3::new(4.0, 5.0, 6.0),
                size: 2.0,
                turn,
                up,
                shade: 1.0,
                luck: 0.5,
            });
            let axis = |k: usize| Vec3::new(rows[0][k], rows[1][k], rows[2][k]);
            let gap = axis(1) - up * 2.0;
            assert!(gap.dot(gap) < 1e-9, "{rows:?}");
            assert_eq!(axis(3), Vec3::new(4.0, 5.0, 6.0));
            // Not mirrored, and as large along every axis.
            let volume = axis(0).cross(axis(1)).dot(axis(2));
            assert!((volume - 8.0).abs() < 1e-4, "{volume}");
        }
    }
}
