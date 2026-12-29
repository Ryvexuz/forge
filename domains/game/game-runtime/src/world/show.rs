//! Hands a [`Picture`] to the renderer in `gpu::scene`.
//!
//! The renderer reads the models of a level itself. This keeps the ones that the next level uses
//! too, and says once for each level what is not in the picture; see [`Show::take_notes`].

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use decals::On;
use foundation::vec::Vec3;
use game_script::EntityId;
use gpu::scene::{
    Adapt, Camera, CloudLayer, Clouds, Cone, Detail, Dress, Environment, Frame, Grade, GraphId,
    GraphValue, LoadedModel, Lookup, ModelId, Paint, Placed, PointLight, Post, Quality,
    SceneRenderer, Surrounded, Tone,
};
use live_link::level_document::{Curve, LightKind, Moon, Sky, Terrain};
use picture_blocks::Store;

use super::crew::{Crew, Task};
use super::decals::LoadedDecal;
use super::floor::Floor;
use super::game::Game;
use super::greenery::Greenery;
use super::marks::Marks;
use super::materials::{GroundPicture, LaidMaterial, LoadedMaterial, Wardrobe};
use super::models::{Model, Rows, ShownPose};
use super::package::PACKED_PICTURES;
use super::picture::{Lens, Picture, ShownModel};
use super::pools::Pools;
use super::project::{LoadedLevel, Project};
use super::puffs::Puffs;

/// The renderer's daylight in terms of the format's default sun, which has intensity 3.
const SUN: f32 = 1.6;
/// The format's default sky strength, which the renderer calls 1.
const SKY: f32 = 0.3;
/// What the renderer's moon gives, in terms of the format's strength of it.
const MOON: f32 = 0.055;
/// How high the upper edge of the moon is before the sky gets light from it, in radians. From mountains
/// one sees below the horizon.
const MOONRISE: f32 = -0.05;
/// Images for which a model has to keep its place to count as standing still again.
const SETTLED: u8 = 60;
/// Bytes that the graphics card may copy per frame, in a world that is loaded in parts. That is a
/// fraction of a millisecond for the slowest cards and 240 MB per second.
const UPLOADS: u64 = 4 << 20;
/// The same for a window in which nobody plays: a level should be whole soon.
const BROUGHT: u64 = 32 << 20;
/// Metres per second that the renderer calls a wind of 1, and the most of that which it is told.
const BREEZE: f32 = 4.0;
const STORM: f32 = 3.0;
/// How much faster it blows where clouds are.
const ALOFT: f32 = 2.0;

/// What there is of a model to draw.
enum Look {
    /// It is made ready beside the game.
    Coming(Task<Result<LoadedModel, String>>),
    /// The graphics card has a part of it.
    Landing(Box<LoadedModel>),
    Ready(ModelId),
    /// The renderer cannot draw it.
    Missing,
}

impl Look {
    fn id(&self) -> Option<ModelId> {
        match self {
            Self::Ready(id) => Some(*id),
            _ => None,
        }
    }

    fn waits(&self) -> bool {
        matches!(self, Self::Coming(_) | Self::Landing(_))
    }

    /// Goes on with one that is on its way, as far as `budget` bytes allow.
    fn further(self, renderer: &mut SceneRenderer, budget: &mut u64) -> Result<Self, String> {
        let mut loaded = match self {
            Self::Coming(task) => match task.poll() {
                None => return Ok(Self::Coming(task)),
                Some(done) => Box::new(done??),
            },
            Self::Landing(loaded) => loaded,
            other => return Ok(other),
        };
        let taken = renderer.take_model(&mut loaded, budget);
        Ok(match taken.map_err(|e| e.to_string())? {
            Some(id) => Self::Ready(id),
            None => Self::Landing(loaded),
        })
    }
}

/// A material that is not as the level has it, with its pictures.
type Tried = (
    Arc<LoadedMaterial>,
    BTreeMap<String, Arc<gpu::scene::PictureFile>>,
);

/// A model of [`Show::keep_models`], as the renderer is told of it in each frame.
struct Kept {
    entity: EntityId,
    id: ModelId,
    place: Rows,
    pose: Option<ShownPose>,
    tint: [f32; 3],
    glow: [f32; 3],
    takes: u8,
    paints: Vec<Paint>,
    /// Those of [`Show::worn`].
    dresses: Range<usize>,
    chance: u32,
    /// Pictures since it moved, as in [`Show::stood`].
    images: u8,
}

/// What one of them wears: on which material, what, and with which values.
type Worn = (Option<u32>, GraphId, Vec<GraphValue>);

#[derive(Clone, Copy)]
struct Stood {
    entity: EntityId,
    place: Rows,
    images: u8,
}

/// What the renderer has of a level, and room for what changes in every frame.
#[derive(Default)]
pub struct Show {
    level: Option<Rc<LoadedLevel>>,
    models: BTreeMap<String, (Arc<Model>, Look)>,
    /// Makes models ready for [`Self::bring_models`].
    crew: Crew,
    floor: Floor,
    greenery: Greenery,
    /// Where the last picture was seen from.
    eye: Option<Vec3>,
    /// What the last picture was seen through.
    lens: Option<Lens>,
    /// Whether a picture surrounds the level.
    surrounded: bool,
    /// Where each entity was last drawn, and for how many images it has been there. In ascending
    /// order, each once.
    stood: Vec<Stood>,
    /// In ascending order.
    kept: Vec<Kept>,
    worn: Vec<Worn>,
    lights: Vec<PointLight>,
    puffs: Puffs,
    marks: Marks,
    wardrobe: Wardrobe,
    /// Materials that somebody edits while the game goes on, by asset name.
    tried: BTreeMap<String, Tried>,
    pools: Pools,
    /// The project whose compressed pictures the renderer uses.
    root: Option<PathBuf>,
    notes: Vec<String>,
    /// It has been said that light does not bounce off all of this level.
    told: bool,
}

