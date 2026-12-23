//! Captured OpenEXR equirectangular environment loading for the live path tracer.
//!
//! Decodes linear HDR `.exr` files via `mediaio::exr` within explicit size and dimension
//! limits, validates radiance channels, and builds a [`GpuHdriEnvMap`] with 2D-CDF
//! importance sampling tables. Bad, truncated, non-EXR, non-finite, or oversized files
//! fail with a clear error message and never panic.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use gpu::rt_types::GpuHdriEnvMap;
use mediaio::exr::{ExrChannel, ExrError, ExrLayer, ExrSamples, decode_exr};
use mediaio::limits::DecodeLimits;

const EXR_MAGIC: &[u8; 4] = &[0x76, 0x2F, 0x31, 0x01];

/// Maximum equirectangular environment width accepted by default (standard 4K 2:1 panorama).
pub const MAX_ENV_WIDTH: u32 = 4096;
/// Maximum equirectangular environment height accepted by default (standard 4K 2:1 panorama).
pub const MAX_ENV_HEIGHT: u32 = 2048;
/// Maximum total pixels accepted by default (`4096 x 2048`, ~160 MiB with 2D CDFs;
/// GPU upload additionally checks the active adapter's storage buffer budget).
pub const MAX_ENV_PIXELS: u64 = (MAX_ENV_WIDTH as u64) * (MAX_ENV_HEIGHT as u64);
/// Maximum encoded `.exr` file size and decoded channel buffer size accepted by default
/// (128 MiB, covering up to a `4096 x 2048` f32 RGBA panorama).
pub const MAX_ENV_FILE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum finite linear radiance kept per channel (matches IEEE-754 half max).
pub const MAX_ENV_RADIANCE: f32 = 65_504.0;

/// Default decode safety limits for captured EXR environments.
#[must_use]
pub const fn default_env_limits() -> DecodeLimits {
    DecodeLimits {
        max_width: MAX_ENV_WIDTH,
        max_height: MAX_ENV_HEIGHT,
        max_pixels: MAX_ENV_PIXELS,
        max_bytes: MAX_ENV_FILE_BYTES,
        max_frames: 1,
        max_channels: 16,
        max_sample_rate: 1,
    }
}

/// Decoded equirectangular HDR environment ready for [`super::LiveViewportEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedEnvironment {
    pub label: String,
    pub source_path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub max_luminance: f32,
    pub mean_luminance: f32,
    pub hdri: GpuHdriEnvMap,
}

impl CapturedEnvironment {
    /// Decodes an OpenEXR environment from in-memory bytes using [`default_env_limits`].
    pub fn from_exr_bytes(label: impl Into<String>, bytes: &[u8]) -> Result<Self, String> {
        Self::from_exr_bytes_with_limits(label, bytes, &default_env_limits())
    }

