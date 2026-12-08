//! Image-based specular lighting (split-sum) and a hemispherical diffuse term.
//!
//! The specular term is the split-sum approximation (Karis, "Real Shading in Unreal Engine 4"): a
//! GGX-prefiltered environment and a 2D lookup of the integrated Schlick Fresnel. The lookup is built
//! with the same height-correlated Smith visibility as `brdf::eval`, so it estimates that BRDF and not
//! a different masking function. The diffuse term is analytic: a sky color and a ground color, cosine
//! weighted about the up axis. It is not a second convolution of the environment.

use crate::brdf::{self, alpha};
use crate::math::Vec3;
use std::sync::Arc;

/// Latitude-longitude environment, row 0 at +Y. Mip 0 is the source. Later mips are GGX-prefiltered
/// at roughness `mip / (mips - 1)`.
pub struct EnvMap {
    width: usize,
    height: usize,
    constant: Option<[f32; 3]>,
    mips: Vec<Vec<[f32; 3]>>,
}

/// Scale and bias of `F0 * scale + bias`, the split-sum Fresnel integral.
pub struct BrdfLut {
    size: usize,
    scale: Vec<f32>,
    bias: Vec<f32>,
}

impl EnvMap {
    /// Every direction returns `color`. Prefiltering is unnecessary.
    pub fn constant(color: [f32; 3]) -> EnvMap {
        EnvMap { width: 1, height: 1, constant: Some(color), mips: Vec::new() }
    }

    /// Builds mip 0 by calling `f` at each texel centre, then prefilters the other mips.
    pub fn from_fn(width: usize, height: usize, samples: u32, f: fn(Vec3) -> [f32; 3]) -> EnvMap {
        let width = width.max(2);
        let height = height.max(2);
        let mut src = vec![[0.0; 3]; width * height];
        for y in 0..height {
            for x in 0..width {
                src[y * width + x] = f(texel_dir(x as f32 + 0.5, y as f32 + 0.5, width, height));
            }
        }
        let mip_count = 5;
        let mut mips = Vec::with_capacity(mip_count);
        mips.push(src);
        for mip in 1..mip_count {
            let roughness = mip as f32 / (mip_count - 1) as f32;
            mips.push(prefilter(&mips[0], width, height, roughness, samples));
        }
        EnvMap { width, height, constant: None, mips }
    }

    /// Linear radiance from the prefiltered environment. `roughness` 0 reads mip 0.
    pub fn sample(&self, dir: Vec3, roughness: f32) -> [f32; 3] {
        if let Some(c) = self.constant {
            return c;
        }
        let roughness = roughness.clamp(0.0, 1.0);
        let last = (self.mips.len() - 1) as f32;
        let t = roughness * last;
        let mip0 = t.floor() as usize;
        let mip1 = (mip0 + 1).min(self.mips.len() - 1);
        let a = sample_mip(&self.mips[mip0], self.width, self.height, dir);
        let b = sample_mip(&self.mips[mip1], self.width, self.height, dir);
        let f = t - mip0 as f32;
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    pub(crate) fn height(&self) -> usize {
        self.height
    }

    pub(crate) fn constant_color(&self) -> Option<[f32; 3]> {
        self.constant
    }

    pub(crate) fn mips(&self) -> &[Vec<[f32; 3]>] {
        &self.mips
    }
}

impl BrdfLut {
    /// `size` by `size` table. `samples` is the number of GGX samples per texel (Hammersley, so a
    /// given size and count always builds the same table).
    pub fn integrate(size: usize, samples: u32) -> BrdfLut {
        let size = size.max(2);
        let samples = samples.max(1);
        let mut scale = vec![0.0; size * size];
        let mut bias = vec![0.0; size * size];
        for y in 0..size {
            let n_dot_v = (y as f32 + 0.5) / size as f32;
            let v = Vec3::new((1.0 - n_dot_v * n_dot_v).max(0.0).sqrt(), 0.0, n_dot_v);
            for x in 0..size {
                let roughness = (x as f32 + 0.5) / size as f32;
                let a = alpha(roughness);
                let (mut sa, mut sb) = (0.0f32, 0.0f32);
                for i in 0..samples {
                    let h = brdf::sample_ggx(brdf::hammersley(i, samples), a);
                    let v_dot_h = v.dot(h).max(0.0);
                    let l = h * (2.0 * v_dot_h) - v;
                    let n_dot_l = l.z;
                    if n_dot_l > 0.0 {
                        let n_dot_h = h.z.max(1.0e-4);
                        let vis = brdf::smith_v(n_dot_l, n_dot_v.max(1.0e-4), a);
                        let g_vis = 4.0 * n_dot_l * vis * v_dot_h / n_dot_h;
                        let fc = {
                            let t = (1.0 - v_dot_h).clamp(0.0, 1.0);
                            t * t * t * t * t
                        };
                        sa += (1.0 - fc) * g_vis;
                        sb += fc * g_vis;
                    }
                }
                let n = samples as f32;
                scale[y * size + x] = sa / n;
                bias[y * size + x] = sb / n;
            }
        }
        BrdfLut { size, scale, bias }
    }

