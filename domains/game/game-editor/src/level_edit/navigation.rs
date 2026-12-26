//! Walkers, links and volumes of navigation: making them, their lines in the 3D view and the far
//! end of a link.

use foundation::transform::DTransform;
use foundation::vec::{DVec3, Vec3};
use live_link::level_document::{
    Body, Collider, ComponentKind, Components, Entity, NAV_GROUND, NavLink, NavSize, NavVolume,
    Shape, Walker,
};

use super::{EditError, LevelEditor};

/// The lines of one link or volume, with the area type it has.
#[derive(Debug, Clone, PartialEq)]
pub struct NavShape {
    pub id: u64,
    pub lines: Vec<[DVec3; 2]>,
    /// The name of the area type. `None` is where nobody can walk.
    pub area: Option<String>,
}

/// What a person can give an object for navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKind {
    Walker,
    Link,
    Volume,
}

/// The walker that a level gets with its first one.
pub const WALKER_SIZE: NavSize = NavSize {
    name: None,
    radius: 0.4,
    height: 1.8,
    climb: 0.35,
    slope: 50.0,
    cell: None,
};
/// How fast a new walker goes, in metres a second.
const SPEED: f32 = 3.5;
/// The mass of the body that a new walker gets, in kilograms.
const MASS: f32 = 70.0;
/// Tokens of steps that this module puts together, apart from those of the controls.
pub(super) const TOKENS: u64 = 1 << 63;

/// A link to two metres ahead, both ways.
pub fn new_link() -> NavLink {
    NavLink {
        end: [2.0, 0.0, 0.0],
        one_way: false,
        area: None,
        cost: 0.0,
    }
}

/// A box of two metres that nobody can walk through.
pub fn new_volume() -> NavVolume {
    NavVolume {
        size: [2.0; 3],
        area: None,
    }
}

impl LevelEditor {
    pub fn walker(&self, id: u64) -> Option<&Walker> {
        self.component(id, ComponentKind::Walker, |c| c.walker.as_ref())
    }

    pub fn nav_link(&self, id: u64) -> Option<&NavLink> {
        self.component(id, ComponentKind::NavLink, |c| c.nav_link.as_ref())
    }

    pub fn nav_volume(&self, id: u64) -> Option<&NavVolume> {
        self.component(id, ComponentKind::NavVolume, |c| c.nav_volume.as_ref())
    }

    /// Give the selected objects a part of navigation, as one step. A level that had no
    /// navigation gets it, and a walker without a body gets a capsule that fits its size.
    pub fn add_navigation_part(&mut self, kind: NavKind) -> Result<(), EditError> {
        self.as_authored(|editor| editor.navigation_part_here(kind))
    }

    fn navigation_part_here(&mut self, kind: NavKind) -> Result<(), EditError> {
        let ids: Vec<u64> = self.selection().iter().copied().collect();
        if ids.is_empty() {
            return Ok(());
        }
        let token = TOKENS | self.revision();
        if self.level().world.navigation.is_empty() {
            self.edit_live("Add Part", token, |tx| {
                tx.world().navigation = vec![WALKER_SIZE];
                Ok(())
            })?;
        }
        let size = self.level().world.navigation[0].clone();
        let scales: Vec<(u64, DVec3)> =
            (ids.iter()).map(|&id| (id, self.world(id).scale)).collect();
        let done = self.change_components("Add Part", Some(token), &ids, |id, parts| {
            let scale = scales.iter().find(|(known, _)| *known == id);
            let scale = scale.map_or(DVec3::splat(1.0), |&(_, scale)| scale);
            give(parts, kind, &size, scale);
        });
        if done.is_err() {
            self.take_back(token);
        }
        done
    }

    /// Put a new link into the level, as one step.
    pub fn add_link(&mut self, at: Vec3) -> Result<u64, EditError> {
        let parts = Components {
            nav_link: Some(new_link()),
            ..Components::default()
        };
        self.add_to_navigation("Nav Link", parts, at)
    }

    /// Put a new volume into the level, as one step.
    pub fn add_volume(&mut self, at: Vec3) -> Result<u64, EditError> {
        let parts = Components {
            nav_volume: Some(new_volume()),
            ..Components::default()
        };
        self.add_to_navigation("Nav Volume", parts, at)
    }

    fn add_to_navigation(
        &mut self,
        name: &str,
        parts: Components,
        at: Vec3,
    ) -> Result<u64, EditError> {
        let mut entity = Entity::new(name, parts);
        entity.transform.translation = at;
        self.edit(&format!("Add {name}"), |tx| {
            if tx.level().world.navigation.is_empty() {
                tx.world().navigation = vec![WALKER_SIZE];
            }
            let id = tx.new_id()?;
            tx.put_entity(id, Some(entity));
            tx.select([id]);
            Ok(id)
        })
    }

    /// Where a link leads, in the level.
    pub fn link_end(&self, id: u64) -> Option<DVec3> {
        let link = self.nav_link(id)?;
        Some(end_of(link, self.world(id)))
    }

