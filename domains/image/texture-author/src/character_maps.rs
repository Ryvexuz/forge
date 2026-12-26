//! Physically calibrated procedural texture synthesizer for `CharacterBundle`
//! conforming to `scene::character::AtlasLayout`.

use std::collections::HashMap;
use std::fmt;
use std::thread;

use scene::character::{
    AtlasLayout, AtlasRect, AtlasRegionId, CharacterBundle, MaterialKind, TextureAsset,
};

use crate::layers::linear_to_srgb_u8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CharacterMapError {
    InvalidScale(u32),
}

impl fmt::Display for CharacterMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScale(s) => write!(f, "texture scale divisor must be >= 1, got {s}"),
        }
    }
}

impl std::error::Error for CharacterMapError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharacterTextureConfig {
    /// Resolution divisor relative to native `AtlasRegionId::dimensions()`
    /// (`1` = 4096/2048, `2` = 2048/1024, `4` = 1024/512, `8` = 512/256).
    pub scale: u32,
    pub seed: u64,
    /// Worker threads for parallel row synthesis (`0` = auto).
    pub num_threads: usize,
}

impl Default for CharacterTextureConfig {
    fn default() -> Self {
        Self {
            scale: 1,
            seed: 0x5445_5831_4d34_0001,
            num_threads: 0,
        }
    }
}

impl CharacterTextureConfig {
    #[must_use]
    pub fn from_full_res(full_res: bool) -> Self {
        Self {
            scale: if full_res { 1 } else { 8 },
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), CharacterMapError> {
        if self.scale == 0 {
            return Err(CharacterMapError::InvalidScale(self.scale));
        }
        Ok(())
    }

    #[must_use]
    pub fn region_dimensions(&self, region: AtlasRegionId) -> (u32, u32) {
        let (w, h) = region.dimensions();
        let s = self.scale.max(1);
        ((w / s).max(16), (h / s).max(16))
    }

    fn effective_threads(&self) -> usize {
        if self.num_threads > 0 {
            self.num_threads
        } else {
            thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 32)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AtlasTextureSet {
    pub region: AtlasRegionId,
    pub albedo: TextureAsset,
    pub normal: Option<TextureAsset>,
    pub roughness: Option<TextureAsset>,
    pub sss_thickness: Option<TextureAsset>,
}

impl AtlasTextureSet {
    #[must_use]
    pub fn into_assets(self) -> Vec<TextureAsset> {
        let mut out = Vec::with_capacity(4);
        out.push(self.albedo);
        if let Some(n) = self.normal {
            out.push(n);
        }
        if let Some(r) = self.roughness {
            out.push(r);
        }
        if let Some(s) = self.sss_thickness {
            out.push(s);
        }
        out
    }
}

// ---------- Deterministic math, color & procedural noise helpers ----------

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn srgb_rgb_to_linear(rgb: [u8; 3]) -> [f32; 3] {
    [
        srgb_u8_to_linear(rgb[0]),
        srgb_u8_to_linear(rgb[1]),
        srgb_u8_to_linear(rgb[2]),
    ]
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
    ]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let denom = edge1 - edge0;
    if denom.abs() < 1e-8 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn gaussian(d: f32, sigma: f32) -> f32 {
    let s = sigma.max(1e-6);
    let q = d / s;
    (-0.5 * q * q).exp()
}

#[inline]
fn hash2d(ix: i32, iy: i32, seed: u64) -> f32 {
    let mut x = (ix as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (iy as i64 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
        ^ seed;
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    ((x >> 40) as f32) * (1.0 / 16_777_215.0)
}

#[inline]
fn value_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - (ix as f32);
    let fy = y - (iy as f32);
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);

    let v00 = hash2d(ix, iy, seed);
    let v10 = hash2d(ix + 1, iy, seed);
    let v01 = hash2d(ix, iy + 1, seed);
    let v11 = hash2d(ix + 1, iy + 1, seed);

    let a = lerp(v00, v10, ux);
    let b = lerp(v01, v11, ux);
    lerp(a, b, uy)
}

#[inline]
fn fbm_2d(x: f32, y: f32, octaves: usize, seed: u64) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    let mut norm = 0.0_f32;
    let mut freq = 1.0_f32;
    for o in 0..octaves {
        sum += amp * value_noise_2d(x * freq, y * freq, seed.wrapping_add((o as u64) * 1013));
        norm += amp;
        amp *= 0.5;
        freq *= 2.03;
    }
    if norm > 0.0 { sum / norm } else { 0.5 }
}

/// Cellular pore/grain pattern in `[0, 1]`, peaking at cell centers (`1.0`).
#[inline]
fn pore_field(x: f32, y: f32, seed: u64) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - (ix as f32);
    let fy = y - (iy as f32);
    let mut min_d2 = 4.0_f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let jx = hash2d(ix + dx, iy + dy, seed ^ 0x1111) * 0.72 + 0.14;
            let jy = hash2d(ix + dx, iy + dy, seed ^ 0x2222) * 0.72 + 0.14;
            let px = (dx as f32) + jx - fx;
            let py = (dy as f32) + jy - fy;
            let d2 = px * px + py * py;
            if d2 < min_d2 {
                min_d2 = d2;
            }
        }
    }
    let d = min_d2.sqrt();
    (1.0 - smoothstep(0.06, 0.34, d)).clamp(0.0, 1.0)
}

