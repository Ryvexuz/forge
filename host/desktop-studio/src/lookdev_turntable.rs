//! Deterministic multi-angle lookdev turntable and contact-sheet render pipeline.
//!
//! Bridges `desktop_studio::dcc_lookdev`, `studio_render`, and `path_tracer::studio` into
//! in-memory RGBA8 frames, `mediaio` PNG streams, a stitched grid contact sheet, luminance and
//! non-blank telemetry, and versioned `asset_db::AssetDb` publication.

use std::collections::{BTreeMap, BTreeSet};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use desktop_studio::dcc_lookdev::{
    LookdevLightingPreset, LookdevMaterial, LookdevMeshInput, LookdevTurnaroundConfig,
    build_lookdev_bundle,
};
use foundation::json::{JsonValue, to_json_canonical};
use mediaio::export_rgba_png_bytes;
use path_tracer::math::Vec3;
use path_tracer::studio::{TileRenderParams, ToneMapOp, render_tile_mt, tonemap_to_srgb_u8};
use studio_render::{SharedBundleAssets, build_panel_scene};

/// Minimum allowed per-frame width/height in pixels.
pub const MIN_FRAME_DIMENSION: u32 = 16;
/// Maximum allowed per-frame width/height in pixels.
pub const MAX_FRAME_DIMENSION: u32 = 512;
/// Minimum allowed turntable angle count.
pub const MIN_ANGLES: usize = 2;
/// Maximum allowed turntable angle count.
pub const MAX_ANGLES: usize = 16;
/// Minimum allowed path-tracer samples per pixel.
pub const MIN_SPP: u32 = 1;
/// Maximum allowed path-tracer samples per pixel.
pub const MAX_SPP: u32 = 64;
/// Maximum allowed linear exposure multiplier.
pub const MAX_EXPOSURE: f32 = 64.0;
/// Maximum allowed asset name length in bytes.
pub const MAX_ASSET_NAME_LEN: usize = 128;
/// Canonical manifest schema identifier published to `AssetDb`.
pub const MANIFEST_SCHEMA: &str = "lookdev_turntable.v1";

const DETERMINISTIC_BASE_SEED: u64 = 0x5455_524E_5442_4C01;
const ANGLE_SEED_STRIDE: u64 = 0x9E37_79B9_7F4A_7C15;
const UNUSED_CELL_RGBA: [u8; 4] = [24, 24, 28, 255];

/// Configuration for a deterministic multi-angle lookdev turntable render.
#[derive(Debug, Clone, PartialEq)]
pub struct TurntableConfig {
    pub asset_name: String,
    pub frame_width: u32,
    pub frame_height: u32,
    pub angles: usize,
    pub samples_per_pixel: u32,
    pub exposure: f32,
    pub base_color: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
}

impl Default for TurntableConfig {
    fn default() -> Self {
        Self {
            asset_name: "lookdev_asset".to_owned(),
            frame_width: 64,
            frame_height: 64,
            angles: 4,
            samples_per_pixel: 2,
            exposure: 1.0,
            base_color: [0.62, 0.42, 0.30],
            roughness: 0.42,
            metallic: 0.10,
        }
    }
}

