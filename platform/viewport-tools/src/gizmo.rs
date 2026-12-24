//! Handles that move, rotate and scale the selection. [`Gizmo::shapes`] gives
//! the lines to draw, and hit testing uses the same lines, so a handle is
//! always exactly where it looks. A [`Drag`] works from the transform the
//! drag started with, so rounding never builds up.

use std::f64::consts::{PI, TAU};

use foundation::intersect::{DPlane, dray_plane};
use foundation::quat::DQuat;
use foundation::transform::DTransform;
use foundation::vec::DVec3;

use crate::view::View;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Move,
    Rotate,
    Scale,
}

/// Which axes the handles follow. Scaling always uses the object's own axes,
/// because stretching along any other would skew it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    World,
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub const ALL: [Self; 3] = [Self::X, Self::Y, Self::Z];

    fn others(self) -> [Self; 2] {
        match self {
            Self::X => [Self::Y, Self::Z],
            Self::Y => [Self::Z, Self::X],
            Self::Z => [Self::X, Self::Y],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    /// Move or stretch along the axis, or turn around it.
    Axis(Axis),
    /// Move or stretch along the two axes other than this one.
    Plane(Axis),
    /// Move across the screen, turn around the line of sight, or scale
    /// evenly.
    View,
}

/// Step sizes. Zero turns a step off.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Snap {
    /// World units. Moving in world space lands on this grid. Moving in local
    /// space covers whole steps from where the drag started.
    pub distance: f64,
    /// Radians.
    pub angle: f64,
    /// Steps of the scale factor.
    pub scale: f64,
}

/// One part of the gizmo, in pixels. Draw later shapes over earlier ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub handle: Handle,
    pub points: Vec<[f64; 2]>,
    /// The last point joins the first and the inside belongs to the handle.
    pub filled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gizmo {
    pub mode: Mode,
    pub space: Space,
    /// Length of an axis handle on screen, in pixels.
    pub size: f64,
    /// How far from a line the cursor still grabs it, in pixels.
    pub reach: f64,
}

impl Default for Gizmo {
    fn default() -> Self {
        Self {
            mode: Mode::Move,
            space: Space::World,
            size: 90.0,
            reach: 7.0,
        }
    }
}

/// Below this sine an axis points at the viewer, and below this cosine a plane
/// is seen from its edge. Dragging there would send objects flying.
const FORESHORTENED: f64 = 0.1;
/// Near and far edge of a plane handle, as parts of the axis length.
const PLANE: [f64; 2] = [0.28, 0.46];
/// Half the size of the centre square, as a part of the axis length.
const CENTRE: f64 = 0.09;
/// Radius of the line-of-sight ring, as a part of the axis length.
const OUTER: f64 = 1.2;
const RING: usize = 64;
/// A cursor near the horizon points this many times further away than the
/// object is. Such a drag holds its last value.
const FARTHEST: f64 = 1000.0;
/// Scaling stops here instead of flipping the object inside out.
const SMALLEST: f64 = 0.001;

/// The handles' axes, in world space.
fn basis(gizmo: &Gizmo, target: &DTransform) -> [DVec3; 3] {
    let world = [DVec3::X, DVec3::Y, DVec3::Z];
    if gizmo.space == Space::Local || gizmo.mode == Mode::Scale {
        let turn = target.rotation.normalize();
        world.map(|axis| turn.rotate_vec(axis))
    } else {
        world
    }
}

/// Two unit vectors that make a right-handed frame with `normal`.
fn across(normal: DVec3) -> [DVec3; 2] {
    let (u, v) = normal.orthonormal_perp_pair(0.9);
    if u.cross(v).dot(normal) < 0.0 {
        [v, u]
    } else {
        [u, v]
    }
}

