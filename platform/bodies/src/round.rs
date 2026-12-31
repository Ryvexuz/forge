//! Cylinders and cones that are really round, so that they roll without steps.
//!
//! What touches what is found with hulls that stand in for them, turned about their axis until the
//! part that touches is exact; see `collide/rolling.rs`. Rays, spheres and mass are exact. What moves
//! fast and what asks for distances takes [`Round::hull`], which lies around it: nothing gets into it, and
//! where that has a corner it is 0.3 % of the radius wider.

use std::sync::Arc;

use foundation::vec::DVec3;

use crate::hull::{Hull, LEAST_THICKNESS};
use crate::math::{Aabb, Mat3, Pose, Quat, Vec3, sin_cos, unit, usable, usable_vec};
use crate::shape::{Mass, Shape, ShapeError};

/// Sides of the hulls that are turned to where it touches.
pub(crate) const SIDES: usize = 16;

/// What differs from round by less than this part of its width still is.
const OVAL: f32 = 1e-3;

/// The shortest turn that takes `y` to a way of length one.
fn from_y_to(way: Vec3) -> Quat {
    let w = 1.0 + way.y;
    if w < 1e-6 {
        return Quat::new(0.0, 1.0, 0.0, 0.0);
    }
    unit(Quat::new(w, way.z, 0.0, -way.x))
}

/// A cylinder, a cone, or a cone without its tip. Never changed once built.
#[derive(Debug, Clone, PartialEq)]
pub struct Round {
    /// Radius at the lower and at the upper end; one may be zero.
    pub bottom: f32,
    pub top: f32,
    pub half_height: f32,
    /// Its axis is the y axis of this pose, and half of its height is on each side of zero.
    pub pose: Pose,
    /// With its corners on the rims, the first two towards +x; and with sides that touch it from
    /// outside, one of them towards +x. Without the pose.
    pub(crate) inner: Arc<Hull>,
    pub(crate) outer: Arc<Hull>,
    /// Around it and close enough where nothing rests or rolls, with the pose.
    pub hull: Arc<Hull>,
}

impl Round {
    pub fn cylinder(radius: f32, half_height: f32, pose: Pose) -> Result<Self, ShapeError> {
        Self::new(radius, radius, half_height, pose)
    }

    /// With its tip up.
    pub fn cone(radius: f32, half_height: f32, pose: Pose) -> Result<Self, ShapeError> {
        Self::new(radius, 0.0, half_height, pose)
    }

    pub fn new(bottom: f32, top: f32, half_height: f32, pose: Pose) -> Result<Self, ShapeError> {
        let turn = pose.turn;
        let fine = [bottom, top, half_height, turn.w, turn.x, turn.y, turn.z]
            .iter()
            .all(|&v| usable(v));
        if !fine || !usable_vec(pose.at) {
            return Err(ShapeError::NotFinite);
        }
        // An end is a tip or has some width.
        let thin = |r: f32| r < LEAST_THICKNESS && r != 0.0;
        if half_height < LEAST_THICKNESS || thin(bottom) || thin(top) || bottom.max(top) == 0.0 {
            return Err(ShapeError::TooThin);
        }
        let hull = |sides: usize, first: f32, wider: f32, pose: &Pose| {
            let part = 2.0 * std::f32::consts::PI / sides as f32;
            let (mut corners, mut faces) = (Vec::new(), vec![Vec::new(); sides]);
            // Against the clock seen from above, so the lower end is listed backwards.
            for (radius, y) in [(bottom, -half_height), (top, half_height)] {
                let from = corners.len() as u8;
                let count = if radius > 0.0 { sides } else { 1 };
                for i in 0..count {
                    let (sin, cos) = sin_cos((i as f32 + first) * part);
                    let r = radius * wider;
                    corners.push(pose.point(Vec3::new(r * cos, y, -r * sin)));
                }
                let around = |i: usize| from + (i % count) as u8;
                for (i, side) in faces.iter_mut().take(sides).enumerate() {
                    if y < 0.0 {
                        side.push(around(i));
                        side.push(around(i + 1));
                    } else {
                        side.push(around(i + 1));
                        side.push(around(i));
                    }
                    // Both are the tip.
                    if count == 1 {
                        side.pop();
                    }
                }
                if count > 1 && y < 0.0 {
                    faces.push((0..count).rev().map(around).collect());
                } else if count > 1 {
                    faces.push((0..count).map(around).collect());
                }
            }
            Hull::from_faces(corners, &faces).map(Arc::new)
        };
        let half_side = std::f32::consts::PI / SIDES as f32;
        Ok(Self {
            bottom,
            top,
            half_height,
            pose,
            inner: hull(SIDES, 0.0, 1.0, &Pose::IDENTITY)?,
            outer: hull(SIDES, 0.5, 1.0 / sin_cos(half_side).1, &Pose::IDENTITY)?,
            hull: hull(42, 0.5, 1.0 / sin_cos(std::f32::consts::PI / 42.0).1, &pose)?,
        })
    }

