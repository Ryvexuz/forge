//! Pictures of levels, particle effects, decals and materials, drawn with the renderer of the game.

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asset_db::catalog::resolve_uri;
use decals::Spot;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{
    self, GroundPicture, LoadedDecal, LoadedEffect, LoadedMaterial, Model, Project, ShownDecal,
    ShownDress, ShownEffect, ShownLight, ShownModel, air, hung, lamps_of, materials_named,
    place_of, tuning_of,
};
use game_script::space::place;
use gpu::scene::PictureFile;
use live_link::LevelError;
use live_link::land::Land;
use live_link::level_document::{LevelDocument, ResolvedEntity, Sky, Sun, Terrain};
use live_link::water::Basin;
use materials::MaterialFile;
use preview_stage::{Floor, LOOK_STEP, extent, solids};
use vfx::{Air, Place, Running, Tuning};
use viewport_tools::{Camera, Lens, Up};

use crate::folder_of;
use crate::models::{Failed, Painter, small};
use crate::shrink::Small;

/// For looking for the best moment of an effect.
const PATIENCE: Duration = Duration::from_secs(1);
/// How much of the daylight falls on an effect. Fire shows best at dusk.
const DUSK: f32 = 0.2;
/// The effects of a level burn for so many steps before the picture.
const BURNING: u32 = 60;

/// How long shaders may take on a busy computer.
const SHADERS: Duration = Duration::from_secs(30);

type Pictures = BTreeMap<String, Arc<PictureFile>>;
type Files = BTreeMap<String, FileBytes>;

/// The effect at `path` in the project.
fn read_effect(root: &Path, path: &str, pictures: &mut Pictures) -> Result<LoadedEffect, String> {
    let bytes = fs::read(root.join(path)).map_err(|e| e.to_string())?;
    let loaded = LoadedEffect::new(bytes, |file| {
        let beside = resolve_uri(folder_of(path), file);
        beside.ok_or_else(|| format!("`{file}` points outside the project"))
    })?;
    for path in loaded.pictures.values() {
        // Without its picture a particle is a soft dot, as in the game.
        let _ = read_picture(root, path, pictures);
    }
    Ok(loaded)
}

fn read_picture(root: &Path, path: &str, pictures: &mut Pictures) -> Result<(), String> {
    if !pictures.contains_key(path) {
        let bytes = fs::read(root.join(path)).map_err(|e| format!("`{path}`: {e}"))?;
        let picture = PictureFile::unpacked(&bytes.into()).map_err(|e| format!("`{path}`: {e}"))?;
        pictures.insert(path.to_owned(), Arc::new(picture));
    }
    Ok(())
}

/// The decal at `path` in the project.
fn read_decal(root: &Path, path: &str, pictures: &mut Pictures) -> Result<LoadedDecal, String> {
    let bytes = fs::read(root.join(path)).map_err(|e| e.to_string())?;
    let loaded = LoadedDecal::new(bytes, |file| {
        let beside = resolve_uri(folder_of(path), file);
        beside.ok_or_else(|| format!("`{file}` points outside the project"))
    })?;
    for path in loaded.pictures.iter().flatten() {
        read_picture(root, path, pictures)?;
    }
    Ok(loaded)
}

/// The material at `path` in the project, with the nodes and values of what it is an instance of.
fn read_material(
    root: &Path,
    path: &str,
    pictures: &mut Pictures,
) -> Result<LoadedMaterial, String> {
    let read = |path: &str| {
        let text = fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
        let mut file = MaterialFile::from_json(&text)?;
        file.files_mut(&mut |_, file| {
            *file = resolve_uri(folder_of(path), file)
                .ok_or_else(|| format!("`{file}` points outside the project"))?;
            Ok(())
        })?;
        Ok(file)
    };
    let (def, _) = read(path)?.unfold(read)?;
    let loaded = LoadedMaterial::new(def, false, |path| Ok(path.to_owned()));
    let loaded = loaded.map_err(|fault| fault.to_string())?;
    for path in loaded.pictures.iter().flatten() {
        // Without its picture it is white there, as in the game.
        let _ = read_picture(root, path, pictures);
    }
    Ok(loaded)
}