#[inline]
fn encode_normal_u8(nx: f32, ny: f32, nz: f32) -> [u8; 3] {
    let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
    let ux = nx / len;
    let uy = ny / len;
    let uz = nz / len;
    [
        ((ux * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((uy * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((uz * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[inline]
fn encode_scalar_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn encode_srgb3(rgb_lin: [f32; 3]) -> [u8; 3] {
    [
        linear_to_srgb_u8(rgb_lin[0]),
        linear_to_srgb_u8(rgb_lin[1]),
        linear_to_srgb_u8(rgb_lin[2]),
    ]
}

#[inline]
fn uv_for_texel(x: u32, y: u32, w: u32, h: u32) -> (f32, f32) {
    ((x as f32 + 0.5) / (w as f32), (y as f32 + 0.5) / (h as f32))
}

#[inline]
fn rect_sdf(u: f32, v: f32, r: AtlasRect) -> f32 {
    let du = (r.u_min - u).max(u - r.u_max).max(0.0);
    let dv = (r.v_min - v).max(v - r.v_max).max(0.0);
    (du * du + dv * dv).sqrt()
}

/// Parallel row synthesis helper for 4-map (albedo + normal + roughness + sss) regions.
fn synthesize_4maps<F>(
    w: u32,
    h: u32,
    num_threads: usize,
    eval_pixel: F,
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>)
where
    F: Fn(u32, u32) -> ([u8; 3], [u8; 3], u8, u8) + Sync,
{
    let n_px = (w as usize) * (h as usize);
    let mut albedo = vec![0_u8; n_px * 3];
    let mut normal = vec![0_u8; n_px * 3];
    let mut roughness = vec![0_u8; n_px];
    let mut sss = vec![0_u8; n_px];

    let rows_per_chunk = (h as usize).div_ceil(num_threads.max(1)).max(1);
    let row_rgb = (w as usize) * 3;
    let row_s = w as usize;

    threads::scope(|scope| {
        let mut a_rest = albedo.as_mut_slice();
        let mut n_rest = normal.as_mut_slice();
        let mut r_rest = roughness.as_mut_slice();
        let mut s_rest = sss.as_mut_slice();
        let mut y_start = 0_u32;

        while y_start < h {
            let chunk_rows = rows_per_chunk.min((h - y_start) as usize);
            let (a_chunk, a_next) = a_rest.split_at_mut(chunk_rows * row_rgb);
            let (n_chunk, n_next) = n_rest.split_at_mut(chunk_rows * row_rgb);
            let (r_chunk, r_next) = r_rest.split_at_mut(chunk_rows * row_s);
            let (s_chunk, s_next) = s_rest.split_at_mut(chunk_rows * row_s);
            a_rest = a_next;
            n_rest = n_next;
            r_rest = r_next;
            s_rest = s_next;

            let y0 = y_start;
            let f_ref = &eval_pixel;
            scope.spawn(move || {
                for dy in 0..chunk_rows {
                    let y = y0 + dy as u32;
                    let base3 = dy * row_rgb;
                    let base1 = dy * row_s;
                    for x in 0..w {
                        let (a, n, r, s) = f_ref(x, y);
                        let i3 = base3 + (x as usize) * 3;
                        a_chunk[i3] = a[0];
                        a_chunk[i3 + 1] = a[1];
                        a_chunk[i3 + 2] = a[2];
                        n_chunk[i3] = n[0];
                        n_chunk[i3 + 1] = n[1];
                        n_chunk[i3 + 2] = n[2];
                        let i1 = base1 + (x as usize);
                        r_chunk[i1] = r;
                        s_chunk[i1] = s;
                    }
                }
            });

            y_start += chunk_rows as u32;
        }
    });

    (albedo, normal, roughness, sss)
}

/// Parallel row synthesis helper for 3-map (albedo + normal + roughness) garment regions.
fn synthesize_3maps<F>(
    w: u32,
    h: u32,
    num_threads: usize,
    eval_pixel: F,
) -> (Vec<u8>, Vec<u8>, Vec<u8>)
where
    F: Fn(u32, u32) -> ([u8; 3], [u8; 3], u8) + Sync,
{
    let n_px = (w as usize) * (h as usize);
    let mut albedo = vec![0_u8; n_px * 3];
    let mut normal = vec![0_u8; n_px * 3];
    let mut roughness = vec![0_u8; n_px];

    let rows_per_chunk = (h as usize).div_ceil(num_threads.max(1)).max(1);
    let row_rgb = (w as usize) * 3;
    let row_s = w as usize;

    threads::scope(|scope| {
        let mut a_rest = albedo.as_mut_slice();
        let mut n_rest = normal.as_mut_slice();
        let mut r_rest = roughness.as_mut_slice();
        let mut y_start = 0_u32;

        while y_start < h {
            let chunk_rows = rows_per_chunk.min((h - y_start) as usize);
            let (a_chunk, a_next) = a_rest.split_at_mut(chunk_rows * row_rgb);
            let (n_chunk, n_next) = n_rest.split_at_mut(chunk_rows * row_rgb);
            let (r_chunk, r_next) = r_rest.split_at_mut(chunk_rows * row_s);
            a_rest = a_next;
            n_rest = n_next;
            r_rest = r_next;

            let y0 = y_start;
            let f_ref = &eval_pixel;
            scope.spawn(move || {
                for dy in 0..chunk_rows {
                    let y = y0 + dy as u32;
                    let base3 = dy * row_rgb;
                    let base1 = dy * row_s;
                    for x in 0..w {
                        let (a, n, r) = f_ref(x, y);
                        let i3 = base3 + (x as usize) * 3;
                        a_chunk[i3] = a[0];
                        a_chunk[i3 + 1] = a[1];
                        a_chunk[i3 + 2] = a[2];
                        n_chunk[i3] = n[0];
                        n_chunk[i3 + 1] = n[1];
                        n_chunk[i3 + 2] = n[2];
                        r_chunk[base1 + (x as usize)] = r;
                    }
                }
            });

            y_start += chunk_rows as u32;
        }
    });

    (albedo, normal, roughness)
}

fn synthesize_1map<F>(w: u32, h: u32, num_threads: usize, eval_pixel: F) -> Vec<u8>
where
    F: Fn(u32, u32) -> [u8; 3] + Sync,
{
    let n_px = (w as usize) * (h as usize);
    let mut albedo = vec![0_u8; n_px * 3];
    let rows_per_chunk = (h as usize).div_ceil(num_threads.max(1)).max(1);
    let row_rgb = (w as usize) * 3;

    threads::scope(|scope| {
        let mut a_rest = albedo.as_mut_slice();
        let mut y_start = 0_u32;

        while y_start < h {
            let chunk_rows = rows_per_chunk.min((h - y_start) as usize);
            let (a_chunk, a_next) = a_rest.split_at_mut(chunk_rows * row_rgb);
            a_rest = a_next;
            let y0 = y_start;
            let f_ref = &eval_pixel;
            scope.spawn(move || {
                for dy in 0..chunk_rows {
                    let y = y0 + dy as u32;
                    let base3 = dy * row_rgb;
                    for x in 0..w {
                        let a = f_ref(x, y);
                        let i3 = base3 + (x as usize) * 3;
                        a_chunk[i3] = a[0];
                        a_chunk[i3 + 1] = a[1];
                        a_chunk[i3 + 2] = a[2];
                    }
                }
            });
            y_start += chunk_rows as u32;
        }
    });
    albedo
}

// ---------- HeadFace Synthesizer ----------

#[inline]
fn eval_brow_mask(u: f32, v: f32, center: [f32; 2], mirror_x: f32, seed: u64) -> f32 {
    // Local coordinates: lx > 0 goes laterally toward temple, ly > 0 goes up
    let lx = (u - center[0]) * mirror_x;
    let ly = v - center[1];
    // Softly arched brow curve peaking slightly lateral of center while staying aligned at center[1]
    let arch_y = 0.006 * (1.0 - ((lx - 0.018) / 0.055).powi(2)).max(-0.5) - 0.004;
    let rel_y = ly - arch_y;
    let half_w = 0.058;
    if lx.abs() > half_w + 0.015 || rel_y.abs() > 0.026 {
        return 0.0;
    }
    let t = (lx + half_w) / (2.0 * half_w); // 0 = medial head, 1 = lateral tail
    let half_thick = lerp(0.012, 0.0045, smoothstep(0.38, 1.0, t)) * smoothstep(-0.02, 0.12, t);
    let env_x = smoothstep(-half_w - 0.008, -half_w + 0.010, lx)
        * (1.0 - smoothstep(half_w - 0.012, half_w + 0.008, lx));
    let env_y = gaussian(rel_y, half_thick.max(0.003));
    let envelope = (env_x * env_y).clamp(0.0, 1.0);
    if envelope < 0.01 {
        return 0.0;
    }

    // Feathered directional hair strands over soft natural brow-shadow core
    let slant = lerp(0.15, 0.78, t);
    let strand_coord = (lx - slant * rel_y) * 1450.0;
    let strand_phase = value_noise_2d(strand_coord * 0.65, rel_y * 110.0, seed ^ 0x4252);
    let fine_strand = 0.5 + 0.5 * (strand_coord * 2.2 + strand_phase * 2.8).sin();
    let hair_density = smoothstep(0.24, 0.80, fine_strand * 0.76 + strand_phase * 0.28);
    let base_fill = 0.56 * envelope * envelope;
    (base_fill + envelope * 0.44 * hair_density).clamp(0.0, 0.98)
}

#[inline]
fn eval_lip_features(u: f32, v: f32) -> (f32, f32, f32) {
    let cx = AtlasLayout::HEAD_LIP_CENTER[0];
    let cy = AtlasLayout::HEAD_LIP_CENTER[1];
    let half_w = AtlasLayout::HEAD_LIP_WIDTH * 0.5;
    let dx = (u - cx) / half_w.max(1e-4);
    let dy = (v - cy) / 0.042;
    if dx.abs() > 1.35 || dy.abs() > 1.45 {
        return (0.0, 0.0, 0.0);
    }

    // Cupid's bow upper profile + fuller lower lip profile with crisp natural vermilion edge
    let bow = 0.28 * gaussian(dx.abs() - 0.32, 0.22) - 0.12 * gaussian(dx, 0.16);
    let upper_edge = (0.60 + bow) * (1.0 - 0.78 * dx * dx).max(0.0);
    let lower_edge = -0.80 * (1.0 - 0.72 * dx * dx).max(0.0);

    let in_upper = if dy >= -0.05 && dy <= upper_edge + 0.18 {
        smoothstep(upper_edge + 0.15, upper_edge - 0.11, dy) * smoothstep(-0.10, 0.04, dy)
    } else {
        0.0
    };
    let in_lower = if dy <= 0.05 && dy >= lower_edge - 0.20 {
        smoothstep(lower_edge - 0.18, lower_edge + 0.13, dy) * smoothstep(0.10, -0.04, dy)
    } else {
        0.0
    };
    let horiz = 1.0 - smoothstep(0.72, 1.06, dx.abs());
    let lip_mask = ((in_upper + in_lower).min(1.0) * horiz).clamp(0.0, 1.0);

    // Subtle soft parting crease around dy = 0 (avoid harsh dark line)
    let seam_wave = 0.04 * (dx * 3.0).cos();
    let mouth_part = gaussian(dy - seam_wave, 0.10) * (1.0 - smoothstep(0.76, 1.02, dx.abs()));

    // Lower-lip pillow specular gloss highlight
    let gloss_band = gaussian(dy + 0.36, 0.24) * (1.0 - smoothstep(0.55, 0.95, dx.abs()));
    (lip_mask, mouth_part, (gloss_band * lip_mask).clamp(0.0, 1.0))
}

#[inline]
fn eval_eye_socket(u: f32, v: f32, center: [f32; 2], mirror_x: f32) -> (f32, f32, f32) {
    let lx = (u - center[0]) * mirror_x;
    let ly = v - center[1];
    let r2 = (lx / 0.074).powi(2) + (ly / 0.046).powi(2);
    if r2 > 2.4 {
        return (0.0, 0.0, 0.0);
    }
    let socket = gaussian(r2.sqrt(), 0.80);
    // Upper eyelid crease above eye center (warm taupe-brown shadow)
    let crease_y = 0.020 * (1.0 - (lx / 0.062).powi(2)).max(0.0);
    let crease = gaussian(ly - crease_y - 0.011, 0.0055) * (1.0 - smoothstep(0.045, 0.070, lx.abs()));
    // Crisp upper & lower lashline definition around lid margin
    let upper_lash = gaussian(ly - crease_y * 0.42, 0.0028) * (1.0 - smoothstep(0.042, 0.062, lx.abs()));
    let lower_lash = gaussian(ly + 0.015, 0.0028) * (1.0 - smoothstep(0.036, 0.056, lx.abs()));
    let lower_lid = gaussian(ly + 0.022, 0.010) * (1.0 - smoothstep(0.035, 0.058, lx.abs()));
    (
        (socket * 0.55 + crease * 0.85).clamp(0.0, 1.0),
        (upper_lash + lower_lash * 0.65).clamp(0.0, 1.0),
        lower_lid,
    )
}

#[inline]
fn eval_head_hair_patch(u: f32, v: f32, seed: u64) -> (f32, [f32; 3], f32) {
    let root_col = srgb_rgb_to_linear([116, 102, 86]); // cool taupe-ash root near v = 0.78
    let mid_blonde = srgb_rgb_to_linear([212, 194, 160]); // champagne golden-blonde midtone
    let lit_blonde = srgb_rgb_to_linear([232, 216, 184]); // sunlit champagne-cream highlights

    let t_len = ((v - 0.78) / 0.19).clamp(0.0, 1.0);
    let warp = value_noise_2d(u * 24.0, v * 14.0, seed ^ 0x711) - 0.5;
    let u_w = u + 0.008 * (v * 52.0 + warp * 3.0).sin();

    let lock = fbm_2d(u_w * 95.0, v * 11.0, 3, seed ^ 0x712);
    let med = fbm_2d(u_w * 340.0, v * 18.0, 3, seed ^ 0x713);
    let phase = value_noise_2d(u_w * 420.0, v * 30.0, seed ^ 0x714);
    let fiber = 0.5 + 0.5 * (u_w * 2600.0 + phase * 3.8).sin();
    let strand_hi = (fiber * 0.52 + med * 0.30 + lock * 0.18).clamp(0.0, 1.0);

    let root_blend = smoothstep(0.0, 0.38, t_len);
    let base_blonde = lerp3(mid_blonde, lit_blonde, smoothstep(0.28, 0.88, strand_hi));
    let mut col = lerp3(root_col, base_blonde, (root_blend * 0.90 + 0.10 * fiber).clamp(0.0, 1.0));
    // Subtle dark inter-strand micro-shadowing for depth
    let crevice = smoothstep(0.45, 0.12, strand_hi);
    col = lerp3(col, root_col, crevice * 0.32);

    let h = 0.38 * fiber + 0.28 * med + 0.16 * lock;
    let rough = lerp(0.40, 0.32, strand_hi);
    (h, col, rough)
}

#[inline]
fn head_face_height(u: f32, v: f32, seed: u64) -> f32 {
    if (0.04..=0.66).contains(&u) && (0.76..=0.99).contains(&v) {
        return eval_head_hair_patch(u, v, seed).0;
    }
    let micro_grain = fbm_2d(u * 380.0, v * 380.0, 3, seed ^ 0xA001) - 0.5;
    let fine_pores = pore_field(u * 460.0, v * 460.0, seed ^ 0xA002);

    let cx = 0.35_f32;
    let nose_zone = gaussian(u - cx, 0.045) * gaussian(v - 0.34, 0.09);
    let cheek_l = gaussian(u - 0.21, 0.07) * gaussian(v - 0.36, 0.07);
    let cheek_r = gaussian(u - 0.49, 0.07) * gaussian(v - 0.36, 0.07);
    let forehead = gaussian(u - cx, 0.13) * gaussian(v - 0.64, 0.07);
    let pore_gain = 0.25 + 0.95 * nose_zone + 0.75 * (cheek_l + cheek_r) + 0.40 * forehead;
    let mut h = micro_grain * 0.08 - fine_pores * 0.12 * pore_gain;

    // Vertical lip creases
    let (lip_mask, mouth_part, _) = eval_lip_features(u, v);
    if lip_mask > 0.01 {
        let dx = u - AtlasLayout::HEAD_LIP_CENTER[0];
        let dy = v - AtlasLayout::HEAD_LIP_CENTER[1];
        let radial = dx + 0.22 * dx * dy.signum();
        let crease_wave = (radial * 520.0 + value_noise_2d(u * 140.0, v * 140.0, seed ^ 0xB001) * 2.5).sin();
        let lip_pillow = gaussian(dy.abs() - 0.015, 0.014);
        h += lip_mask * (0.28 * lip_pillow - 0.10 * crease_wave.abs());
        h -= 0.35 * mouth_part;
    }

    // Eyelid crease & ear ridges
    let (_, crease_l, _) = eval_eye_socket(u, v, AtlasLayout::HEAD_LEFT_EYE_CENTER, 1.0);
    let (_, crease_r, _) = eval_eye_socket(u, v, AtlasLayout::HEAD_RIGHT_EYE_CENTER, -1.0);
    h -= 0.18 * (crease_l + crease_r);

    if AtlasLayout::HEAD_FACE_EARS.contains(u, v) {
        let [eu, ev] = AtlasLayout::HEAD_FACE_EARS.unmap_uv(u, v);
        let r = ((eu - 0.5).powi(2) + (ev - 0.5).powi(2)).sqrt();
        let helix = gaussian(r - 0.34, 0.07);
        let antihelix = gaussian(r - 0.20, 0.06);
        h += 0.25 * helix + 0.15 * antihelix;
    }

    h
}

#[must_use]
pub fn synthesize_head_face(cfg: &CharacterTextureConfig) -> AtlasTextureSet {
    let (w, h) = cfg.region_dimensions(AtlasRegionId::HeadFace);
    let seed = cfg.seed;

    // Calibrated intrinsic diffuse skin & feature reflectance (renders to #E0BCA9 / #E7BDA3 / #C57E76 under SSS + studio tonemap)
    let skin_lit = srgb_rgb_to_linear([238, 206, 189]); // #EECEBD -> lit ~#E0BCA9
    let skin_highlight = srgb_rgb_to_linear([246, 222, 207]); // delicate nose-bridge/cheekbone highlight
    let skin_shadow = srgb_rgb_to_linear([202, 156, 132]);
    let cheek_blush = srgb_rgb_to_linear([230, 173, 157]); // #E6AD9D soft warm cheek blush
    let lip_base = srgb_rgb_to_linear([210, 132, 124]); // #D2847C warm rose-peach lips
    let lip_deep = srgb_rgb_to_linear([176, 98, 92]);
    let brow_ash = srgb_rgb_to_linear([124, 99, 78]); // #7C634E crisp natural ash-blonde brows
    let socket_warm = srgb_rgb_to_linear([158, 124, 105]); // #9E7C69 warm taupe-brown eyelid crease
    let lash_dark = srgb_rgb_to_linear([68, 50, 42]); // sharp upper/lower lashline shading

    let du = 1.0 / (w as f32).max(16.0);
    let dv = 1.0 / (h as f32).max(16.0);
    let normal_strength = 0.0028;

    let (albedo_data, normal_data, rough_data, sss_data) =
        synthesize_4maps(w, h, cfg.effective_threads(), |x, y| {
            let (u, v) = uv_for_texel(x, y, w, h);

            // Blonde hair-strand region in unused upper HeadFace chart [0.04..0.66, 0.76..0.99]
            if (0.04..=0.66).contains(&u) && (0.76..=0.99).contains(&v) {
                let (_, hair_col, hair_rough) = eval_head_hair_patch(u, v, seed);
                let h_l = eval_head_hair_patch(u - du, v, seed).0;
                let h_r = eval_head_hair_patch(u + du, v, seed).0;
                let h_d = eval_head_hair_patch(u, v - dv, seed).0;
                let h_u = eval_head_hair_patch(u, v + dv, seed).0;
                let dh_du = (h_r - h_l) / (2.0 * du);
                let dh_dv = (h_u - h_d) / (2.0 * dv);
                return (
                    encode_srgb3(hair_col),
                    encode_normal_u8(-dh_du * 0.0024, -dh_dv * 0.0024, 1.0),
                    encode_scalar_u8(hair_rough),
                    0, // sss = 0.0 for hair cap/locks
                );
            }

            // Epidermal mottled melanin/hemoglobin variation
            let macro_var = fbm_2d(u * 14.0, v * 14.0, 4, seed ^ 0x101) - 0.5;
            let micro_var = fbm_2d(u * 96.0, v * 96.0, 3, seed ^ 0x102) - 0.5;
            let pores = pore_field(u * 420.0, v * 420.0, seed ^ 0x103);

            let mut col = lerp3(skin_lit, skin_shadow, (0.12 + 0.15 * macro_var).clamp(0.0, 0.38));
            for ch in &mut col {
                *ch = (*ch + micro_var * 0.024 - pores * 0.010).clamp(0.02, 0.96);
            }

            let mut rough = 0.44 + micro_var * 0.03;
            let mut sss = 0.56 + macro_var * 0.05;

            // Front face landmarks & anatomical shading
            let face_env = 1.0 - smoothstep(0.0, 0.08, rect_sdf(u, v, AtlasLayout::HEAD_FACE_FRONT));
            if face_env > 0.0 {
                // Soft rosy-peach cheek contour/blush (#E6AD9D) & nose-tip warmth
                let cheek_l = gaussian((u - 0.21) * 1.1, 0.068) * gaussian(v - 0.36, 0.058);
                let cheek_r = gaussian((u - 0.49) * 1.1, 0.068) * gaussian(v - 0.36, 0.058);
                let nose_tip = gaussian(u - 0.35, 0.032) * gaussian(v - 0.33, 0.028);
                let blush = ((cheek_l + cheek_r) * 0.48 + nose_tip * 0.36) * face_env;
                col = lerp3(col, cheek_blush, blush.clamp(0.0, 0.58));

                // Delicate nose-bridge highlight & soft alar lateral shadows
                let nose_bridge_hi = gaussian(u - 0.35, 0.014) * gaussian(v - 0.40, 0.075);
                let alar_l = gaussian(u - 0.312, 0.016) * gaussian(v - 0.335, 0.038);
                let alar_r = gaussian(u - 0.388, 0.016) * gaussian(v - 0.335, 0.038);
                col = lerp3(col, skin_highlight, (nose_bridge_hi * 0.38 * face_env).clamp(0.0, 0.42));
                col = lerp3(col, skin_shadow, ((alar_l + alar_r) * 0.24 * face_env).clamp(0.0, 0.28));

                // Subtle jawline / under-lip chin contour
                let jaw_l = gaussian(u - 0.11, 0.048) * (1.0 - smoothstep(0.32, 0.50, v));
                let jaw_r = gaussian(u - 0.59, 0.048) * (1.0 - smoothstep(0.32, 0.50, v));
                let chin_cleft = gaussian(u - 0.35, 0.040) * gaussian(v - 0.165, 0.014);
                col = lerp3(
                    col,
                    skin_shadow,
                    (((jaw_l + jaw_r) * 0.34 + chin_cleft * 0.22) * face_env).clamp(0.0, 0.38),
                );

                // Nostril cavities & thin nasal alae SSS
                let nostril_l = gaussian(u - 0.328, 0.011) * gaussian(v - 0.308, 0.008);
                let nostril_r = gaussian(u - 0.372, 0.011) * gaussian(v - 0.308, 0.008);
                let nostrils = (nostril_l + nostril_r).clamp(0.0, 1.0);
                col = lerp3(col, lip_deep, nostrils * 0.40);
                let nose_alae = gaussian(u - 0.35, 0.046) * gaussian(v - 0.315, 0.024);
                sss = lerp(sss, 0.90, (nose_alae * 0.75).clamp(0.0, 1.0));

                // T-zone specular sheen (forehead, nose bridge, cheekbones, chin)
                let forehead = gaussian(u - 0.35, 0.11) * gaussian(v - 0.64, 0.065);
                let nose_bridge = gaussian(u - 0.35, 0.024) * gaussian(v - 0.41, 0.085);
                let cheekbones = (cheek_l + cheek_r) * 0.8;
                let chin = gaussian(u - 0.35, 0.045) * gaussian(v - 0.13, 0.030);
                let t_zone = (forehead + nose_bridge + cheekbones * 0.7 + chin * 0.65).clamp(0.0, 1.0);
                rough = lerp(rough, 0.34, t_zone);

                // Eye sockets, warm taupe-brown upper-eyelid crease (#9E7C69) & crisp lashlines
                let (sock_l, lash_l, low_l) =
                    eval_eye_socket(u, v, AtlasLayout::HEAD_LEFT_EYE_CENTER, 1.0);
                let (sock_r, lash_r, low_r) =
                    eval_eye_socket(u, v, AtlasLayout::HEAD_RIGHT_EYE_CENTER, -1.0);
                let sock = (sock_l + sock_r).clamp(0.0, 1.0);
                let lash = (lash_l + lash_r).clamp(0.0, 1.0);
                let lower_lid = (low_l + low_r).clamp(0.0, 1.0);
                col = lerp3(col, socket_warm, (sock * 0.56).clamp(0.0, 0.60));
                col = lerp3(col, lash_dark, (lash * 0.78).clamp(0.0, 0.82));
                rough = lerp(rough, 0.30, sock * 0.65);
                sss = lerp(sss, 0.88, (lower_lid * 0.85 + sock * 0.25).clamp(0.0, 1.0));

                // Feathered ash-blonde eyebrows (#7C634E)
                let brow_l = eval_brow_mask(u, v, AtlasLayout::HEAD_LEFT_BROW_CENTER, 1.0, seed);
                let brow_r = eval_brow_mask(u, v, AtlasLayout::HEAD_RIGHT_BROW_CENTER, -1.0, seed ^ 7);
                let brow = brow_l.max(brow_r);
                col = lerp3(col, brow_ash, brow);
                rough = lerp(rough, 0.54, brow * 0.75);

                // Cupid's-bow natural rose-peach lips (#D2847C, glossy highlight ~0.16)
                let (lip_mask, mouth_part, lip_gloss) = eval_lip_features(u, v);
                if lip_mask > 0.0 {
                    let lip_col = lerp3(lip_base, lip_deep, mouth_part * 0.40);
                    col = lerp3(col, lip_col, lip_mask);
                    rough = lerp(rough, (0.23 - 0.075 * lip_gloss).clamp(0.14, 0.26), lip_mask);
                    sss = lerp(sss, 0.93, lip_mask);
                }
            }

            // Ears (high SSS translucency + gentle cartilage tonal variation)
            if AtlasLayout::HEAD_FACE_EARS.contains(u, v)
                || rect_sdf(u, v, AtlasLayout::HEAD_FACE_EARS) < 0.03
            {
                let [eu, ev] = AtlasLayout::HEAD_FACE_EARS.unmap_uv(u, v);
                let concha = gaussian((eu - 0.5).hypot(ev - 0.5), 0.24);
                col = lerp3(col, socket_warm, concha * 0.34);
                col = lerp3(col, cheek_blush, (1.0 - concha) * 0.16);
                sss = lerp(sss, 0.96, 0.88);
                rough = lerp(rough, 0.38, 0.5);
            }

            // Neck subtle warmth & vertical tendon blend
            if AtlasLayout::HEAD_FACE_NECK.contains(u, v) {
                let [nu, nv] = AtlasLayout::HEAD_FACE_NECK.unmap_uv(u, v);
                let under_chin = (1.0 - smoothstep(0.60, 0.95, nv)) * 0.22;
                let hollow = gaussian(nu - 0.5, 0.12) * gaussian(nv - 0.18, 0.12) * 0.18;
                col = lerp3(col, skin_shadow, (under_chin + hollow).clamp(0.0, 0.30));
            }

            // Tangent-space normal via finite difference of heightfield
            let h_l = head_face_height(u - du, v, seed);
            let h_r = head_face_height(u + du, v, seed);
            let h_d = head_face_height(u, v - dv, seed);
            let h_u = head_face_height(u, v + dv, seed);
            let dh_du = (h_r - h_l) / (2.0 * du);
            let dh_dv = (h_u - h_d) / (2.0 * dv);

            (
                encode_srgb3(col),
                encode_normal_u8(-dh_du * normal_strength, -dh_dv * normal_strength, 1.0),
                encode_scalar_u8(rough.clamp(0.08, 0.95)),
                encode_scalar_u8(sss.clamp(0.05, 1.0)),
            )
        });

    AtlasTextureSet {
        region: AtlasRegionId::HeadFace,
        albedo: TextureAsset {
            id: "head_face_albedo".to_owned(),
            atlas_region: AtlasRegionId::HeadFace,
            width: w,
            height: h,
            channels: 3,
            is_srgb: true,
            data: albedo_data,
        },
        normal: Some(TextureAsset {
            id: "head_face_normal".to_owned(),
            atlas_region: AtlasRegionId::HeadFace,
            width: w,
            height: h,
            channels: 3,
            is_srgb: false,
            data: normal_data,
        }),
        roughness: Some(TextureAsset {
            id: "head_face_roughness".to_owned(),
            atlas_region: AtlasRegionId::HeadFace,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: rough_data,
        }),
        sss_thickness: Some(TextureAsset {
            id: "head_face_sss".to_owned(),
            atlas_region: AtlasRegionId::HeadFace,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: sss_data,
        }),
    }
}

// ---------- BodySkin Synthesizer ----------

#[inline]
fn body_skin_height(u: f32, v: f32, seed: u64) -> f32 {
    let grain = fbm_2d(u * 320.0, v * 320.0, 3, seed ^ 0xC001) - 0.5;
    let pores = pore_field(u * 380.0, v * 380.0, seed ^ 0xC002);
    let mut h = grain * 0.08 - pores * 0.07;

    if AtlasLayout::BODY_ARMS_HANDS.contains(u, v) {
        let [au, av] = AtlasLayout::BODY_ARMS_HANDS.unmap_uv(u, v);
        // Wrist & knuckle fine horizontal creases on distal arm/hand chart
        if av > 0.68 {
            let wrist_crease = gaussian(av - 0.72, 0.008) * (au * 110.0).sin().abs();
            let knuckle_crease = gaussian(av - 0.84, 0.012) * (au * 150.0).cos();
            h -= 0.14 * wrist_crease + 0.10 * knuckle_crease;
        }
        // Subtle fingernail plate relief near distal finger tips
        if av > 0.90 {
            let nail_plate = gaussian(((au * 5.0).fract() - 0.5).abs(), 0.18) * gaussian(av - 0.94, 0.018);
            h += 0.12 * nail_plate;
        }
    }
    h
}

#[must_use]
pub fn synthesize_body_skin(cfg: &CharacterTextureConfig) -> AtlasTextureSet {
    let (w, h) = cfg.region_dimensions(AtlasRegionId::BodySkin);
    let seed = cfg.seed;

    // Calibrated intrinsic diffuse skin reflectance matching HeadFace (#EECEBD / #F3D4C0 -> #E0BCA9 / #E7BDA3 shaded)
    let skin_base = srgb_rgb_to_linear([238, 206, 189]);
    let skin_cleavage_lit = srgb_rgb_to_linear([243, 212, 192]);
    let skin_shadow = srgb_rgb_to_linear([208, 166, 143]);
    let rose_blush = srgb_rgb_to_linear([234, 184, 168]);
    let nail_ivory = srgb_rgb_to_linear([244, 224, 214]);

    let du = 1.0 / (w as f32).max(16.0);
    let dv = 1.0 / (h as f32).max(16.0);
    let normal_strength = 0.0024;

    let (albedo_data, normal_data, rough_data, sss_data) =
        synthesize_4maps(w, h, cfg.effective_threads(), |x, y| {
            let (u, v) = uv_for_texel(x, y, w, h);
            let macro_var = fbm_2d(u * 12.0, v * 12.0, 4, seed ^ 0x201) - 0.5;
            let micro_var = fbm_2d(u * 84.0, v * 84.0, 3, seed ^ 0x202) - 0.5;
            let pores = pore_field(u * 360.0, v * 360.0, seed ^ 0x203);

            let mut col = lerp3(skin_base, skin_shadow, (0.12 + 0.14 * macro_var).clamp(0.0, 0.35));
            for ch in &mut col {
                *ch = (*ch + micro_var * 0.022 - pores * 0.008).clamp(0.02, 0.96);
            }
            let mut rough = 0.44 + micro_var * 0.025;
            let mut sss = 0.48 + macro_var * 0.04;

            // Front torso & cleavage warmth
            if rect_sdf(u, v, AtlasLayout::BODY_FRONT_TORSO) < 0.04 {
                let [tu, tv] = AtlasLayout::BODY_FRONT_TORSO.unmap_uv(u, v);
                let cl_u = AtlasLayout::BODY_CLEAVAGE_U;
                let bust_slope = gaussian(u - cl_u, 0.105) * gaussian(tv - 0.62, 0.18);
                col = lerp3(col, skin_cleavage_lit, (bust_slope * 0.68).clamp(0.0, 0.72));

                // Deep cleavage shadow & warm SSS rim
                let cleavage_line = gaussian(u - cl_u, 0.012) * gaussian(tv - 0.56, 0.14);
                col = lerp3(col, skin_shadow, (cleavage_line * 0.42).clamp(0.0, 0.45));
                sss = lerp(sss, 0.78, (bust_slope * 0.55 + cleavage_line * 0.45).clamp(0.0, 1.0));

                // Clavicles & sternum sheen
                let clavicle = (gaussian(tu - 0.32, 0.14) + gaussian(tu - 0.68, 0.14))
                    * gaussian(tv - 0.88, 0.055);
                let sternum = gaussian(u - cl_u, 0.03) * gaussian(tv - 0.76, 0.08);
                col = lerp3(col, skin_cleavage_lit, (clavicle * 0.35).clamp(0.0, 0.4));
                col = lerp3(col, skin_shadow, (sternum * 0.15).clamp(0.0, 0.2));
                rough = lerp(rough, 0.37, (clavicle * 0.75 + bust_slope * 0.65).clamp(0.0, 1.0));
            }

            // Back torso (scapula/spine)
            if rect_sdf(u, v, AtlasLayout::BODY_BACK_TORSO) < 0.04 {
                let [bu, bv] = AtlasLayout::BODY_BACK_TORSO.unmap_uv(u, v);
                let spine = gaussian(bu - 0.5, 0.035) * gaussian(bv - 0.55, 0.35);
                let shoulders = (gaussian(bu - 0.28, 0.12) + gaussian(bu - 0.72, 0.12))
                    * gaussian(bv - 0.80, 0.12);
                col = lerp3(col, skin_shadow, (spine * 0.20).clamp(0.0, 0.25));
                rough = lerp(rough, 0.38, shoulders.clamp(0.0, 0.8));
            }

            // Arms, elbows, hands, knuckles & fingernails
            if rect_sdf(u, v, AtlasLayout::BODY_ARMS_HANDS) < 0.04 {
                let [au, av] = AtlasLayout::BODY_ARMS_HANDS.unmap_uv(u, v);
                let shoulder = gaussian(av - 0.10, 0.10);
                let elbow = gaussian(av - 0.48, 0.06) * gaussian(au - 0.5, 0.22);
                let knuckles = gaussian(av - 0.84, 0.035);
                let fingers = smoothstep(0.76, 0.96, av);
                let nail = if av > 0.90 {
                    gaussian(((au * 5.0).fract() - 0.5).abs(), 0.16) * gaussian(av - 0.94, 0.016)
                } else {
                    0.0
                };
                col = lerp3(col, rose_blush, ((elbow * 0.22 + knuckles * 0.26) * 0.9).clamp(0.0, 0.35));
                col = lerp3(col, nail_ivory, (nail * 0.72).clamp(0.0, 0.75));
                rough = lerp(rough, 0.38, shoulder.clamp(0.0, 0.8));
                rough = lerp(rough, 0.22, nail.clamp(0.0, 0.9));
                sss = lerp(sss, 0.88, fingers.clamp(0.0, 1.0));
            }

            // Lower legs / knees / ankles
            if rect_sdf(u, v, AtlasLayout::BODY_LEGS_ANKLES) < 0.04 {
                let [lu, lv] = AtlasLayout::BODY_LEGS_ANKLES.unmap_uv(u, v);
                let knee = gaussian(lv - 0.32, 0.08) * gaussian(lu - 0.5, 0.22);
                let ankle = smoothstep(0.75, 0.98, lv);
                col = lerp3(col, rose_blush, (knee * 0.18).clamp(0.0, 0.22));
                rough = lerp(rough, 0.39, (knee * 0.4).clamp(0.0, 0.5));
                sss = lerp(sss, 0.76, ankle.clamp(0.0, 0.8));
            }

            let h_l = body_skin_height(u - du, v, seed);
            let h_r = body_skin_height(u + du, v, seed);
            let h_d = body_skin_height(u, v - dv, seed);
            let h_u = body_skin_height(u, v + dv, seed);
            let dh_du = (h_r - h_l) / (2.0 * du);
            let dh_dv = (h_u - h_d) / (2.0 * dv);

            (
                encode_srgb3(col),
                encode_normal_u8(-dh_du * normal_strength, -dh_dv * normal_strength, 1.0),
                encode_scalar_u8(rough.clamp(0.10, 0.95)),
                encode_scalar_u8(sss.clamp(0.05, 1.0)),
            )
        });

    AtlasTextureSet {
        region: AtlasRegionId::BodySkin,
        albedo: TextureAsset {
            id: "body_skin_albedo".to_owned(),
            atlas_region: AtlasRegionId::BodySkin,
            width: w,
            height: h,
            channels: 3,
            is_srgb: true,
            data: albedo_data,
        },
        normal: Some(TextureAsset {
            id: "body_skin_normal".to_owned(),
            atlas_region: AtlasRegionId::BodySkin,
            width: w,
            height: h,
            channels: 3,
            is_srgb: false,
            data: normal_data,
        }),
        roughness: Some(TextureAsset {
            id: "body_skin_roughness".to_owned(),
            atlas_region: AtlasRegionId::BodySkin,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: rough_data,
        }),
        sss_thickness: Some(TextureAsset {
            id: "body_skin_sss".to_owned(),
            atlas_region: AtlasRegionId::BodySkin,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: sss_data,
        }),
    }
}

// ---------- Eyes Synthesizer ----------

#[must_use]
pub fn synthesize_eyes(cfg: &CharacterTextureConfig) -> AtlasTextureSet {
    let (w, h) = cfg.region_dimensions(AtlasRegionId::Eyes);
    let seed = cfg.seed;

    let pupil_col = [0.004_f32, 0.004, 0.005];
    let iris_slate = srgb_rgb_to_linear([108, 127, 138]); // blue-grey cool stroma
    let iris_light = srgb_rgb_to_linear([152, 171, 180]);
    let iris_deep = srgb_rgb_to_linear([68, 84, 94]);
    let iris_ochre = srgb_rgb_to_linear([156, 134, 98]); // golden-ochre peripupillary ring
    let limbal_col = srgb_rgb_to_linear([42, 54, 62]); // dark limbal ring
    let sclera_white = srgb_rgb_to_linear([236, 232, 229]); // warm ivory sclera (never 255)
    let sclera_edge = srgb_rgb_to_linear([224, 198, 194]); // subtle pink-warm edge tint
    let vein_red = srgb_rgb_to_linear([192, 114, 114]);

    let albedo_data = synthesize_1map(w, h, cfg.effective_threads(), |x, y| {
        let (u, v) = uv_for_texel(x, y, w, h);

        // Evaluate sclera background first so gutters around iris also blend smoothly
        let eval_sclera = |uu: f32, vv: f32| -> [f32; 3] {
            let [su, sv] = AtlasLayout::EYES_SCLERA_RECT.unmap_uv(uu, vv);
            let edge_d = ((su - 0.5).abs().max((sv - 0.5).abs()) * 2.0).clamp(0.0, 1.0);
            let mut sc = lerp3(sclera_white, sclera_edge, smoothstep(0.55, 1.0, edge_d) * 0.65);

            // Delicate branching capillary veins in outer sclera
            let n_warp = fbm_2d(su * 16.0, sv * 16.0, 3, seed ^ 0x301) - 0.5;
            let v1 = (su * 22.0 + n_warp * 3.5)
                .sin()
                .abs()
                .min((sv * 19.0 - n_warp * 3.2).cos().abs());
            let vein1 = (1.0 - smoothstep(0.0, 0.055, v1)) * smoothstep(0.45, 0.92, edge_d);
            let v2 = (su * 37.0 - sv * 29.0 + n_warp * 4.5).sin().abs();
            let vein2 = (1.0 - smoothstep(0.0, 0.035, v2)) * smoothstep(0.60, 0.98, edge_d);
            let vein = (vein1 * 0.45 + vein2 * 0.35).clamp(0.0, 0.55);
            sc = lerp3(sc, vein_red, vein);
            sc
        };

        if u <= 0.48 && v <= 0.48 {
            let dx = u - AtlasLayout::EYES_IRIS_CENTER[0];
            let dy = v - AtlasLayout::EYES_IRIS_CENTER[1];
            let r = (dx * dx + dy * dy).sqrt();
            let theta = dy.atan2(dx);

            // Angular radial fiber noise (wrap smoothly around theta via cos/sin)
            let ca = theta.cos();
            let sa = theta.sin();
            let fiber_a = fbm_2d(ca * 18.0 + 3.0, sa * 18.0 + 3.0, 4, seed ^ 0x311);
            let fiber_b = fbm_2d(ca * 42.0 + r * 45.0, sa * 42.0 - r * 45.0, 3, seed ^ 0x312);
            let fiber = (fiber_a * 0.60 + fiber_b * 0.40).clamp(0.0, 1.0);

            // Stroma base color with radial fibers & crypts
            let mut iris_col = lerp3(iris_deep, iris_slate, smoothstep(0.25, 0.72, fiber));
            iris_col = lerp3(iris_col, iris_light, smoothstep(0.58, 0.92, fiber) * 0.75);

            // Collarette & golden-ochre peripupillary ring (r ~ 0.065..0.105)
            let ring_t = gaussian(r - 0.082, 0.017) * smoothstep(0.32, 0.75, fiber_a);
            iris_col = lerp3(iris_col, iris_ochre, (ring_t * 0.62).clamp(0.0, 0.70));

            // Dark limbal ring (0.17..0.185)
            let limbal_in = smoothstep(
                AtlasLayout::EYES_LIMBAL_RING_INNER - 0.012,
                AtlasLayout::EYES_LIMBAL_RING_INNER + 0.004,
                r,
            );
            let limbal_out = 1.0
                - smoothstep(
                    AtlasLayout::EYES_LIMBAL_RING_OUTER - 0.004,
                    AtlasLayout::EYES_LIMBAL_RING_OUTER + 0.008,
                    r,
                );
            let limbal_w = (limbal_in * limbal_out).clamp(0.0, 1.0);
            iris_col = lerp3(iris_col, limbal_col, limbal_w * 0.90);

            // Blend iris into sclera beyond EYES_IRIS_RADIUS
            let sclera_blend = smoothstep(
                AtlasLayout::EYES_IRIS_RADIUS - 0.002,
                AtlasLayout::EYES_LIMBAL_RING_OUTER + 0.008,
                r,
            );
            let outer_col = sclera_white;
            let mut final_col = lerp3(iris_col, outer_col, sclera_blend);

            // Crisp pupil mask (r <= EYES_PUPIL_RADIUS = 0.06)
            let pupil_edge = 1.0
                - smoothstep(
                    AtlasLayout::EYES_PUPIL_RADIUS - 0.0025,
                    AtlasLayout::EYES_PUPIL_RADIUS + 0.0025,
                    r,
                );
            final_col = lerp3(final_col, pupil_col, pupil_edge);
            encode_srgb3(final_col)
        } else {
            encode_srgb3(eval_sclera(u, v))
        }
    });

    AtlasTextureSet {
        region: AtlasRegionId::Eyes,
        albedo: TextureAsset {
            id: "eyes_albedo".to_owned(),
            atlas_region: AtlasRegionId::Eyes,
            width: w,
            height: h,
            channels: 3,
            is_srgb: true,
            data: albedo_data,
        },
        normal: None,
        roughness: None,
        sss_thickness: None,
    }
}

// ---------- CamisoleTop Synthesizer ----------

#[inline]
fn camisole_seam_and_weave(u: f32, v: f32, seed: u64) -> (f32, f32, f32) {
    // Returns (height, seam_shadow, roughness_delta)
    // Fine stretch-jersey knit micro-weave (interlocking wales & courses)
    let wale = (u * 2600.0).sin();
    let course = (v * 2900.0 + 0.35 * wale).sin();
    let micro_tex = fbm_2d(u * 220.0, v * 220.0, 3, seed ^ 0x401) - 0.5;
    let mut h = (wale * 0.5 + course * 0.5) * 0.045 + micro_tex * 0.025;
    let mut seam_shadow = 0.0_f32;
    let mut rough_delta = wale * 0.015;

    // Helper for double-needle stitched seam line with subtle topstitch dashes & puckering
    let apply_v_seam = |h: &mut f32, ss: &mut f32, rd: &mut f32, seam_u: f32, span_v: (f32, f32)| {
        if v < span_v.0 - 0.02 || v > span_v.1 + 0.02 {
            return;
        }
        let d = (u - seam_u).abs();
        if d > 0.020 {
            return;
        }
        let v_env = smoothstep(span_v.0 - 0.015, span_v.0 + 0.015, v)
            * (1.0 - smoothstep(span_v.1 - 0.015, span_v.1 + 0.015, v));
        let groove = gaussian(d, 0.0018) * v_env;
        let ridge = gaussian(d - 0.0034, 0.0016) * v_env;
        let stitch_dash = (0.5 + 0.5 * (v * 950.0).sin()).powi(2);
        let stitch = gaussian(d - 0.0029, 0.0010) * stitch_dash * v_env;
        // Subtle transverse puckering ripples near seam
        let pucker = (v * 145.0 + micro_tex * 3.0).sin() * gaussian(d, 0.010) * v_env;

        *h += -0.52 * groove + 0.25 * ridge + 0.22 * stitch + 0.15 * pucker;
        *ss = (*ss + 0.78 * groove + 0.22 * stitch).clamp(0.0, 1.0);
        *rd += 0.08 * groove;
    };

    // Front bodice seams
    if u <= 0.565 && v <= 0.67 {
        apply_v_seam(
            &mut h,
            &mut seam_shadow,
            &mut rough_delta,
            AtlasLayout::CAMISOLE_CENTER_FRONT_SEAM_U,
            (AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V, 0.58),
        );
        apply_v_seam(
            &mut h,
            &mut seam_shadow,
            &mut rough_delta,
            AtlasLayout::CAMISOLE_LEFT_PRINCESS_SEAM_U,
            (AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V, AtlasLayout::CAMISOLE_SWEETHEART_NECKLINE_V),
        );
        apply_v_seam(
            &mut h,
            &mut seam_shadow,
            &mut rough_delta,
            AtlasLayout::CAMISOLE_RIGHT_PRINCESS_SEAM_U,
            (AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V, AtlasLayout::CAMISOLE_SWEETHEART_NECKLINE_V),
        );

        // Sweetheart neckline bound piping around v ~ CAMISOLE_SWEETHEART_NECKLINE_V
        let du_c = ((u - AtlasLayout::CAMISOLE_CENTER_FRONT_SEAM_U) / 0.25).clamp(-1.0, 1.0);
        let neck_v = AtlasLayout::CAMISOLE_SWEETHEART_NECKLINE_V - 0.022 * (1.0 - du_c * du_c);
        let dn = (v - neck_v).abs();
        if dn < 0.025 {
            let piping = gaussian(dn, 0.0045);
            let bind_groove = gaussian(dn - 0.006, 0.0014);
            h += 0.38 * piping - 0.36 * bind_groove;
            seam_shadow = (seam_shadow + 0.45 * bind_groove).clamp(0.0, 1.0);
            rough_delta += 0.05 * bind_groove;
        }

        // Curved bottom waist hem around v ~ CAMISOLE_CURVED_BOTTOM_HEM_V
        let hem_v = AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V - 0.014 * (1.0 - du_c * du_c);
        let dh = (v - hem_v).abs();
        if dh < 0.025 {
            let hem_band = gaussian(dh, 0.005);
            let hem_stitch = gaussian(dh - 0.006, 0.0013);
            h += 0.30 * hem_band - 0.34 * hem_stitch;
            seam_shadow = (seam_shadow + 0.48 * hem_stitch).clamp(0.0, 1.0);
            rough_delta += 0.05 * hem_stitch;
        }
    }

    // Back panel seams (horizontal upper hem + side seams + bottom hem)
    if u >= 0.565 && v <= 0.67 {
        let back_top_d = (v - 0.62).abs();
        if back_top_d < 0.022 {
            let band = gaussian(back_top_d, 0.0045);
            let stitch = gaussian(back_top_d - 0.0055, 0.0014);
            h += 0.34 * band - 0.32 * stitch;
            seam_shadow = (seam_shadow + 0.44 * stitch).clamp(0.0, 1.0);
        }
        let back_bot_d = (v - AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V).abs();
        if back_bot_d < 0.022 {
            let stitch = gaussian(back_bot_d - 0.005, 0.0014);
            h -= 0.32 * stitch;
            seam_shadow = (seam_shadow + 0.44 * stitch).clamp(0.0, 1.0);
        }
        apply_v_seam(&mut h, &mut seam_shadow, &mut rough_delta, 0.66, (0.08, 0.62));
        apply_v_seam(&mut h, &mut seam_shadow, &mut rough_delta, 0.87, (0.08, 0.62));
    }

    // Spaghetti straps & binding strip
    if v >= 0.68 {
        let strap_edge = gaussian((v - 0.74).abs(), 0.002) + gaussian((v - 0.91).abs(), 0.002);
        h -= 0.22 * strap_edge;
        seam_shadow = (seam_shadow + 0.30 * strap_edge).clamp(0.0, 1.0);
    }

    (h, seam_shadow, rough_delta)
}

#[must_use]
pub fn synthesize_camisole_top(cfg: &CharacterTextureConfig) -> AtlasTextureSet {
    let (w, h) = cfg.region_dimensions(AtlasRegionId::CamisoleTop);
    let seed = cfg.seed;

    // Calibrated intrinsic athletic white reflectance (~0.90 linear -> renders to #CFCBCD lit)
    // with delicate white-on-white seam toning (#E3E0E2, ~6% groove shadow).
    let fabric_lit = srgb_rgb_to_linear([243, 241, 243]);
    let fabric_mid = srgb_rgb_to_linear([240, 238, 240]);
    let fabric_shadow = srgb_rgb_to_linear([227, 224, 226]); // #E3E0E2 delicate white-on-white seam

    let du = 1.0 / (w as f32).max(16.0);
    let dv = 1.0 / (h as f32).max(16.0);
    let normal_strength = 0.0022;

    let (albedo_data, normal_data, rough_data) =
        synthesize_3maps(w, h, cfg.effective_threads(), |x, y| {
            let (u, v) = uv_for_texel(x, y, w, h);
            let weave_var = fbm_2d(u * 180.0, v * 180.0, 3, seed ^ 0x410) - 0.5;
            let (hc, seam_shadow, rough_delta) = camisole_seam_and_weave(u, v, seed);

            let mut col = lerp3(fabric_lit, fabric_mid, (0.4 + 0.4 * weave_var).clamp(0.0, 1.0));
            for ch in &mut col {
                *ch = (*ch + hc * 0.045).clamp(0.05, 0.95);
            }
            col = lerp3(col, fabric_shadow, seam_shadow.clamp(0.0, 1.0));

            let rough = (0.57 + rough_delta + weave_var * 0.03).clamp(0.52, 0.65);

            let h_l = camisole_seam_and_weave(u - du, v, seed).0;
            let h_r = camisole_seam_and_weave(u + du, v, seed).0;
            let h_d = camisole_seam_and_weave(u, v - dv, seed).0;
            let h_u = camisole_seam_and_weave(u, v + dv, seed).0;
            let dh_du = (h_r - h_l) / (2.0 * du);
            let dh_dv = (h_u - h_d) / (2.0 * dv);

            (
                encode_srgb3(col),
                encode_normal_u8(-dh_du * normal_strength, -dh_dv * normal_strength, 1.0),
                encode_scalar_u8(rough),
            )
        });

    AtlasTextureSet {
        region: AtlasRegionId::CamisoleTop,
        albedo: TextureAsset {
            id: "camisole_albedo".to_owned(),
            atlas_region: AtlasRegionId::CamisoleTop,
            width: w,
            height: h,
            channels: 3,
            is_srgb: true,
            data: albedo_data,
        },
        normal: Some(TextureAsset {
            id: "camisole_normal".to_owned(),
            atlas_region: AtlasRegionId::CamisoleTop,
            width: w,
            height: h,
            channels: 3,
            is_srgb: false,
            data: normal_data,
        }),
        roughness: Some(TextureAsset {
            id: "camisole_roughness".to_owned(),
            atlas_region: AtlasRegionId::CamisoleTop,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: rough_data,
        }),
        sss_thickness: None,
    }
}

// ---------- Leggings Synthesizer ----------

#[inline]
fn leggings_seam_and_weave(u: f32, v: f32, seed: u64) -> (f32, f32, f32) {
    // Fine compression interlock knit micro-weave
    let rib_u = (u * 3000.0).sin();
    let rib_v = (v * 3100.0 + 0.25 * rib_u).sin();
    let micro_tex = fbm_2d(u * 240.0, v * 240.0, 3, seed ^ 0x501) - 0.5;
    let mut h = (rib_u * 0.55 + rib_v * 0.45) * 0.042 + micro_tex * 0.022;
    let mut seam_shadow = 0.0_f32;
    let mut rough_delta = rib_u * 0.015;

    // Rise & inner-leg seams along LEGGINGS_LEFT_RISE_SEAM_U (0.48) and LEGGINGS_RIGHT_RISE_SEAM_U (0.52)
    if v <= 0.83 {
        let dl = (u - AtlasLayout::LEGGINGS_LEFT_RISE_SEAM_U).abs();
        let dr = (u - AtlasLayout::LEGGINGS_RIGHT_RISE_SEAM_U).abs();
        let d_rise = dl.min(dr);
        if d_rise < 0.022 {
            let groove = gaussian(d_rise, 0.0016);
            let flatlock = gaussian(d_rise - 0.0036, 0.0015) * (0.5 + 0.5 * (v * 820.0).sin());
            h += -0.42 * groove + 0.22 * flatlock;
            seam_shadow = (seam_shadow + 0.52 * groove + 0.16 * flatlock).clamp(0.0, 1.0);
            rough_delta += 0.06 * groove;
        }

        // Ankle cuff hems (LEGGINGS_ANKLE_CUFF_V_MIN..MAX = 0.05..0.09)
        if v <= AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MAX + 0.02 {
            let cuff_top = gaussian(v - AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MAX, 0.0022);
            let cuff_bot = gaussian(v - AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MIN, 0.0020);
            let cuff_band = smoothstep(
                AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MIN,
                AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MIN + 0.006,
                v,
            ) * (1.0
                - smoothstep(
                    AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MAX - 0.006,
                    AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MAX,
                    v,
                ));
            h += 0.22 * cuff_band - 0.36 * cuff_top - 0.28 * cuff_bot;
            seam_shadow = (seam_shadow + 0.45 * cuff_top + 0.30 * cuff_bot).clamp(0.0, 1.0);
            rough_delta += 0.05 * cuff_top;
        }
    }

    // Contoured waistband (LEGGINGS_WAISTBAND = [0.05..0.95, 0.85..0.96])
    if v >= 0.83 {
        let top_seam = gaussian(v - AtlasLayout::LEGGINGS_WAISTBAND.v_max, 0.0022);
        let bot_seam = gaussian(v - AtlasLayout::LEGGINGS_WAISTBAND.v_min, 0.0024);
        let wb_rib = (v * 1600.0).sin() * 0.04;
        h += wb_rib - 0.38 * bot_seam - 0.30 * top_seam;
        seam_shadow = (seam_shadow + 0.52 * bot_seam + 0.35 * top_seam).clamp(0.0, 1.0);
        rough_delta += 0.04 * bot_seam;
    }

    (h, seam_shadow, rough_delta)
}

#[must_use]
pub fn synthesize_leggings(cfg: &CharacterTextureConfig) -> AtlasTextureSet {
    let (w, h) = cfg.region_dimensions(AtlasRegionId::Leggings);
    let seed = cfg.seed;

    // Calibrated intrinsic matte compression white reflectance (~0.91 linear -> renders to #D5D2D6 lit)
    // with delicate white-on-white seam toning (#E3E0E2, ~6% groove shadow).
    let fabric_lit = srgb_rgb_to_linear([245, 243, 246]);
    let fabric_shadow = srgb_rgb_to_linear([227, 224, 226]);

    let du = 1.0 / (w as f32).max(16.0);
    let dv = 1.0 / (h as f32).max(16.0);
    let normal_strength = 0.0022;

    let (albedo_data, normal_data, rough_data) =
        synthesize_3maps(w, h, cfg.effective_threads(), |x, y| {
            let (u, v) = uv_for_texel(x, y, w, h);
            let weave_var = fbm_2d(u * 200.0, v * 200.0, 3, seed ^ 0x510) - 0.5;
            let (hc, seam_shadow, rough_delta) = leggings_seam_and_weave(u, v, seed);

            let mut col = fabric_lit;
            for ch in &mut col {
                *ch = (*ch + weave_var * 0.015 + hc * 0.040).clamp(0.05, 0.95);
            }
            col = lerp3(col, fabric_shadow, (seam_shadow * 0.90).clamp(0.0, 1.0));

            let rough = (0.60 + rough_delta + weave_var * 0.03).clamp(0.55, 0.68);

            let h_l = leggings_seam_and_weave(u - du, v, seed).0;
            let h_r = leggings_seam_and_weave(u + du, v, seed).0;
            let h_d = leggings_seam_and_weave(u, v - dv, seed).0;
            let h_u = leggings_seam_and_weave(u, v + dv, seed).0;
            let dh_du = (h_r - h_l) / (2.0 * du);
            let dh_dv = (h_u - h_d) / (2.0 * dv);

            (
                encode_srgb3(col),
                encode_normal_u8(-dh_du * normal_strength, -dh_dv * normal_strength, 1.0),
                encode_scalar_u8(rough),
            )
        });

    AtlasTextureSet {
        region: AtlasRegionId::Leggings,
        albedo: TextureAsset {
            id: "leggings_albedo".to_owned(),
            atlas_region: AtlasRegionId::Leggings,
            width: w,
            height: h,
            channels: 3,
            is_srgb: true,
            data: albedo_data,
        },
        normal: Some(TextureAsset {
            id: "leggings_normal".to_owned(),
            atlas_region: AtlasRegionId::Leggings,
            width: w,
            height: h,
            channels: 3,
            is_srgb: false,
            data: normal_data,
        }),
        roughness: Some(TextureAsset {
            id: "leggings_roughness".to_owned(),
            atlas_region: AtlasRegionId::Leggings,
            width: w,
            height: h,
            channels: 1,
            is_srgb: false,
            data: rough_data,
        }),
        sss_thickness: None,
    }
}

#[must_use]
pub fn synthesize_all_character_textures(cfg: &CharacterTextureConfig) -> Vec<TextureAsset> {
    let mut out = Vec::with_capacity(15);
    out.extend(synthesize_head_face(cfg).into_assets());
    out.extend(synthesize_body_skin(cfg).into_assets());
    out.extend(synthesize_eyes(cfg).into_assets());
    out.extend(synthesize_camisole_top(cfg).into_assets());
    out.extend(synthesize_leggings(cfg).into_assets());
    out
}

fn upsert_texture(textures: &mut Vec<TextureAsset>, asset: TextureAsset) {
    if let Some(slot) = textures.iter_mut().find(|t| t.id == asset.id) {
        *slot = asset;
    } else {
        textures.push(asset);
    }
}

fn infer_material_region(name: &str, kind: MaterialKind) -> Option<AtlasRegionId> {
    let lower = name.to_ascii_lowercase();
    match kind {
        MaterialKind::EyeCornea | MaterialKind::Hair | MaterialKind::Eyelash => None,
        MaterialKind::EyeIris => Some(AtlasRegionId::Eyes),
        MaterialKind::Lip => Some(AtlasRegionId::HeadFace),
        MaterialKind::SkinSss => {
            if lower.contains("head") || lower.contains("face") || lower.contains("ear") || lower.contains("neck") {
                Some(AtlasRegionId::HeadFace)
            } else {
                Some(AtlasRegionId::BodySkin)
            }
        }
        MaterialKind::Cloth => {
            if lower.contains("legging") || lower.contains("pant") || lower.contains("waist") {
                Some(AtlasRegionId::Leggings)
            } else {
                Some(AtlasRegionId::CamisoleTop)
            }
        }
    }
}

/// Generates calibrated character & garment `TextureAsset`s, binds them into
/// `bundle.textures`, and updates `bundle.materials` texture references.
pub fn populate_character_textures(bundle: &mut CharacterBundle, full_res: bool) {
    let cfg = CharacterTextureConfig::from_full_res(full_res);
    populate_character_textures_with_config(bundle, &cfg);
}

pub fn populate_character_textures_with_config(
    bundle: &mut CharacterBundle,
    cfg: &CharacterTextureConfig,
) {
    let sets = [
        synthesize_head_face(cfg),
        synthesize_body_skin(cfg),
        synthesize_eyes(cfg),
        synthesize_camisole_top(cfg),
        synthesize_leggings(cfg),
    ];

    type RegionTextureIds = (String, Option<String>, Option<String>, Option<String>);
    let mut region_refs: HashMap<AtlasRegionId, RegionTextureIds> = HashMap::new();

    for set in sets {
        let region = set.region;
        let albedo_id = set.albedo.id.clone();
        let normal_id = set.normal.as_ref().map(|t| t.id.clone());
        let rough_id = set.roughness.as_ref().map(|t| t.id.clone());
        let sss_id = set.sss_thickness.as_ref().map(|t| t.id.clone());
        for asset in set.into_assets() {
            upsert_texture(&mut bundle.textures, asset);
        }
        region_refs.insert(region, (albedo_id, normal_id, rough_id, sss_id));
    }

    let mut mat_region: HashMap<u32, AtlasRegionId> = HashMap::new();
    for sub in &bundle.submeshes {
        mat_region.entry(sub.material_id).or_insert(sub.atlas_region);
    }

    for (mi, mat) in bundle.materials.iter_mut().enumerate() {
        let lower = mat.name.to_ascii_lowercase();
        if mat.kind == MaterialKind::Hair && (lower.contains("scalp") || lower.contains("cap") || lower.contains("root")) {
            if let Some((albedo_id, normal_id, rough_id, _)) = region_refs.get(&AtlasRegionId::HeadFace) {
                mat.albedo_tex = Some(albedo_id.clone());
                mat.base_color_linear = [1.0, 1.0, 1.0];
                if let Some(nid) = normal_id {
                    mat.normal_tex = Some(nid.clone());
                }
                if let Some(rid) = rough_id {
                    mat.roughness_tex = Some(rid.clone());
                }
            }
            continue;
        }
        if matches!(
            mat.kind,
            MaterialKind::EyeCornea | MaterialKind::Hair | MaterialKind::Eyelash
        ) {
            continue;
        }
        let region = mat_region
            .get(&(mi as u32))
            .copied()
            .or_else(|| infer_material_region(&mat.name, mat.kind));

        if let Some(reg) = region
            && let Some((albedo_id, normal_id, rough_id, sss_id)) = region_refs.get(&reg)
        {
            mat.albedo_tex = Some(albedo_id.clone());
            // Calibrated sRGB albedo maps encode exact surface reflectance; avoid double darkening.
            mat.base_color_linear = [1.0, 1.0, 1.0];

            if let Some(nid) = normal_id {
                mat.normal_tex = Some(nid.clone());
            }
            if let Some(rid) = rough_id {
                mat.roughness_tex = Some(rid.clone());
                mat.roughness = 1.0;
            }
            if let Some(sid) = sss_id {
                mat.sss_tex = Some(sid.clone());
                mat.sss_weight = 1.0;
            }
        }
    }

    // Conditionally author curved alpha-cutout masks for eyelash/eyebrow cards when present.
    let has_lash = bundle.materials.iter().any(|m| m.kind == MaterialKind::Eyelash);
    let has_brow = bundle
        .materials
        .iter()
        .any(|m| m.name.to_ascii_lowercase().contains("eyebrow"));
    if has_lash {
        let (lw, lh) = (256_u32, 128_u32);
        let mut alpha_buf = vec![0_u8; (lw * lh) as usize];
        for y in 0..lh {
            let v = (y as f32 + 0.5) / (lh as f32);
            for x in 0..lw {
                let u = (x as f32 + 0.5) / (lw as f32);
                // Tapered curved wispy lash clusters along u in [0,1], root v=0 -> tip v=1
                let phase = (u * 95.0).sin() * 0.5 + 0.5;
                let fine = (u * 230.0 + v * 4.5).sin() * 0.5 + 0.5;
                let root_band = smoothstep(0.18, 0.0, v);
                let len_env = 0.65 + 0.35 * phase;
                let tip_taper = smoothstep(len_env, 0.15, v);
                let strand_mask = smoothstep(0.28, 0.78, fine * 0.72 + phase * 0.28);
                let alpha = root_band.max(tip_taper * strand_mask * (1.0 - v * 0.25));
                alpha_buf[(y * lw + x) as usize] = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        upsert_texture(
            &mut bundle.textures,
            TextureAsset {
                id: "eyelash_alpha".to_owned(),
                atlas_region: AtlasRegionId::HeadFace,
                width: lw,
                height: lh,
                channels: 1,
                is_srgb: false,
                data: alpha_buf,
            },
        );
        for mat in &mut bundle.materials {
            if mat.kind == MaterialKind::Eyelash {
                mat.alpha_tex = Some("eyelash_alpha".to_owned());
            }
        }
    }
    if has_brow {
        let (bw, bh) = (256_u32, 128_u32);
        let mut alpha_buf = vec![0_u8; (bw * bh) as usize];
        for y in 0..bh {
            let v = (y as f32 + 0.5) / (bh as f32);
            for x in 0..bw {
                let u = (x as f32 + 0.5) / (bw as f32);
                let edge_u = smoothstep(0.0, 0.12, u) * smoothstep(1.0, 0.85, u);
                let edge_v = smoothstep(0.0, 0.24, v) * smoothstep(1.0, 0.74, v);
                let fine = (u * 180.0 - v * 14.0).sin() * 0.5 + 0.5;
                let wisps = smoothstep(0.24, 0.78, fine);
                let alpha = edge_u * edge_v * (0.45 + 0.55 * wisps);
                alpha_buf[(y * bw + x) as usize] = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        upsert_texture(
            &mut bundle.textures,
            TextureAsset {
                id: "eyebrow_alpha".to_owned(),
                atlas_region: AtlasRegionId::HeadFace,
                width: bw,
                height: bh,
                channels: 1,
                is_srgb: false,
                data: alpha_buf,
            },
        );
        for mat in &mut bundle.materials {
            if mat.name.to_ascii_lowercase().contains("eyebrow") {
                mat.alpha_tex = Some("eyebrow_alpha".to_owned());
            }
        }
    }
}
