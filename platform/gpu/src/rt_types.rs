//! Shared GPU Ray-Tracing Data Types, Texture Atlas, HDRI 2D-CDF, and Material Models.
//!
//! Used uniformly across `ComputeBvh` (`compute_rt.wgsl`), `HardwareRayQuery`
//! (`hw_ray_query.wgsl`), `RayQueryService`, and the deterministic CPU reference.

use bytemuck::{Pod, Zeroable};

use crate::GpuError;

pub const INVALID_ID: u32 = 0xFFFF_FFFF;
pub const EPS_HIT: f32 = 1e-4;
pub const T_MAX_INF: f32 = 1e20;
pub const INV_PI: f32 = std::f32::consts::FRAC_1_PI;
pub const PI: f32 = std::f32::consts::PI;

pub const MAT_DIFFUSE: u32 = 0;
pub const MAT_METALLIC_ROUGHNESS: u32 = 1;
pub const MAT_DIELECTRIC: u32 = 2;
pub const MAT_EMISSIVE: u32 = 3;
pub const MAT_SKIN: u32 = 4;
pub const MAT_EYE: u32 = 5;
pub const MAT_HAIR: u32 = 6;
pub const MAT_CLOTH: u32 = 7;

/// Material behavior flags (`GpuRtMaterial::flags`).
pub const MAT_FLAG_ALPHA_STOCHASTIC: u32 = 1 << 0;
pub const MAT_FLAG_ORM_PACKED: u32 = 1 << 1;
pub const MAT_FLAG_DOUBLE_SIDED: u32 = 1 << 2;
pub const MAT_FLAG_THIN_WALLED: u32 = 1 << 3;
pub const MAT_FLAG_OPACITY_FROM_ALPHA: u32 = 1 << 4;
pub const MAT_FLAG_EXPLICIT_ABSORPTION: u32 = 1 << 5;
pub const MAT_FLAG_DIELECTRIC_PRIO_SHIFT: u32 = 8;
pub const MAT_FLAG_DIELECTRIC_PRIO_MASK: u32 = 0xFF << MAT_FLAG_DIELECTRIC_PRIO_SHIFT;

/// Triangle flags (`GpuRtTriangle::flags`).
pub const TRI_FLAG_DOUBLE_SIDED: u32 = 1 << 0;

/// Ray-tracing execution backend selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RayTracingBackend {
    /// Prefer hardware ray query (`VK_KHR_ray_query` / `EXPERIMENTAL_RAY_QUERY`) when supported,
    /// automatically falling back to portable `ComputeBvh` on non-HW-RT adapters (e.g. DX12 WARP).
    #[default]
    Auto,
    /// Require hardware acceleration structures (`BLAS`/`TLAS`) and WGSL `ray_query`.
    HardwareRayQuery,
    /// Force portable compute-shader BVH2 traversal.
    ComputeBvh,
}

/// Acceleration-structure build/refit timings and counts.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AccelBuildStats {
    pub backend: RayTracingBackend,
    pub blas_build_ms: f64,
    pub tlas_build_ms: f64,
    pub bvh_build_ms: f64,
    pub tri_count: u32,
    pub blas_count: u32,
    pub instance_count: u32,
}

/// Texture pixel format for [`GpuTextureDesc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuTextureFormat {
    Rgba8Unorm = 0,
    Rgba8Srgb = 1,
    Rgba32Float = 2,
}

/// Texture sampling filter mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuTextureFilter {
    Nearest = 0,
    #[default]
    Bilinear = 1,
    Trilinear = 2,
}

/// Texture UV wrap/addressing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuAddressMode {
    #[default]
    Repeat = 0,
    Clamp = 1,
    Mirror = 2,
}

/// Descriptor for registering a 2D texture in [`GpuTextureAtlas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuTextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: GpuTextureFormat,
    pub filter: GpuTextureFilter,
    pub address_u: GpuAddressMode,
    pub address_v: GpuAddressMode,
    pub generate_mipmaps: bool,
}

impl Default for GpuTextureDesc {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            format: GpuTextureFormat::Rgba8Unorm,
            filter: GpuTextureFilter::Bilinear,
            address_u: GpuAddressMode::Repeat,
            address_v: GpuAddressMode::Repeat,
            generate_mipmaps: true,
        }
    }
}

/// GPU-packed texture metadata (`96` bytes = `6 x vec4<f32>` stored via bitcast `u32` bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuTextureMeta {
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub flags: u32,
    pub _pad: u32,
    pub mip_offsets: [u32; 16],
}

impl GpuTextureMeta {
    pub fn to_vec4s(self) -> [[f32; 4]; 6] {
        [
            [
                f32::from_bits(self.width),
                f32::from_bits(self.height),
                f32::from_bits(self.mip_count),
                f32::from_bits(self.filter),
            ],
            [
                f32::from_bits(self.address_u),
                f32::from_bits(self.address_v),
                f32::from_bits(self.flags),
                f32::from_bits(self._pad),
            ],
            [
                f32::from_bits(self.mip_offsets[0]),
                f32::from_bits(self.mip_offsets[1]),
                f32::from_bits(self.mip_offsets[2]),
                f32::from_bits(self.mip_offsets[3]),
            ],
            [
                f32::from_bits(self.mip_offsets[4]),
                f32::from_bits(self.mip_offsets[5]),
                f32::from_bits(self.mip_offsets[6]),
                f32::from_bits(self.mip_offsets[7]),
            ],
            [
                f32::from_bits(self.mip_offsets[8]),
                f32::from_bits(self.mip_offsets[9]),
                f32::from_bits(self.mip_offsets[10]),
                f32::from_bits(self.mip_offsets[11]),
            ],
            [
                f32::from_bits(self.mip_offsets[12]),
                f32::from_bits(self.mip_offsets[13]),
                f32::from_bits(self.mip_offsets[14]),
                f32::from_bits(self.mip_offsets[15]),
            ],
        ]
    }
}

/// Reusable multi-texture 2D mipmapped atlas (`RGBA8`, `RGBA8_sRGB`, `RGBA32F`).
#[derive(Debug, Clone, Default)]
pub struct GpuTextureAtlas {
    pub(crate) metas: Vec<GpuTextureMeta>,
    pub(crate) descs: Vec<GpuTextureDesc>,
    pub(crate) texels: Vec<[f32; 4]>,
}

// WGSL and the CPU sampler address floor-halved levels. For a source axis
// of length 2n+1, output i spans [2i+i/n, 2i+2+(i+1)/n). The three
// integer overlap lengths below use units of 1/n of a source texel.
fn area_mip_texel(src: &[[f32; 4]], w: u32, h: u32, x: u32, y: u32) -> [f32; 4] {
    fn weights(size: u32, i: u32) -> [u32; 3] {
        match size {
            1 => [1, 0, 0],
            s if s % 2 == 0 => [1, 1, 0],
            s => [s / 2 - i, s / 2, i + 1],
        }
    }

    let mut sums = [0.0_f64; 4];
    let mut area = 0.0;
    for (dy, wy) in weights(h, y).into_iter().enumerate() {
        if wy == 0 {
            break;
        }
        for (dx, wx) in weights(w, x).into_iter().enumerate() {
            if wx == 0 {
                break;
            }
            let weight = f64::from(wx) * f64::from(wy);
            let index = (2 * y as usize + dy) * w as usize + 2 * x as usize + dx;
            for (sum, value) in sums.iter_mut().zip(src[index]) {
                *sum += weight * f64::from(value);
            }
            area += weight;
        }
    }
    sums.map(|v| (v / area) as f32)
}