    /// Lead a link to a place in the level. Steps with the same `token` are one.
    pub fn set_link_end(&mut self, id: u64, to: DVec3, token: u64) -> Result<(), EditError> {
        let at = self.world(id);
        let turned = at.rotation.conjugate().rotate_vec(to - at.translation);
        // Nothing can be said along an axis that was squashed to nothing.
        let share = |length: f64, scale: f64| if scale == 0.0 { 0.0 } else { length / scale };
        let end = [
            share(turned.x, at.scale.x) as f32,
            share(turned.y, at.scale.y) as f32,
            share(turned.z, at.scale.z) as f32,
        ];
        self.change_components("Move Link End", Some(token), &[id], |_, parts| {
            if let Some(link) = &mut parts.nav_link {
                link.end = end;
            }
        })
    }

    /// Every link and volume of the level, to colour them by area.
    pub fn navigation_shapes(&self) -> Vec<NavShape> {
        let mut shapes = Vec::new();
        for id in self.objects() {
            let at = self.world(id);
            if let Some(link) = self.nav_link(id) {
                let area = link.area.clone();
                shapes.push(NavShape {
                    id,
                    lines: arc(at.translation, end_of(link, at), link.one_way),
                    area: Some(area.unwrap_or_else(|| NAV_GROUND.to_owned())),
                });
            }
            if let Some(volume) = self.nav_volume(id) {
                shapes.push(NavShape {
                    id,
                    lines: upright_box(volume, at),
                    area: volume.area.clone(),
                });
            }
        }
        shapes
    }

    /// The lines of the link and the volume of an object.
    pub(super) fn navigation_lines(&self, id: u64) -> Vec<[DVec3; 2]> {
        let mut lines = Vec::new();
        let at = self.world(id);
        if let Some(link) = self.nav_link(id) {
            lines.extend(arc(at.translation, end_of(link, at), link.one_way));
        }
        if let Some(volume) = self.nav_volume(id) {
            lines.extend(upright_box(volume, at));
        }
        lines
    }
}

fn give(parts: &mut Components, kind: NavKind, size: &NavSize, scale: DVec3) {
    match kind {
        NavKind::Walker => {
            parts.walker.get_or_insert_with(|| Walker::new(SPEED));
            if parts.collider.is_none() {
                // The size of the capsule is set before the scale of the object.
                let across = scale.x.abs().max(scale.z.abs()).max(1.0e-3) as f32;
                let up = (scale.y.abs().max(1.0e-3)) as f32;
                let radius = size.radius / across;
                let height = (size.height / up).max(2.0 * radius);
                let shape = Shape::Capsule { radius, height };
                let mut collider = Collider::new(shape, Body::Character { mass: MASS });
                // Models stand on their origin.
                if parts.model.is_some() {
                    collider.offset = [0.0, height / 2.0, 0.0];
                }
                parts.collider = Some(collider);
            }
        }
        NavKind::Link => {
            parts.nav_link.get_or_insert_with(new_link);
        }
        NavKind::Volume => {
            parts.nav_volume.get_or_insert_with(new_volume);
        }
    }
}

fn end_of(link: &NavLink, at: DTransform) -> DVec3 {
    let end = DVec3::from_array(link.end.map(f64::from));
    let scaled = DVec3::new(end.x * at.scale.x, end.y * at.scale.y, end.z * at.scale.z);
    at.translation + at.rotation.rotate_vec(scaled)
}

/// A bow from the start to the end, with a point at each end that it can be entered towards.
fn arc(from: DVec3, to: DVec3, one_way: bool) -> Vec<[DVec3; 2]> {
    const PIECES: u32 = 16;
    let length = (to - from).length();
    let rise = (length * 0.25).clamp(0.2, 2.0);
    let at = |t: f64| from.lerp(to, t) + DVec3::Y * (4.0 * rise * t * (1.0 - t));
    let mut lines: Vec<[DVec3; 2]> = (0..PIECES)
        .map(|i| {
            let t = |i: u32| f64::from(i) / f64::from(PIECES);
            [at(t(i)), at(t(i + 1))]
        })
        .collect();
    let mut head = |tip: DVec3, back: DVec3| {
        let Some(along) = (tip - back).try_normalize(1e-9) else {
            return;
        };
        let side = along
            .cross(DVec3::Y)
            .try_normalize(1e-9)
            .unwrap_or(DVec3::X);
        let size = (length * 0.1).clamp(0.1, 0.35);
        for side in [side, -side] {
            lines.push([tip, tip - along * size + side * (size * 0.5)]);
        }
    };
    head(to, at(0.9));
    if !one_way {
        head(from, at(0.1));
    }
    lines
}

/// The edges of a volume, which turns with its object around the vertical only.
fn upright_box(volume: &NavVolume, at: DTransform) -> Vec<[DVec3; 2]> {
    let half = DVec3::new(
        f64::from(volume.size[0]) * at.scale.x.abs(),
        f64::from(volume.size[1]) * at.scale.y.abs(),
        f64::from(volume.size[2]) * at.scale.z.abs(),
    ) * 0.5;
    let forward = at.rotation.rotate_vec(DVec3::Z);
    let turn = foundation::quat::DQuat::from_axis_angle(DVec3::Y, forward.x.atan2(forward.z));
    let corner = |i: usize| {
        let side = |axis: usize, half: f64| if i >> axis & 1 == 0 { -half } else { half };
        let local = DVec3::new(side(0, half.x), side(1, half.y), side(2, half.z));
        at.translation + turn.rotate_vec(local)
    };
    (0..8)
        .flat_map(|i| (0..3).map(move |axis| (i, i | 1 << axis)))
        .filter(|(from, to)| from != to)
        .map(|(from, to)| [corner(from), corner(to)])
        .collect()
}
