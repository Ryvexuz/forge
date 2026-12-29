//! Joints, vehicles and wheels: making them, their lines in the 3D view, and what they point at.

use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::sync::Arc;

use foundation::aabb::DAabb3;
use foundation::transform::{DTransform, Transform};
use foundation::vec::{DVec3, Vec3};
use live_link::level_document::{
    Body, Collider, ComponentKind, Components, Content, Entity, Joint, JointKind,
    MAX_AUTHORED_ENTITY_ID, Rides, Sequence, Shape, Vehicle, Wheel,
};

use super::marks::{arc, ball};
use super::{EditError, LevelEditor, Shapes, times};

/// The mass of something that gets a joint and had no body, in kilograms.
const MASS: f32 = 20.0;
/// The mass of a new vehicle, in kilograms.
const CAR: f32 = 1200.0;
/// The sides of a new vehicle without a model, in metres.
const BODY: DVec3 = DVec3::new(1.8, 0.6, 4.0);
/// The radius of a new wheel, as a part of the length of its vehicle.
const RADIUS: f64 = 0.0875;

/// Every joint that can point at entities of the level.
pub(super) fn joints_mut(entity: &mut Entity) -> Vec<&mut Option<Joint>> {
    match &mut entity.content {
        Content::Own(components) => vec![&mut Arc::make_mut(components).joint],
        Content::Instance(instance) => (instance.overrides.values_mut())
            .map(|change| &mut change.set.joint)
            .collect(),
    }
}

/// Every ride along the path of another entity of the level.
pub(super) fn rides_mut(entity: &mut Entity) -> Vec<&mut Option<Rides>> {
    match &mut entity.content {
        Content::Own(components) => vec![&mut Arc::make_mut(components).rides],
        Content::Instance(instance) => (instance.overrides.values_mut())
            .map(|change| &mut change.set.rides)
            .collect(),
    }
}

/// The same for a ride as [`detach`] for a joint.
pub(super) fn detach_ride(rides: &mut Option<Rides>, nodes: &BTreeMap<u64, u32>) -> Option<Rides> {
    let node = rides.as_ref().and_then(|rides| nodes.get(&rides.path));
    match (rides.as_mut(), node) {
        (Some(rides), Some(&node)) => {
            rides.path = node.into();
            None
        }
        _ => rides.take(),
    }
}

/// Every cutscene whose roles can point at entities of the level.
pub(super) fn sequences_mut(entity: &mut Entity) -> Vec<&mut Sequence> {
    match &mut entity.content {
        Content::Own(components) => (Arc::make_mut(components).sequence.iter_mut()).collect(),
        Content::Instance(instance) => (instance.overrides.values_mut())
            .filter_map(|change| change.set.sequence.as_mut())
            .collect(),
    }
}

/// The same for a cutscene as [`detach`] for a joint.
pub(super) fn detach_roles(
    scene: &mut Option<Sequence>,
    nodes: &BTreeMap<u64, u32>,
) -> Option<Sequence> {
    let inside = |scene: &Sequence| scene.roles.values().all(|id| nodes.contains_key(id));
    if !scene.as_ref().is_some_and(inside) {
        return scene.take();
    }
    for role in scene.iter_mut().flat_map(|scene| scene.roles.values_mut()) {
        if let Some(&node) = nodes.get(role) {
            *role = node.into();
        }
    }
    None
}

/// Lead a joint inside a prefab to its nodes. One that also holds something outside belongs to the
/// copy, and is handed back.
pub(super) fn detach(joint: &mut Option<Joint>, nodes: &BTreeMap<u64, u32>) -> Option<Joint> {
    let inside = |joint: &Joint| joint.links().all(|id| nodes.contains_key(&id));
    if !joint.as_ref().is_some_and(inside) {
        return joint.take();
    }
    for link in joint.iter_mut().flat_map(Joint::links_mut) {
        if let Some(&node) = nodes.get(link) {
            *link = node.into();
        }
    }
    None
}

impl LevelEditor {
    pub fn joint(&self, id: u64) -> Option<&Joint> {
        self.component(id, ComponentKind::Joint, |c| c.joint.as_ref())
    }

    pub fn sequence(&self, id: u64) -> Option<&Sequence> {
        self.component(id, ComponentKind::Sequence, |c| c.sequence.as_ref())
    }