impl GpuTextureAtlas {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.metas.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.metas.is_empty()
    }

    #[must_use]
    pub fn desc(&self, tex_id: u32) -> Option<&GpuTextureDesc> {
        self.descs.get(tex_id as usize)
    }

    /// Adds an `RGBA8` (linear or sRGB) 2D texture and generates mipmaps if enabled.
    pub fn add_rgba8(&mut self, desc: GpuTextureDesc, bytes: &[u8]) -> Result<u32, GpuError> {
        if desc.width == 0 || desc.height == 0 {
            return Err(GpuError::InvalidInput(
                "texture width and height must be > 0".to_owned(),
            ));
        }
        let expected = (desc.width as usize)
            .checked_mul(desc.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| GpuError::InvalidInput("texture size overflow".to_owned()))?;
        if bytes.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "RGBA8 texture expected {expected} bytes for {}x{}, got {}",
                desc.width,
                desc.height,
                bytes.len()
            )));
        }
        let is_srgb = matches!(desc.format, GpuTextureFormat::Rgba8Srgb);
        let mut linear = Vec::with_capacity((desc.width * desc.height) as usize);
        for px in bytes.as_chunks::<4>().0 {
            let r = f32::from(px[0]) / 255.0;
            let g = f32::from(px[1]) / 255.0;
            let b = f32::from(px[2]) / 255.0;
            let a = f32::from(px[3]) / 255.0;
            if is_srgb {
                linear.push([
                    srgb_to_linear_ch(r),
                    srgb_to_linear_ch(g),
                    srgb_to_linear_ch(b),
                    a,
                ]);
            } else {
                linear.push([r, g, b, a]);
            }
        }
        self.push_linear_mips(desc, linear)
    }

    /// Adds an `RGBA32F` 2D texture (linear HDR, normal map, height map, or equirectangular env).
    pub fn add_rgba32f(&mut self, desc: GpuTextureDesc, pixels: &[[f32; 4]]) -> Result<u32, GpuError> {
        if desc.width == 0 || desc.height == 0 {
            return Err(GpuError::InvalidInput(
                "texture width and height must be > 0".to_owned(),
            ));
        }
        let expected = (desc.width as usize)
            .checked_mul(desc.height as usize)
            .ok_or_else(|| GpuError::InvalidInput("texture size overflow".to_owned()))?;
        if pixels.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "RGBA32F texture expected {expected} texels for {}x{}, got {}",
                desc.width,
                desc.height,
                pixels.len()
            )));
        }
        self.push_linear_mips(
            GpuTextureDesc {
                format: GpuTextureFormat::Rgba32Float,
                ..desc
            },
            pixels.to_vec(),
        )
    }

    fn push_linear_mips(
        &mut self,
        desc: GpuTextureDesc,
        base_level: Vec<[f32; 4]>,
    ) -> Result<u32, GpuError> {
        let mut mip_offsets = [0_u32; 16];
        let mut mip_count = 0_u32;
        let mut w = desc.width;
        let mut h = desc.height;
        let mut cur = base_level;

        loop {
            if mip_count >= 16 {
                break;
            }
            mip_offsets[mip_count as usize] = self.texels.len() as u32;
            self.texels.extend_from_slice(&cur);
            mip_count += 1;

            if !desc.generate_mipmaps || (w == 1 && h == 1) {
                break;
            }
            let nw = (w / 2).max(1);
            let nh = (h / 2).max(1);
            let mut next = Vec::with_capacity((nw * nh) as usize);
            let odd = (w > 1 && !w.is_multiple_of(2)) || (h > 1 && !h.is_multiple_of(2));
            for y in 0..nh {
                let y0 = (y * 2).min(h - 1);
                let y1 = (y * 2 + 1).min(h - 1);
                for x in 0..nw {
                    if odd {
                        next.push(area_mip_texel(&cur, w, h, x, y));
                        continue;
                    }
                    let x0 = (x * 2).min(w - 1);
                    let x1 = (x * 2 + 1).min(w - 1);
                    let c00 = cur[(y0 * w + x0) as usize];
                    let c10 = cur[(y0 * w + x1) as usize];
                    let c01 = cur[(y1 * w + x0) as usize];
                    let c11 = cur[(y1 * w + x1) as usize];
                    next.push([
                        0.25 * (c00[0] + c10[0] + c01[0] + c11[0]),
                        0.25 * (c00[1] + c10[1] + c01[1] + c11[1]),
                        0.25 * (c00[2] + c10[2] + c01[2] + c11[2]),
                        0.25 * (c00[3] + c10[3] + c01[3] + c11[3]),
                    ]);
                }
            }
            cur = next;
            w = nw;
            h = nh;
        }

        let id = self.metas.len() as u32;
        self.metas.push(GpuTextureMeta {
            width: desc.width,
            height: desc.height,
            mip_count,
            filter: desc.filter as u32,
            address_u: desc.address_u as u32,
            address_v: desc.address_v as u32,
            flags: 0,
            _pad: 0,
            mip_offsets,
        });
        self.descs.push(desc);
        Ok(id)
    }

    /// Samples a texture at `(uv, lod)` on the CPU, matching the WGSL atlas sampler 1:1.
    #[must_use]
    pub fn sample_rgba(&self, tex_id: u32, uv: [f32; 2], lod: f32) -> [f32; 4] {
        let Some(meta) = self.metas.get(tex_id as usize) else {
            return [1.0, 1.0, 1.0, 1.0];
        };
        let max_mip = meta.mip_count.saturating_sub(1);
        if meta.filter == GpuTextureFilter::Nearest as u32 {
            let mip = (lod.round().clamp(0.0, max_mip as f32)) as u32;
            return self.sample_mip_nearest(meta, uv, mip);
        }
        if meta.filter == GpuTextureFilter::Bilinear as u32 || max_mip == 0 {
            return self.sample_mip_bilinear(meta, uv, 0);
        }
        let clamped_lod = lod.clamp(0.0, max_mip as f32);
        let m0 = (clamped_lod.floor() as u32).min(max_mip);
        let m1 = (m0 + 1).min(max_mip);
        let frac = clamped_lod - (m0 as f32);
        let a = self.sample_mip_bilinear(meta, uv, m0);
        if m0 == m1 || frac <= 1e-5 {
            return a;
        }
        let b = self.sample_mip_bilinear(meta, uv, m1);
        [
            a[0] + (b[0] - a[0]) * frac,
            a[1] + (b[1] - a[1]) * frac,
            a[2] + (b[2] - a[2]) * frac,
            a[3] + (b[3] - a[3]) * frac,
        ]
    }

    fn apply_address(coord: f32, mode: u32) -> f32 {
        match mode {
            1 => coord.clamp(0.0, 1.0), // Clamp
            2 => {
                // Mirror
                let t = coord.rem_euclid(2.0);
                if t > 1.0 { 2.0 - t } else { t }
            }
            _ => coord.rem_euclid(1.0), // Repeat
        }
    }

    fn fetch_mip_texel(&self, meta: &GpuTextureMeta, mip: u32, x: i32, y: i32) -> [f32; 4] {
        let mw = (meta.width >> mip).max(1) as i32;
        let mh = (meta.height >> mip).max(1) as i32;
        let ix = match meta.address_u {
            1 => x.clamp(0, mw - 1),
            2 => {
                let p = x.rem_euclid(mw * 2);
                if p >= mw { mw * 2 - 1 - p } else { p }
            }
            _ => x.rem_euclid(mw),
        } as u32;
        let iy = match meta.address_v {
            1 => y.clamp(0, mh - 1),
            2 => {
                let p = y.rem_euclid(mh * 2);
                if p >= mh { mh * 2 - 1 - p } else { p }
            }
            _ => y.rem_euclid(mh),
        } as u32;
        let base = meta.mip_offsets[mip as usize] as usize;
        self.texels[base + (iy * (mw as u32) + ix) as usize]
    }

    fn sample_mip_nearest(&self, meta: &GpuTextureMeta, uv: [f32; 2], mip: u32) -> [f32; 4] {
        let mw = (meta.width >> mip).max(1) as f32;
        let mh = (meta.height >> mip).max(1) as f32;
        let u = Self::apply_address(uv[0], meta.address_u);
        let v = Self::apply_address(uv[1], meta.address_v);
        let x = ((u * mw).floor() as i32).clamp(0, mw as i32 - 1);
        let y = ((v * mh).floor() as i32).clamp(0, mh as i32 - 1);
        self.fetch_mip_texel(meta, mip, x, y)
    }

    fn sample_mip_bilinear(&self, meta: &GpuTextureMeta, uv: [f32; 2], mip: u32) -> [f32; 4] {
        let mw = (meta.width >> mip).max(1) as f32;
        let mh = (meta.height >> mip).max(1) as f32;
        let u = Self::apply_address(uv[0], meta.address_u);
        let v = Self::apply_address(uv[1], meta.address_v);
        let fx = u * mw - 0.5;
        let fy = v * mh - 0.5;
        let x0 = fx.floor() as i32;
        let y0 = fy.floor() as i32;
        let tx = fx - (x0 as f32);
        let ty = fy - (y0 as f32);
        let c00 = self.fetch_mip_texel(meta, mip, x0, y0);
        let c10 = self.fetch_mip_texel(meta, mip, x0 + 1, y0);
        let c01 = self.fetch_mip_texel(meta, mip, x0, y0 + 1);
        let c11 = self.fetch_mip_texel(meta, mip, x0 + 1, y0 + 1);
        let mut out = [0.0_f32; 4];
        for ch in 0..4 {
            let a = c00[ch] + (c10[ch] - c00[ch]) * tx;
            let b = c01[ch] + (c11[ch] - c01[ch]) * tx;
            out[ch] = a + (b - a) * ty;
        }
        out
    }
}

/// Equirectangular HDRI environment map with precomputed 2D marginal + conditional CDFs
/// for importance sampling + MIS on GPU and CPU.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuHdriEnvMap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
    pub marginal_cdf: Vec<f32>,
    pub conditional_cdf: Vec<f32>,
    pub total_weight: f32,
}

