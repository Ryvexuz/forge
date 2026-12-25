//! What one frame shows, as plain data. Nothing here knows how it is drawn.

use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;
use live_link::level_document::{Camera, Fog, LightKind, Sky, Sun};
use vfx::Running;

use super::effects::LoadedEffect;
use super::game::Game;
use super::models::{Rows, ShownPose};
use super::state::forward;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub eye: Vec3,
    pub forward: Vec3,
    pub up: Vec3,
    /// Vertical field of view in radians.
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShownModel<'a> {
    pub entity: EntityId,
    /// Asset name, a key of [`super::LoadedLevel::models`].
    pub model: &'a str,
    /// Rows of the affine matrix from model to world space.
    pub place: Rows,
    /// For models that play a clip: one matrix per joint of the skin, from the model at rest to
    /// the model as posed.
    pub pose: Option<ShownPose>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShownLight {
    /// `None` for the light of particles.
    pub entity: Option<EntityId>,
    pub kind: LightKind,
    pub position: Vec3,
    /// The way the light travels.
    pub direction: Vec3,
    /// Colour times intensity.
    pub color: Vec3,
    pub shadows: bool,
}

/// A particle effect at the moment of the picture.
#[derive(Clone, Copy, Debug)]
pub struct ShownEffect<'a> {
    pub effect: &'a LoadedEffect,
    pub running: &'a Running,
    /// Where to draw it between its last two steps, for [`vfx::Batch::draw`].
    pub part: f32,
}

#[derive(Clone, Debug)]
pub struct Picture<'a> {
    pub view: View,
    pub sky: &'a Sky,
    pub sun: Option<&'a Sun>,
    pub fog: Option<&'a Fog>,
    /// In ascending entity order.
    pub models: Vec<ShownModel<'a>>,
    /// Stand-ins for what is too far away to be loaded, by name, and where they are.
    pub far: Vec<(&'a str, Rows)>,
    pub lights: Vec<ShownLight>,
    /// Particles light their surroundings with `lights`.
    pub effects: Vec<ShownEffect<'a>>,
}

/// From a place, along the way it faces.
fn looking(at: Transform) -> View {
    View {
        eye: at.translation,
        forward: forward(at.rotation),
        up: at.rotation.rotate_vec(Vec3::Y),
        fov_y: 1.0,
        near: 0.1,
        far: 1000.0,
    }
}

fn seen_by(camera: &Camera, at: Transform) -> View {
    View {
        fov_y: camera.fov.to_radians(),
        near: camera.near,
        far: camera.far,
        ..looking(at)
    }
}

impl View {
    /// The view this part of the way to another one.
    fn toward(&self, to: &Self, part: f32) -> Self {
        let turn = |view: &Self| {
            let right = view.forward.cross(view.up).normalize();
            Quat::from_mat3(Mat3::from_cols(right, view.up, view.forward * -1.0))
        };
        let turned = turn(self).slerp(turn(to), part).normalize();
        let between = |a: f32, b: f32| a + (b - a) * part;
        let at = Transform::new(self.eye.lerp(to.eye, part), turned, Vec3::ONE);
        Self {
            fov_y: between(self.fov_y, to.fov_y),
            near: between(self.near, to.near),
            far: between(self.far, to.far),
            ..looking(at)
        }
    }

    /// Where a point is in a picture that is `aspect` times as wide as high, as shares of its
    /// width and height. `None` behind the camera.
    pub fn project(&self, point: Vec3, aspect: f32) -> Option<[f32; 2]> {
        let to = point - self.eye;
        let right = self.forward.cross(self.up).normalize();
        let up = right.cross(self.forward);
        let depth = to.dot(self.forward);
        let reach = depth * (self.fov_y / 2.0).tan();
        (depth > self.near).then(|| {
            [
                0.5 + to.dot(right) / (reach * aspect) / 2.0,
                0.5 - to.dot(up) / reach / 2.0,
            ]
        })
    }
}

impl Game {
    /// Where the picture is taken from: the camera of a cutscene, or that of the game.
    pub fn view(&self) -> View {
        let part = self.part();
        let own = self.own_view();
        let Some(scene) = self.world().sequences.view(part) else {
            return own;
        };
        let of = |camera: Option<EntityId>| {
            let shown = camera.and_then(|id| self.view_of(id, part, &own));
            shown.unwrap_or(own)
        };
        let now = of(scene.camera);
        match scene.from {
            Some((before, share)) => of(before).toward(&now, share),
            None => now,
        }
    }

