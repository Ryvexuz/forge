//! Hands a [`Picture`] to the renderer in `gpu::scene`.
//!
//! The renderer reads the models of a level itself. This keeps the ones that the next level uses
//! too, and says once for each level what is not in the picture; see [`Show::take_notes`].

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_script::EntityId;
use gpu::scene::{
    Camera, Clouds, Cone, Environment, Frame, Instance, Material, Mesh, ModelId, Panorama, Placed,
    PointLight, Post, SceneRenderer, Surface, Surrounded, Vertex, World,
};
use live_link::level_document::{LightKind, Sky};

use super::crew::{Crew, Task};
use super::game::Game;
use super::ground::Ground;
use super::map::Area;
use super::models::{Model, Rows};
use super::picture::{Picture, ShownModel};
use super::project::LoadedLevel;
use super::puffs::Puffs;

/// The renderer's daylight in terms of the format's default sun, which has intensity 3.
const SUN: f32 = 1.6;
/// The format's default sky strength, which the renderer calls 1.
const SKY: f32 = 0.3;
/// Images for which a model has to keep its place to count as standing still again.
const SETTLED: u8 = 60;
/// Time per frame for handing models to the renderer, in a world that is loaded in parts.
const UPLOADS: Duration = Duration::from_millis(2);
/// Radius of a lamp in metres. The format does not have one.
const LAMP: f32 = 0.05;

/// What there is of a model to draw.
enum Look {
    /// Its pictures are being decoded beside the game.
    Coming(Task<Result<gpu::scene::Model, String>>),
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
}

/// What the renderer has of a level, and room for what changes in every frame.
#[derive(Default)]
pub struct Show {
    level: Option<Rc<LoadedLevel>>,
    models: BTreeMap<String, (Arc<Model>, Look)>,
    ground: Vec<Tile>,
    /// The tiles as they are drawn in this frame.
    tiles: Vec<Instance>,
    /// Whether a picture surrounds the level.
    surrounded: bool,
    /// Where each entity was last drawn, and for how many images it has been there.
    stood: BTreeMap<EntityId, (Rows, u8)>,
    lights: Vec<PointLight>,
    puffs: Puffs,
    notes: Vec<String>,
}

impl Show {
    /// Uploads the level the game is in, if it is not there yet.
    pub fn sync(&mut self, game: &Game, renderer: &mut SceneRenderer) -> Result<(), String> {
        let level = &game.world().level;
        let known = self.level.take();
        let world = game.world();
        if level.document.world.parts.is_some() && world.stream.is_smooth() {
            let models = world.assets.models().chain(world.far.models());
            self.follow_models(models, &world.crew, renderer);
        } else {
            let failed = self.set_models(world.assets.models(), renderer);
            if let Some((name, error)) = failed.first() {
                // So that another try fails with the same words.
                self.forget_models(renderer);
                return Err(format!("model `{name}`: {error}"));
            }
        }
        if known.is_some_and(|known| Rc::ptr_eq(&known, level)) {
            self.level = Some(level.clone());
            return Ok(());
        }
        self.set_ground(level.ground.as_ref(), renderer)?;
        let sky = match &level.document.world.sky.texture {
            Some(name) => {
                let bytes = level.textures.get(name);
                Some(bytes.ok_or_else(|| format!("sky `{name}`: it is not loaded"))?)
            }
            None => None,
        };
        self.set_sky(sky.map(|bytes| &**bytes), renderer)
            .map_err(|e| format!("the sky: {e}"))?;
        self.sync_pictures(level, renderer);
        self.level = Some(level.clone());
        Ok(())
    }

    /// The pictures of the level's particles. Those without one are soft dots.
    fn sync_pictures(&mut self, level: &LoadedLevel, renderer: &mut SceneRenderer) {
        let effects = level.effects.values();
        let names: BTreeSet<&String> = effects.flat_map(|e| e.pictures.values()).collect();
        let mut pictures = Vec::new();
        for name in names {
            let bytes = level.textures.get(name);
            let read = (bytes.ok_or_else(|| "it is not loaded".to_owned()))
                .and_then(|bytes| gpu::scene::Picture::from_file(bytes));
            match read {
                Ok(picture) => pictures.push((name.as_str(), Arc::new(picture))),
                Err(error) => self.notes.push(format!("texture `{name}`: {error}")),
            }
        }
        let known = pictures.iter().map(|(name, picture)| (*name, picture));
        for (name, error) in self.puffs.set_pictures(known, renderer) {
            self.notes.push(format!("texture `{name}`: {error}"));
        }
    }

