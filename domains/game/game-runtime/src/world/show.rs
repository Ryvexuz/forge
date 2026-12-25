//! Hands a [`Picture`] to the renderer in `gpu::scene`.
//!
//! The renderer reads the models of a level itself. This keeps the ones that the next level uses
//! too, and says once for each level what is not in the picture; see [`Show::take_notes`].

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use foundation::vec::Vec3;
use game_script::EntityId;
use gpu::scene::{
    Camera, Clouds, Cone, Environment, Frame, Instance, Material, Mesh, ModelId, Panorama, Placed,
    PointLight, SceneRenderer, Surface, Surrounded, Vertex, World,
};
use live_link::level_document::{LightKind, Sky};

use super::game::Game;
use super::ground::Ground;
use super::letters::Letters;
use super::models::{Model, Rows};
use super::picture::Picture;
use super::project::LoadedLevel;

/// The renderer's daylight in terms of the format's default sun, which has intensity 3.
const SUN: f32 = 1.6;
/// The format's default sky strength, which the renderer calls 1.
const SKY: f32 = 0.3;
/// Images for which a model has to keep its place to count as standing still again.
const SETTLED: u8 = 60;
/// Radius of a lamp in metres. The format does not have one.
const LAMP: f32 = 0.05;

/// What the renderer has of a level, and room for what changes in every frame.
#[derive(Default)]
pub struct Show {
    level: Option<Rc<LoadedLevel>>,
    /// Without a number if the renderer cannot draw the model.
    models: BTreeMap<String, (Arc<Model>, Option<ModelId>)>,
    ground: Option<Instance>,
    /// Whether a picture surrounds the level.
    surrounded: bool,
    /// Where each entity was last drawn, and for how many images it has been there.
    stood: BTreeMap<EntityId, (Rows, u8)>,
    lights: Vec<PointLight>,
    letters: Letters,
    notes: Vec<String>,
}

impl Show {
    /// Uploads the level the game is in, if it is not there yet.
    pub fn sync(&mut self, game: &Game, renderer: &mut SceneRenderer) -> Result<(), String> {
        let level = &game.world().level;
        if self
            .level
            .as_ref()
            .is_some_and(|loaded| Rc::ptr_eq(loaded, level))
        {
            return Ok(());
        }
        let models = level.models.iter();
        let failed = self.set_models(models.map(|(name, model)| (name.as_str(), model)), renderer);
        if let Some((name, error)) = failed.first() {
            // So that another try fails with the same words.
            self.forget_models(renderer);
            return Err(format!("model `{name}`: {error}"));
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
        self.level = Some(level.clone());
        Ok(())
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
            let id = match kept.map(|at| old.swap_remove(at)) {
                Some((_, id)) => id,
                None => gpu::scene::Model::from_document(&model.document)
                    .and_then(|look| renderer.add_model(&look).map_err(|e| e.to_string()))
                    .map_err(|error| failed.push((name.to_owned(), error)))
                    .ok(),
            };
            self.models.insert(name.to_owned(), (model.clone(), id));
        }
        for id in old.into_iter().filter_map(|(_, id)| id) {
            renderer.remove_model(id);
        }
        failed
    }

    fn forget_models(&mut self, renderer: &mut SceneRenderer) {
        for id in std::mem::take(&mut self.models).into_values() {
            if let Some(id) = id.1 {
                renderer.remove_model(id);
            }
        }
    }

    /// Uploads the ground, in place of the one before.
    pub fn set_ground(
        &mut self,
        ground: Option<&Ground>,
        renderer: &mut SceneRenderer,
    ) -> Result<(), String> {
        self.level = None;
        self.ground = None;
        let mut world = World::default();
        if let Some(ground) = ground {
            world.meshes.push(ground_mesh(ground));
            world.materials.push(Material::from(Surface {
                base_color: [0.16, 0.20, 0.09],
                accent: Some([0.24, 0.22, 0.13]),
                roughness: 0.95,
                ..Surface::default()
            }));
        }
        renderer.load(&world).map_err(|e| e.to_string())?;
        self.ground = ground.map(|_| Instance::at(0, 0, [0.0; 3]));
        Ok(())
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
        self.ground = None;
        self.surrounded = false;
        self.stood.clear();
    }

    /// What is in the level but not in the picture.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Draws one image of `width` by `height` pixels with `draw`. `seconds` moves the clouds.
    pub fn frame<R>(
        &mut self,
        picture: &Picture<'_>,
        (width, height): (u32, u32),
        seconds: f32,
        draw: impl FnOnce(&Frame<'_>) -> R,
    ) -> R {
        let before = std::mem::take(&mut self.stood);
        let models: Vec<Placed> = picture
            .models
            .iter()
            .filter_map(|shown| {
                // An editor may still be reading it.
                let id = self.models.get(shown.model)?.1?;
                let images = match before.get(&shown.entity) {
                    Some((place, images)) if *place == shown.place => images.saturating_add(1),
                    Some(_) => 0,
                    None => SETTLED,
                };
                self.stood.insert(shown.entity, (shown.place, images));
                Some(Placed {
                    joints: shown.joints.as_deref().unwrap_or_default(),
                    still: images >= SETTLED && shown.joints.is_none(),
                    ..Placed::new(id, shown.place)
                })
            })
            .collect();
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
                    if !self.notes.iter().any(|n| n == note) {
                        self.notes.push(note.to_owned());
                    }
                }
            }
        }
        let view = &picture.view;
        let camera = Camera {
            eye: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
            fov_y: view.fov_y,
            near: view.near,
            parallel: None,
        };
        draw(&Frame {
            time: seconds,
            models: &models,
            instances: self.ground.as_slice(),
            lights: &self.lights,
            overlay: self
                .letters
                .draw(&picture.lines, width as usize, height as usize),
            ..Frame::new(camera, environment)
        })
    }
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
    out
}

fn smooth_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut sums = vec![Vec3::ZERO; positions.len()];
    for corners in indices.as_chunks::<3>().0 {
        let [a, b, c] = corners.map(|i| Vec3::from_array(positions[i as usize]));
        let face = (b - a).cross(c - a);
        for &index in corners {
            sums[index as usize] += face;
        }
    }
    sums.into_iter()
        .map(|sum| {
            if sum.length() > 0.0 {
                sum.normalize()
            } else {
                Vec3::Y
            }
            .to_array()
        })
        .collect()
}

fn ground_mesh(ground: &Ground) -> Mesh {
    let triangles = ground.triangles();
    let positions: Vec<[f32; 3]> = triangles.vertices.iter().map(|v| v.to_array()).collect();
    let indices: Vec<u32> = triangles.indices.into_iter().flatten().collect();
    let normals = smooth_normals(&positions, &indices);
    let vertices = positions.into_iter().zip(normals);
    Mesh {
        vertices: vertices.map(|(p, n)| Vertex::new(p, n)).collect(),
        indices,
    }
}
