//! Shared OCIO 2.6.0 ACES 2.0 + Khronos PBR Neutral display transforms,
//! GPU 3D LUT baking, `mediaio` OpenEXR/PNG export, and cross-backend PSNR/RSS helpers.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use color::ocio::WorkingSpace;
use color::ocio_lut::{LutDomain, SharedAcesDisplayContext};
use gpu::compute_rt::{GpuLut3D, RtLutDomain, compute_rmse_hdr, compute_rmse_rgba8};
use mediaio::exr::{ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples, encode_exr};
use mediaio::image::{ColorTag, Image, SampleFormat, mse_and_psnr_u8};
use mediaio::png::encode_png;

use crate::math::Vec3;
use crate::studio::{ToneMapOp, apply_tonemap};

/// Selectable display color pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorPipeline {
    OcioAces2,
    Khronos,
}

impl ColorPipeline {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OcioAces2 => "ocio-aces2",
            Self::Khronos => "khronos",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ocio-aces2" | "aces2" | "ocio" => Ok(Self::OcioAces2),
            "khronos" | "khronos-pbr-neutral" => Ok(Self::Khronos),
            other => Err(format!(
                "unknown --color-pipeline `{other}` (expected ocio-aces2 or khronos)"
            )),
        }
    }
}

const ACES2_LUT65_MAGIC: &[u8; 16] = b"BSWACES2LUT65V01";
static ACES2_LUT65_CACHE: OnceLock<GpuLut3D> = OnceLock::new();

fn build_ocio_aces2_lut(lut_size: u32) -> Result<(Option<SharedAcesDisplayContext>, GpuLut3D), String> {
    let shared = SharedAcesDisplayContext::new_srgb(
        WorkingSpace::LinearSrgb,
        lut_size,
        LutDomain::aces_hdr_default(),
    )
    .map_err(|e| format!("failed to initialize OCIO ACES 2.0 display context: {e}"))?;

    let domain = match shared.baked_lut.domain {
        LutDomain::Linear { min, max } => RtLutDomain::Linear { min, max },
        LutDomain::Log2Shaper {
            epsilon,
            max_linear,
        } => RtLutDomain::Log2Shaper {
            epsilon,
            max_linear,
        },
    };
    let gpu_lut = GpuLut3D::new(
        shared.baked_lut.size,
        domain,
        true,
        shared.baked_lut.entries_rgba_f32().to_vec(),
    )
    .map_err(|e| format!("failed to build GpuLut3D from BakedLut3D: {e}"))?;
    Ok((Some(shared), gpu_lut))
}

