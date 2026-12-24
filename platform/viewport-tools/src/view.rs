//! The camera of one 3D view, in pixels and world units.

use foundation::aabb::DAabb3;
use foundation::intersect::{DRay, dray_aabb};
use foundation::transform::DTransform;
use foundation::vec::DVec3;

/// How depth changes size on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lens {
    /// Vertical field of view in radians.
    Perspective { fov_y: f64 },
    /// World units from the bottom to the top of the view.
    Orthographic { height: f64 },
}

/// A right-handed camera. Pixels start at the top left corner of the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    eye: DVec3,
    right: DVec3,
    up: DVec3,
    forward: DVec3,
    lens: Lens,
    size: [f64; 2],
}

/// Nearer than this, a point cannot be placed on screen.
const NEAR: f64 = 1e-6;

impl View {
    /// `None` if the camera has no direction, `up` runs along it, or the size
    /// or lens is unusable.
    pub fn look_at(
        eye: DVec3,
        target: DVec3,
        up: DVec3,
        lens: Lens,
        size: [f64; 2],
    ) -> Option<Self> {
        let forward = (target - eye).try_normalize(1e-12)?;
        let right = forward
            .cross(up.try_normalize(1e-12)?)
            .try_normalize(1e-9)?;
        let lens_ok = match lens {
            Lens::Perspective { fov_y } => fov_y > 1e-4 && fov_y < std::f64::consts::PI - 1e-4,
            Lens::Orthographic { height } => height.is_finite() && height > 0.0,
        };
        let size_ok = size.iter().all(|s| s.is_finite() && *s >= 1.0);
        (lens_ok && size_ok && eye.is_finite()).then_some(Self {
            eye,
            right,
            up: right.cross(forward),
            forward,
            lens,
            size,
        })
    }

    pub fn eye(&self) -> DVec3 {
        self.eye
    }

    pub fn right(&self) -> DVec3 {
        self.right
    }

    pub fn up(&self) -> DVec3 {
        self.up
    }

    /// World units one pixel covers at `depth` along the view.
    fn pixel(&self, depth: f64) -> f64 {
        let height = match self.lens {
            Lens::Perspective { fov_y } => 2.0 * depth * (fov_y * 0.5).tan(),
            Lens::Orthographic { height } => height,
        };
        height / self.size[1]
    }

    /// World units one pixel covers where `point` is, or `None` behind the
    /// camera.
    pub fn world_per_pixel(&self, point: DVec3) -> Option<f64> {
        self.depth(point).map(|depth| self.pixel(depth))
    }

    fn depth(&self, point: DVec3) -> Option<f64> {
        let depth = (point - self.eye).dot(self.forward);
        let shown =
            depth.is_finite() && (depth > NEAR || matches!(self.lens, Lens::Orthographic { .. }));
        shown.then_some(depth)
    }

    /// Where `point` appears, or `None` behind the camera. The result may lie
    /// outside the view.
    pub fn project(&self, point: DVec3) -> Option<[f64; 2]> {
        let pixel = self.pixel(self.depth(point)?);
        let offset = point - self.eye;
        Some([
            self.size[0] * 0.5 + offset.dot(self.right) / pixel,
            self.size[1] * 0.5 - offset.dot(self.up) / pixel,
        ])
    }

    /// The ray under `cursor`, with a direction of length one.
    pub fn ray(&self, cursor: [f64; 2]) -> DRay {
        let side = |pixel: f64| {
            self.right * ((cursor[0] - self.size[0] * 0.5) * pixel)
                + self.up * ((self.size[1] * 0.5 - cursor[1]) * pixel)
        };
        match self.lens {
            Lens::Perspective { .. } => {
                DRay::new(self.eye, (self.forward + side(self.pixel(1.0))).normalize())
            }
            Lens::Orthographic { .. } => DRay::new(self.eye + side(self.pixel(1.0)), self.forward),
        }
    }

    /// The direction from `point` to the viewer, of length one.
    pub fn toward_eye(&self, point: DVec3) -> DVec3 {
        match self.lens {
            Lens::Perspective { .. } => (self.eye - point)
                .try_normalize(1e-12)
                .unwrap_or(-self.forward),
            Lens::Orthographic { .. } => -self.forward,
        }
    }
}

/// The nearest object under `cursor`, with its distance. Each object is a box
/// in its own space. An object without size on an axis can still be hit.
pub fn pick<K>(
    view: &View,
    cursor: [f64; 2],
    objects: impl IntoIterator<Item = (K, DAabb3, DTransform)>,
) -> Option<(K, f64)> {
    let ray = view.ray(cursor);
    let mut best: Option<(K, f64)> = None;
    for (key, bounds, at) in objects {
        // Undoing the transform by hand keeps `t` in world units.
        if at.scale.to_array().iter().any(|s| s.abs() < 1e-12) {
            continue;
        }
        let unrotate = at.rotation.inverse();
        let local = |v: DVec3| {
            let v = unrotate.rotate_vec(v);
            DVec3::new(v.x / at.scale.x, v.y / at.scale.y, v.z / at.scale.z)
        };
        let ray = DRay::new(local(ray.origin - at.translation), local(ray.dir));
        if let Some(t) = dray_aabb(ray, bounds, f64::INFINITY)
            && best.as_ref().is_none_or(|(_, nearest)| t < *nearest)
        {
            best = Some((key, t));
        }
    }
    best
}