impl GpuHdriEnvMap {
    /// Builds a 2D-CDF importance-sampling table from an equirectangular `RGBA32F` environment map.
    pub fn new(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(
                "HDRI width and height must be > 0".to_owned(),
            ));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| GpuError::InvalidInput("HDRI dimensions overflow".to_owned()))?;
        if pixels.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "HDRI expected {expected} pixels for {width}x{height}, got {}",
                pixels.len()
            )));
        }

        let w = width as usize;
        let h = height as usize;
        let mut marginal_cdf = vec![0.0_f32; h + 1];
        let mut conditional_cdf = vec![0.0_f32; h * (w + 1)];
        let mut row_sums = vec![0.0_f64; h];

        for (y, row_sum_out) in row_sums.iter_mut().enumerate() {
            let theta = PI * ((y as f32) + 0.5) / (height as f32);
            let sin_t = f64::from(theta.sin().max(1e-5));
            let row_base = y * (w + 1);
            conditional_cdf[row_base] = 0.0;
            let mut acc = 0.0_f64;
            for x in 0..w {
                let p = pixels[y * w + x];
                let lum = (0.2126 * f64::from(p[0].max(0.0))
                    + 0.7152 * f64::from(p[1].max(0.0))
                    + 0.0722 * f64::from(p[2].max(0.0)))
                .max(1e-5);
                acc += lum * sin_t;
                conditional_cdf[row_base + x + 1] = acc as f32;
            }
            *row_sum_out = acc;
            let inv = if acc > 0.0 { 1.0 / acc } else { 1.0 / (w as f64) };
            for x in 1..w {
                conditional_cdf[row_base + x] = (f64::from(conditional_cdf[row_base + x]) * inv) as f32;
            }
            conditional_cdf[row_base + w] = 1.0;
        }

        let mut total_acc = 0.0_f64;
        marginal_cdf[0] = 0.0;
        for (y, &rs) in row_sums.iter().enumerate() {
            total_acc += rs;
            marginal_cdf[y + 1] = total_acc as f32;
        }
        let inv_total = if total_acc > 0.0 {
            1.0 / total_acc
        } else {
            1.0 / (h as f64)
        };
        for item in &mut marginal_cdf[1..h] {
            *item = (f64::from(*item) * inv_total) as f32;
        }
        marginal_cdf[h] = 1.0;

        Ok(Self {
            width,
            height,
            pixels,
            marginal_cdf,
            conditional_cdf,
            total_weight: total_acc as f32,
        })
    }

    /// Generates a procedural studio HDRI dome (softbox + warm rim + cool fill) for testing/demos.
    #[must_use]
    pub fn studio_softbox_dome(width: u32, height: u32) -> Self {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        let key_dir = normalize3([0.55, 0.72, 0.42]);
        let fill_dir = normalize3([-0.75, 0.35, 0.55]);
        let rim_dir = normalize3([-0.25, 0.55, -0.79]);
        for y in 0..height {
            let v = ((y as f32) + 0.5) / (height as f32);
            let theta = v * PI;
            let sin_t = theta.sin();
            let cos_t = theta.cos();
            for x in 0..width {
                let u = ((x as f32) + 0.5) / (width as f32);
                let phi = u * 2.0 * PI;
                let d = [sin_t * phi.cos(), cos_t, sin_t * phi.sin()];
                let sky = if d[1] >= 0.0 {
                    lerp3([0.22, 0.24, 0.28], [0.12, 0.16, 0.24], d[1])
                } else {
                    [0.05, 0.05, 0.06]
                };
                let key = dot3(d, key_dir).max(0.0).powf(24.0) * 18.0;
                let fill = dot3(d, fill_dir).max(0.0).powf(10.0) * 4.5;
                let rim = dot3(d, rim_dir).max(0.0).powf(16.0) * 7.0;
                pixels.push([
                    sky[0] + key * 1.05 + fill * 0.65 + rim * 1.1,
                    sky[1] + key * 0.98 + fill * 0.85 + rim * 0.95,
                    sky[2] + key * 0.88 + fill * 1.15 + rim * 0.80,
                    1.0,
                ]);
            }
        }
        Self::new(width, height, pixels).expect("studio_softbox_dome valid")
    }

    /// Evaluates continuous solid-angle PDF `pdf(dir)` matching the WGSL binary-search CDF.
    #[must_use]
    pub fn pdf(&self, dir: [f32; 3], rotation_rad: f32) -> f32 {
        let d = normalize3(dir);
        let theta = d[1].clamp(-1.0, 1.0).acos();
        let sin_t = theta.sin().max(1e-5);
        let phi = d[2].atan2(d[0]) + rotation_rad;
        let u = (phi / (2.0 * PI)).rem_euclid(1.0);
        let v = (theta / PI).clamp(0.0, 1.0);
        let row = ((v * (self.height as f32)).floor() as usize).min(self.height as usize - 1);
        let col = ((u * (self.width as f32)).floor() as usize).min(self.width as usize - 1);
        let p_row = (self.marginal_cdf[row + 1] - self.marginal_cdf[row]).max(0.0);
        let row_base = row * (self.width as usize + 1);
        let p_col = (self.conditional_cdf[row_base + col + 1] - self.conditional_cdf[row_base + col]).max(0.0);
        let p_uv = (p_row * (self.height as f32)) * (p_col * (self.width as f32));
        p_uv / (2.0 * PI * PI * sin_t)
    }

    /// Samples a direction from the 2D CDF using `(u1, u2)` in `[0, 1)`, returning `(dir, pdf)`.
    #[must_use]
    pub fn sample(&self, u1: f32, u2: f32, rotation_rad: f32) -> ([f32; 3], f32) {
        let h = self.height as usize;
        let w = self.width as usize;
        let row = binary_search_cdf(&self.marginal_cdf[..=h], u1);
        let c0 = self.marginal_cdf[row];
        let c1 = self.marginal_cdf[row + 1];
        let p_row = (c1 - c0).max(1e-8);
        let dv = ((u1 - c0) / p_row).clamp(0.0, 0.999_999);
        let v = ((row as f32) + dv) / (self.height as f32);

        let row_base = row * (w + 1);
        let cond_slice = &self.conditional_cdf[row_base..=row_base + w];
        let col = binary_search_cdf(cond_slice, u2);
        let k0 = cond_slice[col];
        let k1 = cond_slice[col + 1];
        let p_col = (k1 - k0).max(1e-8);
        let du = ((u2 - k0) / p_col).clamp(0.0, 0.999_999);
        let u = ((col as f32) + du) / (self.width as f32);

        let theta = v * PI;
        let sin_t = theta.sin();
        let phi = u * 2.0 * PI - rotation_rad;
        let dir = normalize3([sin_t * phi.cos(), theta.cos(), sin_t * phi.sin()]);
        let p_uv = (p_row * (self.height as f32)) * (p_col * (self.width as f32));
        let pdf = p_uv / (2.0 * PI * PI * sin_t.max(1e-5));
        (dir, pdf)
    }
}

fn binary_search_cdf(cdf: &[f32], u: f32) -> usize {
    let n = cdf.len().saturating_sub(1);
    if n == 0 {
        return 0;
    }
    let mut lo = 0_usize;
    let mut hi = n;
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if cdf[mid] <= u {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo.min(n - 1)
}

/// Flat depth-first preorder BVH2 node (`32` bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuBvhNode {
    pub aabb_min: [f32; 3],
    pub right_or_first: u32,
    pub aabb_max: [f32; 3],
    pub tri_count: u32,
}

/// GPU path-tracing triangle (`176` bytes: geometry + vertex normals + tangents + UV0 + flags).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtTriangle {
    pub p0: [f32; 3],
    pub material_id: u32,
    pub e1: [f32; 3],
    pub light_id: u32,
    pub e2: [f32; 3],
    pub flags: u32,
    pub n0: [f32; 3],
    pub tangent_sign: f32,
    pub n1: [f32; 3],
    pub _pad1: u32,
    pub n2: [f32; 3],
    pub _pad2: u32,
    pub t0: [f32; 3],
    pub _pad3: u32,
    pub t1: [f32; 3],
    pub _pad4: u32,
    pub t2: [f32; 3],
    pub _pad5: u32,
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub uv2: [f32; 2],
    pub _pad6: [u32; 2],
}

/// Physically-based & domain-shared material descriptor (`192` bytes = `12 x vec4`).
///
/// Supports Diffuse, Metallic-Roughness, Dielectric, Emissive, Skin (Christensen-Burley SSS +
/// dual-lobe specular), Eye (corneal clearcoat/refraction + iris/pupil + scleral SSS),
/// Hair/Eyelashes (Marschner/Chiang R/TT/TRT lobes + alpha-cutout cards), and Cloth
/// (Charlie grazing sheen + woven anisotropy + thin-sheet transmission), plus 8 texture slots.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtMaterial {
    pub base_color: [f32; 3],
    pub material_type: u32,
    pub emission: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub ior: f32,
    pub opacity: f32,
    pub alpha_cutoff: f32,
    pub subsurface_color: [f32; 3],
    pub subsurface_weight: f32,
    pub subsurface_radius: [f32; 3],
    pub anisotropy: f32,
    pub sheen_color: [f32; 3],
    pub sheen_roughness: f32,
    pub coat_weight: f32,
    pub coat_roughness: f32,
    pub normal_strength: f32,
    pub bump_scale: f32,
    pub ao_strength: f32,
    pub specular_lobe_mix: f32,
    pub transmission: f32,
    pub flags: u32,
    pub hair_shift: f32,
    pub hair_azimuthal_roughness: f32,
    pub eye_iris_radius: f32,
    pub eye_pupil_radius: f32,
    pub albedo_tex: u32,
    pub normal_tex: u32,
    pub roughness_tex: u32,
    pub metallic_tex: u32,
    pub ao_tex: u32,
    pub emissive_tex: u32,
    pub opacity_tex: u32,
    pub height_tex: u32,
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
}

impl Default for GpuRtMaterial {
    fn default() -> Self {
        Self::diffuse([0.75, 0.75, 0.75])
    }
}

impl GpuRtMaterial {
    #[must_use]
    pub const fn diffuse(base_color: [f32; 3]) -> Self {
        Self {
            base_color,
            material_type: MAT_DIFFUSE,
            emission: [0.0; 3],
            roughness: 1.0,
            metallic: 0.0,
            ior: 1.5,
            opacity: 1.0,
            alpha_cutoff: 0.0,
            subsurface_color: [1.0, 0.4, 0.25],
            subsurface_weight: 0.0,
            subsurface_radius: [1.0, 0.35, 0.18],
            anisotropy: 0.0,
            sheen_color: [1.0, 1.0, 1.0],
            sheen_roughness: 0.35,
            coat_weight: 0.0,
            coat_roughness: 0.05,
            normal_strength: 1.0,
            bump_scale: 0.0,
            ao_strength: 1.0,
            specular_lobe_mix: 0.35,
            transmission: 0.0,
            flags: 0,
            hair_shift: -0.04,
            hair_azimuthal_roughness: 0.3,
            eye_iris_radius: 0.32,
            eye_pupil_radius: 0.12,
            albedo_tex: INVALID_ID,
            normal_tex: INVALID_ID,
            roughness_tex: INVALID_ID,
            metallic_tex: INVALID_ID,
            ao_tex: INVALID_ID,
            emissive_tex: INVALID_ID,
            opacity_tex: INVALID_ID,
            height_tex: INVALID_ID,
            uv_scale: [1.0, 1.0],
            uv_offset: [0.0, 0.0],
        }
    }

    #[must_use]
    pub const fn metallic_roughness(base_color: [f32; 3], metallic: f32, roughness: f32) -> Self {
        let mut m = Self::diffuse(base_color);
        m.material_type = MAT_METALLIC_ROUGHNESS;
        m.metallic = metallic;
        m.roughness = roughness;
        m
    }

    #[must_use]
    pub const fn dielectric(tint: [f32; 3], ior: f32) -> Self {
        let mut m = Self::diffuse(tint);
        m.material_type = MAT_DIELECTRIC;
        m.roughness = 0.0;
        m.ior = ior;
        m.transmission = 1.0;
        m.subsurface_radius = [0.0; 3];
        m
    }