/// Looks at a round space from the usual side.
fn look_at(middle: DVec3, radius: f64, size: [u32; 2]) -> Option<world::View> {
    let size = size.map(f64::from);
    let mut camera = Camera::new(Up::Y);
    camera.frame(middle, radius, size);
    let view = camera.view(size)?;
    let Lens::Perspective { fov_y } = view.lens() else {
        return None;
    };
    Some(world::View {
        eye: view.eye().into(),
        forward: view.forward().into(),
        up: view.up().into(),
        fov_y: fov_y as f32,
        near: (radius * 0.01).clamp(0.02, 1.0) as f32,
        far: 1e5,
        focus: None,
    })
}

const NO_CAMERA: &str = "there is nothing to look at";

impl Painter {
    pub(crate) fn effect(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let mut pictures = Pictures::new();
        let effect = read_effect(root, path, &mut pictures).map_err(Failed::File)?;
        let (place, still) = (Place::default(), Air::default());
        let begin = || Running::new(effect.effect.clone(), 0, place, Tuning::default(), &still);
        let extent = extent(begin(), place, &still, Some(&Floor), PATIENCE);
        // The same again, up to the moment with the most to see.
        let mut running = begin();
        for _ in 0..extent.best {
            running.step(LOOK_STEP, place, &still, Some(&Floor));
        }
        let effects = vec![ShownEffect {
            effect: &effect,
            running: &running,
            part: 1.0,
        }];
        let ground = Terrain {
            surface: "grass".to_owned(),
            ..Terrain::flat(5000.0)
        };
        let (day, sun) = (Sky::default(), Sun::default());
        let dim = |color: [f32; 3]| color.map(|v| v * DUSK);
        let sky = Sky {
            top: dim(day.top),
            horizon: dim(day.horizon),
            ambient: day.ambient * DUSK,
            ..day
        };
        let sun = Sun {
            intensity: sun.intensity * DUSK,
            ..sun
        };
        let side = edge as u32 * 2;
        let view = look_at(extent.middle, extent.radius, [side; 2]);
        let picture = world::Picture {
            view: view.ok_or_else(|| Failed::File(NO_CAMERA.to_owned()))?,
            lenses: Default::default(),
            sky,
            sun: Some(sun),
            fog: None,
            mist: None,
            look: Default::default(),
            wind: [0.0; 3],
            models: Vec::new(),
            far: Vec::new(),
            lights: lamps_of(&effects).collect(),
            effects,
            decals: Vec::new(),
            tracks: Vec::new(),
            waters: Vec::new(),
            finish: Default::default(),
            presses: Vec::new(),
        };
        let there = There {
            models: None,
            materials: None,
            pictures: &pictures,
            ground: Some(&ground),
            files: &Files::new(),
            sky: None,
        };
        self.scene(&there, &picture, [side; 2], edge)
    }

    /// One mark on the ground, by day.
    pub(crate) fn decal(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let mut pictures = Pictures::new();
        let mut decal = read_decal(root, path, &mut pictures).map_err(Failed::File)?;
        // The size that the file says, whatever the spread.
        decal.def.size_spread = 0.0;
        let def = &decal.def;
        let mark = def.mark(
            Spot {
                at: Vec3::ZERO,
                normal: Vec3::Y,
                turn: 0.0,
                size: 1.0,
            },
            0,
        );
        let decals = vec![ShownDecal {
            decal: &decal,
            place: Transform {
                translation: mark.at,
                rotation: mark.rotation,
                scale: def.sides(mark.size),
            },
            part: def.part(mark.picture),
            tint: [1.0; 4],
        }];
        let ground = Terrain {
            surface: "stone".to_owned(),
            ..Terrain::flat(5000.0)
        };
        let side = edge as u32 * 2;
        let radius = f64::from(def.size[0].hypot(def.size[1]) * 0.45);
        let view = look_at(DVec3::ZERO, radius, [side; 2]);
        let picture = world::Picture {
            view: view.ok_or_else(|| Failed::File(NO_CAMERA.to_owned()))?,
            lenses: Default::default(),
            sky: Sky::default(),
            sun: Some(Sun::default()),
            fog: None,
            mist: None,
            look: Default::default(),
            wind: [0.0; 3],
            models: Vec::new(),
            far: Vec::new(),
            lights: Vec::new(),
            effects: Vec::new(),
            decals,
            tracks: Vec::new(),
            waters: Vec::new(),
            finish: Default::default(),
            presses: Vec::new(),
        };
        let there = There {
            models: None,
            materials: None,
            pictures: &pictures,
            ground: Some(&ground),
            files: &Files::new(),
            sky: None,
        };
        self.scene(&there, &picture, [side; 2], edge)
    }

