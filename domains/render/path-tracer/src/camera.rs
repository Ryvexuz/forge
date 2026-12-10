//! Physically accurate thin-lens camera model with aperture bokeh sampling,
//! wired to `scene::usd_backend::UsdCameraSpec` and `gpu::compute_rt::RtCamera`.

use gpu::compute_rt::RtCamera;
use scene::usd_backend::UsdCameraSpec;

use crate::math::{Ray, Vec3, Vec3Ext};
use crate::scene::Camera;

/// Physically based thin-lens perspective camera (`focal_length_mm`, `sensor_width_mm`,
/// `f_stop`, `focus_distance_m`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThinLensCamera {
    pub eye: Vec3,
    pub look_at: Vec3,
    pub up: Vec3,
    pub focal_length_mm: f64,
    pub sensor_width_mm: f64,
    pub sensor_height_mm: Option<f64>,
    /// Lens aperture f-number (`N`). Values `<= 0.0` or non-finite produce an ideal pinhole.
    pub f_stop: f64,
    pub focus_distance_m: f64,
}

impl Default for ThinLensCamera {
    fn default() -> Self {
        Self {
            eye: Vec3::new(0.0, 1.0, 3.0),
            look_at: Vec3::new(0.0, 1.0, 0.0),
            up: Vec3::new(0.0, 1.0, 0.0),
            focal_length_mm: 50.0,
            sensor_width_mm: 36.0,
            sensor_height_mm: None,
            f_stop: 0.0,
            focus_distance_m: 3.0,
        }
    }
}

impl ThinLensCamera {
    #[must_use]
    pub fn new(
        eye: Vec3,
        look_at: Vec3,
        up: Vec3,
        focal_length_mm: f64,
        sensor_width_mm: f64,
        f_stop: f64,
        focus_distance_m: f64,
    ) -> Self {
        Self {
            eye,
            look_at,
            up,
            focal_length_mm: focal_length_mm.max(1.0),
            sensor_width_mm: sensor_width_mm.max(1.0),
            sensor_height_mm: None,
            f_stop,
            focus_distance_m: focus_distance_m.max(0.01),
        }
    }

    /// Converts an existing pinhole [`Camera`] into a [`ThinLensCamera`] at `aspect = width / height`.
    #[must_use]
    pub fn from_pinhole(
        cam: &Camera,
        sensor_width_mm: f64,
        aspect: f64,
        f_stop: f64,
        focus_distance_m: Option<f64>,
    ) -> Self {
        let sw = sensor_width_mm.max(1.0);
        let sh = sw / aspect.max(1e-6);
        let half_fov = (cam.fov_y_deg.clamp(1.0, 175.0) * 0.5).to_radians();
        let focal_length_mm = ((sh * 0.5) / half_fov.tan().max(1e-6)).max(1.0);
        let focus = focus_distance_m
            .unwrap_or_else(|| (cam.look_at - cam.eye).length())
            .max(0.01);
        Self {
            eye: cam.eye,
            look_at: cam.look_at,
            up: cam.up,
            focal_length_mm,
            sensor_width_mm: sw,
            sensor_height_mm: Some(sh),
            f_stop,
            focus_distance_m: focus,
        }
    }

    /// Constructs a [`ThinLensCamera`] from a composed `UsdGeomCamera` (`UsdCameraSpec`).
    ///
    /// When `up_axis_z` is true, converts OpenUSD Z-up camera pose into broadsword Y-up coordinates
    /// via `(x, y, z) -> (x, z, -y)` (right-handed +90/-90 deg X rotation preserving determinant +1).
    #[must_use]
    pub fn from_usd_camera(spec: &UsdCameraSpec, up_axis_z: bool, scene_scale: f64) -> Self {
        let raw_eye = spec.world_eye();
        let raw_fwd = spec.world_forward();
        let raw_up = spec.world_up();
        let map_pt = |p: [f64; 3]| -> Vec3 {
            if up_axis_z {
                Vec3::new(p[0] * scene_scale, p[2] * scene_scale, -p[1] * scene_scale)
            } else {
                Vec3::new(p[0] * scene_scale, p[1] * scene_scale, p[2] * scene_scale)
            }
        };
        let map_dir = |d: [f64; 3]| -> Vec3 {
            let v = if up_axis_z {
                Vec3::new(d[0], d[2], -d[1])
            } else {
                Vec3::new(d[0], d[1], d[2])
            };
            v.normalize_checked().unwrap_or(Vec3::new(0.0, 0.0, -1.0))
        };

        let eye = map_pt(raw_eye);
        let fwd = map_dir(raw_fwd);
        let up = map_dir(raw_up);
        let focus_dist = if spec.focus_distance > 0.0 && spec.focus_distance.is_finite() {
            (f64::from(spec.focus_distance) * scene_scale).max(0.05)
        } else {
            5.0
        };
        let f_stop = if spec.f_stop > 0.0 && spec.f_stop.is_finite() {
            f64::from(spec.f_stop)
        } else {
            0.0
        };
        Self {
            eye,
            look_at: eye + fwd * focus_dist,
            up,
            focal_length_mm: f64::from(spec.focal_length).max(1.0),
            sensor_width_mm: f64::from(spec.horizontal_aperture).max(1.0),
            sensor_height_mm: if spec.vertical_aperture > 0.0 && spec.vertical_aperture.is_finite() {
                Some(f64::from(spec.vertical_aperture))
            } else {
                None
            },
            f_stop,
            focus_distance_m: focus_dist,
        }
    }