    #[must_use]
    pub const fn with_roughness(mut self, roughness: f32) -> Self {
        self.roughness = roughness.clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub const fn with_transmission(mut self, transmission: f32) -> Self {
        self.transmission = transmission.clamp(0.0, 1.0);
        self
    }

    #[must_use]
    pub const fn with_absorption(mut self, sigma_a: [f32; 3]) -> Self {
        self.subsurface_radius = [sigma_a[0].max(0.0), sigma_a[1].max(0.0), sigma_a[2].max(0.0)];
        self.flags |= MAT_FLAG_EXPLICIT_ABSORPTION;
        self
    }

    #[must_use]
    pub const fn with_thin_walled(mut self, thin_walled: bool) -> Self {
        if thin_walled {
            self.flags |= MAT_FLAG_THIN_WALLED;
        } else {
            self.flags &= !MAT_FLAG_THIN_WALLED;
        }
        self
    }

    #[must_use]
    pub const fn with_dielectric_priority(mut self, priority: u8) -> Self {
        self.flags = (self.flags & !MAT_FLAG_DIELECTRIC_PRIO_MASK)
            | ((priority as u32) << MAT_FLAG_DIELECTRIC_PRIO_SHIFT);
        self
    }

    #[must_use]
    pub const fn emissive(emission: [f32; 3]) -> Self {
        let mut m = Self::diffuse([0.0; 3]);
        m.material_type = MAT_EMISSIVE;
        m.emission = emission;
        m
    }

    /// Physically-motivated skin shader (Christensen-Burley SSS + dual-lobe specular + micro-pore roughness).
    #[must_use]
    pub const fn skin(
        base_color: [f32; 3],
        roughness: f32,
        subsurface_weight: f32,
        subsurface_radius: [f32; 3],
    ) -> Self {
        let mut m = Self::diffuse(base_color);
        m.material_type = MAT_SKIN;
        m.roughness = roughness;
        m.ior = 1.4;
        m.subsurface_color = [0.95, 0.36, 0.20];
        m.subsurface_weight = subsurface_weight;
        m.subsurface_radius = subsurface_radius;
        m.coat_weight = 0.35;
        m.coat_roughness = 0.42;
        m.specular_lobe_mix = 0.35;
        m
    }

    /// Physically-motivated eye shader (wet corneal clearcoat/refraction + iris/pupil + scleral SSS).
    #[must_use]
    pub const fn eye(
        iris_or_sclera_color: [f32; 3],
        cornea_ior: f32,
        iris_radius: f32,
        pupil_radius: f32,
        corneal_depth: f32,
    ) -> Self {
        let mut m = Self::diffuse(iris_or_sclera_color);
        m.material_type = MAT_EYE;
        m.ior = cornea_ior;
        m.roughness = 0.25;
        m.coat_weight = 1.0;
        m.coat_roughness = 0.015;
        m.subsurface_color = [0.95, 0.42, 0.32];
        m.subsurface_weight = 0.45;
        m.subsurface_radius = [0.9, 0.35, 0.25];
        m.transmission = corneal_depth;
        m.eye_iris_radius = iris_radius;
        m.eye_pupil_radius = pupil_radius;
        m
    }

    /// Marschner/Chiang-inspired hair/eyelash shader (dual-lobe R/TT/TRT scattering + alpha card support).
    #[must_use]
    pub const fn hair(
        base_color: [f32; 3],
        longitudinal_roughness: f32,
        azimuthal_roughness: f32,
        cuticle_shift_rad: f32,
    ) -> Self {
        let mut m = Self::diffuse(base_color);
        m.material_type = MAT_HAIR;
        m.roughness = longitudinal_roughness;
        m.ior = 1.55;
        m.hair_shift = cuticle_shift_rad;
        m.hair_azimuthal_roughness = azimuthal_roughness;
        m.flags = MAT_FLAG_DOUBLE_SIDED;
        m
    }

    /// Cloth shader (Charlie grazing sheen + woven anisotropic micro-roughness + thin-sheet transmission).
    #[must_use]
    pub const fn cloth(
        base_color: [f32; 3],
        roughness: f32,
        sheen_color: [f32; 3],
        sheen_roughness: f32,
        anisotropy: f32,
        transmission: f32,
    ) -> Self {
        let mut m = Self::diffuse(base_color);
        m.material_type = MAT_CLOTH;
        m.roughness = roughness;
        m.sheen_color = sheen_color;
        m.sheen_roughness = sheen_roughness;
        m.anisotropy = anisotropy;
        m.transmission = transmission;
        m.flags = MAT_FLAG_DOUBLE_SIDED | MAT_FLAG_THIN_WALLED;
        m
    }

    #[must_use]
    pub const fn with_albedo_tex(mut self, tex_id: u32) -> Self {
        self.albedo_tex = tex_id;
        self
    }

    #[must_use]
    pub const fn with_normal_tex(mut self, tex_id: u32, strength: f32) -> Self {
        self.normal_tex = tex_id;
        self.normal_strength = strength;
        self
    }

    #[must_use]
    pub const fn with_roughness_tex(mut self, tex_id: u32) -> Self {
        self.roughness_tex = tex_id;
        self
    }

    #[must_use]
    pub const fn with_metallic_tex(mut self, tex_id: u32) -> Self {
        self.metallic_tex = tex_id;
        self
    }

    #[must_use]
    pub const fn with_ao_tex(mut self, tex_id: u32, strength: f32) -> Self {
        self.ao_tex = tex_id;
        self.ao_strength = strength;
        self
    }

    #[must_use]
    pub const fn with_emissive_tex(mut self, tex_id: u32) -> Self {
        self.emissive_tex = tex_id;
        self
    }

    #[must_use]
    pub const fn with_opacity_tex(mut self, tex_id: u32, cutoff: f32, stochastic: bool) -> Self {
        self.opacity_tex = tex_id;
        self.alpha_cutoff = cutoff;
        if stochastic {
            self.flags |= MAT_FLAG_ALPHA_STOCHASTIC;
        }
        self
    }

    #[must_use]
    pub const fn with_height_tex(mut self, tex_id: u32, bump_scale: f32) -> Self {
        self.height_tex = tex_id;
        self.bump_scale = bump_scale;
        self
    }

    #[must_use]
    pub const fn with_orm_packed(mut self, orm_tex_id: u32) -> Self {
        self.roughness_tex = orm_tex_id;
        self.metallic_tex = orm_tex_id;
        self.ao_tex = orm_tex_id;
        self.flags |= MAT_FLAG_ORM_PACKED;
        self
    }

    #[must_use]
    pub const fn with_uv_transform(mut self, scale: [f32; 2], offset: [f32; 2]) -> Self {
        self.uv_scale = scale;
        self.uv_offset = offset;
        self
    }
}

/// Triangular area light descriptor for Next Event Estimation + MIS (`64` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtAreaLight {
    pub p0: [f32; 3],
    pub area: f32,
    pub e1: [f32; 3],
    pub tri_index: u32,
    pub e2: [f32; 3],
    pub _pad0: u32,
    pub emission: [f32; 3],
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct RtUniforms {
    pub cam_origin: [f32; 4],
    pub cam_forward: [f32; 4],
    pub cam_right: [f32; 4],
    pub cam_up: [f32; 4],
    pub env_zenith: [f32; 4],
    pub env_horizon: [f32; 4],
    pub env_sun_dir: [f32; 4],
    pub env_sun_radiance: [f32; 4],
    pub wb_params: [f32; 4],
    pub hdri_fparams: [f32; 4],
    pub img_params: [u32; 4],
    pub rng_params: [u32; 4],
    pub scene_counts: [u32; 4],
    pub lut_params: [u32; 4],
    pub lut_shaper: [f32; 4],
    pub lut_domain_min: [f32; 4],
    pub lut_domain_max: [f32; 4],
    pub atlas_offsets: [u32; 4],
    pub hdri_params: [u32; 4],
    pub hdri_params2: [u32; 4],
}

/// Domain mapping for [`GpuLut3D`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RtLutDomain {
    Linear { min: [f32; 3], max: [f32; 3] },
    Log2Shaper { epsilon: f32, max_linear: f32 },
}

/// Optional 3D LUT buffer (`RGBA32F`, `size^3`) uploaded for GPU display transform output.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuLut3D {
    pub size: u32,
    pub domain: RtLutDomain,
    pub is_display_srgb: bool,
    pub entries: Vec<[f32; 4]>,
}