    /// What the camera on an entity or below it sees. Without one it looks the way the entity
    /// faces, with the lens of `usual`.
    fn view_of(&self, id: EntityId, part: f32, usual: &View) -> Option<View> {
        let entities = self.world().entities();
        let parts = entities.subtree(id).into_iter();
        let mut parts = parts.filter_map(|id| entities.get(id));
        let camera = parts.find_map(|thing| Some((thing, thing.components.camera.as_ref()?)));
        Some(match camera {
            Some((thing, camera)) => seen_by(camera, thing.drawn(part)),
            None => View {
                fov_y: usual.fov_y,
                near: usual.near,
                far: usual.far,
                ..looking(entities.get(id)?.drawn(part))
            },
        })
    }

    /// The camera that is marked active, else the first one.
    fn own_view(&self) -> View {
        let part = self.part();
        let mut view: Option<(bool, View)> = None;
        for (_, thing) in self.world().entities().iter() {
            if let Some(camera) = &thing.components.camera
                && view.is_none_or(|(active, _)| camera.active && !active)
            {
                view = Some((camera.active, seen_by(camera, thing.drawn(part))));
            }
        }
        let size = self.world().level.document.world.size;
        view.map_or_else(|| overview(size), |(_, view)| view)
    }

    /// What to draw now, after [`Game::frame`].
    pub fn picture(&self) -> Picture<'_> {
        let part = self.part();
        let world = self.world();
        let settings = &world.level.document.world;
        let mut models = Vec::new();
        let mut lights = Vec::new();
        let mut broken = world.bodies.pieces(part);
        for (entity, thing) in world.entities().iter() {
            let parts = &thing.components;
            if parts.model.is_none() && parts.light.is_none() {
                continue;
            }
            let at = thing.drawn(part);
            if let Some((model, joints)) = broken.remove(&entity) {
                models.push(ShownModel {
                    entity,
                    model,
                    place: rows(Transform::IDENTITY),
                    pose: Some(ShownPose {
                        joints,
                        shapes: Vec::new(),
                    }),
                });
            } else if let Some(model) = &parts.model {
                models.push(ShownModel {
                    entity,
                    model: &model.asset,
                    place: rows(thing.drawn_model(part)),
                    pose: world.animation(entity).map(|moves| moves.shown(part)),
                });
            }
            if let Some(light) = &parts.light {
                lights.push(ShownLight {
                    entity: Some(entity),
                    kind: light.kind,
                    position: at.translation,
                    direction: forward(at.rotation),
                    color: Vec3::from_array(light.color) * light.intensity,
                    shadows: light.shadows,
                });
            }
        }
        let effects = world.effects.iter().map(|(effect, running)| ShownEffect {
            effect,
            running,
            part,
        });
        let effects: Vec<_> = effects.collect();
        lights.extend(lamps_of(&effects));
        Picture {
            view: self.view(),
            sky: &settings.sky,
            sun: settings.sun.as_ref(),
            fog: settings.fog.as_ref(),
            models,
            far: world.far.shown().collect(),
            lights,
            effects,
        }
    }
}

/// The light of particles.
pub fn lamps_of<'a>(effects: &[ShownEffect<'a>]) -> impl Iterator<Item = ShownLight> + use<'a> {
    let mut lamps = Vec::new();
    for shown in effects {
        for batch in shown.running.batches() {
            batch.lamps(shown.part, &mut lamps);
        }
    }
    lamps.into_iter().map(|lamp| ShownLight {
        entity: None,
        kind: LightKind::Point { range: lamp.range },
        position: lamp.position,
        direction: Vec3::Y * -1.0,
        color: Vec3::from_array(lamp.color),
        shadows: false,
    })
}

/// A look at the whole level from its south side, for levels without a camera.
fn overview([width, _, depth]: [f32; 3]) -> View {
    let eye = Vec3::new(0.0, width.max(depth) * 0.6, depth * 0.9);
    let forward = (eye * -1.0).normalize();
    let far = eye.length() * 4.0;
    View {
        eye,
        forward,
        up: Vec3::Y,
        fov_y: 60_f32.to_radians(),
        near: 0.1,
        far,
    }
}

fn rows(at: Transform) -> Rows {
    let [x, y, z] = [
        Vec3::X * at.scale.x,
        Vec3::Y * at.scale.y,
        Vec3::Z * at.scale.z,
    ]
    .map(|axis| at.rotation.rotate_vec(axis));
    let t = at.translation;
    [
        [x.x, y.x, z.x, t.x],
        [x.y, y.y, z.y, t.y],
        [x.z, y.z, z.z, t.z],
    ]
}