fn try_load_cached_aces2_lut65() -> Option<GpuLut3D> {
    let path = std::env::temp_dir().join("broadsword_aces2_lut65_log2_v1.bin");
    let bytes = fs::read(path).ok()?;
    let count = 65_usize * 65 * 65;
    let expected = ACES2_LUT65_MAGIC.len() + count * 16;
    if bytes.len() != expected || &bytes[..16] != ACES2_LUT65_MAGIC {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for px in bytes[16..].as_chunks::<16>().0 {
        let r = f32::from_le_bytes([px[0], px[1], px[2], px[3]]);
        let g = f32::from_le_bytes([px[4], px[5], px[6], px[7]]);
        let b = f32::from_le_bytes([px[8], px[9], px[10], px[11]]);
        let a = f32::from_le_bytes([px[12], px[13], px[14], px[15]]);
        if !r.is_finite() || !g.is_finite() || !b.is_finite() || !a.is_finite() {
            return None;
        }
        entries.push([r, g, b, a]);
    }
    let domain = match LutDomain::aces_hdr_default() {
        LutDomain::Linear { min, max } => RtLutDomain::Linear { min, max },
        LutDomain::Log2Shaper {
            epsilon,
            max_linear,
        } => RtLutDomain::Log2Shaper {
            epsilon,
            max_linear,
        },
    };
    GpuLut3D::new(65, domain, true, entries).ok()
}

fn try_store_cached_aces2_lut65(lut: &GpuLut3D) {
    let count = 65_usize * 65 * 65;
    if lut.size != 65 || lut.entries.len() != count {
        return;
    }
    let dir = std::env::temp_dir();
    let final_path = dir.join("broadsword_aces2_lut65_log2_v1.bin");
    let tmp_path = dir.join(format!(
        "broadsword_aces2_lut65_log2_v1.tmp.{}",
        std::process::id()
    ));
    let mut bytes = Vec::with_capacity(16 + count * 16);
    bytes.extend_from_slice(ACES2_LUT65_MAGIC);
    for px in &lut.entries {
        for &c in px {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    if fs::write(&tmp_path, &bytes).is_ok() {
        let _ = fs::rename(&tmp_path, &final_path);
        let _ = fs::remove_file(&tmp_path);
    }
}

/// Applies `GpuLut3D` trilinear display transform in parallel across `hdr_rgba32f` and quantizes to `RGBA8`.
pub fn encode_lut3d_rgba8_parallel(
    lut: &GpuLut3D,
    width: u32,
    height: u32,
    hdr_rgba32f: &[[f32; 4]],
    exposure_scale: f32,
) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "display encode dimensions overflow".to_string())?;
    if hdr_rgba32f.len() != expected {
        return Err(format!(
            "HDR buffer length {} != expected {expected} ({width}x{height})",
            hdr_rgba32f.len()
        ));
    }
    let mut out = vec![0_u8; expected * 4];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min((height as usize).max(1));
    let rows_per_chunk = (height as usize).div_ceil(threads).max(1);
    let is_srgb = lut.is_display_srgb;

    std::thread::scope(|scope| {
        let mut src = hdr_rgba32f;
        let mut dst = out.as_mut_slice();
        while !src.is_empty() {
            let take_px = (rows_per_chunk * (width as usize)).min(src.len());
            let (s_chunk, s_rest) = src.split_at(take_px);
            let (d_chunk, d_rest) = dst.split_at_mut(take_px * 4);
            src = s_rest;
            dst = d_rest;
            scope.spawn(move || {
                for (px, out_px) in s_chunk.iter().zip(d_chunk.as_chunks_mut::<4>().0.iter_mut()) {
                    let lin = [
                        (px[0] * exposure_scale).max(0.0),
                        (px[1] * exposure_scale).max(0.0),
                        (px[2] * exposure_scale).max(0.0),
                    ];
                    let mapped = lut.sample_trilinear(lin);
                    if is_srgb {
                        out_px[0] = (mapped[0].clamp(0.0, 1.0) * 255.0).round() as u8;
                        out_px[1] = (mapped[1].clamp(0.0, 1.0) * 255.0).round() as u8;
                        out_px[2] = (mapped[2].clamp(0.0, 1.0) * 255.0).round() as u8;
                    } else {
                        out_px[0] = color::linear::linear_to_srgb_u8(mapped[0]);
                        out_px[1] = color::linear::linear_to_srgb_u8(mapped[1]);
                        out_px[2] = color::linear::linear_to_srgb_u8(mapped[2]);
                    }
                    out_px[3] = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            });
        }
    });
    Ok(out)
}

/// Shared OCIO 2.6.0 ACES 2.0 CPU processor + baked `65^3` Log2Shaper GPU 3D LUT context.
pub struct Aces2ColorContext {
    pub shared: Option<SharedAcesDisplayContext>,
    pub gpu_lut: GpuLut3D,
}

impl Aces2ColorContext {
    /// Initializes OCIO 2.6.0 (`Linear Rec.709 (sRGB)` -> `ACES 2.0 - SDR 100 nits (Rec.709)`)
    /// and bakes (or loads cached) `65^3` Log2Shaper 3D LUT for GPU compute path tracing.
    pub fn new(lut_size: u32) -> Result<Self, String> {
        if lut_size == 65 {
            if let Some(cached) = ACES2_LUT65_CACHE.get() {
                return Ok(Self {
                    shared: None,
                    gpu_lut: cached.clone(),
                });
            }
            if let Some(disk_lut) = try_load_cached_aces2_lut65() {
                let _ = ACES2_LUT65_CACHE.set(disk_lut.clone());
                return Ok(Self {
                    shared: None,
                    gpu_lut: disk_lut,
                });
            }
            let (shared, gpu_lut) = build_ocio_aces2_lut(65)?;
            try_store_cached_aces2_lut65(&gpu_lut);
            let _ = ACES2_LUT65_CACHE.set(gpu_lut.clone());
            return Ok(Self { shared, gpu_lut });
        }
        let (shared, gpu_lut) = build_ocio_aces2_lut(lut_size)?;
        Ok(Self { shared, gpu_lut })
    }

    /// Applies OCIO 2.6.0 ACES 2.0 `65^3` trilinear LUT transform in parallel across `hdr_rgba32f`
    /// and quantizes to `RGBA8` (~3-4ms at 1280x720, matching GPU LUT3D display tone-mapping).
    pub fn transform_hdr_to_rgba8_parallel(
        &self,
        width: u32,
        height: u32,
        hdr_rgba32f: &[[f32; 4]],
        exposure_scale: f32,
    ) -> Result<Vec<u8>, String> {
        encode_lut3d_rgba8_parallel(&self.gpu_lut, width, height, hdr_rgba32f, exposure_scale)
    }
}

/// Bakes a deterministic `size^3` Log2Shaper GPU 3D LUT for `KhronosPbrNeutral` display output.
pub fn bake_khronos_gpu_lut3d(size: u32) -> Result<GpuLut3D, String> {
    let domain = LutDomain::aces_hdr_default();
    let rt_domain = RtLutDomain::Log2Shaper {
        epsilon: 1.0 / 256.0,
        max_linear: 16.0,
    };
    let s = size as usize;
    let inv = 1.0_f32 / ((size.saturating_sub(1)).max(1) as f32);
    let mut entries = Vec::with_capacity(s * s * s);
    for b in 0..s {
        let lb = f64::from(domain.to_linear_channel((b as f32) * inv)[2]);
        for g in 0..s {
            let lg = f64::from(domain.to_linear_channel((g as f32) * inv)[1]);
            for r in 0..s {
                let lr = f64::from(domain.to_linear_channel((r as f32) * inv)[0]);
                let toned = apply_tonemap(Vec3::new(lr, lg, lb), 1.0, ToneMapOp::KhronosPbrNeutral);
                entries.push([
                    color::linear::linear_to_srgb_f64(toned.x.clamp(0.0, 1.0)) as f32,
                    color::linear::linear_to_srgb_f64(toned.y.clamp(0.0, 1.0)) as f32,
                    color::linear::linear_to_srgb_f64(toned.z.clamp(0.0, 1.0)) as f32,
                    1.0,
                ]);
            }
        }
    }
    GpuLut3D::new(size, rt_domain, true, entries)
        .map_err(|e| format!("failed to build Khronos GpuLut3D: {e}"))
}

/// Applies `KhronosPbrNeutral` + IEC sRGB OETF to `hdr_rgba32f` on CPU in parallel, returning `RGBA8`.
#[must_use]
pub fn apply_khronos_hdr_to_rgba8_parallel(
    width: u32,
    height: u32,
    hdr_rgba32f: &[[f32; 4]],
    exposure_scale: f32,
) -> Vec<u8> {
    let expected = (width as usize) * (height as usize);
    let mut out = vec![0_u8; expected * 4];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min((height as usize).max(1));
    let rows_per_chunk = (height as usize).div_ceil(threads).max(1);
    let exp = f64::from(exposure_scale);

    std::thread::scope(|scope| {
        let mut src = hdr_rgba32f;
        let mut dst = out.as_mut_slice();
        while !src.is_empty() {
            let take_px = (rows_per_chunk * (width as usize)).min(src.len());
            let (s_chunk, s_rest) = src.split_at(take_px);
            let (d_chunk, d_rest) = dst.split_at_mut(take_px * 4);
            src = s_rest;
            dst = d_rest;
            scope.spawn(move || {
                for (px, out_px) in s_chunk.iter().zip(d_chunk.as_chunks_mut::<4>().0.iter_mut()) {
                    let toned = apply_tonemap(
                        Vec3::new(f64::from(px[0]), f64::from(px[1]), f64::from(px[2])),
                        exp,
                        ToneMapOp::KhronosPbrNeutral,
                    );
                    out_px[0] = color::linear::linear_to_srgb_u8(toned.x as f32);
                    out_px[1] = color::linear::linear_to_srgb_u8(toned.y as f32);
                    out_px[2] = color::linear::linear_to_srgb_u8(toned.z as f32);
                    out_px[3] = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            });
        }
    });
    out
}

/// Writes an `RGBA32F` linear HDR framebuffer to a lossless `ZIP16` OpenEXR file via `mediaio::exr`.
pub fn write_hdr_exr(
    path: &Path,
    width: u32,
    height: u32,
    rgba32f: &[[f32; 4]],
) -> Result<(), String> {
    let expected = (width as usize) * (height as usize);
    if rgba32f.len() != expected || width == 0 || height == 0 {
        return Err(format!(
            "EXR buffer size {} != {}x{} ({expected})",
            rgba32f.len(),
            width,
            height
        ));
    }
    let mut r_bits = Vec::with_capacity(expected);
    let mut g_bits = Vec::with_capacity(expected);
    let mut b_bits = Vec::with_capacity(expected);
    let mut a_bits = Vec::with_capacity(expected);
    for px in rgba32f {
        r_bits.push(px[0].to_bits());
        g_bits.push(px[1].to_bits());
        b_bits.push(px[2].to_bits());
        a_bits.push(px[3].to_bits());
    }

    let exr = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height,
            compression: ExrCompression::Zip16,
            layout: ExrLayout::Scanlines,
            channels: vec![
                ExrChannel {
                    name: "R".into(),
                    samples: ExrSamples::F32Bits(r_bits),
                },
                ExrChannel {
                    name: "G".into(),
                    samples: ExrSamples::F32Bits(g_bits),
                },
                ExrChannel {
                    name: "B".into(),
                    samples: ExrSamples::F32Bits(b_bits),
                },
                ExrChannel {
                    name: "A".into(),
                    samples: ExrSamples::F32Bits(a_bits),
                },
            ],
        }],
    };
    let bytes = encode_exr(&exr).map_err(|e| format!("EXR encode failed: {e}"))?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;
    }
    fs::write(path, bytes).map_err(|e| format!("write EXR {}: {e}", path.display()))
}