impl GpuLut3D {
    pub fn new(
        size: u32,
        domain: RtLutDomain,
        is_display_srgb: bool,
        entries: Vec<[f32; 4]>,
    ) -> Result<Self, GpuError> {
        if !(2..=129).contains(&size) {
            return Err(GpuError::InvalidInput(format!(
                "GpuLut3D size {size} outside 2..=129"
            )));
        }
        let expected = (size as usize) * (size as usize) * (size as usize);
        if entries.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "GpuLut3D expected {expected} entries for size {size}, got {}",
                entries.len()
            )));
        }
        match domain {
            RtLutDomain::Linear { min, max } => {
                for c in 0..3 {
                    if !min[c].is_finite() || !max[c].is_finite() || max[c] <= min[c] {
                        return Err(GpuError::InvalidInput(
                            "GpuLut3D Linear domain min/max invalid".to_owned(),
                        ));
                    }
                }
            }
            RtLutDomain::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                if !epsilon.is_finite()
                    || !max_linear.is_finite()
                    || epsilon <= 0.0
                    || max_linear <= 0.0
                {
                    return Err(GpuError::InvalidInput(
                        "GpuLut3D Log2Shaper domain invalid".to_owned(),
                    ));
                }
            }
        }
        Ok(Self {
            size,
            domain,
            is_display_srgb,
            entries,
        })
    }

    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let u = match self.domain {
            RtLutDomain::Linear { min, max } => [
                ((rgb[0] - min[0]) / (max[0] - min[0]).max(1e-6)).clamp(0.0, 1.0),
                ((rgb[1] - min[1]) / (max[1] - min[1]).max(1e-6)).clamp(0.0, 1.0),
                ((rgb[2] - min[2]) / (max[2] - min[2]).max(1e-6)).clamp(0.0, 1.0),
            ],
            RtLutDomain::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                let eps = epsilon.max(1e-6);
                let max_lin = max_linear.max(1e-3);
                let log_eps = eps.log2();
                let inv_span = 1.0 / ((max_lin + eps).log2() - log_eps).max(1e-6);
                [
                    (((rgb[0].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                    (((rgb[1].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                    (((rgb[2].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                ]
            }
        };
        let n = self.size as usize;
        let scale = (n - 1) as f32;
        let cx = u[0] * scale;
        let cy = u[1] * scale;
        let cz = u[2] * scale;
        let x0 = (cx.floor() as usize).min(n - 2);
        let y0 = (cy.floor() as usize).min(n - 2);
        let z0 = (cz.floor() as usize).min(n - 2);
        let fx = cx - (x0 as f32);
        let fy = cy - (y0 as f32);
        let fz = cz - (z0 as f32);
        let at = |x: usize, y: usize, z: usize| self.entries[(z * n + y) * n + x];
        let mut out = [0.0_f32; 3];
        for (ch, out_ch) in out.iter_mut().enumerate() {
            let c00 = at(x0, y0, z0)[ch] + (at(x0 + 1, y0, z0)[ch] - at(x0, y0, z0)[ch]) * fx;
            let c10 =
                at(x0, y0 + 1, z0)[ch] + (at(x0 + 1, y0 + 1, z0)[ch] - at(x0, y0 + 1, z0)[ch]) * fx;
            let c01 =
                at(x0, y0, z0 + 1)[ch] + (at(x0 + 1, y0, z0 + 1)[ch] - at(x0, y0, z0 + 1)[ch]) * fx;
            let c11 = at(x0, y0 + 1, z0 + 1)[ch]
                + (at(x0 + 1, y0 + 1, z0 + 1)[ch] - at(x0, y0 + 1, z0 + 1)[ch]) * fx;
            let c0 = c00 + (c10 - c00) * fy;
            let c1 = c01 + (c11 - c01) * fy;
            *out_ch = c0 + (c1 - c0) * fz;
        }
        out
    }
}

/// Display tone-mapping / color transform mode for path-tracer `RGBA8` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtToneMapMode {
    RawSrgb = 0,
    #[default]
    AcesFilmic = 1,
    Lut3D = 2,
}

/// Thin-lens perspective camera descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtCamera {
    pub origin: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub fov_y_rad: f32,
    pub aperture_radius: f32,
    pub focus_distance: f32,
}

impl RtCamera {
    #[must_use]
    pub fn look_at(
        origin: [f32; 3],
        target: [f32; 3],
        world_up: [f32; 3],
        fov_y_rad: f32,
        aperture_radius: f32,
        focus_distance: f32,
    ) -> Self {
        let forward = normalize3(sub3(target, origin));
        let right = normalize3(cross3(forward, world_up));
        let up = normalize3(cross3(right, forward));
        Self {
            origin,
            forward,
            right,
            up,
            fov_y_rad,
            aperture_radius: aperture_radius.max(0.0),
            focus_distance: focus_distance.max(0.01),
        }
    }
}

/// Analytic gradient sky dome, directional sun cone, and optional equirectangular HDRI dome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtEnvironment {
    pub enabled: bool,
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    pub sun_enabled: bool,
    pub sun_dir: [f32; 3],
    pub sun_half_angle_rad: f32,
    pub sun_radiance: [f32; 3],
    pub hdri_enabled: bool,
    pub hdri_intensity: f32,
    pub hdri_rotation_rad: f32,
}

impl Default for RtEnvironment {
    fn default() -> Self {
        Self {
            enabled: false,
            zenith: [0.25, 0.45, 0.85],
            horizon: [0.65, 0.72, 0.82],
            sun_enabled: false,
            sun_dir: normalize3([0.4, 0.85, 0.35]),
            sun_half_angle_rad: 2.5_f32.to_radians(),
            sun_radiance: [12.0, 11.2, 9.8],
            hdri_enabled: false,
            hdri_intensity: 1.0,
            hdri_rotation_rad: 0.0,
        }
    }
}

/// Parameters controlling a path-tracing dispatch (single-shot or progressive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtRenderParams {
    pub width: u32,
    pub height: u32,
    pub samples_per_dispatch: u32,
    pub sample_offset: u32,
    pub max_bounces: u32,
    pub base_seed: u32,
    pub reset_accum: bool,
    pub exposure_scale: f32,
    pub tone_map: RtToneMapMode,
    pub readback_hdr: bool,
}

impl Default for RtRenderParams {
    fn default() -> Self {
        Self {
            width: 256,
            height: 256,
            samples_per_dispatch: 8,
            sample_offset: 0,
            max_bounces: 5,
            base_seed: 1337,
            reset_accum: true,
            exposure_scale: 1.0,
            tone_map: RtToneMapMode::AcesFilmic,
            readback_hdr: true,
        }
    }
}

/// Extended Wave 2 render options (EV exposure, white balance, and auxiliary AOV readback).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtRenderOptions {
    pub params: RtRenderParams,
    pub exposure_ev: f32,
    pub white_balance_temp_k: f32,
    pub white_balance_tint: f32,
    pub output_aovs: bool,
    pub readback_display: bool,
}

impl Default for RtRenderOptions {
    fn default() -> Self {
        Self {
            params: RtRenderParams::default(),
            exposure_ev: 0.0,
            white_balance_temp_k: 6500.0,
            white_balance_tint: 0.0,
            output_aovs: false,
            readback_display: true,
        }
    }
}

impl From<RtRenderParams> for RtRenderOptions {
    fn from(params: RtRenderParams) -> Self {
        Self {
            params,
            ..Self::default()
        }
    }
}

/// Output framebuffer(s), auxiliary AOVs, and exact ray-throughput metrics from a path-trace pass.
#[derive(Debug, Clone, PartialEq)]
pub struct RtRenderOutput {
    pub width: u32,
    pub height: u32,
    pub total_samples: u32,
    pub total_rays: u64,
    pub wall_ms: f64,
    pub mrays_per_sec: f64,
    pub display_rgba8: Vec<u8>,
    pub hdr_rgba32f: Option<Vec<[f32; 4]>>,
    pub albedo_aov: Option<Vec<[f32; 4]>>,
    pub normal_aov: Option<Vec<[f32; 4]>>,
    pub depth_aov: Option<Vec<f32>>,
    pub active_backend: RayTracingBackend,
}

/// Prototype triangle mesh range inside [`RtScene::proto_triangles`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtMeshPrototype {
    pub tri_offset: u32,
    pub tri_count: u32,
}

/// Instance placement referencing an [`RtMeshPrototype`] with a row-major 3x4 affine transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtInstance {
    pub prototype_id: u32,
    /// Row-major `3x4` object-to-world affine transform `[m00, m01, m02, tx, m10..ty, m20..tz]`.
    pub transform: [f32; 12],
    /// Optional material override (`INVALID_ID` keeps the prototype triangle's `material_id`).
    pub material_id: u32,
}

impl RtInstance {
    #[must_use]
    pub const fn new(prototype_id: u32, transform: [f32; 12], material_id: u32) -> Self {
        Self {
            prototype_id,
            transform,
            material_id,
        }
    }

    #[must_use]
    pub const fn identity(prototype_id: u32) -> Self {
        Self {
            prototype_id,
            transform: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            material_id: INVALID_ID,
        }
    }

    #[must_use]
    pub fn to_gpu(self, proto_tri_offset: u32) -> GpuRtInstance {
        let m = &self.transform;
        let a00 = m[0];
        let a01 = m[1];
        let a02 = m[2];
        let a10 = m[4];
        let a11 = m[5];
        let a12 = m[6];
        let a20 = m[8];
        let a21 = m[9];
        let a22 = m[10];

        let c00 = a11 * a22 - a12 * a21;
        let c01 = a12 * a20 - a10 * a22;
        let c02 = a10 * a21 - a11 * a20;
        let c10 = a02 * a21 - a01 * a22;
        let c11 = a00 * a22 - a02 * a20;
        let c12 = a01 * a20 - a00 * a21;
        let c20 = a01 * a12 - a02 * a11;
        let c21 = a02 * a10 - a00 * a12;
        let c22 = a00 * a11 - a01 * a10;
        let det = a00 * c00 + a01 * c01 + a02 * c02;
        let det_sign = if det < 0.0 { -1.0_f32 } else { 1.0_f32 };
        let inv_det = if det.abs() > 1e-12 { 1.0 / det } else { 1.0 };

        GpuRtInstance {
            row0: [m[0], m[1], m[2], m[3]],
            row1: [m[4], m[5], m[6], m[7]],
            row2: [m[8], m[9], m[10], m[11]],
            inv_t_row0: [c00 * inv_det, c01 * inv_det, c02 * inv_det, det_sign],
            inv_t_row1: [
                c10 * inv_det,
                c11 * inv_det,
                c12 * inv_det,
                f32::from_bits(proto_tri_offset),
            ],
            inv_t_row2: [
                c20 * inv_det,
                c21 * inv_det,
                c22 * inv_det,
                f32::from_bits(self.material_id),
            ],
        }
    }
}

/// GPU-packed instance transform + inverse-transpose normal matrix (`96` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtInstance {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
    pub inv_t_row0: [f32; 4],
    pub inv_t_row1: [f32; 4],
    pub inv_t_row2: [f32; 4],
}

/// Triangle-mesh + material + texture atlas + BVH2 path-tracing scene builder.
#[derive(Debug, Clone)]
pub struct RtScene {
    pub materials: Vec<GpuRtMaterial>,
    /// Direct geometry until expansion. After expansion this holds the complete
    /// world mesh, possibly reordered by the BVH. Use the add_* methods to edit.
    pub triangles: Vec<GpuRtTriangle>,
    // Keep the direct input only while the world mesh is materialized. A pure
    // instance scene uses an empty boxed slice, which allocates no heap storage.
    direct_before_expansion: Option<Box<[GpuRtTriangle]>>,
    pub prototypes: Vec<RtMeshPrototype>,
    pub proto_triangles: Vec<GpuRtTriangle>,
    pub instances: Vec<RtInstance>,
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub lights: Vec<GpuRtAreaLight>,
    // Instance lights precede direct lights. Their (instance, local primitive)
    // keys are sorted in extraction order, so the position is the light ID.
    instance_emitters: Vec<(u32, u32)>,
    pub texture_atlas: GpuTextureAtlas,
    pub(crate) bvh_dirty: bool,
    pub(crate) lights_dirty: bool,
}

impl Default for RtScene {
    fn default() -> Self {
        Self::new()
    }
}

impl RtScene {
    #[must_use]
    pub fn new() -> Self {
        Self {
            materials: Vec::new(),
            triangles: Vec::new(),
            direct_before_expansion: None,
            prototypes: Vec::new(),
            proto_triangles: Vec::new(),
            instances: Vec::new(),
            bvh_nodes: Vec::new(),
            lights: Vec::new(),
            instance_emitters: Vec::new(),
            texture_atlas: GpuTextureAtlas::new(),
            bvh_dirty: true,
            lights_dirty: true,
        }
    }

    /// Registers a reusable prototype mesh (in local coordinates) and returns its `prototype_id`.
    pub fn add_prototype(&mut self, tris: &[GpuRtTriangle]) -> u32 {
        let id = self.prototypes.len() as u32;
        let tri_offset = self.proto_triangles.len() as u32;
        self.proto_triangles.extend_from_slice(tris);
        self.prototypes.push(RtMeshPrototype {
            tri_offset,
            tri_count: tris.len() as u32,
        });
        self.bvh_dirty = true;
        self.lights_dirty = true;
        id
    }

    /// Adds an instance referencing a previously registered prototype mesh.
    pub fn add_instance(&mut self, inst: RtInstance) -> u32 {
        let id = self.instances.len() as u32;
        self.discard_expansion();
        self.instances.push(inst);
        self.bvh_dirty = true;
        self.lights_dirty = true;
        id
    }