impl Show {
    /// Uploads the level the game is in, if it is not there yet, and sets the quality that the
    /// player has chosen.
    pub fn sync(&mut self, game: &Game, renderer: &mut SceneRenderer) -> Result<(), String> {
        profiler::zone!("models and pictures");
        renderer.set_quality(game.quality());
        renderer.fit_pictures(true);
        self.compress_pictures(&game.project.root, renderer);
        for (name, fault) in self.wardrobe.faults(renderer) {
            self.notes.push(format!("material `{name}`: {fault}"));
        }
        let level = &game.world().level;
        let known = self.level.take();
        let world = game.world();
        if level.document.world.parts.is_some() && world.stream.is_smooth() {
            let models = world.assets.models().chain(world.far.models());
            self.follow_models(models, &world.crew, UPLOADS, renderer);
        } else {
            let failed = self.set_models(world.assets.models(), renderer);
            if let Some((name, error)) = failed.first() {
                // So that another try fails with the same words.
                self.forget_models(renderer);
                return Err(format!("model `{name}`: {error}"));
            }
        }
        if known.is_some_and(|known| Rc::ptr_eq(&known, level)) {
            if let Some(cleared) = world.planted.cleared() {
                self.greenery.clear(cleared, &mut self.notes);
            }
            self.follow_ground(self.eye.unwrap_or_default(), renderer);
            self.level = Some(level.clone());
            return Ok(());
        }
        self.told = false;
        self.lay_ground(level, renderer)?;
        if let Some(cleared) = world.planted.cleared() {
            self.greenery.clear(cleared, &mut self.notes);
        }
        self.follow_ground(game.view().eye, renderer);
        self.lay_sky(level, renderer)?;
        self.sync_pictures(level, renderer);
        self.level = Some(level.clone());
        Ok(())
    }

    /// Gives the renderer all pictures of a level but those of its models.
    fn lay_out(&mut self, level: &LoadedLevel, renderer: &mut SceneRenderer) -> Result<(), String> {
        self.lay_ground(level, renderer)?;
        self.lay_sky(level, renderer)?;
        self.sync_pictures(level, renderer);
        Ok(())
    }

    fn lay_ground(
        &mut self,
        level: &LoadedLevel,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        let mut terrain = level.document.terrain.clone();
        if let Some(terrain) = &mut terrain {
            terrain.land.clone_from(&level.land);
        }
        let file = |name: &str| level.textures.get(name);
        let material = |name: &str| {
            let material = level.materials.get(name)?;
            material.laid(|name| file(name).map(GroundPicture::File))
        };
        self.set_ground(terrain.as_ref(), file, material, renderer)
    }

    fn lay_sky(&mut self, level: &LoadedLevel, renderer: &mut SceneRenderer) -> Result<(), String> {
        let sky = match &level.document.world.sky.texture {
            Some(name) => {
                let bytes = level.textures.get(name);
                Some(bytes.ok_or_else(|| format!("sky `{name}`: it is not loaded"))?)
            }
            None => None,
        };
        self.set_sky(sky, renderer)
            .map_err(|e| format!("the sky: {e}"))?;
        let table = match &level.document.world.color_table {
            Some(name) => {
                let bytes = level.textures.get(name);
                Some(bytes.ok_or_else(|| format!("color table `{name}`: it is not loaded"))?)
            }
            None => None,
        };
        self.set_colors(table, renderer)
            .map_err(|e| format!("the color table: {e}"))
    }

    /// Has the renderer compress the pictures that come from now on, and keeps them for the next
    /// start: in a folder of the project at `root`, or if nobody may write there in the one for
    /// this user. [`Self::sync`] does this for a game.
    pub fn compress_pictures(&mut self, root: &Path, renderer: &mut SceneRenderer) {
        if self.root.as_deref() != Some(root) {
            let store = store_of(root);
            renderer.compress_pictures(Some(Arc::new(store)));
            self.root = Some(root.to_path_buf());
        }
    }

    /// Shows a material of the level like this from now on, and with `None` as the level has it.
    /// `pictures` are by the names in [`LoadedMaterial::pictures`]. Somebody who drags a number may
    /// call this in every frame.
    pub fn try_on(&mut self, name: &str, material: Option<Tried>, renderer: &mut SceneRenderer) {
        let Some(tried) = material else {
            if self.tried.remove(name).is_some() {
                self.level = None;
            }
            return;
        };
        // Before the first picture of a level there is nothing to change.
        if self.level.is_some() {
            let picture = |name: &str| tried.1.get(name);
            let failed = self.wardrobe.put(name, &tried.0, picture, renderer);
            for (name, error) in failed {
                self.notes.push(format!("texture `{name}`: {error}"));
            }
        }
        self.tried.insert(name.to_owned(), tried);
    }