/// Writes an `RGBA8` or `RGB8` sRGB framebuffer to PNG via `mediaio::png`.
pub fn write_srgb_png(
    path: &Path,
    width: u32,
    height: u32,
    channels: u8,
    bytes: &[u8],
) -> Result<(), String> {
    let img = Image::new(
        width,
        height,
        channels,
        SampleFormat::U8,
        ColorTag::Srgb,
        bytes.to_vec(),
    )
    .map_err(|e| format!("PNG image validation failed: {e}"))?;
    let png_bytes = encode_png(&img).map_err(|e| format!("PNG encode failed: {e}"))?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;
    }
    fs::write(path, png_bytes).map_err(|e| format!("write PNG {}: {e}", path.display()))
}

/// Computes `(mean_rgb_psnr_db, rgba8_rmse)` between two `RGBA8` display buffers via `mediaio::image` + `gpu::compute_rt`.
pub fn compare_display_rgba8(
    width: u32,
    height: u32,
    a_rgba8: &[u8],
    b_rgba8: &[u8],
) -> Result<(f64, f64), String> {
    let (_mse, psnr_planes) = mse_and_psnr_u8(width, height, 4, a_rgba8, b_rgba8)
        .map_err(|e| format!("PSNR comparison failed: {e}"))?;
    let mean_rgb_psnr = (psnr_planes[0] + psnr_planes[1] + psnr_planes[2]) / 3.0;
    let (rmse_rgba8, _worst) = compute_rmse_rgba8(a_rgba8, b_rgba8);
    Ok((mean_rgb_psnr, rmse_rgba8))
}

/// Computes `(hdr_rmse, hdr_max_abs)` between two linear `RGBA32F` buffers via `gpu::compute_rt`.
#[must_use]
pub fn compare_hdr_rgba32f(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f64, f64) {
    compute_rmse_hdr(a, b)
}

/// Returns current process peak resident set size in MiB.
#[must_use]
pub fn peak_rss_mib() -> f64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
        }
        #[link(name = "psapi")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut pmc = ProcessMemoryCounters {
            cb: core::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and `pmc` is initialized with `cb`.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
        if ok != 0 {
            return (pmc.peak_working_set_size as f64) / (1024.0 * 1024.0);
        }
        0.0
    }
    #[cfg(not(windows))]
    {
        if let Ok(status) = fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    let kb_str = rest.trim().trim_end_matches("kB").trim();
                    if let Ok(kb) = kb_str.parse::<f64>() {
                        return kb / 1024.0;
                    }
                }
            }
        }
        0.0
    }
}
