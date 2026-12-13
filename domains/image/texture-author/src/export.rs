//! RGBA8 PNG helpers and tagged PBR wear bundle exchange.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::bake::BakeResult;
use crate::hash::fnv1a64;
use crate::layers::{FlattenedPbrMap, linear_to_srgb_u8};
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_compact};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    Io(String),
    DimensionMismatch,
    CorruptPng(&'static str),
    InvalidBundle(&'static str),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "export I/O error: {e}"),
            Self::DimensionMismatch => write!(f, "image buffer length does not match width*height"),
            Self::InvalidBundle(m) => write!(f, "invalid wear bundle: {m}"),
            Self::CorruptPng(m) => write!(f, "PNG decode failed: {m}"),
        }
    }
}

impl std::error::Error for ExportError {}

pub fn encode_rgba8_png(
    width: usize,
    height: usize,
    pixels: &[[u8; 4]],
) -> Result<Vec<u8>, ExportError> {
    if width == 0
        || height == 0
        || u32::try_from(width).is_err()
        || u32::try_from(height).is_err()
        || width.checked_mul(height) != Some(pixels.len())
    {
        return Err(ExportError::DimensionMismatch);
    }
    mediaio::export_rgba_png_bytes(width as u32, height as u32, pixels.as_flattened())
        .map_err(|_| ExportError::DimensionMismatch)
}

pub fn decode_rgba8_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[u8; 4]>), ExportError> {
    let img = mediaio::png::decode_png(bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|_| ExportError::CorruptPng("mediaio PNG decode failed"))?;
    if img.channels != 4 || img.sample != mediaio::image::SampleFormat::U8 {
        return Err(ExportError::CorruptPng("expected 8-bit RGBA PNG"));
    }
    let pixels = img.data.as_chunks::<4>().0.to_vec();
    Ok((img.width as usize, img.height as usize, pixels))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportManifest {
    pub width: usize,
    pub height: usize,
    pub albedo_hash: u64,
    pub orm_hash: u64,
    pub normal_hash: u64,
}

const ALBEDO: &str = "sRGB, straight linear alpha";
const ORM: &str = "linear occlusion, roughness, metallic";
const NORMAL: &str = "linear tangent XYZ, +Y";
const MAX_DIM: u32 = 4096;
const MAX_MANIFEST_BYTES: usize = 65_536;

fn wear_png(
    width: u32,
    height: u32,
    pixels: &[[u8; 4]],
    srgb: bool,
) -> Result<Vec<u8>, ExportError> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        if srgb {
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        } else {
            encoder.set_source_gamma(png::ScaledFloat::from_scaled(100_000));
        }
        let mut writer = encoder
            .write_header()
            .map_err(|e| ExportError::Io(e.to_string()))?;
        writer
            .write_image_data(pixels.as_flattened())
            .map_err(|e| ExportError::Io(e.to_string()))?;
        writer
            .finish()
            .map_err(|e| ExportError::Io(e.to_string()))?;
    }
    Ok(bytes)
}