    /// A ball of it, by day.
    pub(crate) fn material(
        &mut self,
        root: &Path,
        path: &str,
        edge: usize,
    ) -> Result<Small, Failed> {
        const BALL: &str = "ball";
        let mut pictures = Pictures::new();
        let material = read_material(root, path, &mut pictures).map_err(Failed::File)?;
        let materials = BTreeMap::from([(path.to_owned(), Arc::new(material))]);
        let ball = Arc::new(solids::ball().map_err(Failed::File)?);
        let (middle, radius) =
            bounds(&ball.solid.triangles().vertices).unwrap_or((Vec3::ZERO, 1.0));
        let models = BTreeMap::from([(BALL.to_owned(), ball)]);
        let [x, y, z, _] = Transform::IDENTITY.to_mat4().to_rows();
        let mut shown = ShownModel::new(1, BALL, [x, y, z]);
        shown.dresses.push(ShownDress {
            part: None,
            material: path,
            values: Vec::new(),
        });
        let side = edge as u32 * 2;
        // The corners of the room around a ball are empty.
        let view = look_at(middle.into(), f64::from(radius) * 0.62, [side; 2]);
        let picture = world::Picture {
            view: view.ok_or_else(|| Failed::File(NO_CAMERA.to_owned()))?,
            lenses: Default::default(),
            sky: Sky::default(),
            sun: Some(Sun::default()),
            fog: None,
            mist: None,
            look: Default::default(),
            wind: [0.0; 3],
            models: vec![shown],
            far: Vec::new(),
            lights: Vec::new(),
            effects: Vec::new(),
            decals: Vec::new(),
            tracks: Vec::new(),
            waters: Vec::new(),
            finish: Default::default(),
            presses: Vec::new(),
        };
        let there = There {
            models: Some(&models),
            materials: Some(&materials),
            pictures: &pictures,
            ground: None,
            files: &Files::new(),
            sky: None,
        };
        self.scene(&there, &picture, [side; 2], edge)
    }

