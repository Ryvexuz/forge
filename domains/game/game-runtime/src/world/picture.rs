//! What one frame shows, as plain data. Nothing here knows how it is drawn.

use std::collections::BTreeSet;

use decals::On;
use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;
use live_link::level_document::{
    Body, Camera, Collider, Finish, Fog, Light, LightKind, Look, Mist, Sky, Sun,
};
use vfx::Running;

use super::decals::{ShownDecal, ShownTrack, hung};
use super::effects::LoadedEffect;
use super::entities::Entity;
use super::game::Game;
use super::look::lit;
use super::materials::ShownDress;
use super::models::{Rows, ShownPose};
use super::pools::ShownWater;
use super::sight::finish_at;
use super::state::{STEP, World, forward};
use gpu::scene::{Focus, Paint, Press, Stir};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub eye: Vec3,
    pub forward: Vec3,
    pub up: Vec3,
    /// Vertical field of view in radians.
    pub fov_y: f32,
    pub near: f32,
    pub far: f32,
    /// Where it is sharp. Without it that is everywhere.
    pub focus: Option<Focus>,
}

/// What a picture is seen through. Where it is something else than for the picture before, there is a cut
/// between the two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lens {
    /// Levels that were there before this one.
    level: u32,
    /// `None` for a look at a level that has no camera.
    camera: Option<EntityId>,
    /// How often the camera was somewhere else at once.
    leaps: u32,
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
    /// Factors for the colours of its materials.
    pub tint: [f32; 3],
    /// Linear light that its surface gives off besides that of its materials.
    pub glow: [f32; 3],
    /// Which decals it takes, as bits of [`decals::On`].
    pub takes: u8,
    /// Those of its materials that differ from that.
    pub paints: Vec<Paint>,
    /// What it wears in place of its own materials.
    pub dresses: Vec<ShownDress<'a>>,
}

impl<'a> ShownModel<'a> {
    /// One in its own colours that does not move.
    pub fn new(entity: EntityId, model: &'a str, place: Rows) -> Self {
        Self {
            entity,
            model,
            place,
            pose: None,
            tint: [1.0; 3],
            glow: [0.0; 3],
            takes: On::WORLD,
            paints: Vec::new(),
            dresses: Vec::new(),
        }
    }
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
    /// How wide what glows is, in metres.
    pub size: f32,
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
    /// What it is seen through, and before that what the view comes from as long as it goes over from
    /// one to the other.
    pub lenses: [Lens; 2],
    pub sky: &'a Sky,
    pub sun: Option<&'a Sun>,
    pub fog: Option<&'a Fog>,
    pub mist: Option<&'a Mist>,
    pub look: Look,
    /// Metres per second. Where the level has none, plants still move in a breeze.
    pub wind: [f32; 3],
    /// In ascending entity order.
    pub models: Vec<ShownModel<'a>>,
    /// Stand-ins for what is too far away to be loaded, by name, and where they are.
    pub far: Vec<(&'a str, Rows)>,
    pub lights: Vec<ShownLight>,
    /// Particles light their surroundings with `lights`.
    pub effects: Vec<ShownEffect<'a>>,
    /// Marks on things, such as bullet holes.
    pub decals: Vec<ShownDecal<'a>>,
    /// What wheels and feet leave behind.
    pub tracks: Vec<ShownTrack<'a>>,
    pub waters: Vec<ShownWater>,
    pub finish: Finish,
    /// What pushes over the grass it stands on.
    pub presses: Vec<Press>,
    /// What leaves waves behind in water when it moves.
    pub stirs: Vec<Stir>,
}

/// From a place, along the way it faces, with a usual lens.
pub fn looking(at: Transform) -> View {
    View {
        eye: at.translation,
        forward: forward(at.rotation),
        up: at.rotation.rotate_vec(Vec3::Y),
        fov_y: 1.0,
        near: 0.1,
        far: 1000.0,
        focus: None,
    }
}

/// What a camera sees that stands like this.
pub fn seen_by(camera: &Camera, at: Transform) -> View {
    View {
        fov_y: camera.fov.to_radians(),
        near: camera.near,
        far: camera.far,
        focus: camera.focus.map(|distance| Focus {
            distance,
            stop: camera.stop,
            blades: camera.blades,
        }),
        ..looking(at)
    }
}

/// A lens on the way from one to another. One that has everything sharp is as good as closed.
fn refocused(from: Option<Focus>, to: Option<Focus>, part: f32) -> Option<Focus> {
    let known = from.or(to)?;
    let [a, b] = [from, to].map(|focus| focus.unwrap_or(known));
    let between = |a: f32, b: f32| 1.0 / (1.0 / a + (1.0 / b - 1.0 / a) * part);
    // How much is blurred goes by how wide the lens is open.
    let open = |focus: Option<Focus>| focus.map_or(0.0, |focus| 1.0 / focus.stop);
    let open = open(from) + (open(to) - open(from)) * part;
    (open > 0.0).then(|| Focus {
        distance: between(a.distance, b.distance),
        stop: 1.0 / open,
        blades: if part < 0.5 { a.blades } else { b.blades },
    })
}

impl View {
    /// The view this part of the way to another one.
    pub fn mixed(&self, to: &Self, part: f32) -> Self {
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
            focus: refocused(self.focus, to.focus, part),
            ..looking(at)
        }
    }