impl TurntableConfig {
    /// Fail-closed validation of dimensions, angle count, sample count, exposure, and PBR params.
    pub fn validate(&self) -> Result<(), String> {
        validate_asset_name(&self.asset_name)?;
        if !(MIN_FRAME_DIMENSION..=MAX_FRAME_DIMENSION).contains(&self.frame_width) {
            return Err(format!(
                "frame_width {} out of bounds ({MIN_FRAME_DIMENSION}..={MAX_FRAME_DIMENSION})",
                self.frame_width
            ));
        }
        if !(MIN_FRAME_DIMENSION..=MAX_FRAME_DIMENSION).contains(&self.frame_height) {
            return Err(format!(
                "frame_height {} out of bounds ({MIN_FRAME_DIMENSION}..={MAX_FRAME_DIMENSION})",
                self.frame_height
            ));
        }
        if !(MIN_ANGLES..=MAX_ANGLES).contains(&self.angles) {
            return Err(format!(
                "angles {} out of bounds ({MIN_ANGLES}..={MAX_ANGLES})",
                self.angles
            ));
        }
        if !(MIN_SPP..=MAX_SPP).contains(&self.samples_per_pixel) {
            return Err(format!(
                "samples_per_pixel {} out of bounds ({MIN_SPP}..={MAX_SPP})",
                self.samples_per_pixel
            ));
        }
        if !self.exposure.is_finite() || self.exposure <= 0.0 || self.exposure > MAX_EXPOSURE {
            return Err(format!(
                "exposure {} must be finite and in (0.0, {MAX_EXPOSURE}]",
                self.exposure
            ));
        }
        for (idx, &ch) in self.base_color.iter().enumerate() {
            if !ch.is_finite() || !(0.0..=1.0).contains(&ch) {
                return Err(format!(
                    "base_color[{idx}] ({ch}) must be finite and in [0.0, 1.0]"
                ));
            }
        }
        if !self.roughness.is_finite() || !(0.0..=1.0).contains(&self.roughness) {
            return Err(format!(
                "roughness {} must be finite and in [0.0, 1.0]",
                self.roughness
            ));
        }
        if !self.metallic.is_finite() || !(0.0..=1.0).contains(&self.metallic) {
            return Err(format!(
                "metallic {} must be finite and in [0.0, 1.0]",
                self.metallic
            ));
        }
        Ok(())
    }
}

/// Per-frame luminance, variance, and non-blank verification telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct TurntableFrameTelemetry {
    pub mean_luminance: f64,
    pub luminance_std_dev: f64,
    pub luminance_variance: f64,
    pub min_luminance: f64,
    pub max_luminance: f64,
    pub non_zero_pixels: usize,
    pub foreground_pixels: usize,
    pub foreground_fraction: f64,
    pub distinct_color_buckets: usize,
    pub is_non_blank: bool,
}

/// One rendered turntable camera viewpoint, its PNG stream, content hashes, and telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct TurntableFrame {
    pub index: usize,
    pub azimuth_deg: f64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub png_bytes: Vec<u8>,
    pub pixel_sha256: String,
    pub png_sha256: String,
    pub telemetry: TurntableFrameTelemetry,
}

/// Complete output of [`render_lookdev_turntable`], including per-angle frames, stitched
/// contact sheet, canonical JSON manifest, and published `AssetDb` identifiers.
#[derive(Debug, Clone, PartialEq)]
pub struct TurntableOutput {
    pub asset_name: String,
    pub frames: Vec<TurntableFrame>,
    pub grid_cols: u32,
    pub grid_rows: u32,
    pub contact_sheet_width: u32,
    pub contact_sheet_height: u32,
    pub contact_sheet_rgba: Vec<u8>,
    pub contact_sheet_png: Vec<u8>,
    pub contact_sheet_rgba_sha256: String,
    pub contact_sheet_png_sha256: String,
    pub contact_sheet_uri: String,
    pub contact_sheet_asset_id: AssetId,
    pub manifest_json: String,
    pub manifest_sha256: String,
    pub manifest_uri: String,
    pub manifest_asset_id: AssetId,
    pub unique_angle_hashes: usize,
    pub all_angles_distinct: bool,
}

fn validate_asset_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_ASSET_NAME_LEN {
        return Err(format!(
            "asset_name length {} out of bounds (1..={MAX_ASSET_NAME_LEN})",
            name.len()
        ));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(format!("asset_name `{name}` contains invalid path segment"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "asset_name `{name}` must contain only ASCII alphanumeric, `_`, `-`, or `.` characters"
        ));
    }
    Ok(())
}

/// Computes the deterministic `(cols, rows)` grid dimensions for a contact sheet of `angles` frames.
#[must_use]
pub fn contact_sheet_grid(angles: usize) -> (u32, u32) {
    let n = u32::try_from(angles.max(1)).unwrap_or(u32::MAX);
    let cols = (f64::from(n).sqrt().ceil() as u32).max(1);
    let rows = n.div_ceil(cols);
    (cols, rows)
}

