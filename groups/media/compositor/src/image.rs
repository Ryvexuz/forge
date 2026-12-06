//! Linear f32 RGBA buffer, bilinear sampling, Over blend, and stored-deflate PNG codec.

use std::fmt;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[f32; 4]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    InvalidDimensions,
    BufferMismatch,
    CorruptPng(&'static str),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "invalid image dimensions"),
            Self::BufferMismatch => write!(f, "pixel buffer size mismatch"),
            Self::CorruptPng(m) => write!(f, "corrupt PNG: {m}"),
        }
    }
}

impl std::error::Error for ImageError {}

impl ImageRgba {
    pub fn filled(width: usize, height: usize, max_dim: usize, rgba: [f32; 4]) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        if rgba.iter().any(|c| !c.is_finite()) {
            return Err(ImageError::BufferMismatch);
        }
        Ok(Self {
            width,
            height,
            pixels: vec![rgba; width * height],
        })
    }

    pub fn from_pixels(width: usize, height: usize, max_dim: usize, pixels: Vec<[f32; 4]>) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(ImageError::InvalidDimensions);
        }
        if pixels.len() != width * height || pixels.iter().any(|p| p.iter().any(|c| !c.is_finite())) {
            return Err(ImageError::BufferMismatch);
        }
        Ok(Self { width, height, pixels })
    }

    #[must_use]
    pub fn get(&self, x: usize, y: usize) -> [f32; 4] {
        self.pixels[y * self.width + x]
    }

    #[must_use]
    pub fn sample_bilinear(&self, x: f64, y: f64) -> [f32; 4] {
        if x < -0.5 || y < -0.5 || x > (self.width as f64 - 0.5) || y > (self.height as f64 - 0.5) {
            return [0.0, 0.0, 0.0, 0.0];
        }
        let fx = x.clamp(0.0, (self.width - 1) as f64);
        let fy = y.clamp(0.0, (self.height - 1) as f64);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = (fx - x0 as f64) as f32;
        let ty = (fy - y0 as f64) as f32;
        let p00 = self.get(x0, y0);
        let p10 = self.get(x1, y0);
        let p01 = self.get(x0, y1);
        let p11 = self.get(x1, y1);
        let mut out = [0.0_f32; 4];
        for c in 0..4 {
            let a = p00[c] * (1.0 - tx) + p10[c] * tx;
            let b = p01[c] * (1.0 - tx) + p11[c] * tx;
            out[c] = a * (1.0 - ty) + b * ty;
        }
        out
    }

    #[must_use]
    pub fn luma(&self, x: usize, y: usize) -> f64 {
        let p = self.get(x, y);
        0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
    }

    pub fn composite_over(&self, fg: &Self, dx: f64, dy: f64) -> Result<Self, ImageError> {
        if self.width != fg.width || self.height != fg.height {
            return Err(ImageError::InvalidDimensions);
        }
        let mut out = Vec::with_capacity(self.pixels.len());
        for y in 0..self.height {
            for x in 0..self.width {
                let bgp = self.get(x, y);
                let fgp = fg.sample_bilinear(x as f64 - dx, y as f64 - dy);
                let a = fgp[3].clamp(0.0, 1.0);
                out.push([
                    (fgp[0] * a + bgp[0] * (1.0 - a)).clamp(0.0, 1.0),
                    (fgp[1] * a + bgp[1] * (1.0 - a)).clamp(0.0, 1.0),
                    (fgp[2] * a + bgp[2] * (1.0 - a)).clamp(0.0, 1.0),
                    (a + bgp[3] * (1.0 - a)).clamp(0.0, 1.0),
                ]);
            }
        }
        Ok(Self {
            width: self.width,
            height: self.height,
            pixels: out,
        })
    }

    #[must_use]
    pub fn to_rgba8(&self) -> Vec<[u8; 4]> {
        self.pixels
            .iter()
            .map(|p| {
                [
                    (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                ]
            })
            .collect()
    }
}

#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[must_use]
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[must_use]
fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1_u32, 0_u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