pub fn export_wear_bundle(
    out_dir: &Path,
    run_id: &str,
    flat: &FlattenedPbrMap,
    bake: &BakeResult,
) -> Result<ExportManifest, ExportError> {
    let (width, height) = (flat.width, flat.height);
    if width != bake.width
        || height != bake.height
        || !(1..=MAX_DIM as usize).contains(&width)
        || !(1..=MAX_DIM as usize).contains(&height)
    {
        return Err(ExportError::DimensionMismatch);
    }
    let n = width * height;
    if [
        flat.albedo.len(),
        flat.roughness.len(),
        flat.metallic.len(),
        bake.ao.len(),
        bake.tangent_normals_rgba8.len(),
    ]
    .iter()
    .any(|&len| len != n)
    {
        return Err(ExportError::DimensionMismatch);
    }
    if flat
        .albedo
        .iter()
        .flatten()
        .chain(&flat.roughness)
        .chain(&flat.metallic)
        .chain(&bake.ao)
        .any(|v| !v.is_finite())
    {
        return Err(ExportError::InvalidBundle("non-finite channel"));
    }
    if run_id.len() > MAX_MANIFEST_BYTES {
        return Err(ExportError::InvalidBundle("run ID too long"));
    }
    let run_id = to_json_compact(&JsonValue::String(run_id.to_owned()))
        .map_err(|_| ExportError::InvalidBundle("invalid run ID"))?;
    // Reserve room for the fixed field names, dimensions, tags and checksums.
    if run_id.len() > MAX_MANIFEST_BYTES - 1024 {
        return Err(ExportError::InvalidBundle("run ID too long"));
    }

    let albedo_px: Vec<[u8; 4]> = flat
        .albedo
        .iter()
        .map(|p| {
            [
                linear_to_srgb_u8(p[0]),
                linear_to_srgb_u8(p[1]),
                linear_to_srgb_u8(p[2]),
                (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        })
        .collect();
    let orm_px: Vec<[u8; 4]> = (0..flat.width * flat.height)
        .map(|i| {
            [
                (bake.ao[i].clamp(0.0, 1.0) * 255.0).round() as u8,
                (flat.roughness[i].clamp(0.0, 1.0) * 255.0).round() as u8,
                (flat.metallic[i].clamp(0.0, 1.0) * 255.0).round() as u8,
                255,
            ]
        })
        .collect();
    let normal_px = &bake.tangent_normals_rgba8;

    let (w, h) = (width as u32, height as u32);
    let albedo_png = wear_png(w, h, &albedo_px, true)?;
    let orm_png = wear_png(w, h, &orm_px, false)?;
    let normal_png = wear_png(w, h, normal_px, false)?;

    fs::create_dir_all(out_dir).map_err(|e| ExportError::Io(e.to_string()))?;
    fs::write(out_dir.join("albedo.png"), &albedo_png)
        .map_err(|e| ExportError::Io(e.to_string()))?;
    fs::write(out_dir.join("orm.png"), &orm_png).map_err(|e| ExportError::Io(e.to_string()))?;
    fs::write(out_dir.join("normal.png"), &normal_png)
        .map_err(|e| ExportError::Io(e.to_string()))?;

    let manifest = ExportManifest {
        width: flat.width,
        height: flat.height,
        albedo_hash: fnv1a64(&albedo_png),
        orm_hash: fnv1a64(&orm_png),
        normal_hash: fnv1a64(&normal_png),
    };
    let json = format!(
        "{{\n  \"run_id\": {run_id},\n  \"width\": {},\n  \"height\": {},\n  \"albedo_png\": \"albedo.png\",\n  \"orm_png\": \"orm.png\",\n  \"normal_png\": \"normal.png\",\n  \"albedo_encoding\": \"{ALBEDO}\",\n  \"orm_encoding\": \"{ORM}\",\n  \"normal_encoding\": \"{NORMAL}\",\n  \"albedo_hash\": \"{:016x}\",\n  \"orm_hash\": \"{:016x}\",\n  \"normal_hash\": \"{:016x}\"\n}}\n",
        manifest.width,
        manifest.height,
        manifest.albedo_hash,
        manifest.orm_hash,
        manifest.normal_hash
    );
    fs::write(out_dir.join("material_manifest.json"), json)
        .map_err(|e| ExportError::Io(e.to_string()))?;
    Ok(manifest)
}

/// Checked RGBA8 maps for the tagged wear format. RGB in albedo is sRGB.
/// All other channels are linear. Manifest checksums catch stale or swapped files.
pub struct WearMaps {
    pub width: u32,
    pub height: u32,
    pub albedo: Vec<u8>,
    pub orm: Vec<u8>,
    pub normal: Vec<u8>,
}

pub fn decode_wear_bundle(
    manifest: &str,
    albedo: &[u8],
    orm: &[u8],
    normal: &[u8],
) -> Result<WearMaps, ExportError> {
    let doc = parse_json_with_options(manifest, JsonOptions::strict(MAX_MANIFEST_BYTES, 4))
        .map_err(|_| ExportError::InvalidBundle("invalid JSON manifest"))?;
    if doc.get("run_id").and_then(JsonValue::as_str).is_none() {
        return Err(ExportError::InvalidBundle("missing run ID"));
    }
    let size = |name| {
        doc.get(name)
            .and_then(JsonValue::as_u32)
            .filter(|v| (1..=MAX_DIM).contains(v))
            .ok_or(ExportError::DimensionMismatch)
    };
    let width = size("width")?;
    let height = size("height")?;
    let read = |name: &str, encoding: &str, bytes: &[u8]| {
        let string = |key: &str| doc.get(key).and_then(JsonValue::as_str);
        if bytes.len() > 80 * 1024 * 1024
            || string(&format!("{name}_png")) != Some(&format!("{name}.png"))
            || string(&format!("{name}_encoding")) != Some(encoding)
            || string(&format!("{name}_hash")) != Some(&format!("{:016x}", fnv1a64(bytes)))
        {
            return Err(ExportError::InvalidBundle(
                "wrong file, encoding or checksum",
            ));
        }
        let mut reader = png::Decoder::new(bytes)
            .read_info()
            .map_err(|_| ExportError::CorruptPng("invalid PNG header"))?;
        let info = reader.info();
        if info.width != width
            || info.height != height
            || info.color_type != png::ColorType::Rgba
            || info.bit_depth != png::BitDepth::Eight
            || info.animation_control.is_some()
        {
            return Err(ExportError::InvalidBundle(
                "expected a single RGBA8 image of the declared dimensions",
            ));
        }
        let linear = Some(png::ScaledFloat::from_scaled(100_000));
        let tagged = if name == "albedo" {
            info.srgb.is_some()
        } else {
            info.srgb.is_none() && info.source_gamma == linear
        };
        if info.icc_profile.is_some() || !tagged {
            return Err(ExportError::InvalidBundle("unexpected PNG color space"));
        }
        let mut rgba = vec![0; reader.output_buffer_size()];
        reader
            .next_frame(&mut rgba)
            .map_err(|_| ExportError::CorruptPng("invalid PNG pixels"))?;
        reader
            .finish()
            .map_err(|_| ExportError::CorruptPng("invalid PNG trailer"))?;
        Ok(rgba)
    };
    Ok(WearMaps {
        width,
        height,
        albedo: read("albedo", ALBEDO, albedo)?,
        orm: read("orm", ORM, orm)?,
        normal: read("normal", NORMAL, normal)?,
    })
}
