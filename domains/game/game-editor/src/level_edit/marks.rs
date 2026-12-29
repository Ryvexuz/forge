//! Icons and lines that show in the 3D view what has no surface: lights,
//! cameras, sounds, cutscenes, spawns and the shapes that physics uses. Sizes follow the
//! rules of the game, which differ from those for models.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;

use animation_core::figure::limbs::LimbShape;
use foundation::aabb::DAabb3;
use foundation::mat::DMat4;
use foundation::quat::DQuat;
use foundation::transform::DTransform;
use foundation::vec::DVec3;
use live_link::level_document::{
    Body, Camera, Collider, ComponentKind, FinishZone, Light, LightKind, Ragdoll, ReverbZone,
    Shape, ZoneShape,
};

use super::{Has, LevelEditor, Roll, Shapes, times};

/// What an object without a model shows as. One with several parts shows as
/// the first in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Icon {
    Sun,
    Spot,
    Lamp,
    Camera,
    Effect,
    Decal,
    Sound,
    Cutscene,
    Spawn,
    Walker,
    NavLink,
    NavVolume,
    Vehicle,
    Wheel,
    Joint,
    Path,
    Trigger,
    Collider,
    /// Something without parts, such as the parent of a group.
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IconMark {
    pub id: u64,
    pub icon: Icon,
    pub at: DVec3,
    pub selected: bool,
}

/// What lines stand for, to give each its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// The box around a selected model.
    Selection,
    /// Blocks movement.
    Solid,
    /// Notices what enters, blocks nothing.
    Trigger,
    /// How far a light reaches.
    Light,
    /// Where a sound falls silent.
    Sound,
    /// What a camera sees.
    Camera,
    /// The way that something faces.
    Facing,
    /// A link or a volume of navigation.
    Navigation,
    /// A joint, or the wheels and the front of a vehicle.
    Moving,
    /// A path, or the one that something goes along.
    Path,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineMark {
    pub id: u64,
    pub role: Role,
    /// Each pair is one straight line in the world.
    pub lines: Vec<[DVec3; 2]>,
}

/// Which marks to make. Icons are always there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkOptions {
    /// The physics shapes of all objects, not only of selected ones.
    pub all_colliders: bool,
    /// Width by height of the picture that the game's cameras take.
    pub aspect: f64,
}

