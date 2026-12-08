use crate::config::FluidsConfig;
use crate::harness::{FluidsError, validate_finite_slice, validate_non_negative_slice};

#[derive(Debug, Clone)]
pub struct VolumeGrid<'a> {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub spacing: f64,
    pub origin: [f64; 3],
    pub density: &'a [f64],
    pub temperature: Option<&'a [f64]>,
}

#[derive(Debug, Clone)]
pub struct VolumeCamera {
    pub origin: [f64; 3],
    pub forward: [f64; 3],
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub width: usize,
    pub height: usize,
    pub ortho_width: f64,
    pub ortho_height: f64,
}

#[derive(Debug, Clone)]
pub struct VolumeRenderParams {
    pub sigma: f64,
    pub step_size: f64,
    pub scatter_color: [f64; 3],
    pub background_rgb: [u8; 3],
    pub ambient_temperature: f64,
    pub emission_scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayIntegral {
    pub hit: bool,
    pub any_nonzero_density: bool,
    pub path_length: f64,
    pub transmittance: f64,
    pub radiance: [f64; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPpm {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl<'a> VolumeGrid<'a> {
    pub fn validate(&self, config: &FluidsConfig) -> Result<(), FluidsError> {
        let expected = config.validate_grid_dims(self.nx, self.ny, self.nz)?;
        config.validate_spacing(self.spacing)?;
        validate_finite_slice("volume.origin", &self.origin)?;
        if self.density.len() != expected {
            return Err(FluidsError::incomplete_artifact(format!(
                "volume density len {} != expected {expected}",
                self.density.len()
            )));
        }
        validate_non_negative_slice("volume.density", self.density)?;
        if let Some(temp) = self.temperature {
            if temp.len() != expected {
                return Err(FluidsError::incomplete_artifact(format!(
                    "volume temperature len {} != expected {expected}",
                    temp.len()
                )));
            }
            validate_finite_slice("volume.temperature", temp)?;
        }
        Ok(())
    }

    pub fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        let max = [
            self.origin[0] + (self.nx as f64) * self.spacing,
            self.origin[1] + (self.ny as f64) * self.spacing,
            self.origin[2] + (self.nz as f64) * self.spacing,
        ];
        (self.origin, max)
    }

    #[inline]
    fn sample_trilinear(&self, field: &[f64], p: [f64; 3]) -> f64 {
        let gx = ((p[0] - self.origin[0]) / self.spacing - 0.5).clamp(0.0, (self.nx - 1) as f64);
        let gy = ((p[1] - self.origin[1]) / self.spacing - 0.5).clamp(0.0, (self.ny - 1) as f64);
        let gz = ((p[2] - self.origin[2]) / self.spacing - 0.5).clamp(0.0, (self.nz - 1) as f64);

        let i0 = (gx.floor() as usize).min(self.nx - 1);
        let j0 = (gy.floor() as usize).min(self.ny - 1);
        let k0 = (gz.floor() as usize).min(self.nz - 1);
        let i1 = (i0 + 1).min(self.nx - 1);
        let j1 = (j0 + 1).min(self.ny - 1);
        let k1 = (k0 + 1).min(self.nz - 1);

        let tx = gx - (i0 as f64);
        let ty = gy - (j0 as f64);
        let tz = gz - (k0 as f64);

        let idx = |i: usize, j: usize, k: usize| i + self.nx * (j + self.ny * k);
        let c000 = field[idx(i0, j0, k0)];
        let c100 = field[idx(i1, j0, k0)];
        let c010 = field[idx(i0, j1, k0)];
        let c110 = field[idx(i1, j1, k0)];
        let c001 = field[idx(i0, j0, k1)];
        let c101 = field[idx(i1, j0, k1)];
        let c011 = field[idx(i0, j1, k1)];
        let c111 = field[idx(i1, j1, k1)];

        let c00 = c000 * (1.0 - tx) + c100 * tx;
        let c10 = c010 * (1.0 - tx) + c110 * tx;
        let c01 = c001 * (1.0 - tx) + c101 * tx;
        let c11 = c011 * (1.0 - tx) + c111 * tx;

        let c0 = c00 * (1.0 - ty) + c10 * ty;
        let c1 = c01 * (1.0 - ty) + c11 * ty;

        c0 * (1.0 - tz) + c1 * tz
    }
}

const MAX_MARCH_STEPS: usize = 65536;

pub fn validate_render_params(params: &VolumeRenderParams) -> Result<(), FluidsError> {
    if !params.sigma.is_finite() {
        return Err(FluidsError::non_finite("params.sigma is non-finite"));
    }
    if params.sigma < 0.0 {
        return Err(FluidsError::out_of_band("sigma", "sigma must be >= 0"));
    }
    if !params.step_size.is_finite() {
        return Err(FluidsError::non_finite("params.step_size is non-finite"));
    }
    if params.step_size <= 0.0 {
        return Err(FluidsError::out_of_band(
            "step_size",
            "step_size must be > 0",
        ));
    }
    if !params.ambient_temperature.is_finite() {
        return Err(FluidsError::non_finite(
            "params.ambient_temperature is non-finite",
        ));
    }
    if params.ambient_temperature < 0.0 {
        return Err(FluidsError::out_of_band(
            "ambient_temperature",
            "ambient_temperature must be >= 0",
        ));
    }
    if !params.emission_scale.is_finite() {
        return Err(FluidsError::non_finite(
            "params.emission_scale is non-finite",
        ));
    }
    if params.emission_scale < 0.0 {
        return Err(FluidsError::out_of_band(
            "emission_scale",
            "emission_scale must be >= 0",
        ));
    }
    validate_finite_slice("params.scatter_color", &params.scatter_color)?;
    for (c, &val) in params.scatter_color.iter().enumerate() {
        if !(0.0..=1.0).contains(&val) {
            return Err(FluidsError::out_of_band(
                "scatter_color",
                format!("scatter_color[{c}] = {val} outside [0, 1]"),
            ));
        }
    }
    Ok(())
}

pub fn march_ray(
    grid: &VolumeGrid<'_>,
    ray_origin: [f64; 3],
    ray_dir: [f64; 3],
    params: &VolumeRenderParams,
) -> Result<RayIntegral, FluidsError> {
    validate_render_params(params)?;
    validate_finite_slice("ray_origin", &ray_origin)?;
    validate_finite_slice("ray_dir", &ray_dir)?;
    let d_len = (ray_dir[0] * ray_dir[0] + ray_dir[1] * ray_dir[1] + ray_dir[2] * ray_dir[2]).sqrt();
    if d_len <= 1e-12 {
        return Err(FluidsError::out_of_band("ray_dir", "zero ray direction"));
    }
    let dir = [ray_dir[0] / d_len, ray_dir[1] / d_len, ray_dir[2] / d_len];

    let (bmin, bmax) = grid.bounds();
    let Some((t_near, t_far)) = intersect_ray_aabb(ray_origin, dir, bmin, bmax) else {
        return Ok(RayIntegral {
            hit: false,
            any_nonzero_density: false,
            path_length: 0.0,
            transmittance: 1.0,
            radiance: [0.0, 0.0, 0.0],
        });
    };

    let span = t_far - t_near;
    let est_steps = (span / params.step_size).ceil();
    if !est_steps.is_finite() || est_steps > MAX_MARCH_STEPS as f64 {
        return Err(FluidsError::resource_limit(format!(
            "ray-march estimated steps {est_steps} exceeds cap {MAX_MARCH_STEPS}"
        )));
    }

    let mut t = t_near;
    let mut transmittance = 1.0f64;
    let mut radiance = [0.0f64; 3];
    let mut any_nonzero = false;
    let mut steps = 0usize;

    while t < t_far {
        steps += 1;
        if steps > MAX_MARCH_STEPS {
            return Err(FluidsError::resource_limit(format!(
                "ray-march exceeded cap {MAX_MARCH_STEPS}"
            )));
        }
        let dt_step = (t_far - t).min(params.step_size);
        let t_mid = t + 0.5 * dt_step;
        let sample_pos = [
            ray_origin[0] + t_mid * dir[0],
            ray_origin[1] + t_mid * dir[1],
            ray_origin[2] + t_mid * dir[2],
        ];
        let rho = grid.sample_trilinear(grid.density, sample_pos);
        if rho > 0.0 {
            any_nonzero = true;
            let atten = (-params.sigma * rho * dt_step).exp();
            let alpha = 1.0 - atten;
            for c in 0..3 {
                radiance[c] += transmittance * alpha * params.scatter_color[c];
            }
            if let Some(temp_field) = grid.temperature && params.emission_scale > 0.0 {
                let temp = grid.sample_trilinear(temp_field, sample_pos);
                let excess = (temp - params.ambient_temperature).max(0.0);
                if excess > 0.0 {
                    let glow = (excess / 800.0).min(2.0) * params.emission_scale * dt_step;
                    radiance[0] += transmittance * glow;
                    radiance[1] += transmittance * 0.45 * glow;
                    radiance[2] += transmittance * 0.08 * glow;
                }
            }
            transmittance *= atten;
            if transmittance < 1e-6 {
                break;
            }
        }
        t += dt_step;
    }

    Ok(RayIntegral {
        hit: true,
        any_nonzero_density: any_nonzero,
        path_length: t_far - t_near,
        transmittance,
        radiance,
    })
}

pub fn render_volume_ppm(
    grid: &VolumeGrid<'_>,
    camera: &VolumeCamera,
    params: &VolumeRenderParams,
    config: &FluidsConfig,
) -> Result<Vec<u8>, FluidsError> {
    grid.validate(config)?;
    validate_render_params(params)?;
    if camera.width == 0 || camera.height == 0 {
        return Err(FluidsError::out_of_band(
            "camera_dims",
            "camera width and height must be > 0",
        ));
    }
    if !camera.ortho_width.is_finite()
        || camera.ortho_width <= 0.0
        || !camera.ortho_height.is_finite()
        || camera.ortho_height <= 0.0
    {
        return Err(FluidsError::out_of_band(
            "camera_ortho",
            "camera ortho_width and ortho_height must be finite > 0",
        ));
    }
    validate_finite_slice("camera.origin", &camera.origin)?;
    validate_finite_slice("camera.forward", &camera.forward)?;
    validate_finite_slice("camera.right", &camera.right)?;
    validate_finite_slice("camera.up", &camera.up)?;
    validate_finite_slice("params.scatter_color", &params.scatter_color)?;

    let pixel_bytes = camera
        .width
        .checked_mul(camera.height)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| FluidsError::resource_limit("PPM pixel byte count overflow"))?;
    let header = format!("P6\n{} {}\n255\n", camera.width, camera.height);
    let total_bytes = header
        .len()
        .checked_add(pixel_bytes)
        .ok_or_else(|| FluidsError::resource_limit("PPM frame size overflow"))?;
    if total_bytes > config.max_frame_bytes {
        return Err(FluidsError::resource_limit(format!(
            "PPM frame {total_bytes} bytes exceeds max_frame_bytes={}",
            config.max_frame_bytes
        )));
    }

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(header.as_bytes());
    let bg_norm = [
        f64::from(params.background_rgb[0]) / 255.0,
        f64::from(params.background_rgb[1]) / 255.0,
        f64::from(params.background_rgb[2]) / 255.0,
    ];

    for py in 0..camera.height {
        let v = 0.5 - ((py as f64 + 0.5) / (camera.height as f64));
        for px in 0..camera.width {
            let u = ((px as f64 + 0.5) / (camera.width as f64)) - 0.5;
            let ray_origin = [
                camera.origin[0]
                    + u * camera.ortho_width * camera.right[0]
                    + v * camera.ortho_height * camera.up[0],
                camera.origin[1]
                    + u * camera.ortho_width * camera.right[1]
                    + v * camera.ortho_height * camera.up[1],
                camera.origin[2]
                    + u * camera.ortho_width * camera.right[2]
                    + v * camera.ortho_height * camera.up[2],
            ];
            let integral = march_ray(grid, ray_origin, camera.forward, params)?;
            if !integral.hit || !integral.any_nonzero_density {
                out.extend_from_slice(&params.background_rgb);
            } else {
                for c in 0..3 {
                    let final_c = (integral.radiance[c] + integral.transmittance * bg_norm[c])
                        .clamp(0.0, 1.0);
                    out.push((final_c * 255.0).round() as u8);
                }
            }
        }
    }

    Ok(out)
}

pub fn decode_ppm_p6(bytes: &[u8]) -> Result<DecodedPpm, FluidsError> {
    if !bytes.starts_with(b"P6\n") {
        return Err(FluidsError::unsupported_format("PPM must begin with `P6\\n`"));
    }
    let mut pos = 3usize;
    let dims_end = bytes[pos..]
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| FluidsError::incomplete_artifact("PPM missing dimensions line"))?;
    let dims_str = std::str::from_utf8(&bytes[pos..pos + dims_end])
        .map_err(|_| FluidsError::unsupported_format("PPM non-UTF8 dimensions"))?;
    let mut parts = dims_str.split_ascii_whitespace();
    let width: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FluidsError::unsupported_format("PPM invalid width"))?;
    let height: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| FluidsError::unsupported_format("PPM invalid height"))?;
    if parts.next().is_some() || width == 0 || height == 0 {
        return Err(FluidsError::unsupported_format("PPM malformed dimensions"));
    }
    pos += dims_end + 1;

    let maxval_end = bytes[pos..]
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| FluidsError::incomplete_artifact("PPM missing maxval line"))?;
    let maxval_str = std::str::from_utf8(&bytes[pos..pos + maxval_end])
        .map_err(|_| FluidsError::unsupported_format("PPM non-UTF8 maxval"))?;
    if maxval_str.trim() != "255" {
        return Err(FluidsError::unsupported_format("PPM maxval must be 255"));
    }
    pos += maxval_end + 1;

    let expected_pixels = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| FluidsError::resource_limit("PPM pixel count overflow"))?;
    let payload = &bytes[pos..];
    if payload.len() != expected_pixels {
        return Err(FluidsError::incomplete_artifact(format!(
            "PPM payload len {} != expected {expected_pixels}",
            payload.len()
        )));
    }
    Ok(DecodedPpm {
        width,
        height,
        pixels: payload.to_vec(),
    })
}

fn intersect_ray_aabb(
    origin: [f64; 3],
    dir: [f64; 3],
    bmin: [f64; 3],
    bmax: [f64; 3],
) -> Option<(f64, f64)> {
    let mut t_min = 0.0f64;
    let mut t_max = f64::INFINITY;
    for axis in 0..3 {
        if dir[axis].abs() < 1e-15 {
            if origin[axis] < bmin[axis] || origin[axis] > bmax[axis] {
                return None;
            }
        } else {
            let inv_d = 1.0 / dir[axis];
            let mut t1 = (bmin[axis] - origin[axis]) * inv_d;
            let mut t2 = (bmax[axis] - origin[axis]) * inv_d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_max <= t_min {
                return None;
            }
        }
    }
    if t_max > t_min {
        Some((t_min, t_max))
    } else {
        None
    }
}
