//! Opt-in temporal anti-aliasing on an HDR image.
//!
//! The rasterizer stays where it is. A caller jitters `Renderer::render_pbr_hdr` by
//! [`jitter_halton`] (a sub-pixel shift of the projected vertices) and feeds the frames here.
//!
//! What this resolve does: Halton jitter, camera reprojection, a 3×3 RGB neighborhood clamp, and a
//! history blend. What it does not do: per-object motion vectors, a GPU, or variance clipping in
//! YCoCg. A moving mesh smears until the clamp rejects the history. Reprojection uses pixel centers
//! and the camera matrices; the rasterizer's top-left edge rule can disagree by a fraction of a pixel.

use crate::camera::Camera;
use crate::math::Vec3;
use crate::post::{HdrImage, PostError};

/// Sub-pixel jitter for frame `frame`, in pixels, each axis in `[-0.5, 0.5)`.
///
/// Index 0 of the Halton sequence is skipped, so frame 0 is not the origin on both axes.
/// X is base 2, Y is base 3, then shifted by `-0.5`.
pub fn jitter_halton(frame: u32) -> [f32; 2] {
    let i = frame.saturating_add(1);
    [halton(i, 2) - 0.5, halton(i, 3) - 0.5]
}

/// Radical inverse. `index` 0 is 0. Bases below 2 return 0.
pub fn halton(index: u32, base: u32) -> f32 {
    if base < 2 {
        return 0.0;
    }
    let mut f = 1.0f64;
    let mut r = 0.0f64;
    let mut i = index;
    let b = base as f64;
    while i > 0 {
        f /= b;
        r += f * (i % base) as f64;
        i /= base;
    }
    r as f32
}

/// History for [`TaaResolver::resolve`]. The first frame, a size change, or [`TaaResolver::reset`]
/// copies the current image and does not blend.
#[derive(Clone, Debug)]
pub struct TaaResolver {
    history: Option<HdrImage>,
    prev_cam: Option<Camera>,
    prev_jitter: [f32; 2],
}

impl Default for TaaResolver {
    fn default() -> Self {
        Self {
            history: None,
            prev_cam: None,
            prev_jitter: [0.0, 0.0],
        }
    }
}

impl TaaResolver {
    pub fn new() -> TaaResolver {
        TaaResolver::default()
    }

    pub fn reset(&mut self) {
        self.history = None;
        self.prev_cam = None;
        self.prev_jitter = [0.0, 0.0];
    }