/// Computes Rec. 709 luminance mean, variance, standard deviation, and non-blank foreground metrics
/// for an RGBA8 image buffer.
pub fn compute_frame_telemetry(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<TurntableFrameTelemetry, String> {
    if width == 0 || height == 0 {
        return Err("telemetry image dimensions must be non-zero".to_owned());
    }
    let w = width as usize;
    let h = height as usize;
    let total_pixels = w
        .checked_mul(h)
        .ok_or_else(|| "telemetry pixel count overflow".to_owned())?;
    let expected_bytes = total_pixels
        .checked_mul(4)
        .ok_or_else(|| "telemetry RGBA byte length overflow".to_owned())?;
    if rgba.len() != expected_bytes {
        return Err(format!(
            "telemetry RGBA slice len {} != expected {expected_bytes}",
            rgba.len()
        ));
    }

    let px_rgb = |x: usize, y: usize| -> [u8; 3] {
        let off = (y * w + x) * 4;
        [rgba[off], rgba[off + 1], rgba[off + 2]]
    };

    // Estimate per-row backdrop from left/right border columns so vertical studio cyclorama
    // gradients are not mistaken for foreground geometry.
    let border_w = (w / 24).clamp(1, 4);
    let mut row_bg = vec![[0_i32; 3]; h];
    for (y, bg_slot) in row_bg.iter_mut().enumerate() {
        let mut r = 0_i32;
        let mut g = 0_i32;
        let mut b = 0_i32;
        let mut n = 0_i32;
        for x in 0..border_w {
            let left = px_rgb(x, y);
            r += i32::from(left[0]);
            g += i32::from(left[1]);
            b += i32::from(left[2]);
            n += 1;
            let right_x = w.saturating_sub(1 + x);
            if right_x >= border_w {
                let right = px_rgb(right_x, y);
                r += i32::from(right[0]);
                g += i32::from(right[1]);
                b += i32::from(right[2]);
                n += 1;
            }
        }
        *bg_slot = [r / n.max(1), g / n.max(1), b / n.max(1)];
    }

    let mut mean_luma = 0.0_f64;
    let mut m2_luma = 0.0_f64;
    let mut min_luma = f64::INFINITY;
    let mut max_luma = f64::NEG_INFINITY;
    let mut count = 0_usize;
    let mut non_zero_pixels = 0_usize;
    let mut foreground_pixels = 0_usize;
    let mut seen_buckets = [false; 4096];
    let mut distinct_color_buckets = 0_usize;

    for (y, bg) in row_bg.iter().enumerate() {
        let bg_chroma = (bg[0] - bg[1])
            .abs()
            .max((bg[1] - bg[2]).abs())
            .max((bg[0] - bg[2]).abs());
        for x in 0..w {
            let rgb = px_rgb(x, y);
            if rgb[0] > 0 || rgb[1] > 0 || rgb[2] > 0 {
                non_zero_pixels += 1;
            }

            let luma = (0.2126 * f64::from(rgb[0])
                + 0.7152 * f64::from(rgb[1])
                + 0.0722 * f64::from(rgb[2]))
                / 255.0;
            count += 1;
            let delta = luma - mean_luma;
            mean_luma += delta / (count as f64);
            let delta2 = luma - mean_luma;
            m2_luma += delta * delta2;
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);

            let bucket = (usize::from(rgb[0] >> 4) << 8)
                | (usize::from(rgb[1] >> 4) << 4)
                | usize::from(rgb[2] >> 4);
            if !seen_buckets[bucket] {
                seen_buckets[bucket] = true;
                distinct_color_buckets += 1;
            }

            let dr = (i32::from(rgb[0]) - bg[0]).abs();
            let dg = (i32::from(rgb[1]) - bg[1]).abs();
            let db = (i32::from(rgb[2]) - bg[2]).abs();
            let px_chroma = (i32::from(rgb[0]) - i32::from(rgb[1]))
                .abs()
                .max((i32::from(rgb[1]) - i32::from(rgb[2])).abs())
                .max((i32::from(rgb[0]) - i32::from(rgb[2])).abs());
            if (dr + dg + db) > 18 || (px_chroma - bg_chroma).abs() > 10 {
                foreground_pixels += 1;
            }
        }
    }

    let luminance_variance = (m2_luma / (total_pixels as f64)).max(0.0);
    let luminance_std_dev = luminance_variance.sqrt();
    let foreground_fraction = (foreground_pixels as f64) / (total_pixels as f64);
    let min_fg_pixels = (total_pixels / 200).max(4);
    let is_non_blank = luminance_std_dev > 0.004
        && foreground_pixels >= min_fg_pixels
        && distinct_color_buckets >= 4;

    Ok(TurntableFrameTelemetry {
        mean_luminance: mean_luma,
        luminance_std_dev,
        luminance_variance,
        min_luminance: min_luma,
        max_luminance: max_luma,
        non_zero_pixels,
        foreground_pixels,
        foreground_fraction,
        distinct_color_buckets,
        is_non_blank,
    })
}