impl Gizmo {
    /// The visible handles of an object at `target`. Handles that cannot be
    /// dragged from this side are left out. Empty behind the camera.
    pub fn shapes(&self, view: &View, target: &DTransform) -> Vec<Shape> {
        let mut shapes = Vec::new();
        let origin = target.translation;
        let Some(pixel) = view.world_per_pixel(origin) else {
            return shapes;
        };
        let length = pixel * self.size;
        let axes = basis(self, target);
        let sight = view.toward_eye(origin);
        let mut push = |handle, points: Vec<DVec3>, filled| {
            let points: Option<Vec<_>> = points.into_iter().map(|p| view.project(p)).collect();
            if let Some(points) = points {
                shapes.push(Shape {
                    handle,
                    points,
                    filled,
                });
            }
        };
        if self.mode == Mode::Rotate {
            let ring = |[u, v]: [DVec3; 2], radius: f64| {
                (0..=RING).map(move |i| {
                    let angle = TAU * i as f64 / RING as f64;
                    (u * angle.cos() + v * angle.sin()) * radius
                })
            };
            push(
                Handle::View,
                ring([view.right(), view.up()], length * OUTER)
                    .map(|p| origin + p)
                    .collect(),
                false,
            );
            for axis in Axis::ALL {
                // The far half would hide behind the object, and grabbing it
                // would turn the wrong way.
                let points: Vec<_> = ring(across(axes[axis as usize]), length).collect();
                for pair in points.windows(2) {
                    if (pair[0] + pair[1]).dot(sight) > -0.1 * length {
                        push(
                            Handle::Axis(axis),
                            vec![origin + pair[0], origin + pair[1]],
                            false,
                        );
                    }
                }
            }
            return shapes;
        }
        for axis in Axis::ALL {
            if facing(axes[axis as usize], sight) {
                let [u, v] = axis.others().map(|other| axes[other as usize] * length);
                let [near, far] = PLANE;
                let corners = [(near, near), (far, near), (far, far), (near, far)];
                push(
                    Handle::Plane(axis),
                    corners.map(|(a, b)| origin + u * a + v * b).to_vec(),
                    true,
                );
            }
        }
        for axis in Axis::ALL {
            let along = axes[axis as usize];
            if draggable(along, sight) {
                let start = origin + along * (length * CENTRE);
                push(
                    Handle::Axis(axis),
                    vec![start, origin + along * length],
                    false,
                );
            }
        }
        let [u, v] = [view.right(), view.up()].map(|side| side * (length * CENTRE));
        push(
            Handle::View,
            vec![
                origin - u - v,
                origin + u - v,
                origin + u + v,
                origin - u + v,
            ],
            true,
        );
        shapes
    }

    /// The handle under `cursor`. A handle drawn over another wins if the
    /// cursor is inside it, otherwise the nearest line does.
    pub fn hit(&self, view: &View, target: &DTransform, cursor: [f64; 2]) -> Option<Handle> {
        let mut nearest = self.reach;
        let mut hit = None;
        for shape in self.shapes(view, target).iter().rev() {
            if shape.filled {
                if inside(&shape.points, cursor) {
                    return hit.or(Some(shape.handle));
                }
                continue;
            }
            for line in shape.points.windows(2) {
                let distance = distance(cursor, line[0], line[1]);
                if distance <= nearest {
                    (nearest, hit) = (distance, Some(shape.handle));
                }
            }
        }
        hit
    }

    /// Start dragging `handle` from `cursor`. `None` if it cannot be dragged
    /// from this side.
    pub fn begin(
        &self,
        view: &View,
        target: &DTransform,
        handle: Handle,
        cursor: [f64; 2],
    ) -> Option<Drag> {
        let origin = target.translation;
        let sight = view.toward_eye(origin);
        let axes = basis(self, target);
        let (axis, track) = match (self.mode, handle) {
            (Mode::Rotate, _) => {
                let axis = match handle {
                    Handle::Axis(axis) => axes[axis as usize],
                    Handle::Plane(_) => return None,
                    Handle::View => sight,
                };
                let track = if axis.dot(sight).abs() > 0.2 {
                    Track::Turn {
                        across: across(axis),
                    }
                } else {
                    // Seen from its edge, the ring is a line. Follow the
                    // cursor along it, one radius for each radian.
                    let near = (sight - axis * sight.dot(axis)).try_normalize(1e-9)?;
                    let along = axis.cross(near);
                    let radius = self.size * view.world_per_pixel(origin)?;
                    let from = view.project(origin)?;
                    let to = view.project(origin + along * radius)?;
                    let (x, y) = (to[0] - from[0], to[1] - from[1]);
                    let square = x * x + y * y;
                    if square < 1.0 {
                        return None;
                    }
                    Track::Roll {
                        per_pixel: [x / square, y / square],
                    }
                };
                (axis, track)
            }
            (_, Handle::Axis(axis)) => {
                let along = axes[axis as usize];
                if !draggable(along, sight) {
                    return None;
                }
                // The plane through the axis that faces the viewer most.
                let normal = along.cross(sight).cross(along).try_normalize(1e-9)?;
                (along, Track::Plane { normal })
            }
            (_, Handle::Plane(axis)) => {
                let normal = axes[axis as usize];
                if !facing(normal, sight) {
                    return None;
                }
                (normal, Track::Plane { normal })
            }
            (Mode::Move, Handle::View) => (sight, Track::Plane { normal: sight }),
            (Mode::Scale, Handle::View) => (sight, Track::Slide { size: self.size }),
        };
        let mut drag = Drag {
            mode: self.mode,
            space: self.space,
            handle,
            start: *target,
            axes,
            axis,
            track,
            farthest: view.world_per_pixel(origin)? * self.size * FARTHEST,
            cursor,
            from: DVec3::ZERO,
            raw: 0.0,
            turned: 0.0,
        };
        match drag.track {
            Track::Plane { .. } => drag.from = drag.point(view, cursor)?,
            Track::Turn { .. } => drag.raw = drag.angle(view, cursor)?,
            Track::Roll { .. } | Track::Slide { .. } => {}
        }
        // Scaling divides by where the handle was grabbed.
        if drag.mode == Mode::Scale && handle != Handle::View && drag.along(drag.from).abs() < 1e-12
        {
            return None;
        }
        Some(drag)
    }
}