    /// The names of materials that are shown another way than the level has them.
    pub fn tried(&self) -> impl Iterator<Item = &str> {
        self.tried.keys().map(String::as_str)
    }

    /// The pictures of the level's particles, of which those without one are soft dots, and of its
    /// decals and materials, and these materials.
    fn sync_pictures(&mut self, level: &LoadedLevel, renderer: &mut SceneRenderer) {
        let effects = level.effects.values();
        let puffs: BTreeSet<&String> = effects.flat_map(|e| e.pictures.values()).collect();
        let decals = level.decals.values().map(|decal| &**decal);
        let marks = decals.clone().flat_map(|d| d.pictures.iter().flatten());
        let tried = &self.tried;
        let materials = level.materials.iter().map(|(name, material)| {
            let tried = tried.get(name);
            (name.as_str(), tried.map_or(material, |(tried, _)| tried))
        });
        let worn = materials
            .clone()
            .flat_map(|(_, m)| m.pictures.iter().flatten());
        let names: BTreeSet<&String> = puffs.iter().copied().chain(marks).chain(worn).collect();
        let names: Vec<_> = names.into_iter().collect();
        let read = threads::each(names.len(), |at| {
            let mut given = tried.values();
            if let Some(given) = given.find_map(|(_, pictures)| pictures.get(names[at])) {
                return Ok(given.clone());
            }
            let file = level.textures.get(names[at]);
            let file = file.ok_or_else(|| "it is not loaded".to_owned())?;
            let file = gpu::scene::PictureFile::open(file).map(Arc::new);
            file.map_err(|error| format!("the picture {error}"))
        });
        let mut pictures = BTreeMap::new();
        for (name, read) in names.into_iter().zip(read) {
            match read {
                Ok(picture) => {
                    pictures.insert(name.as_str(), picture);
                }
                Err(error) => self.notes.push(format!("texture `{name}`: {error}")),
            }
        }
        let known = pictures.iter().map(|(name, picture)| (*name, picture));
        let known = known.filter(|(name, _)| puffs.iter().any(|puff| puff == name));
        let mut failed = self.puffs.set_pictures(known, renderer);
        let picture = |name: &str| pictures.get(name);
        failed.extend(self.marks.set_pictures(decals, picture, renderer));
        failed.extend(self.wardrobe.set(materials, picture, renderer));
        for (name, error) in failed {
            self.notes.push(format!("texture `{name}`: {error}"));
        }
    }