/// Stitches equal-sized RGBA8 frames into a row-major grid contact-sheet RGBA8 buffer.
///
/// Returns `(grid_cols, grid_rows, sheet_width, sheet_height, rgba_bytes)`.
pub fn stitch_contact_sheet_rgba(
    frame_width: u32,
    frame_height: u32,
    frames: &[&[u8]],
) -> Result<(u32, u32, u32, u32, Vec<u8>), String> {
    if frame_width == 0 || frame_height == 0 {
        return Err("contact sheet frame dimensions must be non-zero".to_owned());
    }
    if frames.is_empty() {
        return Err("contact sheet requires at least one frame".to_owned());
    }

    let expected_frame_bytes = (frame_width as usize)
        .checked_mul(frame_height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "contact sheet frame byte length overflow".to_owned())?;
    for (idx, frame) in frames.iter().enumerate() {
        if frame.len() != expected_frame_bytes {
            return Err(format!(
                "contact sheet frame {idx} byte length {} != expected {expected_frame_bytes}",
                frame.len()
            ));
        }
    }

    let (grid_cols, grid_rows) = contact_sheet_grid(frames.len());
    let sheet_width = frame_width
        .checked_mul(grid_cols)
        .ok_or_else(|| "contact sheet width overflow".to_owned())?;
    let sheet_height = frame_height
        .checked_mul(grid_rows)
        .ok_or_else(|| "contact sheet height overflow".to_owned())?;
    let total_pixels = (sheet_width as usize)
        .checked_mul(sheet_height as usize)
        .ok_or_else(|| "contact sheet pixel count overflow".to_owned())?;
    let total_bytes = total_pixels
        .checked_mul(4)
        .ok_or_else(|| "contact sheet byte length overflow".to_owned())?;

    let mut sheet = Vec::with_capacity(total_bytes);
    for _ in 0..total_pixels {
        sheet.extend_from_slice(&UNUSED_CELL_RGBA);
    }

    let fw = frame_width as usize;
    let fh = frame_height as usize;
    let sw = sheet_width as usize;
    let row_bytes = fw * 4;

    for (idx, frame) in frames.iter().enumerate() {
        let cell_col = idx % (grid_cols as usize);
        let cell_row = idx / (grid_cols as usize);
        let dst_x = cell_col * fw;
        let dst_y = cell_row * fh;
        for y in 0..fh {
            let src_start = y * row_bytes;
            let dst_start = ((dst_y + y) * sw + dst_x) * 4;
            sheet[dst_start..dst_start + row_bytes]
                .copy_from_slice(&frame[src_start..src_start + row_bytes]);
        }
    }

    Ok((grid_cols, grid_rows, sheet_width, sheet_height, sheet))
}