    pub fn vehicle(&self, id: u64) -> Option<&Vehicle> {
        self.component(id, ComponentKind::Vehicle, |c| c.vehicle.as_ref())
    }

    pub fn wheel(&self, id: u64) -> Option<&Wheel> {
        self.component(id, ComponentKind::Wheel, |c| c.wheel.as_ref())
    }

    /// Whether physics lets an object fall.
    fn falls(&self, id: u64) -> bool {
        matches!(
            self.collider(id),
            Some(Collider {
                body: Body::Dynamic { .. },
                ..
            })
        )
    }

    /// Join two selected objects to each other, or each selected one to the world, as one step.
    /// Whatever cannot fall yet becomes something that can.
    pub fn join_selected(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        self.as_authored(|editor| editor.join_here(shapes))
    }

    fn join_here(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        let ids: Vec<u64> = self.selection().iter().copied().collect();
        let (ids, to) = match ids[..] {
            // What falls hangs on what does not. Of two alike, the newer one hangs on the older.
            [a, b] if self.falls(a) && !self.falls(b) => (vec![a], Some(b)),
            [a, b] => (vec![b], Some(a)),
            _ => (ids, None),
        };
        let token = super::navigation::TOKENS | self.revision();
        let done = self.change_components("Join", Some(token), &ids, |_, parts| {
            if parts.joint.is_none() {
                parts.joint = Some(Joint {
                    to,
                    ..Joint::new(JointKind::Fixed)
                });
                make_fall(parts, MASS, shapes);
            }
        });
        let done = done.and_then(|()| {
            let bare = to.filter(|to| self.collider(*to).is_none());
            let bare: Vec<u64> = bare.into_iter().collect();
            // It has to be something that can be held on to, and may well stand still.
            self.change_components("Join", Some(token), &bare, |_, parts| {
                let (shape, offset) = around(parts, shapes);
                let mut collider = Collider::new(shape, Body::Static);
                collider.offset = offset;
                parts.collider = Some(collider);
            })
        });
        if done.is_err() {
            self.take_back(token);
        }
        done
    }

    /// Make every selected object a vehicle, as one step. What is right below it and called a
    /// wheel becomes one. If there is none, it gets four.
    pub fn make_vehicles(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        self.as_authored(|editor| editor.vehicles_here(shapes))
    }

    fn vehicles_here(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        let ids: Vec<u64> = self.selection().iter().copied().collect();
        let own = |id: &u64| {
            let entity = self.level().entities.get(id);
            entity.is_some_and(|entity| matches!(entity.content, Content::Own(_)))
        };
        if !ids.iter().all(own) {
            return super::refused("unpack the prefab copy first, to give it wheels");
        }
        let mut plans = Vec::new();
        for &id in &ids {
            let below: Vec<u64> = (self.level().entities.iter())
                .filter(|(_, entity)| entity.parent == Some(id))
                .map(|(&id, _)| id)
                .collect();
            let there = below.iter().any(|&id| self.wheel(id).is_some());
            let named = |id: &u64| {
                let name = self.name(*id).unwrap_or_default().to_lowercase();
                ["wheel", "tire", "tyre"].iter().any(|w| name.contains(w))
            };
            let found: Vec<(u64, f64, f32)> = (below.iter().filter(|id| named(id)))
                .map(|&id| {
                    let along = self.local(id).map_or(0.0, |at| at.translation.z);
                    let bounds = shapes.bounds(self, id);
                    let across = bounds.map_or(0.0, |b| {
                        let size = b.max - b.min;
                        size.y.max(size.z)
                    });
                    (id, f64::from(along), (across * 0.5) as f32)
                })
                .collect();
            plans.push((id, there, found, self.world(id).scale));
        }
        self.edit("Make Vehicle", |tx| {
            for (id, there, found, scale) in plans {
                let entity = tx.entity(id)?;
                let Content::Own(parts) = &mut entity.content else {
                    continue;
                };
                let parts = Arc::make_mut(parts);
                parts.vehicle.get_or_insert_default();
                make_fall(parts, CAR, shapes);
                let place = parts.collider.as_ref().and_then(|collider| {
                    let Shape::Box(sides) = collider.shape else {
                        return None;
                    };
                    let half = DVec3::from_array(sides.map(f64::from)) * 0.5;
                    let middle = DVec3::from_array(collider.offset.map(f64::from));
                    Some(DAabb3::new(middle - half, middle + half))
                });
                if there {
                    continue;
                }
                if found.is_empty() {
                    let place = place.unwrap_or(DAabb3::new(BODY * -0.5, BODY * 0.5));
                    for (entity, along) in new_wheels(id, place, scale) {
                        let id = tx.new_id()?;
                        let mut entity = entity;
                        entity.content = Content::Own(Arc::new(rolls(along, None)));
                        tx.put_entity(id, Some(entity));
                    }
                    continue;
                }
                let count = found.len() as f64;
                let middle = found.iter().map(|(_, along, _)| along).sum::<f64>() / count;
                for (wheel, along, radius) in found {
                    if let Content::Own(parts) = &mut tx.entity(wheel)?.content {
                        let parts = Arc::make_mut(parts);
                        let radius = Some(radius).filter(|radius| *radius > 0.0);
                        parts.wheel = rolls(along - middle, radius).wheel;
                        // It finds the ground by itself.
                        parts.collider = None;
                    }
                }
            }
            Ok(())
        })
    }