    /// The same shape stretched by `scale` along the axes of the space it is in, where negative numbers
    /// mirror it, and then put into `pose`. If it is no longer round, which only an even scale or one
    /// along its axis leaves it, it becomes a hull around the oval.
    pub fn scaled(&self, scale: Vec3, pose: &Pose) -> Result<Shape, ShapeError> {
        let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|way| self.pose.way(way) * scale);
        let (wide, long) = (x.length(), y.length());
        let near = |a: f32, b: f32| (a - b).abs() <= OVAL * b;
        let square = |a: Vec3, b: Vec3| a.dot(b).abs() <= OVAL * a.length() * b.length();
        if !(near(z.length(), wide) && square(x, z) && square(x, y) && square(z, y)) {
            return self
                .hull
                .scaled(scale, pose)
                .map(|h| Shape::Hull(Arc::new(h)));
        }
        let (Some(axis), at) = (y.try_normalize(0.0), self.pose.at * scale) else {
            return Err(ShapeError::TooThin);
        };
        let place = pose.then(&Pose::new(at, from_y_to(axis)));
        let round = Self::new(
            self.bottom * wide,
            self.top * wide,
            self.half_height * long,
            place,
        );
        round.map(|r| Shape::Round(Arc::new(r)))
    }

    /// Its radius at some height, the change of that for each metre up, and the cosine of how much its
    /// side leans.
    pub(crate) fn side(&self, y: f32) -> (f32, f32, f32) {
        let slope = (self.top - self.bottom) / (2.0 * self.half_height);
        let lean = 1.0 / (1.0 + slope * slope).sqrt();
        let radius = self.bottom + slope * (y + self.half_height);
        (radius, slope, lean)
    }

    pub fn bounds(&self) -> Aabb {
        self.bounds_in(&self.pose)
    }

    /// The box around it if `pose` were where it is.
    pub(crate) fn bounds_in(&self, pose: &Pose) -> Aabb {
        let up = pose.way(Vec3::Y);
        // How far a disc of radius one reaches along each axis.
        let wide = Vec3::ONE - up * up;
        let wide = wide.max(Vec3::ZERO).to_array().map(f32::sqrt);
        let wide = Vec3::from_array(wide);
        let ends = [
            (self.bottom, -self.half_height),
            (self.top, self.half_height),
        ];
        let boxes = ends.map(|(r, y)| {
            let middle = pose.at + up * y;
            (middle - wide * r, middle + wide * r)
        });
        Aabb {
            min: boxes[0].0.min(boxes[1].0),
            max: boxes[0].1.max(boxes[1].1),
        }
    }

    pub(crate) fn mass(&self, density: f32) -> Mass {
        // Slices, weighted as Gauss found: exact for everything that is added up here.
        let far = 0.6f64.sqrt();
        let h = f64::from(self.half_height);
        let (mut volume, mut first, mut about, mut across) = (0.0, 0.0, 0.0, 0.0);
        for (at, weight) in [(-far, 5.0 / 9.0), (0.0, 8.0 / 9.0), (far, 5.0 / 9.0)] {
            let y = at * h;
            let part = 0.5 * (1.0 + at);
            let r = f64::from(self.bottom) * (1.0 - part) + f64::from(self.top) * part;
            let slice = weight * h * std::f64::consts::PI * r * r;
            volume += slice;
            first += slice * y;
            about += slice * 0.5 * r * r;
            across += slice * (0.25 * r * r + y * y);
        }
        let middle = first / volume;
        across -= volume * middle * middle;
        let density = f64::from(density);
        let axis = self.pose.way(Vec3::Y);
        let across = (density * across) as f32;
        let more = (density * about) as f32 - across;
        Mass {
            mass: (density * volume) as f32,
            centre: self.pose.point(Vec3::Y * middle as f32),
            inertia: Mat3::from_cols(
                axis * (axis.x * more) + Vec3::X * across,
                axis * (axis.y * more) + Vec3::Y * across,
                axis * (axis.z * more) + Vec3::Z * across,
            ),
        }
    }

    /// See [`crate::shape::Shape::inner_and_outer`].
    pub(crate) fn inner_and_outer(&self, centre: Vec3) -> (f32, f32) {
        let at = self.pose.point_in(self.hull.centre).y;
        let (radius, _, lean) = self.side(at);
        let inner = (self.half_height - at.abs()).min(radius * lean);
        let p = self.pose.point_in(centre);
        let aside = (p.x * p.x + p.z * p.z).sqrt();
        let far = |r: f32, y: f32| (aside + r) * (aside + r) + (y - p.y) * (y - p.y);
        let far = far(self.bottom, -self.half_height).max(far(self.top, self.half_height));
        (inner, far.sqrt())
    }

    /// The point of it that lies farthest along `way`.
    pub(crate) fn support(&self, way: Vec3) -> Vec3 {
        let way = self.pose.way_in(way);
        let length = (way.x * way.x + way.z * way.z).sqrt();
        let around = if length > 0.0 {
            Vec3::new(way.x, 0.0, way.z) * (1.0 / length)
        } else {
            Vec3::ZERO
        };
        let low = around * self.bottom - Vec3::Y * self.half_height;
        let high = around * self.top + Vec3::Y * self.half_height;
        let higher = high.dot(way) > low.dot(way);
        self.pose.point(if higher { high } else { low })
    }

    /// The point of its surface that is closest to `p`, the way out there, and how far `p` is
    /// outside.
    pub(crate) fn closest(&self, p: Vec3) -> (Vec3, Vec3, f32) {
        let p = self.pose.point_in(p);
        let aside = (p.x * p.x + p.z * p.z).sqrt();
        let around = if aside > 0.0 {
            Vec3::new(p.x, 0.0, p.z) * (1.0 / aside)
        } else {
            Vec3::X
        };
        // Everything in the half plane through the axis and `p`: `x` away from the axis.
        let h = self.half_height;
        let (radius, slope, lean) = self.side(p.y);
        let planes = [
            (Vec3::new(0.0, -1.0, 0.0), -p.y - h),
            (Vec3::Y, p.y - h),
            (Vec3::new(lean, -slope * lean, 0.0), (aside - radius) * lean),
        ];
        let flat = Vec3::new(aside, p.y, 0.0);
        let rims = [Vec3::new(self.bottom, -h, 0.0), Vec3::new(self.top, h, 0.0)];
        let lines = [
            (Vec3::Y * -h, rims[0]),
            (Vec3::Y * h, rims[1]),
            (rims[0], rims[1]),
        ];
        let mut deepest = 0;
        for i in 1..3 {
            if planes[i].1 > planes[deepest].1 {
                deepest = i;
            }
        }
        let (mut normal, mut far) = planes[deepest];
        let mut on = flat - normal * far;
        let (a, b) = lines[deepest];
        let along = (on - a).dot(b - a);
        let long = (b - a).length_sq();
        // Beside what it is above some rim is closest, and a tip is all rim.
        if far > 0.0 && !(along >= 0.0 && along <= long && long > 0.0) {
            let mut least = f32::MAX;
            for (a, b) in lines {
                let near = crate::collide::closest_on_segment(a, b, flat);
                let square = (flat - near).length_sq();
                if square < least {
                    (on, least) = (near, square);
                }
            }
            // Right on the surface the plane has to do.
            if least > 1e-12 {
                far = least.sqrt();
                normal = (flat - on) * (1.0 / far);
            }
        }
        let out = |v: Vec3| around * v.x + Vec3::Y * v.y;
        (self.pose.point(out(on)), self.pose.way(out(normal)), far)
    }

    /// Where a ray enters it, in times `way`, and the way out there; zero for both if it begins inside.
    pub(crate) fn ray(&self, from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
        let turn = self.pose.turn.conjugate().to_mat3();
        let into = |v: DVec3| {
            let [x, y, z] = turn.cols.map(DVec3::from);
            x * v.x + y * v.y + z * v.z
        };
        let (p, d) = (into(from - DVec3::from(self.pose.at)), into(way));
        let h = f64::from(self.half_height);
        // Between the planes of both ends.
        let (mut enter, mut leave) = (0.0, f64::INFINITY);
        let mut normal = DVec3::ZERO;
        if d.y == 0.0 {
            if p.y.abs() > h {
                return None;
            }
        } else {
            let sign = d.y.signum();
            let first = (-h * sign - p.y) / d.y;
            leave = (h * sign - p.y) / d.y;
            if first > 0.0 {
                enter = first;
                normal = DVec3::new(0.0, -sign, 0.0);
            }
        }
        if leave < enter {
            return None;
        }
        // Outside of the side is where `a t² + 2 b t + c` is above zero.
        let slope = (f64::from(self.top) - f64::from(self.bottom)) / (2.0 * h);
        let middle = 0.5 * (f64::from(self.top) + f64::from(self.bottom));
        let radius = middle + slope * p.y;
        let a = d.x * d.x + d.z * d.z - slope * slope * d.y * d.y;
        let b = p.x * d.x + p.z * d.z - slope * d.y * radius;
        let c = p.x * p.x + p.z * p.z - radius * radius;
        if (a * enter + 2.0 * b) * enter + c > 0.0 {
            let root = b * b - a * c;
            if root < 0.0 {
                return None;
            }
            let part = if b < 0.0 {
                c / (root.sqrt() - b)
            } else {
                (-b - root.sqrt()) / a
            };
            if !(part >= enter && part <= leave) {
                return None;
            }
            let at = p + d * part;
            enter = part;
            let out = DVec3::new(at.x, -slope * (middle + slope * at.y), at.z);
            let length = out.length();
            normal = if length > 0.0 {
                out * (1.0 / length)
            } else {
                DVec3::new(0.0, -slope.signum(), 0.0)
            };
        }
        let back = |v: DVec3| {
            let [x, y, z] = self.pose.turn.to_mat3().cols.map(DVec3::from);
            x * v.x + y * v.y + z * v.z
        };
        Some((enter, back(normal)))
    }
}

#[cfg(test)]
mod tests;