fn append_box(
    positions: &mut Vec<[f32; 3]>,
    indices: &mut Vec<[u32; 3]>,
    min: [f32; 3],
    max: [f32; 3],
) {
    let base = positions.len() as u32;
    let corners = [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    positions.extend_from_slice(&corners);
    let tris = [
        [4, 5, 6],
        [4, 6, 7], // +Z
        [1, 0, 3],
        [1, 3, 2], // -Z
        [5, 1, 2],
        [5, 2, 6], // +X
        [0, 4, 7],
        [0, 7, 3], // -X
        [7, 6, 2],
        [7, 2, 3], // +Y
        [0, 1, 5],
        [0, 5, 4], // -Y
    ];
    for [a, b, c] in tris {
        indices.push([base + a, base + b, base + c]);
    }
}

/// Builds a closed asymmetric lookdev sculpture so every turntable azimuth angle produces a
/// distinct silhouette and shading signature under studio lighting.
fn build_lookdev_subject_mesh(cfg: &TurntableConfig) -> LookdevMeshInput {
    let mut positions = Vec::with_capacity(40);
    let mut indices = Vec::with_capacity(60);

    // Pedestal base (wider in X than Z)
    append_box(
        &mut positions,
        &mut indices,
        [-0.42, 0.00, -0.26],
        [0.42, 0.16, 0.26],
    );
    // Central sculptural core
    append_box(
        &mut positions,
        &mut indices,
        [-0.22, 0.16, -0.18],
        [0.22, 0.88, 0.18],
    );
    // Asymmetric tall fin offset to +X/+Z
    append_box(
        &mut positions,
        &mut indices,
        [0.22, 0.26, -0.04],
        [0.48, 0.96, 0.24],
    );
    // Asymmetric cantilevered arm offset to -X/-Z
    append_box(
        &mut positions,
        &mut indices,
        [-0.56, 0.42, -0.22],
        [-0.22, 0.62, 0.04],
    );
    // Asymmetric top crown offset toward +X/+Z
    append_box(
        &mut positions,
        &mut indices,
        [-0.08, 0.88, 0.02],
        [0.18, 1.12, 0.22],
    );

    let material = LookdevMaterial {
        name: format!("{}_pbr", cfg.asset_name),
        base_color_linear: cfg.base_color,
        roughness: cfg.roughness,
        metallic: cfg.metallic,
        ior: 1.45,
        coat_weight: 0.08,
        coat_roughness: 0.25,
        role: None,
    };

    LookdevMeshInput::from_single_mesh_with_material(
        cfg.asset_name.clone(),
        positions,
        Vec::new(),
        indices,
        material,
    )
    .with_pose_label("turntable_default")
}

struct ContactSheetManifestInfo<'a> {
    grid_cols: u32,
    grid_rows: u32,
    width: u32,
    height: u32,
    png_len: usize,
    rgba_sha256: &'a str,
    png_sha256: &'a str,
    uri: &'a str,
    unique_angle_hashes: usize,
    all_angles_distinct: bool,
}