    /// Blends `current` with the previous resolve. `history_weight` is the weight of the clamped
    /// history (0 keeps the current frame, 1 keeps the clamped history).
    ///
    /// Uncovered pixels stay uncovered and are not filled from history, so the clear color does not
    /// pick up a smear. A covered pixel whose history sample falls outside the previous image uses
    /// the current radiance only.
    pub fn resolve(
        &mut self,
        current: &HdrImage,
        cam: &Camera,
        jitter: [f32; 2],
        history_weight: f32,
    ) -> Result<HdrImage, PostError> {
        // Checked before any `width * height`. A public image of `usize::MAX` by 2 must be an
        // error, not a debug overflow panic.
        let n = current.checked_pixel_count()?;
        if current.radiance.len() != n || current.covered.len() != n || current.depth.len() != n {
            return Err(PostError::SizeMismatch {
                a: (current.width, current.height),
                b: (current.radiance.len(), current.covered.len()),
            });
        }
        if !(history_weight.is_finite() && (0.0..=1.0).contains(&history_weight)) {
            return Err(PostError::BadParameter(
                "TAA history weight must be finite and in 0..=1".into(),
            ));
        }
        if !jitter[0].is_finite()
            || !jitter[1].is_finite()
            || jitter[0].abs() >= 1.0
            || jitter[1].abs() >= 1.0
        {
            return Err(PostError::BadParameter(
                "TAA jitter must be finite and inside (-1, 1) pixels".into(),
            ));
        }
        if !camera_finite(cam) {
            return Err(PostError::BadParameter(
                "TAA camera has a non-finite field".into(),
            ));
        }
        let fresh = match &self.history {
            Some(h) if h.width == current.width && h.height == current.height => false,
            _ => true,
        };
        if fresh || history_weight == 0.0 {
            let out = current.clone();
            self.history = Some(out.clone());
            self.prev_cam = Some(*cam);
            self.prev_jitter = jitter;
            return Ok(out);
        }
        let history = self
            .history
            .as_ref()
            .expect("history is set when the frame is not fresh");
        let prev_cam = self
            .prev_cam
            .expect("the previous camera is set with the history");
        let mut out = current.clone();
        let (w, h) = (current.width, current.height);
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if !current.covered[i] {
                    out.radiance[i] = [0.0, 0.0, 0.0];
                    out.covered[i] = false;
                    continue;
                }
                let Some(sample) = previous_sample(
                    [x as f32, y as f32],
                    current.depth[i],
                    w,
                    h,
                    cam,
                    jitter,
                    &prev_cam,
                    self.prev_jitter,
                ) else {
                    continue;
                };
                let Some(hist) = sample_bilinear(history, sample[0], sample[1]) else {
                    continue;
                };
                let (lo, hi) = neighborhood(current, x, y);
                let clamped = [
                    hist[0].clamp(lo[0], hi[0]),
                    hist[1].clamp(lo[1], hi[1]),
                    hist[2].clamp(lo[2], hi[2]),
                ];
                let cur = finite3(current.radiance[i]);
                out.radiance[i] = if clamped == cur {
                    cur
                } else {
                    let keep = 1.0 - history_weight;
                    [
                        clamped[0] * history_weight + cur[0] * keep,
                        clamped[1] * history_weight + cur[1] * keep,
                        clamped[2] * history_weight + cur[2] * keep,
                    ]
                };
                out.covered[i] = true;
            }
        }
        self.history = Some(out.clone());
        self.prev_cam = Some(*cam);
        self.prev_jitter = jitter;
        Ok(out)
    }
}

/// Continuous pixel coordinate (origin at the top left, +y down) where the surface now under pixel
/// `pixel` was in the previous frame. `pixel` is the integer pixel index; the sample is its center,
/// shifted back by `current_jitter` because the rasterizer added that jitter to the vertices.
///
/// Returns `None` when the depth or a camera is not usable.
pub fn previous_sample(
    pixel: [f32; 2],
    ndc_z: f32,
    width: usize,
    height: usize,
    current: &Camera,
    current_jitter: [f32; 2],
    previous: &Camera,
    previous_jitter: [f32; 2],
) -> Option<[f32; 2]> {
    let world = unproject_world(pixel, ndc_z, width, height, current, current_jitter)?;
    let screen = project_screen(previous, world, width, height)?;
    Some([
        screen[0] + previous_jitter[0],
        screen[1] + previous_jitter[1],
    ])
}

/// World position of the pixel-center sample. `ndc_z` is `clip z / clip w`, the value stored in
/// [`HdrImage::depth`](crate::post::HdrImage::depth).
pub fn unproject_world(
    pixel: [f32; 2],
    ndc_z: f32,
    width: usize,
    height: usize,
    cam: &Camera,
    jitter: [f32; 2],
) -> Option<Vec3> {
    if width == 0 || height == 0 || !ndc_z.is_finite() || !camera_finite(cam) {
        return None;
    }
    if !pixel[0].is_finite()
        || !pixel[1].is_finite()
        || !jitter[0].is_finite()
        || !jitter[1].is_finite()
    {
        return None;
    }
    let sx = pixel[0] + 0.5 - jitter[0];
    let sy = pixel[1] + 0.5 - jitter[1];
    let ndc_x = sx / width as f32 * 2.0 - 1.0;
    let ndc_y = 1.0 - sy / height as f32 * 2.0;
    let m22 = (cam.far + cam.near) / (cam.near - cam.far);
    let m23 = 2.0 * cam.far * cam.near / (cam.near - cam.far);
    let denom = ndc_z + m22;
    if !(denom.is_finite() && denom != 0.0) {
        return None;
    }
    let depth = m23 / denom;
    if !(depth.is_finite() && depth > 0.0) {
        return None;
    }
    let f = 1.0 / (cam.fov_y * 0.5).tan();
    if !f.is_finite() {
        return None;
    }
    let vx = ndc_x * depth * cam.aspect / f;
    let vy = ndc_y * depth / f;
    let vz = -depth;
    if !(vx.is_finite() && vy.is_finite()) {
        return None;
    }
    let view = cam.view();
    let right = Vec3::new(view.m[0][0], view.m[0][1], view.m[0][2]);
    let up = Vec3::new(view.m[1][0], view.m[1][1], view.m[1][2]);
    let back = Vec3::new(view.m[2][0], view.m[2][1], view.m[2][2]);
    let world = cam.position + right * vx + up * vy + back * vz;
    if world.x.is_finite() && world.y.is_finite() && world.z.is_finite() {
        Some(world)
    } else {
        None
    }
}