    /// Uploads the pictures of particles that the renderer does not have yet and frees those not
    /// used any more. Returns the ones that it refused. For editors, like [`Self::set_models`].
    pub fn set_pictures<'a>(
        &mut self,
        pictures: impl Iterator<Item = (&'a str, &'a Arc<gpu::scene::Picture>)>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        self.level = None;
        self.puffs.set_pictures(pictures, renderer)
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
        let known = self.models.iter().map(|(name, (model, _))| (name, model));
        if models.clone().count() == known.len()
            && (models.clone().zip(known))
                .all(|((name, model), (known, has))| name == known && Arc::ptr_eq(model, has))
        {
            return Vec::new();
        }
        let mut old: Vec<_> = std::mem::take(&mut self.models).into_values().collect();
        let mut failed = Vec::new();
        for (name, model) in models {
            let kept = old.iter().position(|(has, _)| Arc::ptr_eq(has, model));
            let look = match kept.map(|at| old.swap_remove(at)) {
                Some((_, look)) => look,
                None => {
                    let look = gpu::scene::Model::from_document(&model.document);
                    add_model(look, renderer).unwrap_or_else(|error| {
                        failed.push((name.to_owned(), error));
                        Look::Missing
                    })
                }
            };
            self.models.insert(name.to_owned(), (model.clone(), look));
        }
        for id in old.into_iter().filter_map(|(_, look)| look.id()) {
            renderer.remove_model(id);
        }
        failed
    }

    /// The same for a world that is loaded in parts, where models come and go all the time. They
    /// are made ready beside the game and handed over a few in each frame. Pictures leave them out
    /// until then, and those for good that cannot be drawn.
    fn follow_models<'a>(
        &mut self,
        models: impl Iterator<Item = (&'a str, &'a Arc<Model>)>,
        crew: &Crew,
        renderer: &mut SceneRenderer,
    ) {
        self.level = None;
        let mut old = std::mem::take(&mut self.models);
        let begin = Instant::now();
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
                let model = model.clone();
                Look::Coming(crew.run(move || gpu::scene::Model::from_document(&model.document)))
            });
            let look = match look {
                Look::Coming(task) if begin.elapsed() < UPLOADS => match task.poll() {
                    None => Look::Coming(task),
                    Some(done) => {
                        let done = done.and_then(|done| done);
                        add_model(done, renderer).unwrap_or_else(|error| {
                            self.notes.push(format!("model `{name}`: {error}"));
                            Look::Missing
                        })
                    }
                },
                other => other,
            };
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

    /// Uploads the ground, in place of the one before.
    pub fn set_ground(
        &mut self,
        ground: Option<&Ground>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        self.ground.clear();
        let mut world = World::default();
        if let Some(ground) = ground {
            (self.ground, world.meshes) = tiles_of(ground);
            world.materials.push(Material::from(Surface {
                base_color: [0.16, 0.20, 0.09],
                accent: Some([0.24, 0.22, 0.13]),
                roughness: 0.95,
                ..Surface::default()
            }));
        }
        renderer.load(&world).map_err(|e| {
            self.ground.clear();
            e.to_string()
        })
    }

    /// Surrounds the level with a picture, given as the bytes of its file.
    pub fn set_sky(
        &mut self,
        file: Option<&[u8]>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        self.surrounded = false;
        let panorama = file.map(Panorama::from_file).transpose()?;
        let set = renderer.set_panorama(panorama.as_ref());
        set.map_err(|e| e.to_string())?;
        self.surrounded = panorama.is_some();
        Ok(())
    }

    /// Starts over, for a new renderer.
    pub fn forget(&mut self) {
        self.level = None;
        self.models.clear();
        self.ground.clear();
        self.surrounded = false;
        self.stood.clear();
        self.puffs.forget();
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
        let changed = |shown: &ShownModel| shown.tint != [1.0; 3] || shown.glow != [0.0; 3];
        if picture.models.iter().any(changed) {
            self.note_once("tints and glows of models are not drawn yet");
        }
        let mut models: Vec<Placed> = picture
            .models
            .iter()
            .filter_map(|shown| {
                // An editor may still be reading it.
                let id = self.models.get(shown.model)?.1.id()?;
                let images = match before.get(&shown.entity) {
                    Some((place, images)) if *place == shown.place => images.saturating_add(1),
                    Some(_) => 0,
                    None => SETTLED,
                };
                self.stood.insert(shown.entity, (shown.place, images));
                let pose = shown.pose.as_ref();
                Some(Placed {
                    joints: pose.map_or(&[], |pose| &pose.joints),
                    weights: pose.map_or(&[], |pose| &pose.shapes),
                    still: images >= SETTLED && pose.is_none(),
                    ..Placed::new(id, shown.place)
                })
            })
            .collect();
        models.extend(picture.far.iter().filter_map(|(name, place)| {
            let id = self.models.get(*name)?.1.id()?;
            Some(Placed {
                still: true,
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
                radius: LAMP,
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
        let view = &picture.view;
        self.tiles.clear();
        let tiles = self.ground.iter().map(|tile| tile.seen_from(view.eye));
        self.tiles.extend(tiles);
        let camera = Camera {
            eye: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
            fov_y: view.fov_y,
            near: view.near,
            parallel: None,
        };
        self.puffs.collect(&picture.effects, view);
        draw(&Frame {
            time: seconds,
            particles: &self.puffs.clouds(),
            ribbons: &self.puffs.trails(),
            models: &models,
            instances: &self.tiles,
            lights: &self.lights,
            ..Frame::new(camera, environment)
        })
    }
}

fn add_model(
    look: Result<gpu::scene::Model, String>,
    renderer: &mut SceneRenderer,
) -> Result<Look, String> {
    let id = renderer.add_model(&look?).map_err(|e| e.to_string())?;
    Ok(Look::Ready(id))
}

fn environment(picture: &Picture<'_>) -> Environment {
    let Sky {
        top,
        horizon,
        ambient,
        ..
    } = *picture.sky;
    let mut out = Environment::default();
    match picture.sun {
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
    out.sky.clouds = out.sky.clouds.map(|clouds| Clouds {
        cover: 0.25,
        ..clouds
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
    let finishing = picture.finishing;
    out.post = Post {
        exposure: finishing.exposure,
        saturation: finishing.saturation,
        contrast: finishing.contrast,
        bloom: finishing.bloom,
        vignette: finishing.vignette,
        ..out.post
    };
    out
}

/// Squares of the height grid along a side of a [`Tile`].
const TILE: usize = 64;
/// Of so many points along each side one is left, for tiles near and far.
const DETAIL: [usize; 3] = [1, 4, 16];
/// Distances at which the next detail is enough, in widths of a tile.
const DETAIL_ENDS: [f32; 2] = [1.5, 5.0];

/// A square of the ground. The ground is drawn in tiles so that those out of sight cost nothing and
/// those far away little.
struct Tile {
    /// The mesh with the most detail. The others follow it.
    first: u32,
    area: Area,
    /// Of a whole tile. Those at the end may be narrower.
    width: f32,
}

impl Tile {
    fn seen_from(&self, eye: Vec3) -> Instance {
        let away = self.area.distance(eye) / self.width;
        let detail = DETAIL_ENDS.iter().filter(|end| away > **end).count();
        Instance::at(self.first + detail as u32, 0, [0.0; 3])
    }
}

fn tiles_of(ground: &Ground) -> (Vec<Tile>, Vec<Mesh>) {
    let normals = normals_of(ground);
    let (mut tiles, mut meshes) = (Vec::new(), Vec::new());
    for row in (0..ground.rows - 1).step_by(TILE) {
        for column in (0..ground.columns - 1).step_by(TILE) {
            let last = [
                (column + TILE).min(ground.columns - 1),
                (row + TILE).min(ground.rows - 1),
            ];
            let corner = |[column, row]: [usize; 2]| {
                let at = ground.point(row * ground.columns + column);
                [at.x, at.z]
            };
            tiles.push(Tile {
                width: ground.size * TILE as f32 / (ground.columns - 1) as f32,
                first: meshes.len() as u32,
                area: Area {
                    low: corner([column, row]),
                    high: corner(last),
                },
            });
            for step in DETAIL {
                meshes.push(tile_mesh(ground, &normals, [column, row], last, step));
            }
        }
    }
    (tiles, meshes)
}

/// The points from `first` to `last` as far as `step` takes them, and a skirt around them that
/// hides the gaps to neighbours with another detail.
fn tile_mesh(
    ground: &Ground,
    normals: &[Vec3],
    first: [usize; 2],
    last: [usize; 2],
    step: usize,
) -> Mesh {
    let along = |axis: usize| -> Vec<usize> {
        let mut points: Vec<usize> = (first[axis]..last[axis]).step_by(step).collect();
        points.push(last[axis]);
        points
    };
    let (columns, rows) = (along(0), along(1));
    let wide = columns.len();
    let mut vertices = Vec::with_capacity((wide + 2) * (rows.len() + 2));
    let mut indices = Vec::new();
    for row in &rows {
        for column in &columns {
            let index = row * ground.columns + column;
            let normal = normals[index].to_array();
            vertices.push(Vertex::new(ground.point(index).to_array(), normal));
        }
    }
    for row in 0..rows.len() - 1 {
        for column in 0..wide - 1 {
            let a = (row * wide + column) as u32;
            let below = a + wide as u32;
            indices.extend([a, below, a + 1, a + 1, below, below + 1]);
        }
    }
    if ground.columns <= TILE + 1 && ground.rows <= TILE + 1 {
        // There are no neighbours.
        return Mesh { vertices, indices };
    }
    // Once around, so that the outside of the skirt faces away from the tile.
    let bottom = rows.len() - 1;
    let edge: Vec<usize> = (0..bottom)
        .map(|row| row * wide)
        .chain((0..wide - 1).map(|column| bottom * wide + column))
        .chain((1..=bottom).rev().map(|row| row * wide + wide - 1))
        .chain((1..wide).rev())
        .collect();
    let depth = ground.size / (ground.columns - 1) as f32 * DETAIL[DETAIL.len() - 1] as f32 * 0.5;
    let start = vertices.len() as u32;
    for index in &edge {
        let mut low = vertices[*index];
        low.position[1] -= depth;
        vertices.push(low);
    }
    for (n, index) in edge.iter().enumerate() {
        let next = (n + 1) % edge.len();
        let (a, b) = (*index as u32, edge[next] as u32);
        let (c, d) = (start + n as u32, start + next as u32);
        indices.extend([a, c, b, b, c, d]);
    }
    Mesh { vertices, indices }
}

/// The way up at every point of the ground, from the slopes to its neighbours.
fn normals_of(ground: &Ground) -> Vec<Vec3> {
    let (columns, rows) = (ground.columns, ground.rows);
    let height = |column: usize, row: usize| ground.heights[row * columns + column];
    let slope = |low: f32, high: f32, points: usize, count: usize| {
        (high - low) / (points as f32 * ground.size / (count - 1) as f32)
    };
    let mut normals = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let (left, right) = (column.saturating_sub(1), (column + 1).min(columns - 1));
            let (up, down) = (row.saturating_sub(1), (row + 1).min(rows - 1));
            let x = slope(height(left, row), height(right, row), right - left, columns);
            let z = slope(height(column, up), height(column, down), down - up, rows);
            normals.push(Vec3::new(-x, 1.0, -z).normalize());
        }
    }
    normals
}

#[cfg(test)]
mod tests {
    use live_link::level::TerrainHeightfield;
    use live_link::level_document::Terrain;

    use super::*;
    use crate::world::Finishing;

    #[test]
    fn the_usual_picture_is_that_of_the_renderer() {
        let post = Environment::default().post;
        let usual = Finishing::default();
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

    #[test]
    fn tiles_cover_the_ground_once_and_hang_together() {
        let count = 130;
        let height = |n: usize| ((n % count) as f32 * 0.1).sin() + (n / count) as f32 * 0.05;
        let ground = Ground::new(&Terrain {
            size: 258.0,
            height_scale: 1.0,
            surface: "grass".into(),
            layers: Vec::new(),
            mix: None,
            heightfield: Some(TerrainHeightfield {
                ncols: count,
                nrows: count,
                heights: (0..count * count).map(height).collect(),
            }),
            stamps: Vec::new(),
        });
        let (tiles, meshes) = tiles_of(&ground);
        assert_eq!((tiles.len(), meshes.len()), (9, 27));
        for detail in 0..3 {
            let mut flat = 0.0;
            for tile in &tiles {
                let mesh = &meshes[tile.first as usize + detail];
                for corners in mesh.indices.as_chunks::<3>().0 {
                    let [a, b, c] =
                        corners.map(|i| Vec3::from_array(mesh.vertices[i as usize].position));
                    let up = (b - a).cross(c - a).y / 2.0;
                    // Skirts hang straight down.
                    assert!(up > -1e-2, "{up}");
                    flat += up;
                }
            }
            assert!((flat - 258.0 * 258.0).abs() < 1.0, "{detail}: {flat}");
        }
        // From the middle, the near tiles have the most detail.
        let near = tiles.iter().map(|tile| tile.seen_from(Vec3::ZERO).mesh % 3);
        assert_eq!(near.collect::<Vec<_>>(), [0; 9]);
        let far = tiles[8].seen_from(Vec3::new(-2000.0, 0.0, 0.0));
        assert_eq!(far.mesh, 26);
        // Flat ground is two triangles, whatever its size.
        let flat = Ground::new(&Terrain {
            size: 5_000.0,
            height_scale: 1.0,
            surface: "grass".into(),
            layers: Vec::new(),
            mix: None,
            heightfield: None,
            stamps: Vec::new(),
        });
        let meshes = tiles_of(&flat).1;
        assert!(meshes.iter().all(|mesh| mesh.indices.len() == 6));
        let normals = normals_of(&ground);
        assert!(
            normals
                .iter()
                .all(|n| n.y > 0.9 && (n.length() - 1.0).abs() < 1e-3)
        );
    }
}