    /// Decodes an OpenEXR environment from in-memory bytes using explicit `limits`.
    pub fn from_exr_bytes_with_limits(
        label: impl Into<String>,
        bytes: &[u8],
        limits: &DecodeLimits,
    ) -> Result<Self, String> {
        if bytes.is_empty() {
            return Err("Invalid EXR environment: input is empty".into());
        }
        if bytes.len() > limits.max_bytes {
            return Err(format!(
                "EXR environment exceeds size limit: {} bytes (limit {} bytes)",
                bytes.len(),
                limits.max_bytes
            ));
        }
        if !bytes.starts_with(EXR_MAGIC) {
            return Err("Invalid EXR environment: missing OpenEXR magic header".into());
        }

        let exr = decode_exr(bytes, limits).map_err(map_exr_error)?;
        let layer = select_radiance_layer(&exr.layers).ok_or_else(|| {
            "Invalid EXR environment: no layer with RGB or Y radiance channels found".to_string()
        })?;

        let dw = exr.display_window;
        check_env_dimensions(dw.width, dw.height, limits)?;
        check_env_dimensions(layer.width, layer.height, limits)?;

        let layer_expected = (layer.width as usize)
            .checked_mul(layer.height as usize)
            .ok_or_else(|| "EXR environment dimensions overflow pixel count".to_string())?;
        let out_expected = (dw.width as usize)
            .checked_mul(dw.height as usize)
            .ok_or_else(|| "EXR environment display window overflows pixel count".to_string())?;

        let channels = resolve_radiance_channels(layer)?;
        validate_channel_lengths(&channels, layer_expected)?;

        let data_x0 = i64::from(layer.data_position.0);
        let data_y0 = i64::from(layer.data_position.1);
        let data_x1 = data_x0 + i64::from(layer.width);
        let data_y1 = data_y0 + i64::from(layer.height);
        let disp_x0 = i64::from(dw.min_x);
        let disp_y0 = i64::from(dw.min_y);
        let disp_x1 = disp_x0 + i64::from(dw.width);
        let disp_y1 = disp_y0 + i64::from(dw.height);

        if data_x1 <= disp_x0 || data_x0 >= disp_x1 || data_y1 <= disp_y0 || data_y0 >= disp_y1 {
            return Err(
                "Invalid EXR environment: data window does not intersect display window".into(),
            );
        }

        // Place decoded data-window samples at their true display-window coordinates so
        // cropped or overscan EXRs keep accurate spherical directions (black outside data).
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; out_expected];
        let mut max_lum = 0.0_f32;
        let mut lum_sum = 0.0_f64;

        let layer_w = layer.width as usize;
        let disp_w = dw.width as usize;
        for ly in 0..layer.height {
            let out_y = data_y0 + i64::from(ly) - disp_y0;
            let y_in = out_y >= 0 && out_y < i64::from(dw.height);
            for lx in 0..layer.width {
                let src_idx = (ly as usize) * layer_w + (lx as usize);
                let rgb = match channels {
                    RadianceChannels::Rgb { r, g, b } => [
                        decode_radiance_sample(r, src_idx, "R")?,
                        decode_radiance_sample(g, src_idx, "G")?,
                        decode_radiance_sample(b, src_idx, "B")?,
                    ],
                    RadianceChannels::Luma(y) => {
                        let v = decode_radiance_sample(y, src_idx, "Y")?;
                        [v, v, v]
                    }
                };
                let out_x = data_x0 + i64::from(lx) - disp_x0;
                if y_in && out_x >= 0 && out_x < i64::from(dw.width) {
                    let lum = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                    max_lum = max_lum.max(lum);
                    lum_sum += f64::from(lum);
                    let dst_idx = (out_y as usize) * disp_w + (out_x as usize);
                    pixels[dst_idx] = [rgb[0], rgb[1], rgb[2], 1.0];
                }
            }
        }

        let width = dw.width;
        let height = dw.height;
        let mean_luminance = if out_expected > 0 {
            (lum_sum / out_expected as f64) as f32
        } else {
            0.0
        };

        let hdri = GpuHdriEnvMap::new(width, height, pixels)
            .map_err(|e| format!("Failed to build HDRI importance-sampling table: {e}"))?;