fn build_manifest_json(
    cfg: &TurntableConfig,
    frames: &[TurntableFrame],
    sheet: &ContactSheetManifestInfo<'_>,
) -> Result<String, String> {
    let mut cfg_obj = BTreeMap::new();
    cfg_obj.insert("angles".to_owned(), JsonValue::Int(cfg.angles as i64));
    cfg_obj.insert(
        "base_color".to_owned(),
        JsonValue::Array(vec![
            JsonValue::Float(f64::from(cfg.base_color[0])),
            JsonValue::Float(f64::from(cfg.base_color[1])),
            JsonValue::Float(f64::from(cfg.base_color[2])),
        ]),
    );
    cfg_obj.insert(
        "exposure".to_owned(),
        JsonValue::Float(f64::from(cfg.exposure)),
    );
    cfg_obj.insert(
        "frame_height".to_owned(),
        JsonValue::Int(i64::from(cfg.frame_height)),
    );
    cfg_obj.insert(
        "frame_width".to_owned(),
        JsonValue::Int(i64::from(cfg.frame_width)),
    );
    cfg_obj.insert(
        "metallic".to_owned(),
        JsonValue::Float(f64::from(cfg.metallic)),
    );
    cfg_obj.insert(
        "roughness".to_owned(),
        JsonValue::Float(f64::from(cfg.roughness)),
    );
    cfg_obj.insert(
        "samples_per_pixel".to_owned(),
        JsonValue::Int(i64::from(cfg.samples_per_pixel)),
    );

    let mut sheet_obj = BTreeMap::new();
    sheet_obj.insert(
        "grid_cols".to_owned(),
        JsonValue::Int(i64::from(sheet.grid_cols)),
    );
    sheet_obj.insert(
        "grid_rows".to_owned(),
        JsonValue::Int(i64::from(sheet.grid_rows)),
    );
    sheet_obj.insert("height".to_owned(), JsonValue::Int(i64::from(sheet.height)));
    sheet_obj.insert("png_bytes".to_owned(), JsonValue::Int(sheet.png_len as i64));
    sheet_obj.insert(
        "png_sha256".to_owned(),
        JsonValue::String(sheet.png_sha256.to_owned()),
    );
    sheet_obj.insert(
        "rgba_sha256".to_owned(),
        JsonValue::String(sheet.rgba_sha256.to_owned()),
    );
    sheet_obj.insert("uri".to_owned(), JsonValue::String(sheet.uri.to_owned()));
    sheet_obj.insert("width".to_owned(), JsonValue::Int(i64::from(sheet.width)));

    let mut distinct_obj = BTreeMap::new();
    distinct_obj.insert(
        "all_angles_distinct".to_owned(),
        JsonValue::Bool(sheet.all_angles_distinct),
    );
    distinct_obj.insert(
        "unique_angle_hashes".to_owned(),
        JsonValue::Int(sheet.unique_angle_hashes as i64),
    );

    let mut frame_items = Vec::with_capacity(frames.len());
    for f in frames {
        let mut fobj = BTreeMap::new();
        fobj.insert("azimuth_deg".to_owned(), JsonValue::Float(f.azimuth_deg));
        fobj.insert(
            "distinct_color_buckets".to_owned(),
            JsonValue::Int(f.telemetry.distinct_color_buckets as i64),
        );
        fobj.insert(
            "foreground_fraction".to_owned(),
            JsonValue::Float(f.telemetry.foreground_fraction),
        );
        fobj.insert(
            "foreground_pixels".to_owned(),
            JsonValue::Int(f.telemetry.foreground_pixels as i64),
        );
        fobj.insert("height".to_owned(), JsonValue::Int(i64::from(f.height)));
        fobj.insert("index".to_owned(), JsonValue::Int(f.index as i64));
        fobj.insert(
            "is_non_blank".to_owned(),
            JsonValue::Bool(f.telemetry.is_non_blank),
        );
        fobj.insert(
            "luminance_std_dev".to_owned(),
            JsonValue::Float(f.telemetry.luminance_std_dev),
        );
        fobj.insert(
            "luminance_variance".to_owned(),
            JsonValue::Float(f.telemetry.luminance_variance),
        );
        fobj.insert(
            "max_luminance".to_owned(),
            JsonValue::Float(f.telemetry.max_luminance),
        );
        fobj.insert(
            "mean_luminance".to_owned(),
            JsonValue::Float(f.telemetry.mean_luminance),
        );
        fobj.insert(
            "min_luminance".to_owned(),
            JsonValue::Float(f.telemetry.min_luminance),
        );
        fobj.insert(
            "non_zero_pixels".to_owned(),
            JsonValue::Int(f.telemetry.non_zero_pixels as i64),
        );
        fobj.insert(
            "pixel_sha256".to_owned(),
            JsonValue::String(f.pixel_sha256.clone()),
        );
        fobj.insert(
            "png_bytes".to_owned(),
            JsonValue::Int(f.png_bytes.len() as i64),
        );
        fobj.insert(
            "png_sha256".to_owned(),
            JsonValue::String(f.png_sha256.clone()),
        );
        fobj.insert("width".to_owned(), JsonValue::Int(i64::from(f.width)));
        frame_items.push(JsonValue::Object(fobj));
    }

    let mut root = BTreeMap::new();
    root.insert(
        "asset_name".to_owned(),
        JsonValue::String(cfg.asset_name.clone()),
    );
    root.insert("config".to_owned(), JsonValue::Object(cfg_obj));
    root.insert("contact_sheet".to_owned(), JsonValue::Object(sheet_obj));
    root.insert(
        "distinct_angles".to_owned(),
        JsonValue::Object(distinct_obj),
    );
    root.insert("frames".to_owned(), JsonValue::Array(frame_items));
    root.insert(
        "schema".to_owned(),
        JsonValue::String(MANIFEST_SCHEMA.to_owned()),
    );

    to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to serialize canonical turntable manifest: {e}"))
}