    /// Vertical field of view in degrees derived from focal length and sensor height.
    #[must_use]
    pub fn fov_y_deg(&self, aspect: f64) -> f64 {
        let sh = self
            .sensor_height_mm
            .unwrap_or_else(|| self.sensor_width_mm / aspect.max(1e-6));
        let fl = self.focal_length_mm.max(1e-3);
        2.0 * (sh / (2.0 * fl)).atan().to_degrees()
    }

    /// Physical thin-lens entrance-pupil radius in meters (`0.5 * f_m / N`), or `0.0` for pinhole.
    #[must_use]
    pub fn aperture_radius_m(&self) -> f64 {
        if self.f_stop > 0.0 && self.f_stop.is_finite() {
            let f_m = self.focal_length_mm.max(1e-3) * 0.001;
            0.5 * f_m / self.f_stop
        } else {
            0.0
        }
    }

    /// Shirley-Chiu concentric disk mapping for circular bokeh aperture sampling (`[-1, 1]^2` -> unit disk).
    #[must_use]
    pub fn sample_concentric_disk(u1: f64, u2: f64) -> (f64, f64) {
        let sx = 2.0 * u1.clamp(0.0, 1.0) - 1.0;
        let sy = 2.0 * u2.clamp(0.0, 1.0) - 1.0;
        if sx == 0.0 && sy == 0.0 {
            return (0.0, 0.0);
        }
        let (r, theta) = if sx.abs() > sy.abs() {
            (sx, std::f64::consts::FRAC_PI_4 * (sy / sx))
        } else {
            (
                sy,
                std::f64::consts::FRAC_PI_2 - std::f64::consts::FRAC_PI_4 * (sx / sy),
            )
        };
        (r * theta.cos(), r * theta.sin())
    }

    /// Generates a world-space camera ray with pixel jitter `(jx, jy)` and lens sample `(lens_u1, lens_u2)`.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn generate_ray(
        &self,
        px: u32,
        py: u32,
        width: u32,
        height: u32,
        jx: f64,
        jy: f64,
        lens_u1: f64,
        lens_u2: f64,
    ) -> Ray {
        let forward = (self.look_at - self.eye)
            .normalize_checked()
            .unwrap_or(Vec3::new(0.0, 0.0, -1.0));
        let right = forward
            .cross(self.up)
            .normalize_checked()
            .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
        let up = right.cross(forward);

        let aspect = f64::from(width.max(1)) / f64::from(height.max(1));
        let half_h = (self.fov_y_deg(aspect).to_radians() * 0.5).tan();
        let half_w = aspect * half_h;

        let ndc_x = ((f64::from(px) + jx) / f64::from(width.max(1))) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((f64::from(py) + jy) / f64::from(height.max(1))) * 2.0;

        let pinhole_dir = (forward + right * (ndc_x * half_w) + up * (ndc_y * half_h))
            .normalize_checked()
            .unwrap_or(forward);

        let aperture = self.aperture_radius_m();
        if aperture > 0.0 {
            let (dx, dy) = Self::sample_concentric_disk(lens_u1, lens_u2);
            let focus_pt = self.eye + pinhole_dir * self.focus_distance_m.max(0.01);
            let origin = self.eye + right * (dx * aperture) + up * (dy * aperture);
            let dir = (focus_pt - origin).normalize_checked().unwrap_or(pinhole_dir);
            Ray {
                origin,
                dir,
                t_min: 1e-5,
                t_max: 1e9,
            }
        } else {
            Ray {
                origin: self.eye,
                dir: pinhole_dir,
                t_min: 1e-5,
                t_max: 1e9,
            }
        }
    }

    /// Converts this physical camera into a `gpu::compute_rt::RtCamera`.
    #[must_use]
    pub fn to_rt_camera(&self, aspect: f64) -> RtCamera {
        RtCamera::look_at(
            [self.eye.x as f32, self.eye.y as f32, self.eye.z as f32],
            [
                self.look_at.x as f32,
                self.look_at.y as f32,
                self.look_at.z as f32,
            ],
            [self.up.x as f32, self.up.y as f32, self.up.z as f32],
            self.fov_y_deg(aspect).to_radians() as f32,
            self.aperture_radius_m() as f32,
            self.focus_distance_m.max(0.01) as f32,
        )
    }

    /// Converts to a pinhole [`Camera`] preserving vertical FoV at `aspect`.
    #[must_use]
    pub fn to_pinhole_camera(&self, aspect: f64) -> Camera {
        Camera {
            eye: self.eye,
            look_at: self.look_at,
            up: self.up,
            fov_y_deg: self.fov_y_deg(aspect),
        }
    }
}