    fn discard_expansion(&mut self) {
        if let Some(direct) = self.direct_before_expansion.take() {
            self.triangles = direct.into_vec();
            self.bvh_dirty = true;
        }
    }

    /// Remove authored triangles and any cached world mesh, retaining the instances.
    pub fn clear_direct_triangles(&mut self) {
        self.discard_expansion();
        self.triangles.clear();
        self.bvh_dirty = true;
        self.lights_dirty = true;
    }

    /// Author-supplied world triangles, excluding any expanded instance copies.
    #[must_use]
    pub fn direct_triangles(&self) -> &[GpuRtTriangle] {
        self.direct_before_expansion.as_deref().unwrap_or(&self.triangles)
    }

    /// Count each direct triangle and each instance exactly once, including after BVH sorting.
    #[must_use]
    pub fn logical_triangle_count(&self) -> usize {
        self.instances.iter()
            .filter_map(|inst| self.prototypes.get(inst.prototype_id as usize))
            .fold(self.direct_triangles().len(), |n, p| n.saturating_add(p.tri_count as usize))
    }

    /// Validate references and index capacity before allocating or using a cached mesh.
    pub fn checked_triangle_count(&self) -> Result<u32, GpuError> {
        let overflow = || GpuError::InvalidInput("expanded triangle count exceeds 32-bit indices".into());
        let mut count = u32::try_from(self.direct_triangles().len()).map_err(|_| overflow())?;
        for inst in &self.instances {
            let proto = self.prototypes.get(inst.prototype_id as usize)
                .ok_or_else(|| GpuError::InvalidInput("instance prototype_id out of bounds".into()))?;
            if self.proto_triangles.get(proto.tri_offset as usize..)
                .and_then(|tail| tail.get(..proto.tri_count as usize)).is_none()
            {
                return Err(GpuError::InvalidInput("prototype triangle range out of bounds".into()));
            }
            count = count.checked_add(proto.tri_count).ok_or_else(overflow)?;
        }
        Ok(count)
    }

    pub fn add_material(&mut self, mat: GpuRtMaterial) -> u32 {
        let id = self.materials.len() as u32;
        self.materials.push(mat);
        self.bvh_dirty = true;
        self.lights_dirty = true;
        id
    }

    pub fn add_texture_rgba8(
        &mut self,
        desc: GpuTextureDesc,
        bytes: &[u8],
    ) -> Result<u32, GpuError> {
        self.texture_atlas.add_rgba8(desc, bytes)
    }

    pub fn add_texture_rgba32f(
        &mut self,
        desc: GpuTextureDesc,
        pixels: &[[f32; 4]],
    ) -> Result<u32, GpuError> {
        self.texture_atlas.add_rgba32f(desc, pixels)
    }

