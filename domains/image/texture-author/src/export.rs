//! Pure-std stored-deflate PNG encoder/decoder and PBR wear bundle exporter for Node 3.8.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::bake::BakeResult;
use crate::hash::fnv1a64;
use crate::layers::{linear_to_srgb_u8, FlattenedPbrMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    Io(String),
    DimensionMismatch,
    CorruptPng(&'static str),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "export I/O error: {e}"),
            Self::DimensionMismatch => write!(f, "image buffer length does not match width*height"),
            Self::CorruptPng(m) => write!(f, "PNG decode failed: {m}"),
        }
    }
}

impl std::error::Error for ExportError {}

pub fn encode_rgba8_png(width: usize, height: usize, pixels: &[[u8; 4]]) -> Result<Vec<u8>, ExportError> {
    if width == 0 || height == 0 || pixels.len() != width * height {
        return Err(ExportError::DimensionMismatch);
    }
    let mut flat = Vec::with_capacity(pixels.len() * 4);
    for px in pixels {
        flat.extend_from_slice(px);
    }
    mediaio::export_rgba_png_bytes(width as u32, height as u32, &flat)
        .map_err(|_| ExportError::DimensionMismatch)
}

pub fn decode_rgba8_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[u8; 4]>), ExportError> {
    let img = mediaio::png::decode_png(bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|_| ExportError::CorruptPng("mediaio PNG decode failed"))?;
    if img.channels != 4 || img.sample != mediaio::image::SampleFormat::U8 {
        return Err(ExportError::CorruptPng("expected 8-bit RGBA PNG"));
    }
    let pixels = img
        .data
        .chunks_exact(4)
        .map(|c| [c[0], c[1], c[2], c[3]])
        .collect();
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

pub fn export_wear_bundle(
    out_dir: &Path,
    run_id: &str,
    flat: &FlattenedPbrMap,
    bake: &BakeResult,
) -> Result<ExportManifest, ExportError> {
    if flat.width != bake.width || flat.height != bake.height {
        return Err(ExportError::DimensionMismatch);
    }
    fs::create_dir_all(out_dir).map_err(|e| ExportError::Io(e.to_string()))?;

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

    let albedo_png = encode_rgba8_png(flat.width, flat.height, &albedo_px)?;
    let orm_png = encode_rgba8_png(flat.width, flat.height, &orm_px)?;
    let normal_png = encode_rgba8_png(flat.width, flat.height, normal_px)?;

    fs::write(out_dir.join("albedo.png"), &albedo_png).map_err(|e| ExportError::Io(e.to_string()))?;
    fs::write(out_dir.join("orm.png"), &orm_png).map_err(|e| ExportError::Io(e.to_string()))?;
    fs::write(out_dir.join("normal.png"), &normal_png).map_err(|e| ExportError::Io(e.to_string()))?;

    let manifest = ExportManifest {
        width: flat.width,
        height: flat.height,
        albedo_hash: fnv1a64(&albedo_png),
        orm_hash: fnv1a64(&orm_png),
        normal_hash: fnv1a64(&normal_png),
    };
    let json = format!(
        "{{\n  \"run_id\": \"{run_id}\",\n  \"width\": {},\n  \"height\": {},\n  \"albedo_png\": \"albedo.png\",\n  \"orm_png\": \"orm.png\",\n  \"normal_png\": \"normal.png\",\n  \"albedo_hash\": \"{:016x}\",\n  \"orm_hash\": \"{:016x}\",\n  \"normal_hash\": \"{:016x}\"\n}}\n",
        manifest.width,
        manifest.height,
        manifest.albedo_hash,
        manifest.orm_hash,
        manifest.normal_hash
    );
    fs::write(out_dir.join("material_manifest.json"), json).map_err(|e| ExportError::Io(e.to_string()))?;
    Ok(manifest)
}
