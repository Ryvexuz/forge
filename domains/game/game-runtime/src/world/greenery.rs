//! Shows what grows on the ground of a level: patches of it that come and go around the eye.
//!
//! [`super::plants`] says where everything stands. This works it out beside the game, for squares of
//! the ground in reach of the eye, and makes simpler versions of each model for the distance.

use std::collections::{BTreeMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::Arc;

use foundation::vec::Vec3;
use gpu::scene::{
    Blade, Cloth, Dress, GraphId, LoadedModel, Meadow, ModelId, SceneRenderer, Stand, StandCopy,
    StandLevel, StandPatch,
};
use live_link::level_document::{Plant, Terrain};
use materials::Blend;

use super::crew::{Crew, Task};
use super::look::materials_named;
use super::materials::LoadedMaterial;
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
/// So many simpler versions at most. Each has two thirds of the leaves' surface of the one before.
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
    /// With what its flat picture wears.
    Coming(Task<Result<(Simpler, Vec<Cloth>), String>>),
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
    /// What `flat` wears, or what the one that comes in its place does.
    worn: Vec<Cloth>,
    other: Option<Flat>,
}

/// Another flat picture for a plant that wears something else now.
enum Flat {
    Coming(Task<Result<LoadedModel, String>>),
    Landing(Box<LoadedModel>),
}