pub fn encode_png(img: &ImageRgba) -> Vec<u8> {
    let rgba8 = img.to_rgba8();
    let mut scan = Vec::with_capacity(img.height * (1 + img.width * 4));
    for y in 0..img.height {
        scan.push(0);
        for x in 0..img.width {
            scan.extend_from_slice(&rgba8[y * img.width + x]);
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let mut off = 0;
    while off < scan.len() {
        let take = (scan.len() - off).min(65535);
        zlib.push(u8::from(off + take == scan.len()));
        let len16 = take as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&scan[off..off + take]);
        off += take;
    }
    zlib.extend_from_slice(&adler32(&scan).to_be_bytes());

    let mut out = PNG_SIG.to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(img.width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(img.height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &zlib);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[u8; 4]>), ImageError> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIG {
        return Err(ImageError::CorruptPng("bad signature"));
    }
    let mut pos = 8;
    let (mut w, mut h) = (0_usize, 0_usize);
    let mut zlib = Vec::new();
    let (mut ihdr, mut iend) = (false, false);
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + 8 + len > bytes.len() {
            return Err(ImageError::CorruptPng("truncated chunk"));
        }
        let kind: [u8; 4] = bytes[pos..pos + 4].try_into().unwrap();
        let data = &bytes[pos + 4..pos + 4 + len];
        let ecrc = u32::from_be_bytes(bytes[pos + 4 + len..pos + 8 + len].try_into().unwrap());
        if crc32(&bytes[pos..pos + 4 + len]) != ecrc {
            return Err(ImageError::CorruptPng("CRC mismatch"));
        }
        pos += 8 + len;
        match &kind {
            b"IHDR" => {
                if data.len() != 13 || data[8] != 8 || data[9] != 6 {
                    return Err(ImageError::CorruptPng("unsupported IHDR"));
                }
                w = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
                h = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
                ihdr = true;
            }
            b"IDAT" => zlib.extend_from_slice(data),
            b"IEND" => {
                iend = true;
                break;
            }
            _ => {}
        }
    }
    if !ihdr || !iend || w == 0 || h == 0 || zlib.len() < 6 {
        return Err(ImageError::CorruptPng("missing chunks"));
    }
    let mut zp = 2;
    let mut raw = Vec::new();
    while zp + 5 <= zlib.len() - 4 {
        let bfinal = zlib[zp] & 1;
        if (zlib[zp] >> 1) & 3 != 0 {
            return Err(ImageError::CorruptPng("unsupported compression"));
        }
        let blen = u16::from_le_bytes([zlib[zp + 1], zlib[zp + 2]]) as usize;
        let bnlen = u16::from_le_bytes([zlib[zp + 3], zlib[zp + 4]]);
        if (blen as u16) != !bnlen {
            return Err(ImageError::CorruptPng("stored len mismatch"));
        }
        zp += 5;
        if zp + blen > zlib.len() - 4 {
            return Err(ImageError::CorruptPng("truncated deflate"));
        }
        raw.extend_from_slice(&zlib[zp..zp + blen]);
        zp += blen;
        if bfinal == 1 {
            break;
        }
    }
    if adler32(&raw) != u32::from_be_bytes(zlib[zlib.len() - 4..].try_into().unwrap()) {
        return Err(ImageError::CorruptPng("Adler32 mismatch"));
    }
    let stride = 1 + w * 4;
    if raw.len() != h * stride {
        return Err(ImageError::CorruptPng("scanline mismatch"));
    }
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        if raw[y * stride] != 0 {
            return Err(ImageError::CorruptPng("bad filter"));
        }
        for x in 0..w {
            let i = y * stride + 1 + x * 4;
            px.push([raw[i], raw[i + 1], raw[i + 2], raw[i + 3]]);
        }
    }
    Ok((w, h, px))
}

fn write_chunk(dst: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let s = dst.len();
    dst.extend_from_slice(kind);
    dst.extend_from_slice(data);
    dst.extend_from_slice(&crc32(&dst[s..]).to_be_bytes());
}