    /// Take a vehicle apart: nothing below it is a wheel any more either. One step.
    pub fn remove_vehicles(&mut self) -> Result<(), EditError> {
        let ids: Vec<u64> = self.selection().iter().copied().collect();
        let mut all: Vec<u64> = (self.objects())
            .filter(|&id| self.wheel(id).is_some())
            .filter(|&id| self.parent(id).is_some_and(|above| ids.contains(&above)))
            .collect();
        all.extend(&ids);
        self.change_components("Remove Vehicle", None, &all, |id, parts| {
            if ids.contains(&id) {
                parts.vehicle = None;
            }
            parts.wheel = None;
        })
    }

    /// Give every selected object a wheel, as large as its model.
    pub fn make_wheels(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        self.as_authored(|editor| editor.wheels_here(shapes))
    }

    fn wheels_here(&mut self, shapes: &impl Shapes) -> Result<(), EditError> {
        let ids: Vec<u64> = self.selection().iter().copied().collect();
        self.change_components("Add Part", None, &ids, |_, parts| {
            if parts.wheel.is_none() {
                let mut wheel = Wheel::default();
                let model = parts.model.as_ref();
                if let Some(bounds) = model.and_then(|model| shapes.model_bounds(&model.asset)) {
                    let size = bounds.max - bounds.min;
                    wheel.radius = (size.y.max(size.z) * 0.5) as f32;
                }
                parts.wheel = Some(wheel);
                parts.collider = None;
            }
        })
    }

    /// The lines of what an object holds or drives on.
    pub(super) fn moving_lines(&self, id: u64, shapes: &impl Shapes) -> Vec<[DVec3; 2]> {
        let mut lines = Vec::new();
        if let Some(joint) = self.joint(id) {
            self.joint_lines(id, joint, shapes, &mut lines);
        }
        if let Some(wheel) = self.wheel(id) {
            let at = self.world(id);
            let size = at.scale.y.abs().max(at.scale.z.abs());
            let radius = f64::from(wheel.radius) * size;
            let [y, z] = [DVec3::Y, DVec3::Z].map(|axis| at.rotation.rotate_vec(axis));
            lines.extend(arc(at.translation, y * radius, z * radius, TAU));
            let up = y * (f64::from(wheel.travel) * size);
            lines.push([at.translation, at.translation + up]);
        }
        if self.vehicle(id).is_some() {
            // An arrow on the ground of the vehicle, to where its front is.
            let at = self.world(id);
            let bounds = shapes.bounds(self, id);
            let half = bounds.map_or(BODY.z * 0.5, |b| -b.min.z * at.scale.z.abs());
            let [x, forward] = [DVec3::X, -DVec3::Z].map(|axis| at.rotation.rotate_vec(axis));
            let from = at.translation + forward * half;
            let tip = from + forward;
            lines.push([from, tip]);
            lines.extend([x, -x].map(|side| [tip, tip + (side * 0.6 - forward) * 0.3]));
        }
        lines
    }