/// Finds a model of the level, and what the renderer calls it.
pub type ModelOf<'a> = &'a dyn Fn(&str) -> Option<(&'a Arc<Model>, Option<ModelId>)>;
/// Finds a material by the name that a plant has for it.
pub type ClothOf<'a> = &'a dyn Fn(&str) -> Option<(GraphId, Cloth)>;

impl Ready {
    /// Says how large copies are that each version is drawn for, of a model with so many triangles.
    fn share_out(&mut self, triangles: u32) {
        let last = self.levels.len() - 1;
        for (i, level) in self.levels.iter_mut().enumerate() {
            let along = i as f32 / last.max(1) as f32;
            let from = if last == 0 {
                LIGHTER
            } else {
                FULL * (LIGHTER / FULL).powf(along)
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
    /// What it wears, for the renderer.
    dresses: Vec<Dress<'static>>,
    /// It has been said that a material cannot be on it.
    told: bool,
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
}

/// The number of pixels from which on a model with so many triangles is worth it.
fn worth(pixels: f32, triangles: u32) -> f32 {
    // Something simple costs little, wherever it stands.
    pixels * (triangles as f32 / HEAVY).sqrt().clamp(0.2, 1.0)
}

/// Whether something would look the same in these.
fn alike(a: &[Cloth], b: &[Cloth]) -> bool {
    let same = |(a, b): (&Cloth, &Cloth)| {
        let pictures = a.pictures.iter().zip(&b.pictures);
        a.material == b.material
            && Arc::ptr_eq(&a.compiled, &b.compiled)
            && a.pictures.len() == b.pictures.len()
            && pictures.into_iter().all(|pair| match pair {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            })
    };
    a.len() == b.len() && a.iter().zip(b).all(same)
}

/// The numbers of the materials of a model that a plant wears something in place of, with the name of that.
/// `None` stands for all others.
fn worn<'a>(plant: &'a Plant, model: &'a Model) -> Vec<(Option<u32>, &'a String)> {
    let parts = plant.materials.iter().flat_map(|(part, material)| {
        let all = part.is_empty().then_some(None);
        let named = materials_named(model, part).filter(|_| !part.is_empty());
        all.into_iter()
            .chain(named.map(Some))
            .map(move |part| (part, material))
    });
    parts.collect()
}

/// The picture for the distance.
fn flat_of(whole: &gpu::scene::Model, worn: &[Cloth]) -> gpu::scene::Model {
    if worn.is_empty() {
        whole.impostor()
    } else {
        whole.dressed(worn).impostor()
    }
}

fn simplify(
    model: &Model,
    worn: &[Cloth],
    loader: &gpu::scene::ModelLoader,
) -> Result<Simpler, String> {
    let whole = gpu::scene::Model::from_document(&model.document)?;
    let load = |model: &gpu::scene::Model| loader.load(model).map_err(|e| e.to_string());
    let heavy = whole.triangles() as f32 > HEAVY;
    let first = heavy.then(|| whole.lighter()).flatten();
    let next = |model: &gpu::scene::Model| {
        let heavy = model.triangles() > STILL_HEAVY;
        heavy.then(|| model.lighter()).flatten()
    };
    let lighter = std::iter::successors(first, next).take(VERSIONS);
    Ok(Simpler {
        bounds: whole.bounds(),
        triangles: whole.triangles(),
        lighter: lighter
            .map(|model| load(&model))
            .collect::<Result<_, _>>()?,
        flat: load(&flat_of(&whole, worn))?,
    })
}

/// Makes the simpler forms of all models that grow in a level, so that `loader` keeps what it needs for
/// them from now on. What is wrong with one shows when somebody plays.
pub(super) fn prepare(level: &LoadedLevel, loader: &gpu::scene::ModelLoader) {
    let plants = level.document.terrain.iter().flat_map(|t| &t.plants);
    let looks = plants.filter_map(|plant| Some(((plant.model.as_ref()?, &plant.materials), plant)));
    let looks: BTreeMap<_, _> = looks.collect();
    for ((name, _), plant) in looks {
        let Some(model) = level.models.get(name) else {
            continue;
        };
        let worn = worn(plant, model).into_iter().filter_map(|(part, name)| {
            let material = level.materials.get(name)?;
            suits(material).then(|| Cloth {
                material: part,
                compiled: material.compiled.clone(),
                pictures: pictures_of(level, material),
            })
        });
        let _ = simplify(model, &worn.collect::<Vec<_>>(), loader);
    }
}

/// The pictures of a material, without those that cannot be read.
fn pictures_of(
    level: &LoadedLevel,
    material: &LoadedMaterial,
) -> Vec<Option<Arc<gpu::scene::PictureFile>>> {
    let files = material.pictures.iter();
    let read = |name: &Option<String>| {
        let file = level.textures.get(name.as_ref()?)?;
        Some(Arc::new(gpu::scene::PictureFile::open(file).ok()?))
    };
    files.map(read).collect()
}

/// Whether plants can wear it. The renderer draws nothing of them that lets see what is behind it.
fn suits(material: &LoadedMaterial) -> bool {
    material.compiled.blend != Blend::Blended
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
            dresses: Vec::new(),
            told: false,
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

    /// Follows the model that the renderer has. Returns whether something is still on its way.
    fn follow_model(
        &mut self,
        (model, cloth): (Option<(&Arc<Model>, Option<ModelId>)>, ClothOf<'_>),
        crew: &Crew,
        renderer: &mut SceneRenderer,
        budget: &mut u64,
        waits: bool,
        notes: &mut Vec<String>,
    ) -> Result<bool, String> {
        if matches!(self.form, Form::Blades) {
            return Ok(false);
        }
        let Some((model, Some(id))) = model else {
            // It comes later, or cannot be drawn, which others say.
            if self.model.take().is_some() {
                self.remove(renderer);
            }
            return Ok(false);
        };
        let worn = self.wear(model, cloth, notes);
        if !(self.model.as_ref()).is_some_and(|known| Arc::ptr_eq(known, model)) {
            self.remove(renderer);
            self.model = Some(model.clone());
            let (model, loader, worn) = (model.clone(), renderer.loader(), worn.clone());
            self.form = Form::Coming(crew.run(move || {
                let simpler = simplify(&model, &worn, &loader)?;
                Ok((simpler, worn))
            }));
        }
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
                let most = if waits { &mut all } else { &mut *budget };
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
        if let Form::Ready(ready) = &mut self.form
            && ready.change(model, worn, crew, renderer, budget)?
        {
            return Ok(true);
        }
        Ok(matches!(self.form, Form::Coming(_) | Form::Landing(..)))
    }

    /// Finds what it wears now.
    fn wear(&mut self, model: &Model, cloth: ClothOf<'_>, notes: &mut Vec<String>) -> Vec<Cloth> {
        self.dresses.clear();
        let mut out = Vec::new();
        for (part, name) in worn(&self.plant, model) {
            // An editor may still be reading it.
            let Some((graph, cloth)) = cloth(name) else {
                continue;
            };
            if cloth.compiled.blend == Blend::Blended {
                if !std::mem::replace(&mut self.told, true) {
                    notes.push(format!(
                        "plant `{}` keeps its own material, because `{name}` blends, which plants cannot",
                        self.plant.name
                    ));
                }
                continue;
            }
            self.dresses.push(Dress {
                material: part,
                graph,
                values: &[],
            });
            out.push(Cloth {
                material: part,
                ..cloth
            });
        }
        out
    }
}

impl Ready {
    /// Has the flat picture follow what the plant wears, one after another while somebody drags a number.
    /// Returns whether that goes on.
    fn change(
        &mut self,
        model: &Arc<Model>,
        worn: Vec<Cloth>,
        crew: &Crew,
        renderer: &mut SceneRenderer,
        budget: &mut u64,
    ) -> Result<bool, String> {
        if self.other.is_none() {
            if alike(&self.worn, &worn) {
                return Ok(false);
            }
            self.worn.clone_from(&worn);
            let (model, loader) = (model.clone(), renderer.loader());
            self.other = Some(Flat::Coming(crew.run(move || {
                let whole = gpu::scene::Model::from_document(&model.document)?;
                let flat = loader.load(&flat_of(&whole, &worn));
                flat.map_err(|e| e.to_string())
            })));
        }
        self.other = match self.other.take() {
            Some(Flat::Coming(task)) => Some(match task.poll() {
                None => Flat::Coming(task),
                Some(done) => Flat::Landing(Box::new(done??)),
            }),
            other => other,
        };
        if let Some(Flat::Landing(flat)) = &mut self.other
            && let Some(id) = (renderer.take_model(flat, budget)).map_err(|e| e.to_string())?
        {
            if let Some(old) = self.flat.replace(id) {
                renderer.remove_model(old);
            }
            self.other = None;
        }
        Ok(true)
    }
}

fn landing((simpler, worn): (Simpler, Vec<Cloth>), id: ModelId) -> Form {
    let mut ready = Ready {
        bounds: simpler.bounds,
        levels: vec![StandLevel {
            model: id,
            from: 0.0,
        }],
        flat: None,
        worn,
        other: None,
    };
    ready.share_out(simpler.triangles);
    Form::Landing(Box::new(simpler), ready)
}

impl Greenery {
    /// For a new renderer.
    pub fn forget(&mut self) {
        self.soil = None;
        self.kinds.clear();
    }

    /// Grows what this ground has from now on. What is there stays in the picture until something
    /// else has grown in its place.
    pub fn set(&mut self, terrain: Option<&Terrain>, renderer: &mut SceneRenderer) {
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
            // What it wears changes no place.
            let same = Plant {
                materials: plant.materials.clone(),
                ..(*kind.plant).clone()
            } == *plant;
            let new = Kind::new(plant.clone());
            if kind.side != new.side {
                // Its patches are others now.
                kind.patches.clear();
            }
            (kind.side, kind.plant, kind.told) = (new.side, new.plant, false);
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

    /// Goes on around `eye`, a little in each frame. Returns whether the next picture will be another
    /// one. An error is said once.
    pub fn follow(
        &mut self,
        eye: Vec3,
        (model, cloth): (ModelOf<'_>, ClothOf<'_>),
        renderer: &mut SceneRenderer,
        budget: &mut u64,
        notes: &mut Vec<String>,
    ) -> bool {
        let Some(soil) = &self.soil else {
            return false;
        };
        // The first picture has all of it.
        let begins = std::mem::take(&mut self.begins);
        let mut goes_on = false;
        for kind in &mut self.kinds {
            let known = kind.plant.model.as_ref().and_then(|name| model(name));
            let known = (known, cloth);
            let done = kind.follow_model(known, &self.crew, renderer, budget, begins, notes);
            goes_on |= done.unwrap_or_else(|error| {
                notes.push(format!("plant `{}`: {error}", kind.plant.name));
                kind.form = Form::Broken;
                false
            });
        }
        let half = soil.size() * 0.5;
        let eye = [f64::from(eye.x), f64::from(eye.z)];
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
                            dresses: &kind.dresses,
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