    /// The way to what is at a place in the picture, which is the other way round of
    /// [`Self::project`].
    pub fn toward(&self, [x, y]: [f32; 2], aspect: f32) -> Vec3 {
        let right = self.forward.cross(self.up).normalize();
        let up = right.cross(self.forward);
        let reach = (self.fov_y / 2.0).tan();
        let way = self.forward
            + right * ((x - 0.5) * 2.0 * reach * aspect)
            + up * ((0.5 - y) * 2.0 * reach);
        way.normalize()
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

impl World {
    /// Vehicles with all that hangs on them, such as doors and wheels, but not who sits in them.
    fn of_vehicles(&self) -> BTreeSet<EntityId> {
        // Nothing asks where there are no decals.
        let all = self
            .entities
            .iter()
            .filter(|_| !self.level.decals.is_empty());
        let vehicles = all.filter(|(_, thing)| thing.components.vehicle.is_some());
        let parts = vehicles.flat_map(|(id, _)| self.entities.subtree(id));
        parts.filter(|&id| self.animation(id).is_none()).collect()
    }

    /// The bottoms of all that moves by itself or falls, and of wheels, as far away as grass gives way.
    fn presses(&self, part: f32, eye: Vec3) -> Vec<Press> {
        const REACH_M: f32 = 32.0;
        let terrain = self.level.document.terrain.as_ref();
        if terrain.is_none_or(|terrain| terrain.plants.is_empty()) {
            return Vec::new();
        }
        let all = self.entities.iter().flat_map(|(id, thing)| {
            let at = thing.drawn(part);
            let away = at.translation - eye;
            if away.x.hypot(away.z) > REACH_M || self.is_hidden(id) {
                return Vec::new();
            }
            if let Some(wheel) = &thing.components.wheel {
                let size = at.scale.y.abs().max(at.scale.z.abs());
                let down = Vec3::Y * (wheel.radius * size);
                return vec![(at.translation - down, 0.5 * wheel.radius * size)];
            }
            let collider = thing.components.collider.as_ref();
            let moves =
                |c: &&Collider| matches!(c.body, Body::Dynamic { .. } | Body::Character { .. });
            (collider.filter(moves)).map_or_else(Vec::new, |c| self.underside(c, at))
        });
        all.map(|(at, radius)| Press {
            at: at.to_array(),
            radius,
        })
        .collect()
    }

    /// All that moves by itself, falls or is moved, and is in water or right above it, as far away as its waves are
    /// shown. It counts where it is seen: so that is the same for what other computers of a game move.
    fn stirs(&self, part: f32, eye: Vec3, time: f64) -> Vec<Stir> {
        const REACH_M: f32 = 128.0;
        /// What falls into the water has to be there before that.
        const ABOVE_M: f32 = 2.0;
        if self.waters.basins().next().is_none() {
            return Vec::new();
        }
        let all = self.entities.iter().filter_map(|(id, thing)| {
            let collider = thing.components.collider.as_ref();
            let collider = collider.filter(|c| c.body != Body::Static)?;
            let at = thing.drawn(part);
            let away = at.translation - eye;
            if away.x.hypot(away.z) > REACH_M || self.is_hidden(id) {
                return None;
            }
            let (middle, right, half) = self.seen_from_above(collider, at);
            let ends = [middle.y - half.y - ABOVE_M, middle.y + half.y];
            let surface = self.waters.height(middle.x, middle.z, ends, time)?;
            Some(Stir {
                id,
                at: [middle.x, middle.z],
                right,
                half: [half.x, half.z],
                tall: half.y * 2.0,
                deep: surface - middle.y + half.y,
            })
        });
        all.collect()
    }

    /// Where the picture is taken from: the camera of a cutscene, or that of the game.
    /// `part` is how far it is on the way from the step before to the last one.
    pub(super) fn view(&self, part: f32) -> View {
        self.view_through(part).0
    }

    /// The same, with [`Picture::lenses`].
    fn view_through(&self, part: f32) -> (View, [Lens; 2]) {
        let (own, camera) = self.own_view(part);
        let own = (own, self.lens(camera));
        let Some(scene) = self.sequences.view(part) else {
            return (own.0, [own.1; 2]);
        };
        let of = |camera: Option<EntityId>| {
            let shown = camera.and_then(|id| Some((self.view_of(id, part, &own.0)?, id)));
            shown.map_or(own, |(view, id)| (view, self.lens(Some(id))))
        };
        let (now, lens) = of(scene.camera);
        match scene.from {
            Some((before, share)) => {
                let (before, from) = of(before);
                (before.mixed(&now, share), [from, lens])
            }
            None => (now, [lens; 2]),
        }
    }

    fn lens(&self, camera: Option<EntityId>) -> Lens {
        let thing = camera.and_then(|id| self.entities.get(id));
        Lens {
            level: self.entered(),
            camera,
            leaps: thing.map_or(0, Entity::leaps),
        }
    }

    /// What the camera on an entity or below it sees. Without one it looks the way the entity
    /// faces, with the lens of `usual`.
    fn view_of(&self, id: EntityId, part: f32, usual: &View) -> Option<View> {
        let entities = &self.entities;
        let mut parts = entities.subtree(id).into_iter();
        let camera = parts.find_map(|id| {
            let thing = entities.get(id)?;
            Some((id, thing, thing.components.camera.as_ref()?))
        });
        Some(match camera {
            Some((id, thing, camera)) => seen_by(&self.camera_now(id, camera), thing.drawn(part)),
            None => View {
                fov_y: usual.fov_y,
                near: usual.near,
                far: usual.far,
                focus: usual.focus,
                ..looking(entities.get(id)?.drawn(part))
            },
        })
    }

    /// The camera that is marked active, else the first one, and which that is.
    fn own_view(&self, part: f32) -> (View, Option<EntityId>) {
        let mut view: Option<(bool, (View, Option<EntityId>))> = None;
        for (id, thing) in self.entities.iter() {
            if let Some(camera) = &thing.components.camera
                && view.is_none_or(|(active, _)| camera.active && !active)
            {
                let seen = seen_by(&self.camera_now(id, camera), thing.drawn(part));
                view = Some((camera.active, (seen, Some(id))));
            }
        }
        let size = self.level.document.world.size;
        view.map_or_else(|| (overview(size), None), |(_, view)| view)
    }
}

impl Game {
    /// Where the picture is taken from.
    pub fn view(&self) -> View {
        self.world().view(self.part())
    }

    /// What to draw now, after [`Game::frame`].
    pub fn picture(&self) -> Picture<'_> {
        let part = self.part();
        let world = self.world();
        let settings = &world.level.document.world;
        let mut models = Vec::new();
        let mut lights = Vec::new();
        let mut hanging = Vec::new();
        let mut broken = world.bodies.pieces(part);
        let vehicles = world.of_vehicles();
        let mut zones = Vec::new();
        for (entity, thing) in world.entities().iter() {
            let parts = &thing.components;
            if let Some(zone) = &parts.finish {
                zones.push((entity, zone, thing.drawn(part)));
            }
            if parts.model.is_none() && parts.light.is_none() && parts.decal.is_none() {
                continue;
            }
            let pieces = broken.remove(&entity);
            if world.is_hidden(entity) {
                continue;
            }
            let at = thing.drawn(part);
            let (tint, glow) = world.colors(entity);
            let takes = match world.animation(entity) {
                _ if vehicles.contains(&entity) => On::VEHICLES,
                Some(_) => On::CHARACTERS,
                None => On::WORLD,
            };
            // What is cut out of a model has the same materials, and one more.
            let paints = parts.model.as_ref().map_or_else(Vec::new, |model| {
                world.paints(entity, &model.asset, (tint, glow))
            });
            let dresses = (parts.model.as_ref()).map_or_else(Vec::new, |model| {
                world.dresses(entity, model, pieces.is_some())
            });
            if let Some((model, joints)) = pieces {
                models.push(ShownModel {
                    entity,
                    model,
                    place: rows(Transform::IDENTITY),
                    pose: Some(ShownPose {
                        joints,
                        shapes: Vec::new(),
                    }),
                    tint,
                    glow,
                    takes,
                    paints,
                    dresses,
                });
            } else if let Some(model) = &parts.model {
                models.push(ShownModel {
                    entity,
                    model: &model.asset,
                    place: rows(thing.drawn_model(part)),
                    pose: world.animation(entity).map(|moves| moves.shown(part)),
                    tint,
                    glow,
                    takes,
                    paints,
                    dresses,
                });
            }
            if let Some(own) = &parts.decal
                && let Some(loaded) = world.level.decals.get(&own.asset)
            {
                hanging.push(hung(own, loaded, at, tint));
            }
            let light = parts.light.as_ref();
            if let Some(light) = light.and_then(|light| lit(world.looks.get(entity), light)) {
                lights.push(ShownLight {
                    entity: Some(entity),
                    kind: light.kind,
                    position: at.translation,
                    direction: forward(at.rotation),
                    color: Vec3::from_array(light.color) * light.intensity,
                    size: light.size,
                    shadows: light.shadows,
                });
            }
        }
        let effects = world.effects.iter();
        let seen = effects.filter(|(on, ..)| !on.is_some_and(|entity| world.is_hidden(entity)));
        let effects = seen.map(|(_, effect, running)| ShownEffect {
            effect,
            running,
            part,
        });
        let effects: Vec<_> = effects.collect();
        lights.extend(lamps_of(&effects));
        let (mut decals, tracks) = world.decals.shown(|entity| {
            let thing = world.entities.get(entity)?;
            (!world.is_hidden(entity)).then(|| thing.drawn(part))
        });
        decals.append(&mut hanging);
        let (view, lenses) = world.view_through(part);
        // Everything else is between its last two steps, too.
        let time = world.waters.time() - STEP * f64::from(1.0 - part);
        let waters = world.waters.basins();
        let waters = waters.filter(|(id, ..)| !world.is_hidden(*id));
        let waters = waters.map(|(_, basin, _)| ShownWater {
            basin: basin.clone(),
            time,
        });
        Picture {
            view,
            lenses,
            sky: &settings.sky,
            sun: settings.sun.as_ref(),
            fog: settings.fog.as_ref(),
            mist: settings.mist.as_ref(),
            look: settings.look,
            wind: settings.wind,
            models,
            far: world.far.shown().collect(),
            lights,
            effects,
            decals,
            tracks,
            waters: waters.collect(),
            finish: world.sight.now(finish_at(settings.finish, zones, view.eye)),
            presses: world.presses(part, view.eye),
            stirs: world.stirs(part, view.eye, time),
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
        size: Light::SIZE,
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
        focus: None,
    }
}

pub(super) fn rows(at: Transform) -> Rows {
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