/// Renders a deterministic multi-angle lookdev turntable, verifies non-blank and distinct
/// camera viewpoints, stitches a grid contact sheet PNG, and publishes both the contact sheet
/// and canonical JSON manifest into `db`.
pub fn render_lookdev_turntable(
    cfg: &TurntableConfig,
    db: &mut AssetDb,
) -> Result<TurntableOutput, String> {
    cfg.validate()?;

    let angles_deg: Vec<f64> = (0..cfg.angles)
        .map(|i| 360.0 * (i as f64) / (cfg.angles as f64))
        .collect();

    let mesh = build_lookdev_subject_mesh(cfg);
    let lookdev_cfg = LookdevTurnaroundConfig {
        width: cfg.frame_width,
        height: cfg.frame_height,
        spp: cfg.samples_per_pixel,
        max_depth: 4,
        turntable_angles_deg: angles_deg.clone(),
        camera_elevation_deg: 14.0,
        fov_y_deg: 30.0,
        framing_margin: 1.24,
        lighting_preset: LookdevLightingPreset::WarmKeyCoolFill,
        exposure_ev: 0.0,
        denoise: false,
        tonemap: ToneMapOp::KhronosPbrNeutral,
        seed: DETERMINISTIC_BASE_SEED,
        num_threads: 0,
        ..LookdevTurnaroundConfig::default()
    };

    let built = build_lookdev_bundle(&mesh, &lookdev_cfg, &angles_deg)?;
    let shared = SharedBundleAssets::from_bundle(&built.bundle)
        .map_err(|e| format!("failed to build shared studio-render assets: {e}"))?;

    let exposure = f64::from(cfg.exposure);
    let pixel_count = (cfg.frame_width as usize) * (cfg.frame_height as usize);
    let mut frames = Vec::with_capacity(cfg.angles);

    for (idx, panel) in built.bundle.turnaround.panels.iter().enumerate() {
        let azimuth_deg = angles_deg[idx];
        let scene = build_panel_scene(&built.bundle, &shared, panel)
            .map_err(|e| format!("failed to build studio panel scene {idx}: {e}"))?;

        let panel_seed =
            DETERMINISTIC_BASE_SEED.wrapping_add((idx as u64).wrapping_mul(ANGLE_SEED_STRIDE));
        let tile_params = TileRenderParams {
            full_width: cfg.frame_width,
            full_height: cfg.frame_height,
            tile_x: 0,
            tile_y: 0,
            tile_w: cfg.frame_width,
            tile_h: cfg.frame_height,
            halo_px: 0,
            spp: cfg.samples_per_pixel,
            min_spp: cfg.samples_per_pixel,
            variance_threshold: 0.0,
            max_depth: 4,
            sss_max_steps: 16,
            seed: panel_seed,
            num_threads: 0,
            denoise: false,
            ..TileRenderParams::default()
        };

        let tile_out = render_tile_mt(&scene, tile_params);
        if tile_out.radiance.len() != pixel_count {
            return Err(format!(
                "rendered tile {idx} pixel count {} != expected {pixel_count}",
                tile_out.radiance.len()
            ));
        }

        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for rad in &tile_out.radiance {
            let rgb = tonemap_to_srgb_u8(
                Vec3::new(f64::from(rad[0]), f64::from(rad[1]), f64::from(rad[2])),
                exposure,
                ToneMapOp::KhronosPbrNeutral,
            );
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }

        let telemetry = compute_frame_telemetry(cfg.frame_width, cfg.frame_height, &rgba)?;
        if !telemetry.is_non_blank {
            return Err(format!(
                "turntable frame {idx} ({azimuth_deg:.1} deg) failed non-blank verification \
                 (mean_luma={:.4}, std_dev={:.4}, fg_pixels={}, color_buckets={})",
                telemetry.mean_luminance,
                telemetry.luminance_std_dev,
                telemetry.foreground_pixels,
                telemetry.distinct_color_buckets
            ));
        }

        let png_bytes = export_rgba_png_bytes(cfg.frame_width, cfg.frame_height, &rgba)
            .map_err(|e| format!("failed to encode turntable frame {idx} PNG: {e}"))?;
        let pixel_sha256 = sha256_hex(&rgba);
        let png_sha256 = sha256_hex(&png_bytes);

        frames.push(TurntableFrame {
            index: idx,
            azimuth_deg,
            width: cfg.frame_width,
            height: cfg.frame_height,
            rgba,
            png_bytes,
            pixel_sha256,
            png_sha256,
            telemetry,
        });
    }

    let unique_hashes: BTreeSet<&str> = frames.iter().map(|f| f.pixel_sha256.as_str()).collect();
    let unique_angle_hashes = unique_hashes.len();
    let all_angles_distinct = unique_angle_hashes == frames.len();
    if !all_angles_distinct {
        return Err(format!(
            "turntable viewpoints did not produce distinct pixel hashes: \
             {unique_angle_hashes} unique out of {} angles",
            frames.len()
        ));
    }

    let frame_slices: Vec<&[u8]> = frames.iter().map(|f| f.rgba.as_slice()).collect();
    let (grid_cols, grid_rows, contact_sheet_width, contact_sheet_height, contact_sheet_rgba) =
        stitch_contact_sheet_rgba(cfg.frame_width, cfg.frame_height, &frame_slices)?;
    let contact_sheet_png = export_rgba_png_bytes(
        contact_sheet_width,
        contact_sheet_height,
        &contact_sheet_rgba,
    )
    .map_err(|e| format!("failed to encode contact sheet PNG: {e}"))?;
    let contact_sheet_rgba_sha256 = sha256_hex(&contact_sheet_rgba);
    let contact_sheet_png_sha256 = sha256_hex(&contact_sheet_png);

    let contact_sheet_uri = format!("render://lookdev/{}/contact_sheet.png", cfg.asset_name);
    let manifest_uri = format!("render://lookdev/{}/manifest.json", cfg.asset_name);

    let manifest_json = build_manifest_json(
        cfg,
        &frames,
        &ContactSheetManifestInfo {
            grid_cols,
            grid_rows,
            width: contact_sheet_width,
            height: contact_sheet_height,
            png_len: contact_sheet_png.len(),
            rgba_sha256: &contact_sheet_rgba_sha256,
            png_sha256: &contact_sheet_png_sha256,
            uri: &contact_sheet_uri,
            unique_angle_hashes,
            all_angles_distinct,
        },
    )?;
    let manifest_sha256 = sha256_hex(manifest_json.as_bytes());

    let mut sheet_meta = BTreeMap::new();
    sheet_meta.insert("angles".to_owned(), cfg.angles.to_string());
    sheet_meta.insert("asset_name".to_owned(), cfg.asset_name.clone());
    sheet_meta.insert("format".to_owned(), "png".to_owned());
    sheet_meta.insert("grid_cols".to_owned(), grid_cols.to_string());
    sheet_meta.insert("grid_rows".to_owned(), grid_rows.to_string());
    sheet_meta.insert("height".to_owned(), contact_sheet_height.to_string());
    sheet_meta.insert("sha256".to_owned(), contact_sheet_png_sha256.clone());
    sheet_meta.insert("width".to_owned(), contact_sheet_width.to_string());
    let contact_sheet_asset_id = db.upsert(
        contact_sheet_uri.clone(),
        AssetKind::Texture,
        contact_sheet_png.clone(),
        sheet_meta,
    );

    let mut manifest_meta = BTreeMap::new();
    manifest_meta.insert("asset_name".to_owned(), cfg.asset_name.clone());
    manifest_meta.insert("contact_sheet_uri".to_owned(), contact_sheet_uri.clone());
    manifest_meta.insert(
        "contact_sheet_sha256".to_owned(),
        contact_sheet_png_sha256.clone(),
    );
    manifest_meta.insert("format".to_owned(), "json".to_owned());
    manifest_meta.insert("schema".to_owned(), MANIFEST_SCHEMA.to_owned());
    manifest_meta.insert("sha256".to_owned(), manifest_sha256.clone());
    let manifest_asset_id = db.upsert(
        manifest_uri.clone(),
        AssetKind::Generic,
        manifest_json.as_bytes().to_vec(),
        manifest_meta,
    );
    db.add_dependency(manifest_asset_id, contact_sheet_asset_id)
        .map_err(|e| format!("failed to record manifest->contact_sheet dependency: {e}"))?;

    Ok(TurntableOutput {
        asset_name: cfg.asset_name.clone(),
        frames,
        grid_cols,
        grid_rows,
        contact_sheet_width,
        contact_sheet_height,
        contact_sheet_rgba,
        contact_sheet_png,
        contact_sheet_rgba_sha256,
        contact_sheet_png_sha256,
        contact_sheet_uri,
        contact_sheet_asset_id,
        manifest_json,
        manifest_sha256,
        manifest_uri,
        manifest_asset_id,
        unique_angle_hashes,
        all_angles_distinct,
    })
}