        Ok(Self {
            label: label.into(),
            source_path: None,
            width,
            height,
            max_luminance: max_lum,
            mean_luminance,
            hdri,
        })
    }

    /// Reads and decodes an OpenEXR environment file using [`default_env_limits`].
    pub fn from_exr_file(path: &Path) -> Result<Self, String> {
        Self::from_exr_file_with_limits(path, &default_env_limits())
    }

    /// Reads and decodes an OpenEXR environment file using explicit `limits`.
    ///
    /// Rejects non-regular files (including named pipes/FIFOs) before opening, re-verifies
    /// the opened descriptor, and caps reads at `limits.max_bytes + 1` bytes so growing
    /// files cannot exhaust memory.
    pub fn from_exr_file_with_limits(path: &Path, limits: &DecodeLimits) -> Result<Self, String> {
        let pre_meta = std::fs::metadata(path)
            .map_err(|e| format!("Cannot open EXR environment '{}': {e}", path.display()))?;
        if !pre_meta.is_file() {
            return Err(format!(
                "EXR environment '{}' is not a regular file",
                path.display()
            ));
        }
        let max_bytes_u64 = u64::try_from(limits.max_bytes).unwrap_or(u64::MAX);
        if pre_meta.len() > max_bytes_u64 {
            return Err(format!(
                "EXR environment '{}' exceeds size limit: {} bytes (limit {} bytes)",
                path.display(),
                pre_meta.len(),
                limits.max_bytes
            ));
        }

        let file = open_exr_file_nonblocking(path)
            .map_err(|e| format!("Cannot open EXR environment '{}': {e}", path.display()))?;
        let meta = file.metadata().map_err(|e| {
            format!(
                "Cannot read EXR environment metadata '{}': {e}",
                path.display()
            )
        })?;
        if !meta.is_file() {
            return Err(format!(
                "EXR environment '{}' is not a regular file",
                path.display()
            ));
        }
        if meta.len() > max_bytes_u64 {
            return Err(format!(
                "EXR environment '{}' exceeds size limit: {} bytes (limit {} bytes)",
                path.display(),
                meta.len(),
                limits.max_bytes
            ));
        }

        let mut buf = Vec::new();
        let cap = max_bytes_u64.saturating_add(1);
        file.take(cap)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Cannot read EXR environment '{}': {e}", path.display()))?;
        if buf.len() > limits.max_bytes {
            return Err(format!(
                "EXR environment '{}' grew past size limit ({} bytes)",
                path.display(),
                limits.max_bytes
            ));
        }

        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("captured.exr")
            .to_string();
        let mut env = Self::from_exr_bytes_with_limits(label, &buf, limits)?;
        env.source_path = Some(path.to_path_buf());
        Ok(env)
    }

    /// Byte contribution of this environment (pixels, metadata, and 2D CDFs) to the
    /// path tracer's packed `rt-atlas-and-tables` storage buffer.
    #[must_use]
    pub fn estimated_gpu_bytes(&self) -> u64 {
        let pixels = self.hdri.pixels.len() as u64;
        let marginal = (self.hdri.marginal_cdf.len() as u64).div_ceil(4);
        let conditional = (self.hdri.conditional_cdf.len() as u64).div_ceil(4);
        let meta = 6_u64;
        (pixels + marginal + conditional + meta).saturating_mul(16)
    }
}

fn open_exr_file_nonblocking(path: &Path) -> std::io::Result<File> {
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NONBLOCK: i32 = 0o4000;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
    }
    #[cfg(not(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    )))]
    {
        File::open(path)
    }
}

enum RadianceChannels<'a> {
    Rgb {
        r: &'a ExrChannel,
        g: &'a ExrChannel,
        b: &'a ExrChannel,
    },
    Luma(&'a ExrChannel),
}

fn map_exr_error(err: ExrError) -> String {
    match err {
        ExrError::LimitsExceeded(msg) => format!("EXR environment exceeds size limits: {msg}"),
        ExrError::Decode(msg) => format!("Invalid EXR environment: {msg}"),
        ExrError::UnsupportedLossyCompression(c) => {
            format!("Unsupported EXR environment compression: {c:?}")
        }
        other => format!("EXR environment error: {other}"),
    }
}

fn check_env_dimensions(width: u32, height: u32, limits: &DecodeLimits) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!(
            "Invalid EXR environment dimensions: {width}x{height}"
        ));
    }
    if width > limits.max_width || height > limits.max_height {
        return Err(format!(
            "EXR environment dimensions {width}x{height} exceed limit {}x{}",
            limits.max_width, limits.max_height
        ));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "EXR environment dimensions overflow pixel count".to_string())?;
    if pixels > limits.max_pixels {
        return Err(format!(
            "EXR environment pixel count {pixels} exceeds limit {}",
            limits.max_pixels
        ));
    }
    Ok(())
}