impl Default for MarkOptions {
    fn default() -> Self {
        Self {
            all_colliders: false,
            aspect: 16.0 / 9.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Marks {
    pub icons: Vec<IconMark>,
    pub lines: Vec<LineMark>,
}

/// Straight lines in one circle.
const CIRCLE: u32 = 48;
/// The arrow of things that only have a direction, in metres.
const ARROW: f64 = 1.0;

impl LevelEditor {
    /// Everything to draw over the models. Objects below a selected one count
    /// as selected.
    pub fn marks(&self, shapes: &impl Shapes, options: MarkOptions) -> Marks {
        let mut marks = Marks::default();
        let roll = self.roll();
        let chosen = self.chosen(&roll);
        for one in roll.all() {
            let id = one.id;
            let selected = chosen.contains(&id);
            // Most of them have nothing to show, and this is about all objects.
            let model = one.has.any(Has::MODEL);
            let collides = options.all_colliders && one.has.any(Has::COLLIDER);
            if model && !selected && !collides {
                continue;
            }
            let bounds = model.then(|| shapes.bounds(self, id)).flatten();
            let collider = (one.has.any(Has::COLLIDER)).then(|| self.collider(id));
            let collider = collider.flatten();
            let shown = collider.filter(|_| selected || options.all_colliders);
            if bounds.is_some() && !selected && shown.is_none() {
                continue;
            }
            let at = one.world;
            if bounds.is_none() {
                marks.icons.push(IconMark {
                    id,
                    icon: one.icon.unwrap_or_else(|| self.icon(id)),
                    at: at.translation,
                    selected,
                });
            }
            let mut line = |role, lines: Vec<[DVec3; 2]>| {
                // Broken values would draw across the whole view.
                if !lines.is_empty() && lines.iter().flatten().all(|p| p.is_finite()) {
                    marks.lines.push(LineMark { id, role, lines });
                }
            };
            if let Some(collider) = shown {
                let role = match collider.body {
                    Body::Sensor => Role::Trigger,
                    _ => Role::Solid,
                };
                line(role, solid(collider, at, shapes));
            }
            if !selected {
                continue;
            }
            if let Some(bounds) = bounds {
                line(Role::Selection, cuboid(bounds, at.to_mat4()));
            }
            if let Some(light) = self.light(id) {
                line(Role::Light, light_reach(light, at));
            }
            if let Some(sound) = self.sound(id).filter(|sound| sound.range > 0.0) {
                line(Role::Sound, ball(at.translation, sound.range.into()));
            }
            if let Some(reverb) = self.reverb(id) {
                let upright = DTransform::new(at.translation, DQuat::IDENTITY, at.scale);
                line(Role::Sound, zone_bounds(reverb.shape, upright));
            }
            if let Some(zone) = self.finish_zone(id) {
                line(Role::Camera, zone_bounds(zone.shape, at));
            }
            if let Some(camera) = self.camera(id) {
                line(Role::Camera, seen(camera, options.aspect, at));
            }
            if self.spawn(id).is_some() {
                line(Role::Facing, arrow(at, ARROW));
            }
            if self.ragdoll(id).is_some() {
                line(Role::Moving, self.limb_lines(id, shapes));
            }
            line(Role::Navigation, self.navigation_lines(id));
            line(Role::Moving, self.moving_lines(id, shapes));
            line(Role::Path, self.path_lines(id));
            line(Role::Path, self.shores(id));
            if let Some(rides) = self.rides(id) {
                line(Role::Path, self.path_lines(rides.path));
            }
        }
        marks
    }

    /// What is selected, and everything below it.
    fn chosen(&self, roll: &Roll) -> BTreeSet<u64> {
        let mut chosen = BTreeSet::new();
        if self.selection().is_empty() {
            return chosen;
        }
        let mut below: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for one in roll.all() {
            if let Some(parent) = one.parent {
                below.entry(parent).or_default().push(one.id);
            }
        }
        let mut next: Vec<u64> = self.selection().iter().copied().collect();
        while let Some(id) = next.pop() {
            if chosen.insert(id) {
                next.extend(below.get(&id).into_iter().flatten());
            }
        }
        chosen
    }

    /// The icon of an object without a model.
    pub fn icon(&self, id: u64) -> Icon {
        if let Some(light) = self.light(id) {
            return match light.kind {
                LightKind::Directional => Icon::Sun,
                LightKind::Spot { .. } => Icon::Spot,
                LightKind::Point { .. } => Icon::Lamp,
            };
        }
        if self.camera(id).is_some() || self.finish_zone(id).is_some() {
            Icon::Camera
        } else if self.effect(id).is_some() {
            Icon::Effect
        } else if self.decal(id).is_some() {
            Icon::Decal
        } else if self.sound(id).is_some() || self.reverb(id).is_some() {
            Icon::Sound
        } else if self.sequence(id).is_some() {
            Icon::Cutscene
        } else if self.spawn(id).is_some() {
            Icon::Spawn
        } else if self.walker(id).is_some() {
            Icon::Walker
        } else if self.nav_link(id).is_some() {
            Icon::NavLink
        } else if self.nav_volume(id).is_some() {
            Icon::NavVolume
        } else if self.vehicle(id).is_some() {
            Icon::Vehicle
        } else if self.wheel(id).is_some() {
            Icon::Wheel
        } else if self.joint(id).is_some() {
            Icon::Joint
        } else if self.path(id).is_some() {
            Icon::Path
        } else {
            match self.collider(id).map(|collider| collider.body) {
                Some(Body::Sensor) => Icon::Trigger,
                Some(_) => Icon::Collider,
                None => Icon::Empty,
            }
        }
    }

    pub fn collider(&self, id: u64) -> Option<&Collider> {
        self.component(id, ComponentKind::Collider, |c| c.collider.as_ref())
    }

    pub fn light(&self, id: u64) -> Option<&Light> {
        if let Some(light) = self.acted(id).and_then(|acted| acted.light.as_ref()) {
            return Some(light);
        }
        self.component(id, ComponentKind::Light, |c| c.light.as_ref())
    }

    pub fn camera(&self, id: u64) -> Option<&Camera> {
        if let Some(camera) = self.acted(id).and_then(|acted| acted.camera.as_ref()) {
            return Some(camera);
        }
        self.component(id, ComponentKind::Camera, |c| c.camera.as_ref())
    }

    pub fn effect(&self, id: u64) -> Option<&live_link::level_document::Effect> {
        self.component(id, ComponentKind::Effect, |c| c.effect.as_ref())
    }

    pub fn decal(&self, id: u64) -> Option<&live_link::level_document::Decal> {
        self.component(id, ComponentKind::Decal, |c| c.decal.as_ref())
    }

    pub fn sound(&self, id: u64) -> Option<&live_link::level_document::Sound> {
        self.component(id, ComponentKind::Sound, |c| c.sound.as_ref())
    }

    pub fn reverb(&self, id: u64) -> Option<&ReverbZone> {
        self.component(id, ComponentKind::Reverb, |c| c.reverb.as_ref())
    }

    /// Where pictures are finished in a way of their own.
    pub fn finish_zone(&self, id: u64) -> Option<&FinishZone> {
        self.component(id, ComponentKind::Finish, |c| c.finish.as_ref())
    }

    pub fn ragdoll(&self, id: u64) -> Option<&Ragdoll> {
        self.component(id, ComponentKind::Ragdoll, |c| c.ragdoll.as_ref())
    }

    /// The limbs that something falls with: of its own model, or else of the first one below it that
    /// can fall.
    fn limb_lines(&self, id: u64, shapes: &impl Shapes) -> Vec<[DVec3; 2]> {
        let below = |at: u64| {
            let mut above = std::iter::successors(self.parent(at), |&at| self.parent(at));
            above.any(|at| at == id)
        };
        let parts = std::iter::once(id).chain(self.objects().filter(|at| below(*at)));
        let mut figures = parts.filter_map(|part| {
            let limbs = shapes.limbs(&self.model(part)?.asset);
            (!limbs.is_empty()).then(|| (self.world(part), limbs))
        });
        let Some((at, limbs)) = figures.next() else {
            return Vec::new();
        };
        // The game cannot stretch limbs one way only either.
        let size = (at.scale.x * at.scale.y * at.scale.z).abs().cbrt();
        let mut lines = Vec::new();
        for (shape, (turn, middle)) in limbs {
            let turn = at.rotation * DQuat::new(turn.w, turn.x, turn.y, turn.z);
            let middle = at.translation + at.rotation.rotate_vec(times(*middle, at.scale));
            lines.extend(match *shape {
                LimbShape::Capsule { radius, half } => {
                    capsule(middle, turn, radius * size, (half - radius) * size)
                }
                LimbShape::Box(half) => {
                    let place = DTransform::new(middle, turn, DVec3::splat(size));
                    cuboid(DAabb3::new(-half, half), place.to_mat4())
                }
            });
        }
        lines
    }

    pub fn spawn(&self, id: u64) -> Option<&String> {
        self.component(id, ComponentKind::Spawn, |c| c.spawn.as_ref())
    }
}

/// A physics shape as the game makes it: round shapes stay round and take the
/// largest scale across, and characters stay upright.
fn solid(collider: &Collider, at: DTransform, shapes: &impl Shapes) -> Vec<[DVec3; 2]> {
    let scale = DVec3::from_array(at.scale.to_array().map(f64::abs));
    let offset = times(DVec3::from_array(collider.offset.map(f64::from)), at.scale);
    let upright = matches!(collider.body, Body::Character { .. });
    let turn = if upright {
        DQuat::IDENTITY
    } else {
        at.rotation
    };
    let middle = at.translation + turn.rotate_vec(offset);
    match &collider.shape {
        Shape::Box(size) => {
            let half = times(DVec3::from_array(size.map(f64::from)), scale) * 0.5;
            let place = DTransform::new(middle, turn, DVec3::splat(1.0));
            cuboid(DAabb3::new(-half, half), place.to_mat4())
        }
        Shape::Sphere { radius } => ball(
            middle,
            f64::from(*radius) * scale.x.max(scale.y).max(scale.z),
        ),
        Shape::Capsule { radius, height } => {
            let radius = f64::from(*radius) * scale.x.max(scale.z);
            let straight = (f64::from(*height) * scale.y * 0.5 - radius).max(0.0);
            capsule(middle, turn, radius, straight)
        }
        // The triangles are the model's own. The box says where they are.
        Shape::Mesh(asset) => shapes.model_bounds(asset).map_or_else(Vec::new, |bounds| {
            let place = DTransform::new(middle, turn, at.scale);
            cuboid(bounds, place.to_mat4())
        }),
    }
}

/// `straight` is from the middle to where the round ends begin.
fn capsule(middle: DVec3, turn: DQuat, radius: f64, straight: f64) -> Vec<[DVec3; 2]> {
    let [x, y, z] = [DVec3::X, DVec3::Y, DVec3::Z].map(|axis| turn.rotate_vec(axis));
    let mut lines = Vec::new();
    for (side, end) in [(1.0, middle + y * straight), (-1.0, middle - y * straight)] {
        lines.extend(arc(end, x * radius, z * radius, TAU));
        for across in [x, z] {
            lines.extend(arc(end, across * radius, y * (radius * side), TAU * 0.5));
        }
    }
    for across in [x, -x, z, -z] {
        let edge = middle + across * radius;
        lines.push([edge - y * straight, edge + y * straight]);
    }
    lines
}

/// `at` is without a rotation for zones that stay upright.
fn zone_bounds(shape: ZoneShape, at: DTransform) -> Vec<[DVec3; 2]> {
    let scale = DVec3::from_array(at.scale.to_array().map(f64::abs));
    match shape {
        ZoneShape::Sphere { radius } => ball(
            at.translation,
            f64::from(radius) * scale.x.max(scale.y).max(scale.z),
        ),
        ZoneShape::Box(size) => {
            let half = times(DVec3::from_array(size.map(f64::from)), scale) * 0.5;
            let place = DTransform::new(at.translation, at.rotation, DVec3::splat(1.0));
            cuboid(DAabb3::new(-half, half), place.to_mat4())
        }
    }
}

/// Lights keep their range whatever the size of their object.
fn light_reach(light: &Light, at: DTransform) -> Vec<[DVec3; 2]> {
    let [x, y, forward] = axes(at);
    match light.kind {
        LightKind::Directional => {
            let mut lines = arrow(at, ARROW);
            for aside in [x, -x, y, -y] {
                let from = at.translation + aside * (0.25 * ARROW);
                lines.push([from, from + forward * ARROW]);
            }
            lines
        }
        LightKind::Point { range } => ball(at.translation, range.into()),
        LightKind::Spot {
            range,
            inner,
            outer,
        } => {
            let ring = |half_angle: f32| {
                let (sin, cos) = f64::from(half_angle).to_radians().sin_cos();
                let range = f64::from(range);
                (at.translation + forward * (range * cos), range * sin)
            };
            let (middle, radius) = ring(outer);
            let mut lines = arc(middle, x * radius, y * radius, TAU);
            for aside in [x, -x, y, -y] {
                lines.push([at.translation, middle + aside * radius]);
            }
            let (middle, radius) = ring(inner);
            lines.extend(arc(middle, x * radius, y * radius, TAU));
            lines
        }
    }
}

/// The space that a camera sees.
fn seen(camera: &Camera, aspect: f64, at: DTransform) -> Vec<[DVec3; 2]> {
    let [x, y, forward] = axes(at);
    let half = (f64::from(camera.fov).to_radians() * 0.5).tan();
    let corner = |distance: f32, side: [f64; 2]| {
        let distance = f64::from(distance);
        at.translation + (forward + x * (side[0] * half * aspect) + y * (side[1] * half)) * distance
    };
    let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    let mut lines = Vec::new();
    for i in 0..4 {
        let (here, next) = (corners[i], corners[(i + 1) % 4]);
        for distance in [camera.near, camera.far] {
            lines.push([corner(distance, here), corner(distance, next)]);
        }
        lines.push([corner(camera.near, here), corner(camera.far, here)]);
    }
    lines
}

/// Right, up and forward of an object. Lights, cameras and spawns face -Z.
fn axes(at: DTransform) -> [DVec3; 3] {
    [DVec3::X, DVec3::Y, -DVec3::Z].map(|axis| at.rotation.rotate_vec(axis))
}

fn arrow(at: DTransform, length: f64) -> Vec<[DVec3; 2]> {
    let [x, y, forward] = axes(at);
    let tip = at.translation + forward * length;
    let mut lines = vec![[at.translation, tip]];
    for aside in [x, -x, y, -y] {
        lines.push([tip, tip + (aside * 0.5 - forward) * (0.2 * length)]);
    }
    lines
}

/// Part of a circle around `middle`, from `from` towards `to`.
pub(super) fn arc(middle: DVec3, from: DVec3, to: DVec3, turn: f64) -> Vec<[DVec3; 2]> {
    let steps = (f64::from(CIRCLE) * turn / TAU).ceil() as u32;
    let point = |i: u32| {
        let (sin, cos) = (turn * f64::from(i) / f64::from(steps)).sin_cos();
        middle + from * cos + to * sin
    };
    (0..steps).map(|i| [point(i), point(i + 1)]).collect()
}

pub(super) fn ball(middle: DVec3, radius: f64) -> Vec<[DVec3; 2]> {
    let [x, y, z] = [DVec3::X, DVec3::Y, DVec3::Z].map(|axis| axis * radius);
    [(x, y), (y, z), (z, x)]
        .into_iter()
        .flat_map(|(a, b)| arc(middle, a, b, TAU))
        .collect()
}

fn cuboid(bounds: DAabb3, to_world: DMat4) -> Vec<[DVec3; 2]> {
    let corner = |i: usize| {
        let pick = |axis: usize, low: f64, high: f64| if i >> axis & 1 == 0 { low } else { high };
        to_world.transform_point(DVec3::new(
            pick(0, bounds.min.x, bounds.max.x),
            pick(1, bounds.min.y, bounds.max.y),
            pick(2, bounds.min.z, bounds.max.z),
        ))
    };
    (0..8)
        .flat_map(|i| (0..3).map(move |axis| (i, i | 1 << axis)))
        .filter(|(from, to)| from != to)
        .map(|(from, to)| [corner(from), corner(to)])
        .collect()
}