    fn joint_lines(
        &self,
        id: u64,
        joint: &Joint,
        shapes: &impl Shapes,
        lines: &mut Vec<[DVec3; 2]>,
    ) {
        let own = self.world(id);
        let point = |local: [f32; 3]| at(own, local);
        let middle = |id: u64| {
            let place = self.world(id);
            let bounds = shapes.bounds(self, id);
            let middle = bounds.map_or(DVec3::ZERO, |b| (b.min + b.max) * 0.5);
            place.translation + place.rotation.rotate_vec(times(middle, place.scale))
        };
        let anchor = point(joint.at);
        let held = middle(joint.of.unwrap_or(id));
        if joint.of.is_some() {
            lines.push([anchor, held]);
        }
        let turned = |axis: [f32; 3]| {
            let axis = own
                .rotation
                .rotate_vec(DVec3::from_array(axis.map(f64::from)));
            axis.try_normalize(1e-9).unwrap_or(DVec3::Y)
        };
        // How large to draw what has no size.
        let far = (held - anchor).length().clamp(0.25, 2.0);
        let to = joint.to.map(middle);
        let mut end_at = None;
        match &joint.kind {
            JointKind::Fixed => {
                for axis in [DVec3::X, DVec3::Y, DVec3::Z] {
                    let axis = own.rotation.rotate_vec(axis) * (far * 0.2);
                    lines.push([anchor - axis, anchor + axis]);
                }
            }
            JointKind::Ball(limits) => {
                lines.extend(ball(anchor, far * 0.15));
                if let Some(limits) = limits {
                    let axis = turned(limits.axis);
                    let (x, y) = across(axis, held - anchor);
                    let (sin, cos) = f64::from(limits.swing).to_radians().sin_cos();
                    let (ring, radius) = (anchor + axis * (far * cos), far * sin);
                    lines.push([anchor, anchor + axis * far]);
                    lines.extend(arc(ring, x * radius, y * radius, TAU));
                    for side in [x, -x, y, -y] {
                        lines.push([anchor, ring + side * radius]);
                    }
                }
            }
            JointKind::Hinge(guide) => {
                let axis = turned(guide.axis);
                lines.push([anchor - axis * (far * 0.6), anchor + axis * (far * 0.6)]);
                let (x, y) = across(axis, held - anchor);
                let [low, high] = match guide.limits {
                    Some(limits) => limits.map(|limit| f64::from(limit).to_radians()),
                    None => [0.0, TAU],
                };
                let turn = |angle: f64| (x * angle.cos() + y * angle.sin()) * far;
                let quarter = |angle: f64| (y * angle.cos() - x * angle.sin()) * far;
                lines.extend(arc(anchor, turn(low), quarter(low), high - low));
                if guide.limits.is_some() {
                    lines.extend([low, high].map(|end| [anchor, anchor + turn(end)]));
                }
            }
            JointKind::Slider(guide) => {
                let axis = turned(guide.axis);
                let (x, y) = across(axis, DVec3::X);
                let [low, high] = guide.limits.map_or([-far, far], |l| l.map(f64::from));
                let ends = [low, high].map(|way| held + axis * way);
                lines.push(ends);
                for (end, back) in ends.into_iter().zip([axis, -axis]) {
                    for side in [x, -x, y, -y] {
                        let side = side * (far * 0.15);
                        // An end that stops it is flat, and one that does not is an arrow.
                        let from = match guide.limits {
                            Some(_) => end,
                            None => end + side + back * (far * 0.2),
                        };
                        lines.push([
                            from,
                            if guide.limits.is_some() {
                                end + side
                            } else {
                                end
                            },
                        ]);
                    }
                }
            }
            JointKind::Rope { end, .. } => {
                end_at = Some(point(*end));
                lines.push([anchor, point(*end)]);
            }
            JointKind::Spring { end, .. } => {
                const TURNS: u32 = 12;
                let end = point(*end);
                end_at = Some(end);
                let (x, _) = across(end - anchor, DVec3::X);
                let wide = (end - anchor).length() * 0.05;
                let bend = |i: u32| {
                    let along = anchor.lerp(end, f64::from(i) / f64::from(TURNS));
                    let side = match i {
                        0 | TURNS => 0.0,
                        i if i % 2 == 0 => wide,
                        _ => -wide,
                    };
                    along + x * side
                };
                lines.extend((0..TURNS).map(|i| [bend(i), bend(i + 1)]));
            }
        }
        if let Some(to) = to {
            lines.push([end_at.unwrap_or(anchor), to]);
        }
    }
}