fn find_channel<'a>(layer: &'a ExrLayer, exact: &str) -> Option<&'a ExrChannel> {
    layer
        .channels
        .iter()
        .find(|c| c.name == exact)
        .or_else(|| {
            layer
                .channels
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(exact))
        })
        .or_else(|| {
            let suffix = format!(".{exact}");
            let suffix_bytes = suffix.as_bytes();
            layer.channels.iter().find(|c| {
                let bytes = c.name.as_bytes();
                bytes.len() > suffix_bytes.len()
                    && bytes[bytes.len() - suffix_bytes.len()..].eq_ignore_ascii_case(suffix_bytes)
            })
        })
}

fn layer_has_radiance(layer: &ExrLayer) -> bool {
    let has_rgb = find_channel(layer, "R").is_some()
        && find_channel(layer, "G").is_some()
        && find_channel(layer, "B").is_some();
    has_rgb || find_channel(layer, "Y").is_some()
}

fn select_radiance_layer(layers: &[ExrLayer]) -> Option<&ExrLayer> {
    layers
        .iter()
        .find(|l| l.name.is_none() && layer_has_radiance(l))
        .or_else(|| layers.iter().find(|l| layer_has_radiance(l)))
}

fn resolve_radiance_channels(layer: &ExrLayer) -> Result<RadianceChannels<'_>, String> {
    if let (Some(r), Some(g), Some(b)) = (
        find_channel(layer, "R"),
        find_channel(layer, "G"),
        find_channel(layer, "B"),
    ) {
        return Ok(RadianceChannels::Rgb { r, g, b });
    }
    if let Some(y) = find_channel(layer, "Y") {
        return Ok(RadianceChannels::Luma(y));
    }
    Err("Invalid EXR environment: expected R/G/B or Y radiance channels".into())
}

fn sample_len(ch: &ExrChannel) -> usize {
    match &ch.samples {
        ExrSamples::F16Bits(v) => v.len(),
        ExrSamples::F32Bits(v) => v.len(),
        ExrSamples::U32(v) => v.len(),
    }
}

fn validate_channel_lengths(
    channels: &RadianceChannels<'_>,
    expected: usize,
) -> Result<(), String> {
    let check = |ch: &ExrChannel| {
        let len = sample_len(ch);
        if len != expected {
            Err(format!(
                "Invalid EXR environment: channel '{}' has {len} samples, expected {expected}",
                ch.name
            ))
        } else {
            Ok(())
        }
    };
    match channels {
        RadianceChannels::Rgb { r, g, b } => {
            check(r)?;
            check(g)?;
            check(b)?;
            Ok(())
        }
        RadianceChannels::Luma(y) => check(y),
    }
}

fn decode_radiance_sample(ch: &ExrChannel, idx: usize, label: &str) -> Result<f32, String> {
    let raw = match &ch.samples {
        ExrSamples::F16Bits(v) => f16_bits_to_f32(v[idx]),
        ExrSamples::F32Bits(v) => f32::from_bits(v[idx]),
        ExrSamples::U32(v) => (f64::from(v[idx]) / f64::from(u32::MAX)) as f32,
    };
    if !raw.is_finite() {
        return Err(format!(
            "Invalid EXR environment: channel '{label}' contains non-finite radiance at pixel {idx}"
        ));
    }
    Ok(raw.clamp(0.0, MAX_ENV_RADIANCE))
}

#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e = -14_i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            let f32_exp = ((e + 127) as u32) << 23;
            sign | f32_exp | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        let f32_exp = (exp + 112) << 23;
        sign | f32_exp | (frac << 13)
    };
    f32::from_bits(f32_bits)
}