    /// A level as it begins. What cannot be read is left out, because a picture with a hole
    /// says more than none.
    pub(crate) fn level(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let shown = |e: LevelError| Failed::File(e.to_string());
        let file = root.join(path);
        let level = LevelDocument::load_from_path(&file).map_err(shown)?;
        let entities = level.resolve().map_err(shown)?;
        // The files of a level are named from the folder of its game.
        let root = Project::root_of(&file);
        let path_of = |name: &str| Some(level.assets.get(name)?.path.as_str());
        let places = places(&entities);

        let mut models: BTreeMap<String, Arc<Model>> = BTreeMap::new();
        let mut effects: BTreeMap<String, LoadedEffect> = BTreeMap::new();
        let mut decals: BTreeMap<String, LoadedDecal> = BTreeMap::new();
        let mut worn: BTreeMap<String, Arc<LoadedMaterial>> = BTreeMap::new();
        let mut pictures = Pictures::new();
        let grown = level.terrain.iter().flat_map(|ground| &ground.plants);
        for name in grown.filter_map(|plant| plant.model.as_ref()) {
            if !models.contains_key(name)
                && let Some(Ok(read)) = path_of(name).map(|path| read_model(root, path))
            {
                models.insert(name.clone(), Arc::new(read));
            }
        }
        let layers = level.terrain.iter().flat_map(|ground| &ground.layers);
        let plants = level.terrain.iter().flat_map(|terrain| &terrain.plants);
        let plants = plants.flat_map(|plant| plant.materials.values());
        let layers = layers.filter_map(|layer| layer.material.as_ref());
        for asset in layers.chain(plants) {
            if let Some(Ok(read)) =
                path_of(asset).map(|path| read_material(root, path, &mut pictures))
            {
                worn.insert(asset.clone(), Arc::new(read));
            }
        }
        for entity in &entities {
            let parts = &entity.components;
            if let Some(model) = &parts.model
                && !models.contains_key(&model.asset)
                && let Some(Ok(read)) = path_of(&model.asset).map(|path| read_model(root, path))
            {
                models.insert(model.asset.clone(), Arc::new(read));
            }
            let dresses = parts
                .model
                .iter()
                .flat_map(|model| model.materials.values());
            for asset in dresses {
                if !worn.contains_key(asset)
                    && let Some(Ok(read)) =
                        path_of(asset).map(|path| read_material(root, path, &mut pictures))
                {
                    worn.insert(asset.clone(), Arc::new(read));
                }
            }
            if let Some(effect) = &parts.effect
                && !effects.contains_key(&effect.asset)
                && let Some(Ok(read)) =
                    path_of(&effect.asset).map(|path| read_effect(root, path, &mut pictures))
            {
                effects.insert(effect.asset.clone(), read);
            }
            if let Some(decal) = &parts.decal
                && !decals.contains_key(&decal.asset)
                && let Some(Ok(read)) =
                    path_of(&decal.asset).map(|path| read_decal(root, path, &mut pictures))
            {
                decals.insert(decal.asset.clone(), read);
            }
        }

        let (mut shown, mut lights, mut marks) = (Vec::new(), Vec::new(), Vec::new());
        let mut waters = Vec::new();
        let mut burning: Vec<(&LoadedEffect, Running)> = Vec::new();
        let begin = Instant::now();
        for entity in &entities {
            let (parts, at) = (&entity.components, places[&entity.id]);
            if let Some(model) = &parts.model
                && let Some(file) = models.get(&model.asset)
            {
                let [x, y, z, _] = at.to_mat4().to_rows();
                let mut one = ShownModel::new(entity.id, &model.asset, [x, y, z]);
                for (part, material) in &model.materials {
                    let dress = |part| ShownDress {
                        part,
                        material: material.as_str(),
                        values: Vec::new(),
                    };
                    if part.is_empty() {
                        one.dresses.push(dress(None));
                    } else {
                        let parts = materials_named(file, part);
                        one.dresses.extend(parts.map(|part| dress(Some(part))));
                    }
                }
                shown.push(one);
            }
            if let Some(water) = &parts.water {
                let basin = Arc::new(Basin::new(water, parts.path.as_ref(), at));
                waters.push(world::ShownWater { basin, time: 0.0 });
            }
            if let Some(light) = &parts.light {
                lights.push(ShownLight {
                    entity: Some(entity.id),
                    kind: light.kind,
                    position: at.translation,
                    direction: at.rotation.rotate_vec(Vec3::Z * -1.0),
                    color: Vec3::from_array(light.color) * light.intensity,
                    size: light.size,
                    shadows: light.shadows,
                });
            }
            if let Some(decal) = &parts.decal
                && let Some(loaded) = decals.get(&decal.asset)
            {
                marks.push(hung(decal, loaded, at, [1.0; 3]));
            }
            if let Some(effect) = &parts.effect
                && let Some(loaded) = effects.get(&effect.asset)
                && begin.elapsed() < PATIENCE
            {
                let (place, around) = (place_of(at), air(&level.world));
                let (made, tuning) = (loaded.effect.clone(), tuning_of(effect));
                let mut running = Running::new(made, entity.id as u32, place, tuning, &around);
                for _ in 0..BURNING {
                    running.step(LOOK_STEP, place, &around, None);
                }
                burning.push((loaded, running));
            }
        }
        let effects: Vec<_> = (burning.iter())
            .map(|(effect, running)| ShownEffect {
                effect,
                running,
                part: 1.0,
            })
            .collect();
        lights.extend(lamps_of(&effects));

        let bounds: BTreeMap<&str, (Vec3, f32)> = (models.iter())
            .filter_map(|(name, model)| {
                Some((name.as_str(), bounds(&model.solid.triangles().vertices)?))
            })
            .collect();
        let round: Vec<(Vec3, f32)> = (entities.iter())
            .filter_map(|entity| {
                let model = entity.components.model.as_ref()?;
                let (middle, radius) = bounds.get(model.asset.as_str())?;
                let at = places[&entity.id];
                let scale = at.scale.abs();
                let scale = scale.x.max(scale.y).max(scale.z);
                Some((at.transform_point(*middle), radius * scale))
            })
            .chain(waters.iter().filter_map(|water| pool(&water.basin)))
            .collect();
        let size = [edge as u32 * 2, edge as u32 * 9 / 8];
        let view = view_of(&entities, &places, &round, size)
            .or_else(|| {
                let (middle, radius) = around(&round).unwrap_or((Vec3::ZERO, 10.0));
                look_at(middle.into(), f64::from(radius.max(0.1)), size)
            })
            .ok_or_else(|| Failed::File(NO_CAMERA.to_owned()))?;

        let read = |name: &str| {
            let (file, _) = FileBytes::open(&root.join(path_of(name)?), u64::MAX).ok()?;
            Some(file)
        };
        let mut ground = level.terrain.clone();
        if let Some(terrain) = &mut ground
            && let Some(file) = &terrain.file
        {
            let land = path_of(file).and_then(|path| Land::open(&root.join(path)).ok());
            terrain.land = land.filter(|land| land.layers() == terrain.layers.len());
        }
        let ground = ground.filter(|terrain| terrain.file.is_none() || terrain.land.is_some());
        let layers = ground.iter().flat_map(|terrain| &terrain.layers);
        let files: Files = layers
            .flat_map(|layer| [&layer.texture, &layer.normal])
            .flatten()
            .filter_map(|name| Some((name.clone(), read(name)?)))
            .collect();
        let sky = level.world.sky.texture.as_deref().and_then(read);
        let picture = world::Picture {
            view,
            lenses: Default::default(),
            sky: level.world.sky.clone(),
            sun: level.world.sun.clone(),
            fog: level.world.fog.as_ref(),
            mist: level.world.mist.clone(),
            look: level.world.look,
            wind: level.world.wind,
            models: shown,
            far: Vec::new(),
            lights,
            effects,
            decals: marks,
            tracks: Vec::new(),
            waters,
            finish: level.world.finish,
            presses: Vec::new(),
        };
        let there = There {
            models: Some(&models),
            materials: Some(&worn),
            pictures: &pictures,
            ground: ground.as_ref(),
            files: &files,
            sky: sky.as_ref(),
        };
        self.scene(&there, &picture, size, edge)
    }