/// A place in the space of an object.
fn at(own: DTransform, local: [f32; 3]) -> DVec3 {
    let local = times(DVec3::from_array(local.map(f64::from)), own.scale);
    own.translation + own.rotation.rotate_vec(local)
}

/// Two directions across an axis, the first towards `near` if that is not along the axis. Turning
/// left about the axis goes from the first to the second.
fn across(axis: DVec3, near: DVec3) -> (DVec3, DVec3) {
    let axis = axis.try_normalize(1e-12).unwrap_or(DVec3::Y);
    let x = [near, DVec3::X, DVec3::Z]
        .into_iter()
        .find_map(|way| (way - axis * way.dot(axis)).try_normalize(1e-6))
        .unwrap_or(DVec3::X);
    (x, axis.cross(x))
}

/// The box around the model of an object, or of a metre without one, and where its middle is.
fn around(parts: &Components, shapes: &impl Shapes) -> (Shape, [f32; 3]) {
    let model = parts.model.as_ref();
    let bounds = model.and_then(|model| shapes.model_bounds(&model.asset));
    let Some(bounds) = bounds else {
        return (Shape::Box([1.0; 3]), [0.0; 3]);
    };
    let narrow = |v: DVec3| v.to_array().map(|v| v as f32);
    let sides = narrow(bounds.max - bounds.min).map(|side| side.max(0.001));
    (Shape::Box(sides), narrow((bounds.min + bounds.max) * 0.5))
}

/// Lets physics move something. A shape that it has stays if it can.
fn make_fall(parts: &mut Components, mass: f32, shapes: &impl Shapes) {
    let (shape, offset) = around(parts, shapes);
    let body = Body::Dynamic { mass };
    match &mut parts.collider {
        None => {
            let shape = match (&parts.model, parts.vehicle) {
                (None, Some(_)) => Shape::Box(BODY.to_array().map(|side| side as f32)),
                _ => shape,
            };
            let mut collider = Collider::new(shape, body);
            collider.offset = offset;
            parts.collider = Some(collider);
        }
        Some(collider) => {
            if matches!(collider.shape, Shape::Mesh(_)) {
                // Triangles cannot fall.
                (collider.shape, collider.offset) = (shape, offset);
            }
            if !matches!(collider.body, Body::Dynamic { .. }) {
                collider.body = body;
            }
        }
    }
}

/// A wheel at the front, which is where `along` is below zero, steers. One at the back drives.
fn rolls(along: f64, radius: Option<f32>) -> Components {
    let front = along < 0.0;
    let mut wheel = Wheel {
        steered: front,
        driven: !front,
        braked: true,
        ..Wheel::default()
    };
    wheel.radius = radius.unwrap_or(wheel.radius);
    Components {
        wheel: Some(wheel),
        ..Components::default()
    }
}

/// Four wheels at the lower edges of a box, round even if the vehicle is stretched.
fn new_wheels(vehicle: u64, place: DAabb3, scale: DVec3) -> impl Iterator<Item = (Entity, f64)> {
    debug_assert!(vehicle <= MAX_AUTHORED_ENTITY_ID);
    let middle = (place.min + place.max) * 0.5;
    let half = (place.max - place.min) * 0.5;
    let length = half.z * 2.0 * scale.z.abs();
    let size = (length * RADIUS / f64::from(Wheel::default().radius)).max(0.05);
    let share = move |scale: f64| (size / scale.abs().max(1.0e-6)) as f32;
    let names = [
        ("Wheel front left", -1.0, -1.0),
        ("Wheel front right", 1.0, -1.0),
        ("Wheel rear left", -1.0, 1.0),
        ("Wheel rear right", 1.0, 1.0),
    ];
    names.into_iter().map(move |(name, side, along)| {
        let at = middle + DVec3::new(half.x * side, -half.y, half.z * 0.65 * along);
        let mut entity = Entity::new(name, Components::default());
        entity.parent = Some(vehicle);
        entity.transform = Transform {
            translation: at.into(),
            scale: Vec3::new(share(scale.x), share(scale.y), share(scale.z)),
            ..Transform::IDENTITY
        };
        (entity, along)
    })
}