    /// Uploads the pictures of particles that the renderer does not have yet and frees those not
    /// used any more. Returns the ones that it refused. For editors, like [`Self::set_models`].
    pub fn set_pictures<'a>(
        &mut self,
        pictures: impl Iterator<Item = (&'a str, &'a Arc<gpu::scene::PictureFile>)>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        self.level = None;
        self.puffs.set_pictures(pictures, renderer)
    }

    /// The same for the pictures of `decals`. `picture` finds them by the names in
    /// [`LoadedDecal::pictures`]. A decal shows once all of its pictures are there.
    pub fn set_decals<'a>(
        &mut self,
        decals: impl Iterator<Item = &'a LoadedDecal>,
        picture: impl Fn(&str) -> Option<&'a Arc<gpu::scene::PictureFile>>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        self.level = None;
        self.marks.set_pictures(decals, picture, renderer)
    }

    /// The same for `materials`, by their names in [`ShownDress::material`](super::ShownDress).
    /// Things look as they did until the shaders of a material are there.
    pub fn set_materials<'a>(
        &mut self,
        materials: impl Iterator<Item = (&'a str, &'a Arc<LoadedMaterial>)>,
        picture: impl Fn(&str) -> Option<&'a Arc<gpu::scene::PictureFile>>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        self.level = None;
        self.wardrobe.set(materials, picture, renderer)
    }

    /// The materials that the renderer has, to ask how far they have come.
    pub fn wardrobe(&mut self) -> &mut Wardrobe {
        &mut self.wardrobe
    }

    /// Uploads the models that the renderer does not have yet and frees those not used any more.
    /// Returns the new ones that cannot be drawn, which pictures leave out.
    ///
    /// Names have to come in order. This and the next two are for levels that change while they
    /// are shown, such as in an editor. A game has [`Self::sync`].
    pub fn set_models<'a>(
        &mut self,
        models: impl Iterator<Item = (&'a str, &'a Arc<Model>)> + Clone,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        self.level = None;
        // Those that are on their way are made ready here and now.
        self.models.retain(|_, (_, look)| !look.waits());
        let known = self.models.iter().map(|(name, (model, _))| (name, model));
        if models.clone().count() == known.len()
            && (models.clone().zip(known))
                .all(|((name, model), (known, has))| name == known && Arc::ptr_eq(model, has))
        {
            return Vec::new();
        }
        let mut old: Vec<_> = std::mem::take(&mut self.models).into_values().collect();
        let looks = models.clone().map(|(_, model)| {
            let kept = old.iter().position(|(has, _)| Arc::ptr_eq(has, model));
            kept.map(|at| old.swap_remove(at).1)
        });
        let looks: Vec<_> = looks.collect();
        let new = std::iter::zip(models.clone(), &looks);
        let new = new.filter_map(|((_, model), look)| look.is_none().then_some(model));
        let mut made = add_models(&new.collect::<Vec<_>>(), renderer).into_iter();
        let mut failed = Vec::new();
        for ((name, model), look) in models.zip(looks) {
            let look = look.unwrap_or_else(|| {
                let made = made.next().expect("there is one for each");
                made.map_or_else(
                    |error| {
                        failed.push((name.to_owned(), error));
                        Look::Missing
                    },
                    Look::Ready,
                )
            });
            self.models.insert(name.to_owned(), (model.clone(), look));
        }
        for id in old.into_iter().filter_map(|(_, look)| look.id()) {
            renderer.remove_model(id);
        }
        failed
    }

    /// The same as [`Self::set_models`] without waiting for it: a window with a large level would
    /// stand still for seconds. Call it again until [`Self::waits_for_models`] is `false`. What
    /// cannot be drawn is in [`Self::take_notes`].
    pub fn bring_models<'a>(
        &mut self,
        models: impl Iterator<Item = (&'a str, &'a Arc<Model>)> + Clone,
        renderer: &mut SceneRenderer,
    ) {
        // One that shows and is another way now would be gone for a moment.
        let changed = models.clone().filter(|(name, model)| {
            let known = self.models.get(*name);
            known.is_some_and(|(has, look)| {
                matches!(look, Look::Ready(_)) && !Arc::ptr_eq(has, model)
            })
        });
        let changed: Vec<_> = changed.collect();
        let new: Vec<_> = changed.iter().map(|(_, model)| *model).collect();
        for ((name, model), made) in changed.into_iter().zip(add_models(&new, renderer)) {
            let new = made.map_or_else(
                |error| {
                    self.notes.push(format!("model `{name}`: {error}"));
                    Look::Missing
                },
                Look::Ready,
            );
            let old = self.models.insert(name.to_owned(), (model.clone(), new));
            if let Some(old) = old.and_then(|(_, look)| look.id()) {
                renderer.remove_model(old);
            }
        }
        let crew = std::mem::take(&mut self.crew);
        self.follow_models(models, &crew, BROUGHT, renderer);
        self.crew = crew;
    }

    /// Whether models are on their way to the graphics card.
    pub fn waits_for_models(&self) -> bool {
        self.models.values().any(|(_, look)| look.waits())
    }

    /// The same for a world that is loaded in parts, where models come and go all the time. They
    /// are made ready beside the game and copied to the graphics card a little in each frame.
    /// Pictures leave them out until then, and those for good that cannot be drawn.
    fn follow_models<'a>(
        &mut self,
        models: impl Iterator<Item = (&'a str, &'a Arc<Model>)>,
        crew: &Crew,
        mut budget: u64,
        renderer: &mut SceneRenderer,
    ) {
        self.level = None;
        let mut old = std::mem::take(&mut self.models);
        for (name, model) in models {
            let known = old.remove(name);
            let (known, other) = match known {
                Some((has, look)) if Arc::ptr_eq(&has, model) => (Some(look), None),
                other => (None, other),
            };
            if let Some(id) = other.and_then(|(_, look)| look.id()) {
                renderer.remove_model(id);
            }
            let look = known.unwrap_or_else(|| {
                let (model, loader) = (model.clone(), renderer.loader());
                Look::Coming(crew.run(move || {
                    let look = gpu::scene::Model::from_document(&model.document)?;
                    loader.load(&look).map_err(|e| e.to_string())
                }))
            });
            let look = look.further(renderer, &mut budget).unwrap_or_else(|error| {
                self.notes.push(format!("model `{name}`: {error}"));
                Look::Missing
            });
            self.models.insert(name.to_owned(), (model.clone(), look));
        }
        for id in old.into_values().filter_map(|(_, look)| look.id()) {
            renderer.remove_model(id);
        }
    }

    fn forget_models(&mut self, renderer: &mut SceneRenderer) {
        let models = std::mem::take(&mut self.models);
        for id in models.into_values().filter_map(|(_, look)| look.id()) {
            renderer.remove_model(id);
        }
    }

    /// Shows this ground from now on. Only what differs from the one before is uploaded, so this
    /// can be called for every stroke of a brush. `file` finds the bytes of a layer's picture by
    /// its asset name, and `material` what a layer wears. Large ground needs [`Self::follow_ground`] too.
    pub fn set_ground<'a>(
        &mut self,
        terrain: Option<&Terrain>,
        file: impl Fn(&str) -> Option<&'a FileBytes>,
        material: impl Fn(&str) -> Option<LaidMaterial<'a>>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        self.greenery.set(terrain, renderer);
        self.floor
            .set(terrain, file, material, renderer, &mut self.notes)
    }

    /// Plants of a level come once they are ready, as models do with [`Self::bring_models`]. Without
    /// this its first picture waits for all of them, and a window stands still for so long.
    pub const fn bring_plants_later(&mut self) {
        self.greenery.come_later();
    }

    /// Brings large ground and what grows on it to the graphics card where it is seen from `eye`,
    /// a little in each frame. The models of plants have to be there already or come later with
    /// [`Self::set_models`]. Returns whether that goes on, so that the next picture will be another one.
    /// [`Self::sync`] does this for a game.
    pub fn follow_ground(&mut self, eye: Vec3, renderer: &mut SceneRenderer) -> bool {
        let left_out = renderer.stats().left_out;
        if left_out > 0 && !self.told {
            self.told = true;
            self.notes.push(format!(
                "the graphics card has no room for {left_out} of the things around here in bounced light, so light \
                 goes through them: use simpler models or fewer triangles"
            ));
        }
        let models = &self.models;
        let model = |name: &str| models.get(name).map(|(model, look)| (model, look.id()));
        let mut budget = UPLOADS;
        let grows = (self.greenery).follow(eye, model, renderer, &mut budget, &mut self.notes);
        grows
            | match self.floor.follow(eye, renderer) {
                Ok((changed, goes_on)) => changed || goes_on,
                Err(error) => {
                    self.notes.push(format!("the ground: {error}"));
                    true
                }
            }
    }

    /// Surrounds the level with a picture, given as its file.
    pub fn set_sky(
        &mut self,
        file: Option<&FileBytes>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        self.surrounded = false;
        let set = renderer.set_panorama_file(file);
        set.map_err(|e| e.to_string())?;
        self.surrounded = file.is_some();
        Ok(())
    }

    /// Sets the table of [`Finish::table`], given as its file.
    ///
    /// [`Finish::table`]: live_link::level_document::Finish::table
    pub fn set_colors(
        &mut self,
        file: Option<&FileBytes>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        let table = file.map(|file| {
            let bytes = file.read().map_err(|e| e.to_string())?;
            let text = std::str::from_utf8(&bytes).map_err(|_| "it is not text".to_owned())?;
            Lookup::from_cube(text)
        });
        let set = renderer.set_lookup(table.transpose()?.as_ref());
        set.map_err(|e| e.to_string())
    }

    /// Starts over, for a new renderer.
    pub fn forget(&mut self) {
        self.level = None;
        self.models.clear();
        self.floor.forget();
        self.greenery.forget();
        self.surrounded = false;
        self.lens = None;
        self.root = None;
        self.stood.clear();
        self.kept.clear();
        self.puffs.forget();
        self.marks.forget();
        self.wardrobe.forget();
        self.told = false;
    }

    /// What is in the level but not in the picture.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    fn note_once(&mut self, note: &str) {
        if !self.notes.iter().any(|known| known == note) {
            self.notes.push(note.to_owned());
        }
    }

    /// Draws one image with `draw`. `seconds` moves the clouds.
    pub fn frame<R>(
        &mut self,
        picture: &Picture<'_>,
        seconds: f32,
        draw: impl FnOnce(&Frame<'_>) -> R,
    ) -> R {
        let before = std::mem::take(&mut self.stood);
        self.stood.reserve(picture.models.len());
        // Pictures of a game have their models in order, so the next one is almost always here.
        let mut next = 0;
        let mut stood_before = |entity: EntityId| {
            if before.get(next).is_none_or(|stood| stood.entity != entity) {
                next = before.partition_point(|stood| stood.entity < entity);
            }
            let stood = before.get(next).filter(|stood| stood.entity == entity);
            next += usize::from(stood.is_some());
            stood
        };
        let mut dresses = Vec::new();
        let mut worn = Vec::new();
        for shown in &picture.models {
            let from = dresses.len();
            dresses.extend(self.wardrobe.dresses(&shown.dresses));
            worn.push(from..dresses.len());
        }
        let models: Vec<Placed> = picture
            .models
            .iter()
            .zip(worn)
            .filter_map(|(shown, worn)| {
                // An editor may still be reading it.
                let id = self.models.get(shown.model)?.1.id()?;
                let images = match stood_before(shown.entity) {
                    Some(stood) if stood.place == shown.place => stood.images.saturating_add(1),
                    Some(_) => 0,
                    None => SETTLED,
                };
                self.stood.push(Stood {
                    entity: shown.entity,
                    place: shown.place,
                    images,
                });
                let pose = shown.pose.as_ref();
                Some(Placed {
                    joints: pose.map_or(&[], |pose| &pose.joints),
                    weights: pose.map_or(&[], |pose| &pose.shapes),
                    still: images >= SETTLED && pose.is_none(),
                    tint: shown.tint,
                    glow: shown.glow,
                    takes: shown.takes,
                    paints: &shown.paints,
                    dresses: &dresses[worn],
                    key: key_of(shown.entity),
                    chance: chance_of(shown.entity, shown.model),
                    ..Placed::new(id, shown.place)
                })
            })
            .collect();
        if !self.stood.is_sorted_by(|a, b| a.entity < b.entity) {
            // Of an entity with several models the last one counts.
            self.stood.reverse();
            self.stood.sort_by_key(|stood| stood.entity);
            self.stood.dedup_by_key(|stood| stood.entity);
        }
        self.frame_of(picture, models, seconds, draw)
    }

    /// Takes the models of a picture for all frames of [`Self::frame_kept`] from now on, for an
    /// editor where the eye moves more often than the level changes. Do this again when any of them
    /// or their materials change, and when [`Self::waits_for_models`] or the wardrobe waited.
    pub fn keep_models(&mut self, models: &[ShownModel<'_>]) {
        let mut before = std::mem::take(&mut self.kept).into_iter().peekable();
        self.worn.clear();
        for shown in models {
            // An editor may still be reading it.
            let Some(id) = (self.models.get(shown.model)).and_then(|(_, look)| look.id()) else {
                continue;
            };
            let from = self.worn.len();
            let dresses = self.wardrobe.dresses(&shown.dresses);
            let worn = dresses.map(|dress| (dress.material, dress.graph, dress.values.to_vec()));
            self.worn.extend(worn);
            while before.next_if(|old| old.entity < shown.entity).is_some() {}
            let old = before.next_if(|old| old.entity == shown.entity);
            self.kept.push(Kept {
                entity: shown.entity,
                id,
                place: shown.place,
                pose: shown.pose.clone(),
                tint: shown.tint,
                glow: shown.glow,
                takes: shown.takes,
                paints: shown.paints.clone(),
                dresses: from..self.worn.len(),
                chance: chance_of(shown.entity, shown.model),
                images: match old {
                    Some(old) if old.place == shown.place => old.images,
                    Some(_) => 0,
                    None => SETTLED,
                },
            });
        }
    }

    /// Takes over where some of the models of [`Self::keep_models`] are now, in ascending order.
    pub fn move_kept(&mut self, places: &[(u64, Rows)]) {
        for (entity, place) in places {
            let at = self.kept.partition_point(|one| one.entity < *entity);
            let own = self.kept[at..].iter_mut();
            for one in own.take_while(|one| one.entity == *entity) {
                if one.place != *place {
                    one.place = *place;
                    one.images = 0;
                }
            }
        }
    }

    /// [`Self::frame`] with the models of [`Self::keep_models`]. Those of the picture do not count.
    pub fn frame_kept<R>(
        &mut self,
        picture: &Picture<'_>,
        seconds: f32,
        draw: impl FnOnce(&Frame<'_>) -> R,
    ) -> R {
        let mut kept = std::mem::take(&mut self.kept);
        let worn = std::mem::take(&mut self.worn);
        let dresses = worn.iter().map(|(material, graph, values)| Dress {
            material: *material,
            graph: *graph,
            values,
        });
        let dresses: Vec<Dress> = dresses.collect();
        let models = kept.iter().map(|one| {
            let pose = one.pose.as_ref();
            Placed {
                joints: pose.map_or(&[], |pose| &pose.joints),
                weights: pose.map_or(&[], |pose| &pose.shapes),
                still: one.images >= SETTLED && pose.is_none(),
                tint: one.tint,
                glow: one.glow,
                takes: one.takes,
                paints: &one.paints,
                dresses: &dresses[one.dresses.clone()],
                key: key_of(one.entity),
                chance: one.chance,
                ..Placed::new(one.id, one.place)
            }
        });
        let done = self.frame_of(picture, models.collect(), seconds, draw);
        for one in &mut kept {
            one.images = one.images.saturating_add(1);
        }
        self.kept = kept;
        self.worn = worn;
        done
    }

    /// One image with these models and those that stand far away.
    fn frame_of<R>(
        &mut self,
        picture: &Picture<'_>,
        mut models: Vec<Placed<'_>>,
        seconds: f32,
        draw: impl FnOnce(&Frame<'_>) -> R,
    ) -> R {
        models.extend(picture.far.iter().filter_map(|(name, place)| {
            let id = self.models.get(*name)?.1.id()?;
            Some(Placed {
                still: true,
                takes: On::WORLD,
                ..Placed::new(id, *place)
            })
        }));
        let mut environment = environment(picture);
        environment.sky.panorama = self.surrounded.then(Surrounded::default);
        let mut sun = picture.sun.is_some();
        self.lights.clear();
        for light in &picture.lights {
            let color = light.color.to_array();
            let lamp = |range, cone| PointLight {
                position: light.position.to_array(),
                color,
                range,
                radius: 0.5 * light.size,
                shadow: light.shadows,
                cone,
                ..PointLight::default()
            };
            match light.kind {
                LightKind::Point { range } => self.lights.push(lamp(range, None)),
                LightKind::Spot {
                    range,
                    inner,
                    outer,
                } => {
                    let cone = Cone {
                        direction: light.direction.to_array(),
                        inner: inner.to_radians(),
                        outer: outer.to_radians(),
                    };
                    self.lights.push(lamp(range, Some(cone)));
                }
                // One light can stand in for a missing sun.
                LightKind::Directional if !sun => {
                    sun = true;
                    environment.sun.direction = (light.direction * -1.0).to_array();
                    environment.sun.color = (light.color * SUN).to_array();
                }
                LightKind::Directional => {
                    let note = "only one directional light is drawn, the sun if the level has one";
                    self.note_once(note);
                }
            }
        }
        // It follows a sun that is a light of the level as well.
        environment.sky.moon = picture
            .sky
            .air
            .and_then(|air| moon(&air.moon, &environment.sun));
        let view = &picture.view;
        self.eye = Some(view.eye);
        let [_, now] = picture.lenses;
        let before = self.lens.replace(now);
        let cut = before.is_some_and(|before| !picture.lenses.contains(&before));
        let camera = Camera {
            eye: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
            fov_y: view.fov_y,
            near: view.near,
            parallel: None,
        };
        self.puffs.collect(&picture.effects, view);
        self.marks.collect(&picture.decals, &picture.tracks);
        self.pools.collect(&picture.waters, view.eye);
        draw(&Frame {
            time: seconds,
            particles: &self.puffs.clouds(),
            ribbons: &self.puffs.trails(),
            decals: &self.marks.decals,
            tracks: &self.marks.tracks(),
            waters: &self.pools.waters,
            models: &models,
            grounds: self.floor.ids(),
            stands: &self.greenery.stands(),
            meadows: &self.greenery.meadows(),
            presses: &picture.presses,
            lights: &self.lights,
            cut,
            ..Frame::new(camera, environment)
        })
    }
}

/// Names an entity for the renderer, to which zero is something that never moves. All that is drawn of
/// one, such as the pieces it broke into, is one model.
/// What tells a thing from others that are like it, for everybody who plays and in every game that goes on.
/// The pieces of one road or fence are like each other.
fn chance_of(entity: EntityId, model: &str) -> u32 {
    let from = match super::laid::whole_of(model) {
        Some(whole) => (whole.bytes()).fold(7, |sum: u64, byte| {
            sum.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte)
        }),
        None => entity,
    };
    let mixed = (from ^ (from >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((mixed >> 32) as u32).max(1)
}

const fn key_of(entity: EntityId) -> u64 {
    entity.wrapping_add(1)
}

/// The same for a game, which may have brought some along.
pub(super) fn store_of(root: &Path) -> Store {
    pictures_of(root).with_given(root.join(PACKED_PICTURES))
}

/// The compressed pictures of the project at `root`, which are made when somebody asks for them.
fn pictures_of(root: &Path) -> Store {
    Store::new(picture_folders(root, |key| std::env::var_os(key)))
}

/// Has every picture of a project compressed that a game may show, and returns the files. This
/// takes long for those that nobody has seen yet. Fails without a graphics card that reads them.
pub(super) fn compress_all(project: &Project) -> Result<Vec<PathBuf>, String> {
    let ctx = gpu::shared_context().map_err(|e| e.to_string())?;
    let able = gpu::wgpu::Features::TEXTURE_COMPRESSION_BC;
    if !ctx.features.contains(able) {
        return Err("this graphics card does not read compressed pictures".to_owned());
    }
    let store = Arc::new(pictures_of(&project.root));
    let fresh = || -> Result<SceneRenderer, String> {
        let format = gpu::wgpu::TextureFormat::Rgba8UnormSrgb;
        let made = SceneRenderer::new(ctx.clone(), format, Detail::Full);
        let mut renderer = made.map_err(|e| e.to_string())?;
        renderer.set_quality(Quality {
            pictures: u32::MAX,
            ..Quality::HIGH
        });
        renderer.compress_pictures(Some(store.clone()));
        Ok(renderer)
    };
    // So much can wait at once, so a second round may find what was left out.
    let until_all_are_there = |mut ask: Box<dyn FnMut() -> Result<(), String> + '_>| {
        let mut before = usize::MAX;
        loop {
            ask()?;
            // What the card has made is written down once it is done with it.
            let done = ctx.device.poll(gpu::wgpu::PollType::wait_indefinitely());
            done.map_err(|e| format!("the graphics card: {e}"))?;
            store.finish();
            let (_, missing) = store.wanted();
            if missing == 0 || missing >= before {
                return Ok::<(), String>(());
            }
            before = missing;
        }
    };
    let mut models = fresh()?;
    for name in project.levels.keys() {
        for level in project.in_all_languages(name)? {
            for model in level.models.values() {
                until_all_are_there(Box::new(|| {
                    // The game says what is wrong with it when somebody plays.
                    for id in add_models(&[model], &mut models).into_iter().flatten() {
                        models.remove_model(id);
                    }
                    Ok(())
                }))?;
            }
            until_all_are_there(Box::new(|| {
                super::greenery::prepare(&level, &models.loader());
                Ok(())
            }))?;
            until_all_are_there(Box::new(|| Show::default().lay_out(&level, &mut fresh()?)))?;
        }
    }
    Ok(store.wanted().0)
}

/// Where programs of this user keep what they can make again, from the environment that `var` reads.
fn user_cache(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |key: &str| var(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let user = if cfg!(windows) {
        absolute("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        absolute("HOME").map(|home| home.join("Library/Caches"))
    } else {
        absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))
    };
    Some(user?.join("broadsword-games"))
}

/// Has the graphics card's compiled shaders kept for this user, so that later starts need not wait for
/// them. Call it before anything is drawn. Each kind of `program` has a folder of its own, because they
/// would forget what the others need.
pub fn keep_pipelines(program: &str) {
    if let Some(folder) = user_cache(|key| std::env::var_os(key)) {
        gpu::keep_pipelines_in(&folder.join("pipelines").join(program));
    }
}

/// Where the compressed pictures of a project may be, from the environment that `var` reads.
fn picture_folders(root: &Path, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let own = root.join(asset_db::catalog::FOLDER).join("pictures");
    let shared = user_cache(var).map(|user| user.join("pictures"));
    std::iter::once(own).chain(shared).collect()
}

/// Uploads several models at once.
fn add_models(
    models: &[&Arc<Model>],
    renderer: &mut SceneRenderer,
) -> Vec<Result<ModelId, String>> {
    let loader = renderer.loader();
    let made = threads::each(models.len(), |at| {
        let look = gpu::scene::Model::from_document(&models[at].document)?;
        loader.load_now(&look).map_err(|e| e.to_string())
    });
    let taken = made.into_iter().map(|made| {
        let id = renderer.take_model(&mut made?, &mut 0);
        let id = id.map_err(|e| e.to_string())?;
        id.ok_or_else(|| "the graphics card did not get all of it".to_owned())
    });
    taken.collect()
}

/// The moon beside this sun, while there is something of it to see.
fn moon(moon: &Moon, sun: &gpu::scene::Sun) -> Option<gpu::scene::Moon> {
    let shines = sun.color.iter().any(|c| *c > 0.0);
    // Its face is lit by the sun.
    if moon.light <= 0.0 || !(shines || moon.full) {
        return None;
    }
    let to_sun = Vec3::from_array(sun.direction);
    let way = match moon.from {
        Some(from) => Vec3::from_array(from).normalize(),
        None => Moon::toward(moon.day, to_sun),
    };
    let size = 0.5 * moon.size.to_radians();
    // By day a full one is on the other side of the world, and a sky without a moon costs less.
    (way.y.clamp(-1.0, 1.0).asin() + size > MOONRISE).then(|| gpu::scene::Moon {
        direction: way.to_array(),
        color: moon.color.map(|c| c * moon.light * MOON),
        size,
        full: moon.full,
        ..gpu::scene::Moon::default()
    })
}

fn environment(picture: &Picture<'_>) -> Environment {
    let Sky {
        top,
        horizon,
        ambient,
        bounce,
        mirrors,
        air,
        ..
    } = picture.sky;
    let mut out = Environment::default();
    let [x, _, z] = picture.wind;
    let speed = x.hypot(z);
    if speed > 0.0 {
        // The renderer counts a fresh breeze as 1.
        let strength = (speed / BREEZE).min(STORM);
        out.wind = [x, z].map(|v| v / speed * strength);
    }
    match &picture.sun {
        Some(sun) => {
            out.sun.direction = sun.direction.map(|v| -v);
            out.sun.color = sun.color.map(|v| v * sun.intensity * SUN);
        }
        None => {
            out.sun.color = [0.0; 3];
            out.sky.disc = 0.0;
            out.sky.glow_strength = 0.0;
        }
    }
    out.sky.zenith = top;
    out.sky.horizon = horizon;
    out.sky.haze = horizon;
    out.sky.ambient = ambient / SKY;
    out.bounce = bounce;
    out.mirrors = mirrors;
    out.sky.clouds = out.sky.clouds.map(|clouds| Clouds {
        cover: air.map_or(0.25, |air| air.clouds),
        layer: air.map(|air| CloudLayer {
            from: air.clouds_from,
            high: air.clouds_high,
            // It blows harder up there.
            drift: [x, z].map(|v| v * ALOFT),
            ice: air.ice,
        }),
        ..clouds
    });
    out.sky.air = air.map(|air| gpu::scene::Air {
        density: air.density,
        dust: air.dust,
        height: air.above,
        land: air.land,
        stars: air.stars,
        ..gpu::scene::Air::default()
    });
    match picture.fog {
        Some(fog) => {
            // Distance fades into the band along the horizon, so that takes the colour.
            out.sky.haze = fog.color;
            out.fog.start = fog.start;
            out.fog.range = 1.0 / fog.density.max(1e-6);
            out.fog.limit = 1.0;
            out.fog.falloff = 0.0;
        }
        None => out.fog.limit = 0.0,
    }
    out.mist = picture.mist.as_ref().map(|mist| gpu::scene::Mist {
        density: mist.density,
        height: (mist.height > 0.0).then_some(mist.height),
        floor: mist.floor,
        color: mist.color,
        forward: mist.forward,
    });
    let finish = picture.finish;
    out.post = Post {
        exposure: finish.exposure * picture.look.exposure.exp2(),
        white: picture.look.white,
        saturation: finish.saturation,
        contrast: finish.contrast,
        bloom: finish.bloom,
        vignette: finish.vignette,
        focus: picture.view.focus,
        shutter: finish.shutter,
        grade: Grade {
            warmth: finish.warmth,
            tint: finish.tint,
            dark: finish.dark,
            middle: finish.middle,
            bright: finish.bright,
            lookup: finish.table,
        },
        grain: finish.grain,
        fringe: finish.fringe,
        tone: match picture.look.curve {
            Curve::Neutral => Tone::Neutral,
            Curve::Film => Tone::Film,
            Curve::Natural => Tone::Natural,
        },
        adapt: (picture.look.adapt > 0.0).then_some(Adapt {
            share: picture.look.adapt,
            stops: picture.look.stops,
            ..Adapt::default()
        }),
        even: picture.look.even,
        ..out.post
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn things_differ_and_pieces_of_one_road_do_not() {
        let all: std::collections::BTreeSet<u32> =
            (0..1000).map(|entity| chance_of(entity, "crate")).collect();
        assert_eq!(all.len(), 1000);
        assert!(!all.contains(&0));
        // Not by the model, which can change.
        assert_eq!(chance_of(4, "crate"), chance_of(4, "broken_crate"));
        let piece = |entity, n| chance_of(entity, &format!("(road 7 road {n})"));
        assert_eq!(piece(90, 0), piece(91, 13));
        assert_ne!(piece(90, 0), chance_of(90, "(road 8 road 0)"));
    }

    #[test]
    fn the_usual_picture_is_that_of_the_renderer() {
        let post = Environment::default().post;
        let usual = live_link::level_document::Finish::default();
        let same = [
            usual.exposure,
            usual.saturation,
            usual.contrast,
            usual.bloom,
            usual.vignette,
        ];
        let of = [
            post.exposure,
            post.saturation,
            post.contrast,
            post.bloom,
            post.vignette,
        ];
        assert_eq!(same, of);
    }
}
