//! Pure-std stored-deflate PNG encoder/decoder and PBR wear bundle exporter for Node 3.8.

use std::fmt;
use std::fs;
use std::path::Path;

use crate::bake::BakeResult;
use crate::hash::{adler32, crc32, fnv1a64};
use crate::layers::{linear_to_srgb_u8, FlattenedPbrMap};

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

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
    let mut raw_scanlines = Vec::with_capacity(height * (1 + width * 4));
    for y in 0..height {
        raw_scanlines.push(0); // filter 0 (None)
        for x in 0..width {
            raw_scanlines.extend_from_slice(&pixels[y * width + x]);
        }
    }

    // Zlib header (CM=8, CINFO=7 => 0x78, FCHECK => 0x01) + stored deflate blocks
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0_usize;
    while offset < raw_scanlines.len() {
        let take = (raw_scanlines.len() - offset).min(65535);
        let is_final = u8::from(offset + take == raw_scanlines.len());
        zlib.push(is_final);
        let len_u16 = take as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[offset..offset + take]);
        offset += take;
    }
    zlib.extend_from_slice(&adler32(&raw_scanlines).to_be_bytes());

    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(&PNG_SIG);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &zlib);
    write_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

pub fn decode_rgba8_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[u8; 4]>), ExportError> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIG {
        return Err(ExportError::CorruptPng("bad PNG signature"));
    }
    let mut pos = 8_usize;
    let mut width = 0_usize;
    let mut height = 0_usize;
    let mut zlib = Vec::new();
    let mut saw_ihdr = false;
    let mut saw_iend = false;

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + 4 + len + 4 > bytes.len() {
            return Err(ExportError::CorruptPng("truncated chunk"));
        }
        let kind: [u8; 4] = bytes[pos..pos + 4].try_into().unwrap();
        let data = &bytes[pos + 4..pos + 4 + len];
        let expected_crc = u32::from_be_bytes(bytes[pos + 4 + len..pos + 8 + len].try_into().unwrap());
        if crc32(&bytes[pos..pos + 4 + len]) != expected_crc {
            return Err(ExportError::CorruptPng("CRC mismatch"));
        }
        pos += 8 + len;

        match &kind {
            b"IHDR" => {
                if data.len() != 13 || data[8] != 8 || data[9] != 6 {
                    return Err(ExportError::CorruptPng("unsupported IHDR format"));
                }
                width = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
                height = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
                saw_ihdr = true;
            }
            b"IDAT" => zlib.extend_from_slice(data),
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    if !saw_ihdr || !saw_iend || width == 0 || height == 0 || zlib.len() < 6 {
        return Err(ExportError::CorruptPng("missing required chunks"));
    }

    // Stored-block deflate decode
    let mut zpos = 2_usize;
    let mut raw = Vec::new();
    while zpos + 5 <= zlib.len() - 4 {
        let bfinal = zlib[zpos] & 1;
        let btype = (zlib[zpos] >> 1) & 3;
        if btype != 0 {
            return Err(ExportError::CorruptPng("only stored deflate supported"));
        }
        let blen = u16::from_le_bytes([zlib[zpos + 1], zlib[zpos + 2]]) as usize;
        let bnlen = u16::from_le_bytes([zlib[zpos + 3], zlib[zpos + 4]]);
        if (blen as u16) != !bnlen {
            return Err(ExportError::CorruptPng("stored block length complement mismatch"));
        }
        zpos += 5;
        if zpos + blen > zlib.len() - 4 {
            return Err(ExportError::CorruptPng("truncated deflate payload"));
        }
        raw.extend_from_slice(&zlib[zpos..zpos + blen]);
        zpos += blen;
        if bfinal == 1 {
            break;
        }
    }
    let expected_adler = u32::from_be_bytes(zlib[zlib.len() - 4..].try_into().unwrap());
    if adler32(&raw) != expected_adler {
        return Err(ExportError::CorruptPng("Adler32 mismatch"));
    }

    let stride = 1 + width * 4;
    if raw.len() != height * stride {
        return Err(ExportError::CorruptPng("scanline byte length mismatch"));
    }
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        if raw[y * stride] != 0 {
            return Err(ExportError::CorruptPng("unsupported scanline filter"));
        }
        for x in 0..width {
            let p = y * stride + 1 + x * 4;
            pixels.push([raw[p], raw[p + 1], raw[p + 2], raw[p + 3]]);
        }
    }
    Ok((width, height, pixels))
}

fn write_chunk(dst: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = dst.len();
    dst.extend_from_slice(kind);
    dst.extend_from_slice(data);
    let crc = crc32(&dst[crc_start..]);
    dst.extend_from_slice(&crc.to_be_bytes());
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