    /// Bilinear lookup. Returns `(scale, bias)`.
    pub fn get(&self, n_dot_v: f32, roughness: f32) -> (f32, f32) {
        let x = roughness.clamp(0.0, 1.0) * (self.size - 1) as f32;
        let y = n_dot_v.clamp(0.0, 1.0) * (self.size - 1) as f32;
        let x0 = (x.floor() as usize).min(self.size - 1);
        let y0 = (y.floor() as usize).min(self.size - 1);
        let x1 = (x0 + 1).min(self.size - 1);
        let y1 = (y0 + 1).min(self.size - 1);
        let tx = x - x0 as f32;
        let ty = y - y0 as f32;
        let at = |xx: usize, yy: usize, table: &[f32]| table[yy * self.size + xx];
        let lerp = |table: &[f32]| {
            let a = at(x0, y0, table) + (at(x1, y0, table) - at(x0, y0, table)) * tx;
            let b = at(x0, y1, table) + (at(x1, y1, table) - at(x0, y1, table)) * tx;
            a + (b - a) * ty
        };
        (lerp(&self.scale), lerp(&self.bias))
    }

    pub(crate) fn size(&self) -> usize {
        self.size
    }

    pub(crate) fn scale(&self) -> &[f32] {
        &self.scale
    }

    pub(crate) fn bias(&self) -> &[f32] {
        &self.bias
    }
}

/// Specular image-based light for one shaded point. `r` is the reflection direction, `f0` the
/// normal-incidence specular color.
pub fn specular_ibl(r: Vec3, roughness: f32, f0: [f32; 3], n_dot_v: f32, env: &EnvMap, lut: &BrdfLut) -> [f32; 3] {
    let env_c = env.sample(r, roughness);
    let (scale, bias) = lut.get(n_dot_v, roughness);
    [
        env_c[0] * (f0[0] * scale + bias),
        env_c[1] * (f0[1] * scale + bias),
        env_c[2] * (f0[2] * scale + bias),
    ]
}

/// Cosine-weighted average radiance of the upper and lower hemispheres of `env` about +Y.
/// For a constant environment both sides equal that constant, up to the integration grid.
pub fn hemisphere_from_env(env: &EnvMap) -> ([f32; 3], [f32; 3]) {
    (average_about_up(env, true), average_about_up(env, false))
}

fn average_about_up(env: &EnvMap, upper: bool) -> [f32; 3] {
    let n = 24u32;
    let dw = std::f32::consts::TAU / (n * n) as f32;
    let mut acc = [0.0f32; 3];
    for i in 0..n {
        for j in 0..n {
            let phi = std::f32::consts::TAU * (i as f32 + 0.5) / n as f32;
            let cos_theta = (j as f32 + 0.5) / n as f32;
            let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
            let (s, c) = phi.sin_cos();
            let y = if upper { cos_theta } else { -cos_theta };
            let dir = Vec3::new(sin_theta * c, y, sin_theta * s);
            let sample = env.sample(dir, 0.0);
            for k in 0..3 {
                acc[k] += sample[k] * cos_theta * dw;
            }
        }
    }
    let inv_pi = 1.0 / std::f32::consts::PI;
    [acc[0] * inv_pi, acc[1] * inv_pi, acc[2] * inv_pi]
}

/// Analytic sky used to fill the default environment: blue zenith, warm horizon, dark ground. No sun
/// disc, so a directional light can be the sun without being counted twice.
pub fn sky_color(dir: Vec3) -> [f32; 3] {
    let y = dir.normalize_recip().y.clamp(-1.0, 1.0);
    let zenith = [0.18, 0.32, 0.62];
    let horizon = [0.72, 0.62, 0.50];
    let ground = [0.10, 0.09, 0.08];
    if y >= 0.0 {
        lerp3(horizon, zenith, y.powf(0.6))
    } else {
        lerp3(horizon, ground, (-y).powf(0.5))
    }
}

pub(crate) fn shared_lut() -> Arc<BrdfLut> {
    use std::sync::OnceLock;
    static LUT: OnceLock<Arc<BrdfLut>> = OnceLock::new();
    LUT.get_or_init(|| Arc::new(BrdfLut::integrate(32, 64))).clone()
}

pub(crate) fn shared_sky() -> Arc<EnvMap> {
    use std::sync::OnceLock;
    static SKY: OnceLock<Arc<EnvMap>> = OnceLock::new();
    SKY.get_or_init(|| Arc::new(EnvMap::from_fn(64, 32, 32, sky_color))).clone()
}

fn prefilter(src: &[[f32; 3]], width: usize, height: usize, roughness: f32, samples: u32) -> Vec<[f32; 3]> {
    let samples = samples.max(1);
    let a = alpha(roughness);
    let mut out = vec![[0.0; 3]; width * height];
    for y in 0..height {
        for x in 0..width {
            let n = texel_dir(x as f32 + 0.5, y as f32 + 0.5, width, height);
            let (t, b, nn) = basis(n);
            let (mut sum, mut weight) = ([0.0f32; 3], 0.0f32);
            for i in 0..samples {
                let h = brdf::sample_ggx(brdf::hammersley(i, samples), a);
                let v_dot_h = h.z.max(0.0);
                let l_local = h * (2.0 * v_dot_h) - Vec3::new(0.0, 0.0, 1.0);
                let n_dot_l = l_local.z;
                if n_dot_l > 0.0 {
                    let world = t * l_local.x + b * l_local.y + nn * l_local.z;
                    let s = sample_mip(src, width, height, world);
                    for k in 0..3 {
                        sum[k] += s[k] * n_dot_l;
                    }
                    weight += n_dot_l;
                }
            }
            out[y * width + x] = if weight > 0.0 {
                [sum[0] / weight, sum[1] / weight, sum[2] / weight]
            } else {
                sample_mip(src, width, height, n)
            };
        }
    }
    out
}

fn sample_mip(tex: &[[f32; 3]], width: usize, height: usize, dir: Vec3) -> [f32; 3] {
    let (u, v) = dir_to_uv(dir);
    let x = u * width as f32 - 0.5;
    let y = v * height as f32 - 0.5;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let at = |xx: i32, yy: i32| {
        let xx = xx.rem_euclid(width as i32) as usize;
        let yy = yy.clamp(0, height as i32 - 1) as usize;
        tex[yy * width + xx]
    };
    let c00 = at(x0, y0);
    let c10 = at(x0 + 1, y0);
    let c01 = at(x0, y0 + 1);
    let c11 = at(x0 + 1, y0 + 1);
    let mut o = [0.0; 3];
    for k in 0..3 {
        let a = c00[k] + (c10[k] - c00[k]) * tx;
        let b = c01[k] + (c11[k] - c01[k]) * tx;
        o[k] = a + (b - a) * ty;
    }
    o
}

fn dir_to_uv(dir: Vec3) -> (f32, f32) {
    let d = dir.normalize_recip();
    let u = d.z.atan2(d.x) * (1.0 / std::f32::consts::TAU) + 0.5;
    let v = 0.5 - d.y.clamp(-1.0, 1.0).asin() * (1.0 / std::f32::consts::PI);
    (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
}

fn texel_dir(x: f32, y: f32, width: usize, height: usize) -> Vec3 {
    let u = x / width as f32;
    let v = y / height as f32;
    let phi = (u - 0.5) * std::f32::consts::TAU;
    let lat = (0.5 - v) * std::f32::consts::PI;
    let (sp, cp) = phi.sin_cos();
    let cl = lat.cos();
    Vec3::new(cl * cp, lat.sin(), cl * sp)
}

fn basis(n: Vec3) -> (Vec3, Vec3, Vec3) {
    let helper = if n.y.abs() < 0.999 { Vec3::new(0.0, 1.0, 0.0) } else { Vec3::new(1.0, 0.0, 0.0) };
    let t = n.cross(helper).normalize_recip();
    let b = n.cross(t);
    (t, b, n)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