/// Whether an axis is long enough on screen to drag along.
fn draggable(axis: DVec3, sight: DVec3) -> bool {
    axis.cross(sight).length() > FORESHORTENED
}

/// Whether a plane is open enough on screen to drag across.
fn facing(normal: DVec3, sight: DVec3) -> bool {
    normal.dot(sight).abs() > FORESHORTENED
}

fn distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let square = dx * dx + dy * dy;
    let t = if square > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / square).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - dx * t).hypot(p[1] - a[1] - dy * t)
}

/// `corners` of a convex shape, in either direction.
fn inside(corners: &[[f64; 2]], p: [f64; 2]) -> bool {
    let side = |i: usize| {
        let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
        (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
    };
    let first = side(0);
    (1..corners.len()).all(|i| side(i) * first > 0.0)
}

fn step(value: f64, size: f64) -> f64 {
    if size > 0.0 {
        (value / size).round() * size
    } else {
        value
    }
}

#[derive(Debug, Clone, Copy)]
enum Track {
    /// Follow the cursor across this plane through the object.
    Plane { normal: DVec3 },
    /// Follow the cursor around the axis.
    Turn { across: [DVec3; 2] },
    /// Radians for each pixel to the right and down.
    Roll { per_pixel: [f64; 2] },
    /// Grow by one for each `size` pixels to the right or up.
    Slide { size: f64 },
}

/// A drag in progress. Dropping it cancels; [`Drag::start`] is the transform
/// to go back to.
#[derive(Debug, Clone)]
pub struct Drag {
    mode: Mode,
    space: Space,
    handle: Handle,
    start: DTransform,
    axes: [DVec3; 3],
    axis: DVec3,
    track: Track,
    farthest: f64,
    cursor: [f64; 2],
    from: DVec3,
    raw: f64,
    turned: f64,
}

impl Drag {
    pub fn start(&self) -> DTransform {
        self.start
    }

    pub fn handle(&self) -> Handle {
        self.handle
    }

    /// What the drag has done so far. `None` if the cursor points past the
    /// horizon; keep the previous change. Call this for every cursor event,
    /// because turning past half a circle needs the way there.
    pub fn update(&mut self, view: &View, cursor: [f64; 2], snap: Snap) -> Option<Change> {
        let change = match self.mode {
            Mode::Rotate => {
                match self.track {
                    Track::Roll { per_pixel } => {
                        self.turned = (cursor[0] - self.cursor[0]) * per_pixel[0]
                            + (cursor[1] - self.cursor[1]) * per_pixel[1];
                    }
                    _ => {
                        let now = self.angle(view, cursor)?;
                        self.turned += (now - self.raw + PI).rem_euclid(TAU) - PI;
                        self.raw = now;
                    }
                }
                Change::Rotate {
                    pivot: self.start.translation,
                    axis: self.axis,
                    angle: step(self.turned, snap.angle),
                }
            }
            Mode::Move => {
                Change::Move(self.moved(self.point(view, cursor)? - self.from, snap.distance))
            }
            Mode::Scale => {
                let factor = match self.track {
                    Track::Slide { size } => {
                        1.0 + (cursor[0] - self.cursor[0] - cursor[1] + self.cursor[1]) / size
                    }
                    _ => self.along(self.point(view, cursor)?) / self.along(self.from),
                };
                let factor = step(factor, snap.scale).max(if snap.scale > 0.0 {
                    snap.scale
                } else {
                    SMALLEST
                });
                let by = |axis| if self.moves(axis) { factor } else { 1.0 };
                Change::Scale {
                    pivot: self.start.translation,
                    axes: self.axes,
                    factors: DVec3::new(by(Axis::X), by(Axis::Y), by(Axis::Z)),
                }
            }
        };
        change.is_finite().then_some(change)
    }

    fn moves(&self, axis: Axis) -> bool {
        match self.handle {
            Handle::Axis(held) => held == axis,
            Handle::Plane(normal) => normal != axis,
            Handle::View => true,
        }
    }

    /// Keep the part of `by` that the handle allows, on the grid if there is
    /// one.
    fn moved(&self, by: DVec3, grid: f64) -> DVec3 {
        if self.handle == Handle::View && grid <= 0.0 {
            return by;
        }
        let mut total = DVec3::ZERO;
        for axis in Axis::ALL.into_iter().filter(|&axis| self.moves(axis)) {
            let along = self.axes[axis as usize];
            let amount = if self.space == Space::World {
                let from = self.start.translation.dot(along);
                step(from + by.dot(along), grid) - from
            } else {
                step(by.dot(along), grid)
            };
            total += along * amount;
        }
        total
    }

    /// Where the cursor meets the drag plane, relative to the object.
    fn point(&self, view: &View, cursor: [f64; 2]) -> Option<DVec3> {
        let normal = match self.track {
            Track::Plane { normal } => normal,
            _ => self.axis,
        };
        let ray = view.ray(cursor);
        let t = dray_plane(
            ray,
            DPlane::from_point_normal(self.start.translation, normal),
        )?;
        let point = ray.at(t) - self.start.translation;
        (point.length() <= self.farthest).then_some(point)
    }

    /// How far `point` is out along the handle.
    fn along(&self, point: DVec3) -> f64 {
        Axis::ALL
            .into_iter()
            .filter(|&axis| self.moves(axis))
            .map(|axis| point.dot(self.axes[axis as usize]))
            .sum()
    }

    fn angle(&self, view: &View, cursor: [f64; 2]) -> Option<f64> {
        let Track::Turn { across: [u, v] } = self.track else {
            return None;
        };
        let point = self.point(view, cursor)?;
        let (x, y) = (point.dot(u), point.dot(v));
        // At the very centre there is no direction.
        (x.hypot(y) > self.farthest / FARTHEST * 1e-3).then(|| y.atan2(x))
    }
}

/// What a drag does, ready to apply to every selected object.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Move(DVec3),
    /// Radians around `axis` through `pivot`.
    Rotate {
        pivot: DVec3,
        axis: DVec3,
        angle: f64,
    },
    /// Factors along `axes` for positions around `pivot`, and along each
    /// object's own axes for its size.
    Scale {
        pivot: DVec3,
        axes: [DVec3; 3],
        factors: DVec3,
    },
}

impl Change {
    /// `start` is the object's transform from before the drag.
    pub fn apply(&self, start: DTransform) -> DTransform {
        let mut to = start;
        match *self {
            Self::Move(by) => to.translation += by,
            Self::Rotate { pivot, axis, angle } => {
                let turn = DQuat::from_axis_angle(axis, angle);
                to.translation = pivot + turn.rotate_vec(start.translation - pivot);
                to.rotation = (turn * start.rotation).normalize();
            }
            Self::Scale {
                pivot,
                axes,
                factors,
            } => {
                let from = start.translation - pivot;
                to.translation = pivot;
                for (axis, factor) in axes.into_iter().zip(factors.to_array()) {
                    to.translation += axis * (from.dot(axis) * factor);
                }
                to.scale = start.scale * factors;
            }
        }
        to
    }

    fn is_finite(&self) -> bool {
        match self {
            Self::Move(by) => by.is_finite(),
            Self::Rotate { angle, .. } => angle.is_finite(),
            Self::Scale { factors, .. } => factors.is_finite(),
        }
    }
}