    pub fn add_triangle(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        material_id: u32,
    ) -> u32 {
        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let n = normalize3(cross3(e1, e2));
        self.add_triangle_with_uvs(
            p0,
            p1,
            p2,
            n,
            n,
            n,
            [0.0, 0.0],
            [1.0, 0.0],
            [0.0, 1.0],
            material_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_triangle_with_normals(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        n0: [f32; 3],
        n1: [f32; 3],
        n2: [f32; 3],
        material_id: u32,
    ) -> u32 {
        self.add_triangle_with_uvs(
            p0,
            p1,
            p2,
            n0,
            n1,
            n2,
            [0.0, 0.0],
            [1.0, 0.0],
            [0.0, 1.0],
            material_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_triangle_with_uvs(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        n0: [f32; 3],
        n1: [f32; 3],
        n2: [f32; 3],
        uv0: [f32; 2],
        uv1: [f32; 2],
        uv2: [f32; 2],
        material_id: u32,
    ) -> u32 {
        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let (t, sign) = compute_tangent_from_uvs(e1, e2, uv0, uv1, uv2, normalize3(cross3(e1, e2)));
        self.add_triangle_full(p0, p1, p2, n0, n1, n2, t, t, t, sign, uv0, uv1, uv2, 0, material_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_triangle_full(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        n0: [f32; 3],
        n1: [f32; 3],
        n2: [f32; 3],
        t0: [f32; 3],
        t1: [f32; 3],
        t2: [f32; 3],
        tangent_sign: f32,
        uv0: [f32; 2],
        uv1: [f32; 2],
        uv2: [f32; 2],
        flags: u32,
        material_id: u32,
    ) -> u32 {
        self.discard_expansion();
        let idx = self.triangles.len() as u32;
        self.triangles.push(GpuRtTriangle {
            p0,
            material_id,
            e1: sub3(p1, p0),
            light_id: INVALID_ID,
            e2: sub3(p2, p0),
            flags,
            n0: normalize3(n0),
            tangent_sign: if tangent_sign < 0.0 { -1.0 } else { 1.0 },
            n1: normalize3(n1),
            _pad1: 0,
            n2: normalize3(n2),
            _pad2: 0,
            t0: normalize3(t0),
            _pad3: 0,
            t1: normalize3(t1),
            _pad4: 0,
            t2: normalize3(t2),
            _pad5: 0,
            uv0,
            uv1,
            uv2,
            _pad6: [0, 0],
        });
        self.bvh_dirty = true;
        self.lights_dirty = true;
        idx
    }

    /// Adds a quad `(p0, p1, p2, p3)` in counter-clockwise winding with `[0, 1]^2` UVs.
    pub fn add_quad(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        p3: [f32; 3],
        material_id: u32,
    ) {
        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let n = normalize3(cross3(e1, e2));
        self.add_triangle_with_uvs(p0, p1, p2, n, n, n, [0.0, 0.0], [1.0, 0.0], [1.0, 1.0], material_id);
        self.add_triangle_with_uvs(p0, p2, p3, n, n, n, [0.0, 0.0], [1.0, 1.0], [0.0, 1.0], material_id);
    }

    /// Adds a quad `(p0, p1, p2, p3)` with explicit UVs `(uv0, uv1, uv2, uv3)`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_quad_with_uvs(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        p3: [f32; 3],
        uv0: [f32; 2],
        uv1: [f32; 2],
        uv2: [f32; 2],
        uv3: [f32; 2],
        material_id: u32,
    ) {
        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let n = normalize3(cross3(e1, e2));
        self.add_triangle_with_uvs(p0, p1, p2, n, n, n, uv0, uv1, uv2, material_id);
        self.add_triangle_with_uvs(p0, p2, p3, n, n, n, uv0, uv2, uv3, material_id);
    }

    /// Adds an axis-aligned box `[min, max]` (12 outward-facing triangles with UVs & tangents).
    pub fn add_box(&mut self, min: [f32; 3], max: [f32; 3], material_id: u32) {
        let [x0, y0, z0] = min;
        let [x1, y1, z1] = max;
        self.add_quad([x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1], material_id);
        self.add_quad([x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0], material_id);
        self.add_quad([x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1], material_id);
        self.add_quad([x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0], material_id);
        self.add_quad([x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0], material_id);
        self.add_quad([x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1], material_id);
    }

    /// Adds a smooth UV sphere with analytic vertex normals, UVs, and tangents.
    pub fn add_uv_sphere(
        &mut self,
        center: [f32; 3],
        radius: f32,
        stacks: u32,
        slices: u32,
        material_id: u32,
    ) {
        let stacks = stacks.max(4);
        let slices = slices.max(6);
        let vert = |i: u32, j: u32| -> ([f32; 3], [f32; 3], [f32; 3], [f32; 2]) {
            let v = (i as f32) / (stacks as f32);
            let u = (j as f32) / (slices as f32);
            let phi = v * PI;
            let theta = u * 2.0 * PI;
            let n = [
                phi.sin() * theta.cos(),
                phi.cos(),
                phi.sin() * theta.sin(),
            ];
            let t = normalize3([-theta.sin(), 0.0, theta.cos()]);
            let p = [
                center[0] + n[0] * radius,
                center[1] + n[1] * radius,
                center[2] + n[2] * radius,
            ];
            (p, n, t, [u, v])
        };

        for i in 0..stacks {
            for j in 0..slices {
                let (p00, n00, t00, uv00) = vert(i, j);
                let (p10, n10, t10, uv10) = vert(i + 1, j);
                let (p11, n11, t11, uv11) = vert(i + 1, j + 1);
                let (p01, n01, t01, uv01) = vert(i, j + 1);
                if i > 0 {
                    self.add_triangle_full(
                        p00, p01, p10, n00, n01, n10, t00, t01, t10, 1.0, uv00, uv01, uv10, 0,
                        material_id,
                    );
                }
                if i + 1 < stacks {
                    self.add_triangle_full(
                        p10, p01, p11, n10, n01, n11, t10, t01, t11, 1.0, uv10, uv01, uv11, 0,
                        material_id,
                    );
                }
            }
        }
    }

    /// A shared prototype cannot store the light ID of a particular copy.
    #[must_use]
    pub fn instance_light_id(&self, instance: u32, primitive: u32) -> u32 {
        if self.lights_dirty {
            return INVALID_ID;
        }
        self.instance_emitters
            .binary_search(&(instance, primitive))
            .map_or(INVALID_ID, |i| i as u32)
    }

    /// Extracts emissive area lights and sets `tri.light_id` without building a CPU BVH2.
    pub fn ensure_lights_ready(&mut self) -> Result<(), GpuError> {
        if self.materials.is_empty() || (self.triangles.is_empty() && self.instances.is_empty()) {
            return Err(GpuError::InvalidInput(
                "RtScene requires at least 1 material and 1 triangle or instance".to_owned(),
            ));
        }
        if !self.lights_dirty {
            return Ok(());
        }
        // Recompute light IDs on authored geometry only, then refresh any
        // world copy. A BVH build may have permuted that copy arbitrarily.
        let expanded = self.direct_before_expansion.is_some();
        self.discard_expansion();
        self.lights.clear();
        self.instance_emitters.clear();
        if !self.instances.is_empty() {
            for proto in &self.prototypes {
                let start = proto.tri_offset as usize;
                let tris = self.proto_triangles.get_mut(start..)
                    .and_then(|tail| tail.get_mut(..proto.tri_count as usize))
                    .ok_or_else(|| GpuError::InvalidInput("prototype triangle range out of bounds".into()))?;
                for tri in tris {
                    tri.light_id = INVALID_ID;
                }
            }
            for (instance, inst) in self.instances.iter().enumerate() {
                let Some(&proto) = self.prototypes.get(inst.prototype_id as usize) else {
                    return Err(GpuError::InvalidInput(format!(
                        "instance references out-of-bounds prototype_id {}",
                        inst.prototype_id
                    )));
                };
                let start = proto.tri_offset as usize;
                let end = start + (proto.tri_count as usize);
                for (primitive, tri) in self.proto_triangles[start..end].iter().enumerate() {
                    let mat_id = if inst.material_id != INVALID_ID {
                        inst.material_id
                    } else {
                        tri.material_id
                    };
                    let Some(&mat) = self.materials.get(mat_id as usize) else {
                        return Err(GpuError::InvalidInput(format!(
                            "prototype triangle references out-of-bounds material_id {mat_id}"
                        )));
                    };
                    if mat.material_type == MAT_EMISSIVE {
                        let p0 = xform_point_3x4(&inst.transform, tri.p0);
                        let e1 = xform_dir_3x4(&inst.transform, tri.e1);
                        let e2 = xform_dir_3x4(&inst.transform, tri.e2);
                        let area = 0.5 * len3(cross3(e1, e2));
                        if area > 1e-8 {
                            self.instance_emitters.push((instance as u32, primitive as u32));
                            self.lights.push(GpuRtAreaLight {
                                p0,
                                area,
                                e1,
                                tri_index: INVALID_ID,
                                e2,
                                _pad0: 0,
                                emission: mat.emission,
                                _pad1: 0,
                            });
                        }
                    }
                }
            }
        }
        for (idx, tri) in self.triangles.iter_mut().enumerate() {
            let Some(&mat) = self.materials.get(tri.material_id as usize) else {
                return Err(GpuError::InvalidInput(format!(
                    "triangle {idx} references out-of-bounds material_id {}",
                    tri.material_id
                )));
            };
            if mat.material_type == MAT_EMISSIVE {
                let area = 0.5 * len3(cross3(tri.e1, tri.e2));
                if area > 1e-8 {
                    let lid = self.lights.len() as u32;
                    tri.light_id = lid;
                    self.lights.push(GpuRtAreaLight {
                        p0: tri.p0,
                        area,
                        e1: tri.e1,
                        tri_index: idx as u32,
                        e2: tri.e2,
                        _pad0: 0,
                        emission: mat.emission,
                        _pad1: 0,
                    });
                } else {
                    tri.light_id = INVALID_ID;
                }
            } else {
                tri.light_id = INVALID_ID;
            }
        }
        self.lights_dirty = false;
        if expanded {
            self.materialize_world_triangles()?;
        }
        Ok(())
    }

    /// Expands instanced prototypes into flat world-space `self.triangles` for `ComputeBvh`/`Cpu`.
    /// Pure instance caches are reused in constant time. Edit geometry with the
    /// builder methods. Direct vector mutations do not invalidate a cached mesh.
    pub fn materialize_world_triangles(&mut self) -> Result<(), GpuError> {
        if self.instances.is_empty() || self.direct_before_expansion.as_ref().is_some_and(|v| v.is_empty()) {
            return Ok(());
        }
        let total = self.checked_triangle_count()?;
        if self.direct_before_expansion.is_some() {
            return Ok(());
        }
        let mut world = Vec::new();
        world.try_reserve_exact(total as usize)
            .map_err(|_| GpuError::InvalidInput("cannot allocate expanded triangle storage".into()))?;
        world.extend_from_slice(&self.triangles);
        for (instance, inst) in self.instances.iter().enumerate() {
            let proto = self.prototypes[inst.prototype_id as usize];
            let gpu_inst = inst.to_gpu(proto.tri_offset);
            let n_m0 = [gpu_inst.inv_t_row0[0], gpu_inst.inv_t_row0[1], gpu_inst.inv_t_row0[2]];
            let n_m1 = [gpu_inst.inv_t_row1[0], gpu_inst.inv_t_row1[1], gpu_inst.inv_t_row1[2]];
            let n_m2 = [gpu_inst.inv_t_row2[0], gpu_inst.inv_t_row2[1], gpu_inst.inv_t_row2[2]];
            let det_neg = gpu_inst.inv_t_row0[3] < 0.0;
            let start = proto.tri_offset as usize;
            let end = start + (proto.tri_count as usize);
            for (primitive, src) in self.proto_triangles[start..end].iter().enumerate() {
                let mut t = *src;
                t.light_id = self.instance_light_id(instance as u32, primitive as u32);
                if t.light_id != INVALID_ID {
                    self.lights[t.light_id as usize].tri_index = world.len() as u32;
                }
                let p0 = xform_point_3x4(&inst.transform, src.p0);
                let mut e1 = xform_dir_3x4(&inst.transform, src.e1);
                let mut e2 = xform_dir_3x4(&inst.transform, src.e2);
                let n0 = normalize3(xform_mat3(n_m0, n_m1, n_m2, src.n0));
                let mut n1 = normalize3(xform_mat3(n_m0, n_m1, n_m2, src.n1));
                let mut n2 = normalize3(xform_mat3(n_m0, n_m1, n_m2, src.n2));
                let t0 = normalize3(xform_dir_3x4(&inst.transform, src.t0));
                let mut t1 = normalize3(xform_dir_3x4(&inst.transform, src.t1));
                let mut t2 = normalize3(xform_dir_3x4(&inst.transform, src.t2));
                if det_neg {
                    std::mem::swap(&mut e1, &mut e2);
                    std::mem::swap(&mut n1, &mut n2);
                    std::mem::swap(&mut t1, &mut t2);
                    std::mem::swap(&mut t.uv1, &mut t.uv2);
                }
                t.p0 = p0;
                t.e1 = e1;
                t.e2 = e2;
                t.n0 = n0;
                t.n1 = n1;
                t.n2 = n2;
                t.t0 = t0;
                t.t1 = t1;
                t.t2 = t2;
                if inst.material_id != INVALID_ID {
                    t.material_id = inst.material_id;
                }
                world.push(t);
            }
        }
        self.direct_before_expansion = Some(std::mem::replace(&mut self.triangles, world).into_boxed_slice());
        Ok(())
    }

    /// Builds a flat depth-first binned-SAH BVH2 and preserves canonical area-light ordering.
    pub fn build_bvh(&mut self) -> Result<(), GpuError> {
        if self.direct_before_expansion.is_some() {
            self.checked_triangle_count()?;
        }
        self.ensure_lights_ready()?;
        let had_lights = !self.lights.is_empty();
        self.materialize_world_triangles()?;
        if self.materials.is_empty() || self.triangles.is_empty() {
            return Err(GpuError::InvalidInput(
                "RtScene requires at least 1 material and 1 triangle".to_owned(),
            ));
        }
        for (idx, tri) in self.triangles.iter().enumerate() {
            if (tri.material_id as usize) >= self.materials.len() {
                return Err(GpuError::InvalidInput(format!(
                    "triangle {idx} references out-of-bounds material_id {}",
                    tri.material_id
                )));
            }
        }

        let n_tris = self.triangles.len();
        let mut tri_info: Vec<BvhBuildTri> = self
            .triangles
            .iter()
            .copied()
            .map(|tri| {
                let p1 = add3(tri.p0, tri.e1);
                let p2 = add3(tri.p0, tri.e2);
                let bmin = min3(tri.p0, min3(p1, p2));
                let bmax = max3(tri.p0, max3(p1, p2));
                let centroid = mul3_s(add3(bmin, bmax), 0.5);
                BvhBuildTri {
                    tri,
                    bmin,
                    bmax,
                    centroid,
                }
            })
            .collect();

        let mut nodes = Vec::with_capacity(n_tris * 2);
        build_bvh_recursive(&mut tri_info, 0, n_tris, &mut nodes);

        self.triangles.clear();
        if had_lights {
            for (i, item) in tri_info.into_iter().enumerate() {
                let tri = item.tri;
                if tri.light_id != INVALID_ID
                    && let Some(light) = self.lights.get_mut(tri.light_id as usize) {
                        light.tri_index = i as u32;
                    }
                self.triangles.push(tri);
            }
        } else {
            for item in tri_info {
                self.triangles.push(item.tri);
            }
        }

        self.bvh_nodes = nodes;
        self.bvh_dirty = false;
        self.lights_dirty = false;
        Ok(())
    }

    pub fn ensure_bvh_built(&mut self) -> Result<(), GpuError> {
        if self.bvh_dirty || self.bvh_nodes.is_empty() {
            self.build_bvh()?;
        }
        Ok(())
    }
}

struct BvhBuildTri {
    tri: GpuRtTriangle,
    bmin: [f32; 3],
    bmax: [f32; 3],
    centroid: [f32; 3],
}

fn build_bvh_recursive(
    items: &mut [BvhBuildTri],
    global_offset: usize,
    count: usize,
    nodes: &mut Vec<GpuBvhNode>,
) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut cmin = [f32::INFINITY; 3];
    let mut cmax = [f32::NEG_INFINITY; 3];
    for item in &items[..count] {
        bmin = min3(bmin, item.bmin);
        bmax = max3(bmax, item.bmax);
        cmin = min3(cmin, item.centroid);
        cmax = max3(cmax, item.centroid);
    }

    let pad = [1e-4_f32; 3];
    bmin = sub3(bmin, pad);
    bmax = add3(bmax, pad);

    let node_idx = nodes.len();
    if count <= 4 {
        nodes.push(GpuBvhNode {
            aabb_min: bmin,
            right_or_first: global_offset as u32,
            aabb_max: bmax,
            tri_count: count as u32,
        });
        return;
    }

    let extent = sub3(cmax, cmin);
    let mut axis = 0_usize;
    if extent[1] > extent[axis] {
        axis = 1;
    }
    if extent[2] > extent[axis] {
        axis = 2;
    }

    let mut split_idx = count / 2;
    if extent[axis] > 1e-6 {
        const BINS: usize = 8;
        let mut bin_counts = [0_usize; BINS];
        let mut bin_min = [[f32::INFINITY; 3]; BINS];
        let mut bin_max = [[f32::NEG_INFINITY; 3]; BINS];
        let scale = (BINS as f32) / extent[axis];
        for item in &items[..count] {
            let b = (((item.centroid[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
            bin_counts[b] += 1;
            bin_min[b] = min3(bin_min[b], item.bmin);
            bin_max[b] = max3(bin_max[b], item.bmax);
        }

        let mut left_area = [0.0_f32; BINS - 1];
        let mut left_cnt = [0_usize; BINS - 1];
        let mut lmin = [f32::INFINITY; 3];
        let mut lmax = [f32::NEG_INFINITY; 3];
        let mut lsum = 0_usize;
        for i in 0..(BINS - 1) {
            lsum += bin_counts[i];
            lmin = min3(lmin, bin_min[i]);
            lmax = max3(lmax, bin_max[i]);
            left_cnt[i] = lsum;
            left_area[i] = if lsum > 0 { aabb_area(lmin, lmax) } else { 0.0 };
        }

        let mut rmin = [f32::INFINITY; 3];
        let mut rmax = [f32::NEG_INFINITY; 3];
        let mut rsum = 0_usize;
        let mut best_cost = f32::INFINITY;
        let mut best_bin = None;
        for i in (0..(BINS - 1)).rev() {
            rsum += bin_counts[i + 1];
            rmin = min3(rmin, bin_min[i + 1]);
            rmax = max3(rmax, bin_max[i + 1]);
            let rarea = if rsum > 0 { aabb_area(rmin, rmax) } else { 0.0 };
            if left_cnt[i] > 0 && rsum > 0 {
                let cost = (left_cnt[i] as f32) * left_area[i] + (rsum as f32) * rarea;
                if cost < best_cost {
                    best_cost = cost;
                    best_bin = Some(i);
                }
            }
        }

        if let Some(split_bin) = best_bin {
            let mut i = 0_usize;
            let mut j = count;
            while i < j {
                let b = (((items[i].centroid[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
                if b <= split_bin {
                    i += 1;
                } else {
                    j -= 1;
                    items.swap(i, j);
                }
            }
            if i > 0 && i < count {
                split_idx = i;
            }
        } else {
            items[..count].select_nth_unstable_by(split_idx, |a, b| {
                a.centroid[axis].total_cmp(&b.centroid[axis])
            });
        }
    }

    nodes.push(GpuBvhNode {
        aabb_min: bmin,
        right_or_first: 0,
        aabb_max: bmax,
        tri_count: 0,
    });
    build_bvh_recursive(&mut items[..split_idx], global_offset, split_idx, nodes);
    let right_idx = nodes.len();
    build_bvh_recursive(
        &mut items[split_idx..count],
        global_offset + split_idx,
        count - split_idx,
        nodes,
    );
    nodes[node_idx].right_or_first = right_idx as u32;
}

fn aabb_area(bmin: [f32; 3], bmax: [f32; 3]) -> f32 {
    let d = sub3(bmax, bmin);
    2.0 * (d[0] * d[1] + d[1] * d[2] + d[2] * d[0]).max(0.0)
}

fn compute_tangent_from_uvs(
    e1: [f32; 3],
    e2: [f32; 3],
    uv0: [f32; 2],
    uv1: [f32; 2],
    uv2: [f32; 2],
    n: [f32; 3],
) -> ([f32; 3], f32) {
    let du1 = uv1[0] - uv0[0];
    let dv1 = uv1[1] - uv0[1];
    let du2 = uv2[0] - uv0[0];
    let dv2 = uv2[1] - uv0[1];
    let det = du1 * dv2 - du2 * dv1;
    if det.abs() > 1e-8 {
        let inv = 1.0 / det;
        let t_raw = [
            (e1[0] * dv2 - e2[0] * dv1) * inv,
            (e1[1] * dv2 - e2[1] * dv1) * inv,
            (e1[2] * dv2 - e2[2] * dv1) * inv,
        ];
        let b_raw = [
            (e2[0] * du1 - e1[0] * du2) * inv,
            (e2[1] * du1 - e1[1] * du2) * inv,
            (e2[2] * du1 - e1[2] * du2) * inv,
        ];
        let t_ortho = normalize3(sub3(t_raw, mul3_s(n, dot3(n, t_raw))));
        if len3(t_ortho) > 1e-6 {
            let sign = if dot3(cross3(n, t_ortho), b_raw) < 0.0 {
                -1.0
            } else {
                1.0
            };
            return (t_ortho, sign);
        }
    }
    let up = if n[2].abs() < 0.999 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    (normalize3(cross3(up, n)), 1.0)
}

#[inline]
pub(crate) fn srgb_to_linear_ch(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn kelvin_to_linear_rgb(kelvin: f32) -> [f32; 3] {
    let t = kelvin.clamp(1500.0, 20000.0) / 100.0;
    let r = if t <= 66.0 {
        1.0
    } else {
        (329.698_73 * (t - 60.0).powf(-0.133_204_76) / 255.0).clamp(0.0, 1.0)
    };
    let g = if t <= 66.0 {
        ((99.470_8 * t.ln() - 161.119_57) / 255.0).clamp(0.0, 1.0)
    } else {
        (288.122_16 * (t - 60.0).powf(-0.075_514_85) / 255.0).clamp(0.0, 1.0)
    };
    let b = if t >= 66.0 {
        1.0
    } else if t <= 19.0 {
        0.0
    } else {
        ((138.517_73 * (t - 10.0).ln() - 305.044_8) / 255.0).clamp(0.0, 1.0)
    };
    [
        srgb_to_linear_ch(r).max(1e-3),
        srgb_to_linear_ch(g).max(1e-3),
        srgb_to_linear_ch(b).max(1e-3),
    ]
}

/// Computes linear RGB white-balance gain normalized to neutral `[1, 1, 1]` at `6500K, tint = 0`.
#[must_use]
pub fn white_balance_rgb(temp_k: f32, tint: f32) -> [f32; 3] {
    if (temp_k - 6500.0).abs() < 1e-2 && tint.abs() < 1e-5 {
        return [1.0, 1.0, 1.0];
    }
    let ref_rgb = kelvin_to_linear_rgb(6500.0);
    let cur_rgb = kelvin_to_linear_rgb(temp_k);
    let mut g = [
        ref_rgb[0] / cur_rgb[0],
        ref_rgb[1] / cur_rgb[1],
        ref_rgb[2] / cur_rgb[2],
    ];
    let t = tint.clamp(-1.0, 1.0);
    g[0] *= 1.0 + 0.25 * t;
    g[1] *= (1.0 - 0.25 * t).max(0.2);
    g[2] *= 1.0 + 0.25 * t;
    let lum = 0.2126 * g[0] + 0.7152 * g[1] + 0.0722 * g[2];
    if lum > 1e-6 {
        mul3_s(g, 1.0 / lum)
    } else {
        [1.0, 1.0, 1.0]
    }
}

#[inline]
fn xform_point_3x4(m: &[f32; 12], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3],
        m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7],
        m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11],
    ]
}

#[inline]
fn xform_dir_3x4(m: &[f32; 12], d: [f32; 3]) -> [f32; 3] {
    [
        m[0] * d[0] + m[1] * d[1] + m[2] * d[2],
        m[4] * d[0] + m[5] * d[1] + m[6] * d[2],
        m[8] * d[0] + m[9] * d[1] + m[10] * d[2],
    ]
}

#[inline]
fn xform_mat3(r0: [f32; 3], r1: [f32; 3], r2: [f32; 3], v: [f32; 3]) -> [f32; 3] {
    [dot3(r0, v), dot3(r1, v), dot3(r2, v)]
}

#[inline]
pub(crate) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(crate) fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn mul3_s(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn mul3_c(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

#[inline]
pub(crate) fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn min3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}

#[inline]
pub(crate) fn max3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

#[inline]
pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

#[inline]
pub(crate) fn normalize3(a: [f32; 3]) -> [f32; 3] {
    let l = len3(a);
    if l > 1e-12 {
        mul3_s(a, 1.0 / l)
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
pub(crate) fn reflect3(v: [f32; 3], n: [f32; 3]) -> [f32; 3] {
    sub3(v, mul3_s(n, 2.0 * dot3(v, n)))
}

#[inline]
pub(crate) fn refract3(uv: [f32; 3], n: [f32; 3], eta: f32) -> [f32; 3] {
    let cos_t = (-dot3(uv, n)).clamp(-1.0, 1.0);
    let r_perp = mul3_s(add3(uv, mul3_s(n, cos_t)), eta);
    let k = (1.0 - dot3(r_perp, r_perp)).max(0.0);
    add3(r_perp, mul3_s(n, -k.sqrt()))
}

#[cfg(test)]
mod mip_tests {
    use super::*;

    #[test]
    fn thin_srgb_mips_keep_the_last_texel_and_linear_alpha() {
        for (width, height) in [(3, 1), (1, 3)] {
            let mut atlas = GpuTextureAtlas::new();
            let tex = atlas
                .add_rgba8(
                    GpuTextureDesc {
                        width,
                        height,
                        filter: GpuTextureFilter::Trilinear,
                        format: GpuTextureFormat::Rgba8Srgb,
                        ..Default::default()
                    },
                    &[0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 255],
                )
                .unwrap();
            for (lod, value) in [(0.5, 1.0 / 6.0), (1.0, 1.0 / 3.0)] {
                assert_eq!(
                    atlas.sample_rgba(tex, [0.5; 2], lod),
                    [value, 0., 0., value]
                );
            }
        }
    }

    #[test]
    fn odd_mips_split_center_texels_and_preserve_the_final_mean() {
        let mut atlas = GpuTextureAtlas::new();
        // 5x3 -> 2x1 splits column two evenly between the two equal-area cells.
        let pixels: Vec<_> = (0..15)
            .map(|i| {
                [
                    i as f32,
                    if i == 14 { 15.0 } else { 0.0 },
                    if i == 7 { 15.0 } else { 0.0 },
                    (i / 5) as f32 / 2.0,
                ]
            })
            .collect();
        let id = atlas
            .add_rgba32f(
                GpuTextureDesc {
                    width: 5,
                    height: 3,
                    filter: GpuTextureFilter::Nearest,
                    ..Default::default()
                },
                &pixels,
            )
            .unwrap();
        assert_eq!(atlas.sample_rgba(id, [0.25, 0.5], 1.), [5.8, 0., 1., 0.5]);
        assert_eq!(atlas.sample_rgba(id, [0.75, 0.5], 1.), [8.2, 2., 1., 0.5]);
        assert_eq!(atlas.sample_rgba(id, [0.5; 2], 2.), [7., 1., 1., 0.5]);
    }
}