    /// Draws a picture of the game's world, and lets go of everything it needed.
    fn scene(
        &mut self,
        there: &There<'_>,
        picture: &world::Picture<'_>,
        size: [u32; 2],
        edge: usize,
    ) -> Result<Small, Failed> {
        let (capture, show) = (&mut self.capture, &mut self.show);
        let renderer = capture.renderer_mut();
        // Those that the renderer refuses are left out of the picture.
        let models = there.models.into_iter().flatten();
        show.set_models(models.map(|(name, model)| (name.as_str(), model)), renderer);
        let puffs: BTreeSet<&str> = (picture.effects.iter())
            .flat_map(|shown| shown.effect.pictures.values().map(String::as_str))
            .collect();
        let pictures = there.pictures.iter();
        let pictures = pictures.map(|(name, picture)| (name.as_str(), picture));
        show.set_pictures(pictures.filter(|(name, _)| puffs.contains(name)), renderer);
        let decals = picture.decals.iter().map(|shown| shown.decal);
        show.set_decals(decals, |name| there.pictures.get(name), renderer);
        let worn = there.materials.into_iter().flatten();
        let worn = worn.map(|(name, material)| (name.as_str(), material));
        show.set_materials(worn, |name| there.pictures.get(name), renderer);
        let file = |name: &str| there.files.get(name);
        let material = |name: &str| {
            let picture = |name: &str| there.pictures.get(name).map(GroundPicture::Read);
            there.materials?.get(name)?.laid(picture)
        };
        let set = (show.set_ground(there.ground, file, material, renderer)).and_then(|()| {
            show.set_sky(there.sky, renderer)
                .or_else(|_| show.set_sky(None, renderer))
        });
        // Large ground comes a little at a time.
        let begin = Instant::now();
        while show.follow_ground(picture.view.eye, renderer) && begin.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_millis(1));
        }
        let drawn = match set {
            Ok(()) => {
                let begin = Instant::now();
                loop {
                    let drawn = show.frame(picture, 0.0, |frame| {
                        let drawn = capture.capture(frame, size[0], size[1]);
                        drawn.map_err(|e| e.to_string())
                    });
                    // Until its shaders are there a thing looks as it would without the material.
                    if drawn.is_err() || !show.wardrobe().waits(capture.renderer()) {
                        break drawn;
                    }
                    if begin.elapsed() > SHADERS {
                        break Err("its shaders take too long".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            Err(error) => Err(error),
        };
        let renderer = capture.renderer_mut();
        show.set_models(std::iter::empty(), renderer);
        show.set_pictures(std::iter::empty(), renderer);
        show.set_decals(std::iter::empty(), |_| None, renderer);
        show.set_materials(std::iter::empty(), |_| None, renderer);
        let freed = (show.set_ground(None, |_| None, |_| None, renderer))
            .and_then(|()| show.set_sky(None, renderer));
        show.take_notes();
        let drawn = drawn.and_then(|drawn| freed.map(|()| drawn));
        drawn
            .map(|drawn| small(&drawn, edge))
            .map_err(|error| self.failed(error))
    }
}

/// What a scene needs besides its [`world::Picture`].
struct There<'a> {
    models: Option<&'a BTreeMap<String, Arc<Model>>>,
    materials: Option<&'a BTreeMap<String, Arc<LoadedMaterial>>>,
    pictures: &'a Pictures,
    ground: Option<&'a Terrain>,
    /// The pictures of the ground, by the names of their assets.
    files: &'a Files,
    sky: Option<&'a FileBytes>,
}

fn read_model(root: &Path, path: &str) -> Result<Model, String> {
    let bytes = fs::read(root.join(path)).map_err(|e| e.to_string())?;
    Model::new(bytes, |uri| {
        let beside = resolve_uri(folder_of(path), uri).ok_or("it points outside the project")?;
        fs::read(root.join(beside)).map_err(|e| e.to_string())
    })
}

/// Where everything is in the world. `entities` are in ascending order of their ids, but a parent
/// can come after its children.
fn places(entities: &[ResolvedEntity]) -> BTreeMap<u64, Transform> {
    let by_id: BTreeMap<u64, &ResolvedEntity> = entities.iter().map(|it| (it.id, it)).collect();
    let mut out: BTreeMap<u64, Transform> = BTreeMap::new();
    for entity in entities {
        // Up to one that is known, and back down. A checked level has no loops.
        let mut way = Vec::new();
        let mut next = Some(entity.id);
        while let Some(it) = next.and_then(|id| by_id.get(&id))
            && !out.contains_key(&it.id)
        {
            way.push(*it);
            next = it.parent;
        }
        for it in way.into_iter().rev() {
            let above = it.parent.and_then(|parent| out.get(&parent)).copied();
            let at = above.map_or(it.transform, |above| place(above, it.transform));
            out.insert(it.id, at);
        }
    }
    out
}

/// The middle of a box around the points, and how far it reaches from there.
fn bounds(points: &[Vec3]) -> Option<(Vec3, f32)> {
    let first = *points.first()?;
    let (low, high) = (points.iter()).fold((first, first), |(low, high), &at| {
        (low.min(at), high.max(at))
    });
    let middle = (low + high) * 0.5;
    Some((middle, (high - middle).length()))
}

/// Where a lake or river is, and how large. The sea is everywhere.
fn pool(basin: &Basin) -> Option<(Vec3, f32)> {
    let [low, high] = basin.bounds();
    let middle = DVec3::new(
        (low[0] + high[0]) * 0.5,
        basin.highest(),
        (low[1] + high[1]) * 0.5,
    );
    let radius = 0.5 * (high[0] - low[0]).hypot(high[1] - low[1]);
    radius.is_finite().then(|| (middle.into(), radius as f32))
}

fn around(round: &[(Vec3, f32)]) -> Option<(Vec3, f32)> {
    let ends = |&(middle, radius): &(Vec3, f32)| {
        let reach = Vec3::new(radius, radius, radius);
        [middle - reach, middle + reach]
    };
    let points: Vec<Vec3> = round.iter().flat_map(ends).collect();
    // The corners of the box are farther away than anything in it.
    bounds(&points).map(|(middle, radius)| (middle, radius / 3_f32.sqrt()))
}

/// Through the camera that the level begins with, if it sees any model or water from there. Often a script
/// moves it to its place first.
fn view_of(
    entities: &[ResolvedEntity],
    places: &BTreeMap<u64, Transform>,
    round: &[(Vec3, f32)],
    size: [u32; 2],
) -> Option<world::View> {
    let mut cameras = entities.iter().filter_map(|entity| {
        let camera = entity.components.camera.as_ref()?;
        Some((camera, places[&entity.id]))
    });
    let first = cameras.next()?;
    let (camera, at) = match first.0.active {
        true => first,
        false => cameras.find(|(camera, _)| camera.active).unwrap_or(first),
    };
    let view = world::View {
        eye: at.translation,
        forward: at.rotation.rotate_vec(Vec3::Z * -1.0),
        up: at.rotation.rotate_vec(Vec3::Y),
        fov_y: camera.fov.to_radians(),
        near: camera.near,
        far: camera.far,
        focus: None,
    };
    let aspect = size[0] as f32 / size[1] as f32;
    let sees = |(middle, radius): &(Vec3, f32)| {
        // Not from the inside, and not a speck.
        let away = (*middle - view.eye).length();
        let shows = away > *radius && away < radius * 100.0;
        let at = view.project(*middle, aspect).filter(|_| shows);
        at.is_some_and(|at| at.iter().all(|share| (0.05..0.95).contains(share)))
    };
    round.iter().any(sees).then_some(view)
}
