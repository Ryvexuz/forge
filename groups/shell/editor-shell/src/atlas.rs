//! PGM P5 glyph atlas loader (`# atlas v1`) and deterministic box-atlas generator.

use core::fmt;

pub const ATLAS_GRID_COLS: u32 = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atlas {
    pub cell_w: u32,
    pub cell_h: u32,
    pub first_char: u8,
    pub count: u8,
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtlasError {
    InvalidMagic,
    MissingMetadataComment,
    InvalidMetadata(String),
    InvalidDimensions,
    InvalidMaxval(u32),
    TruncatedPixels { expected: usize, actual: usize },
}

impl fmt::Display for AtlasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "expected P5 PGM magic"),
            Self::MissingMetadataComment => write!(f, "missing '# atlas v1' comment line"),
            Self::InvalidMetadata(s) => write!(f, "invalid atlas metadata '{s}'"),
            Self::InvalidDimensions => write!(f, "invalid atlas dimensions"),
            Self::InvalidMaxval(v) => write!(f, "invalid PGM maxval {v} (expected 255)"),
            Self::TruncatedPixels { expected, actual } => {
                write!(f, "atlas pixel payload {actual} bytes != expected {expected}")
            }
        }
    }
}

impl std::error::Error for AtlasError {}

/// Generate deterministic `tests/fixtures/atlas_box_8x16_v1.pgm` bytes.
pub fn generate_box_atlas_pgm() -> Vec<u8> {
    let cell_w = 8u32;
    let cell_h = 16u32;
    let first = 32u8;
    let count = 95u8;
    let cols = ATLAS_GRID_COLS;
    let rows = (count as u32).div_ceil(cols);
    let width = cols * cell_w;
    let height = rows * cell_h;

    let header = format!(
        "P5\n# atlas v1 cell={}x{} first={} count={}\n{} {}\n255\n",
        cell_w, cell_h, first, count, width, height
    );
    let mut out = Vec::with_capacity(header.len() + (width * height) as usize);
    out.extend_from_slice(header.as_bytes());
    out.resize(header.len() + (width * height) as usize, 0);
    let pix = &mut out[header.len()..];

    for idx in 0..count as u32 {
        let ch = first as u32 + idx;
        if ch == 32 {
            // Space remains blank.
            continue;
        }
        let gx = (idx % cols) * cell_w;
        let gy = (idx / cols) * cell_h;
        for ly in 2..(cell_h - 2) {
            for lx in 1..(cell_w - 1) {
                let border = ly == 2 || ly == cell_h - 3 || lx == 1 || lx == cell_w - 2;
                let fill = if border {
                    255u8
                } else if ((lx + ly + ch) & 3) == 0 {
                    180u8
                } else {
                    220u8
                };
                let px = gx + lx;
                let py = gy + ly;
                pix[(py * width + px) as usize] = fill;
            }
        }
    }
    out
}

pub fn load(bytes: &[u8]) -> Result<Atlas, AtlasError> {
    let mut pos = 0usize;
    let magic = next_line(bytes, &mut pos).ok_or(AtlasError::InvalidMagic)?;
    if magic != "P5" {
        return Err(AtlasError::InvalidMagic);
    }

    let comment = next_line(bytes, &mut pos).ok_or(AtlasError::MissingMetadataComment)?;
    let Some(meta) = comment.strip_prefix("# atlas v1 ") else {
        return Err(AtlasError::MissingMetadataComment);
    };

    let mut cell_w = 0u32;
    let mut cell_h = 0u32;
    let mut first_char: Option<u8> = None;
    let mut count: Option<u8> = None;
    for part in meta.split_ascii_whitespace() {
        if let Some(val) = part.strip_prefix("cell=") {
            let Some((w_s, h_s)) = val.split_once('x') else {
                return Err(AtlasError::InvalidMetadata(part.to_string()));
            };
            cell_w = w_s
                .parse()
                .map_err(|_| AtlasError::InvalidMetadata(part.to_string()))?;
            cell_h = h_s
                .parse()
                .map_err(|_| AtlasError::InvalidMetadata(part.to_string()))?;
        } else if let Some(val) = part.strip_prefix("first=") {
            first_char = Some(
                val.parse()
                    .map_err(|_| AtlasError::InvalidMetadata(part.to_string()))?,
            );
        } else if let Some(val) = part.strip_prefix("count=") {
            count = Some(
                val.parse()
                    .map_err(|_| AtlasError::InvalidMetadata(part.to_string()))?,
            );
        }
    }
    let first_char = first_char.ok_or_else(|| AtlasError::InvalidMetadata(meta.to_string()))?;
    let count = count.ok_or_else(|| AtlasError::InvalidMetadata(meta.to_string()))?;
    if cell_w == 0 || cell_h == 0 || count == 0 {
        return Err(AtlasError::InvalidDimensions);
    }

    let dims = next_non_comment_line(bytes, &mut pos).ok_or(AtlasError::InvalidDimensions)?;
    let mut dims_it = dims.split_ascii_whitespace();
    let width: u32 = dims_it
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or(AtlasError::InvalidDimensions)?;
    let height: u32 = dims_it
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or(AtlasError::InvalidDimensions)?;
    if dims_it.next().is_some() || width == 0 || height == 0 {
        return Err(AtlasError::InvalidDimensions);
    }

    let maxval_line = next_non_comment_line(bytes, &mut pos).ok_or(AtlasError::InvalidMaxval(0))?;
    let maxval: u32 = maxval_line
        .trim()
        .parse()
        .map_err(|_| AtlasError::InvalidMaxval(0))?;
    if maxval != 255 {
        return Err(AtlasError::InvalidMaxval(maxval));
    }

    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or(AtlasError::InvalidDimensions)?;
    let actual = bytes.len().saturating_sub(pos);
    if actual != expected {
        return Err(AtlasError::TruncatedPixels { expected, actual });
    }

    let cols = (width / cell_w).max(1);
    let rows = (height / cell_h).max(1);

    Ok(Atlas {
        cell_w,
        cell_h,
        first_char,
        count,
        cols,
        rows,
        width,
        height,
        pixels: bytes[pos..].to_vec(),
    })
}

fn next_line<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    if *pos >= bytes.len() {
        return None;
    }
    let start = *pos;
    while *pos < bytes.len() && bytes[*pos] != b'\n' {
        *pos += 1;
    }
    let end = *pos;
    if *pos < bytes.len() && bytes[*pos] == b'\n' {
        *pos += 1;
    }
    let slice = &bytes[start..end];
    let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
    std::str::from_utf8(trimmed).ok()
}

fn next_non_comment_line<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    while let Some(line) = next_line(bytes, pos) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return Some(trimmed);
    }
    None
}