fn project_screen(cam: &Camera, world: Vec3, width: usize, height: usize) -> Option<[f32; 2]> {
    let clip = cam.view_proj().transform_point(world);
    if !(clip[3] > 0.0) || !clip[3].is_finite() {
        return None;
    }
    let inv_w = 1.0 / clip[3];
    let sx = (clip[0] * inv_w * 0.5 + 0.5) * width as f32;
    let sy = (0.5 - clip[1] * inv_w * 0.5) * height as f32;
    if sx.is_finite() && sy.is_finite() {
        Some([sx, sy])
    } else {
        None
    }
}

fn sample_bilinear(img: &HdrImage, x: f32, y: f32) -> Option<[f32; 3]> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    // `x` is a continuous pixel coordinate in the same space as vertex screen x (0 is the left edge).
    if x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32 {
        return None;
    }
    let x0 = (x - 0.5).floor();
    let y0 = (y - 0.5).floor();
    let tx = (x - 0.5) - x0;
    let ty = (y - 0.5) - y0;
    let at = |ix: i32, iy: i32| -> [f32; 3] {
        let ix = ix.clamp(0, img.width as i32 - 1) as usize;
        let iy = iy.clamp(0, img.height as i32 - 1) as usize;
        finite3(img.radiance[iy * img.width + ix])
    };
    let c00 = at(x0 as i32, y0 as i32);
    let c10 = at(x0 as i32 + 1, y0 as i32);
    let c01 = at(x0 as i32, y0 as i32 + 1);
    let c11 = at(x0 as i32 + 1, y0 as i32 + 1);
    let mut o = [0.0f32; 3];
    for k in 0..3 {
        let a = c00[k] + (c10[k] - c00[k]) * tx;
        let b = c01[k] + (c11[k] - c01[k]) * tx;
        o[k] = a + (b - a) * ty;
    }
    Some(o)
}

fn neighborhood(img: &HdrImage, x: usize, y: usize) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    let y0 = y.saturating_sub(1);
    let x0 = x.saturating_sub(1);
    let y1 = (y + 1).min(img.height - 1);
    let x1 = (x + 1).min(img.width - 1);
    for yy in y0..=y1 {
        for xx in x0..=x1 {
            let p = finite3(img.radiance[yy * img.width + xx]);
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    (lo, hi)
}

fn finite3(c: [f32; 3]) -> [f32; 3] {
    if c.iter().all(|v| v.is_finite()) {
        c
    } else {
        [0.0; 3]
    }
}

fn camera_finite(cam: &Camera) -> bool {
    cam.position.x.is_finite()
        && cam.position.y.is_finite()
        && cam.position.z.is_finite()
        && cam.yaw.is_finite()
        && cam.pitch.is_finite()
        && cam.fov_y.is_finite()
        && cam.fov_y > 0.0
        && cam.fov_y < std::f32::consts::PI
        && cam.aspect.is_finite()
        && cam.aspect > 0.0
        && cam.near.is_finite()
        && cam.far.is_finite()
        && cam.near > 0.0
        && cam.far > cam.near
}
