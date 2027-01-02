//! BMP decoder: BITMAPINFOHEADER and later, palettes, 16/24/32-bit, RLE4/RLE8.

use crate::error::{Error, malformed, unsupported};
use crate::limits::Limits;
use crate::picture::{Color, Depth, Picture};

/// Decode a BMP file into 8-bit RGB or RGBA.
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<Picture, Error> {
    if bytes.len() < 14 + 12 || &bytes[..2] != b"BM" {
        return Err(malformed("missing BMP signature"));
    }
    let pixel_off = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let dib = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
    if dib < 12 {
        return Err(malformed("BMP DIB header too small"));
    }
    if 14 + dib as usize > bytes.len() {
        return Err(malformed("BMP DIB header truncated"));
    }

    let (width, height_raw, planes, bpp, compression, clr_used, masks, header_len) = if dib == 12 {
        let w = u16::from_le_bytes(bytes[18..20].try_into().unwrap()) as i32;
        let h = u16::from_le_bytes(bytes[20..22].try_into().unwrap()) as i32;
        let planes = u16::from_le_bytes(bytes[22..24].try_into().unwrap());
        let bpp = u16::from_le_bytes(bytes[24..26].try_into().unwrap());
        (w, h, planes, bpp, 0_u32, 0_u32, None, 12_usize)
    } else {
        if dib < 40 {
            return Err(unsupported(format!("BMP DIB header size {dib}")));
        }
        let w = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
        let h = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
        let planes = u16::from_le_bytes(bytes[26..28].try_into().unwrap());
        let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
        let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
        let clr_used = u32::from_le_bytes(bytes[46..50].try_into().unwrap());
        let masks = if compression == 3 || compression == 6 {
            let (r, g, b, a) = if dib >= 52 {
                (
                    u32::from_le_bytes(bytes[54..58].try_into().unwrap()),
                    u32::from_le_bytes(bytes[58..62].try_into().unwrap()),
                    u32::from_le_bytes(bytes[62..66].try_into().unwrap()),
                    if dib >= 56 {
                        u32::from_le_bytes(bytes[66..70].try_into().unwrap())
                    } else {
                        0
                    },
                )
            } else if pixel_off >= 14 + 40 + 12 {
                (
                    u32::from_le_bytes(bytes[54..58].try_into().unwrap()),
                    u32::from_le_bytes(bytes[58..62].try_into().unwrap()),
                    u32::from_le_bytes(bytes[62..66].try_into().unwrap()),
                    0,
                )
            } else {
                return Err(malformed("BMP bitfields masks missing"));
            };
            Some((r, g, b, a))
        } else {
            None
        };
        (
            w,
            h,
            planes,
            bpp,
            compression,
            clr_used,
            masks,
            dib as usize,
        )
    };

    if planes != 1 {
        return Err(malformed("BMP planes must be 1"));
    }
    if width <= 0 {
        return Err(malformed("BMP width must be positive"));
    }
    let top_down = height_raw < 0;
    let height = height_raw.unsigned_abs();
    let width = width as u32;
    if height == 0 {
        return Err(malformed("BMP height must be non-zero"));
    }

    let has_alpha = matches!(bpp, 32) || masks.is_some_and(|m| m.3 != 0);
    let color = if has_alpha { Color::Rgba } else { Color::Rgb };
    limits.check(width, height, color.channels())?;

    let palette_count = if bpp <= 8 {
        let max = 1_u32 << bpp;
        if clr_used == 0 {
            max
        } else {
            clr_used.min(max)
        }
    } else {
        0
    };
    let palette_bytes = if dib == 12 { 3 } else { 4 };
    let palette_off = 14 + header_len + if compression == 3 && dib == 40 { 12 } else { 0 };
    let mut palette = Vec::new();
    if palette_count > 0 {
        let need = palette_off + palette_count as usize * palette_bytes;
        if need > bytes.len() {
            return Err(malformed("BMP palette truncated"));
        }
        for i in 0..palette_count as usize {
            let at = palette_off + i * palette_bytes;
            palette.push([bytes[at + 2], bytes[at + 1], bytes[at], 255]);
        }
    }

    if pixel_off > bytes.len() {
        return Err(malformed("BMP pixel offset past end"));
    }
    let pixels = &bytes[pixel_off..];
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0_u8; w * h * 4];

    match (bpp, compression) {
        (1 | 4 | 8, 0) => decode_indexed(pixels, w, h, bpp, &palette, top_down, &mut rgba)?,
        (8, 1) => decode_rle8(pixels, w, h, &palette, top_down, &mut rgba)?,
        (4, 2) => decode_rle4(pixels, w, h, &palette, top_down, &mut rgba)?,
        (16, 0) => decode_rgb16(pixels, w, h, top_down, 0x7c00, 0x03e0, 0x001f, &mut rgba)?,
        (16, 3) => {
            let (r, g, b, _) = masks.unwrap();
            decode_rgb16(pixels, w, h, top_down, r, g, b, &mut rgba)?;
        }
        (24, 0) => decode_rgb24(pixels, w, h, top_down, &mut rgba)?,
        (32, 0) => decode_rgb32(pixels, w, h, top_down, false, &mut rgba)?,
        (32, 3) => {
            let (r, g, b, a) = masks.unwrap();
            decode_bitfields32(pixels, w, h, top_down, r, g, b, a, &mut rgba)?;
        }
        _ => {
            return Err(unsupported(format!(
                "BMP bit depth {bpp} compression {compression}"
            )));
        }
    }

    let mut data = Vec::with_capacity(w * h * color.channels());
    for px in rgba.chunks_exact(4) {
        if color == Color::Rgba {
            data.extend_from_slice(px);
        } else {
            data.extend_from_slice(&px[..3]);
        }
    }
    Picture::new(width, height, color, Depth::U8, data)
}

fn row_dst(y: usize, h: usize, top_down: bool) -> usize {
    if top_down { y } else { h - 1 - y }
}

fn decode_indexed(
    pixels: &[u8],
    w: usize,
    h: usize,
    bpp: u16,
    palette: &[[u8; 4]],
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let row_bits = w * bpp as usize;
    let stride = row_bits.div_ceil(32) * 4;
    if pixels.len() < stride * h {
        return Err(malformed("BMP pixel data truncated"));
    }
    for y in 0..h {
        let row = &pixels[y * stride..y * stride + stride];
        let dy = row_dst(y, h, top_down);
        for x in 0..w {
            let idx = match bpp {
                8 => row[x] as usize,
                4 => {
                    let b = row[x / 2];
                    if x % 2 == 0 {
                        (b >> 4) as usize
                    } else {
                        (b & 0x0f) as usize
                    }
                }
                1 => {
                    let b = row[x / 8];
                    ((b >> (7 - (x % 8))) & 1) as usize
                }
                _ => 0,
            };
            let color = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
            let at = (dy * w + x) * 4;
            rgba[at..at + 4].copy_from_slice(&color);
        }
    }
    Ok(())
}

fn decode_rle8(
    pixels: &[u8],
    w: usize,
    h: usize,
    palette: &[[u8; 4]],
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let mut i = 0;
    let mut x = 0;
    let mut y = 0;
    while i < pixels.len() && y < h {
        let a = pixels[i];
        i += 1;
        if a > 0 {
            if i >= pixels.len() {
                return Err(malformed("BMP RLE8 truncated"));
            }
            let idx = pixels[i] as usize;
            i += 1;
            let color = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
            for _ in 0..a {
                if x < w && y < h {
                    put(rgba, w, h, x, y, top_down, color);
                }
                x += 1;
            }
        } else {
            if i >= pixels.len() {
                return Err(malformed("BMP RLE8 truncated"));
            }
            let b = pixels[i];
            i += 1;
            match b {
                0 => {
                    x = 0;
                    y += 1;
                }
                1 => return Ok(()),
                2 => {
                    if i + 1 >= pixels.len() {
                        return Err(malformed("BMP RLE delta truncated"));
                    }
                    x += pixels[i] as usize;
                    y += pixels[i + 1] as usize;
                    i += 2;
                }
                n => {
                    let n = n as usize;
                    if i + n > pixels.len() {
                        return Err(malformed("BMP RLE8 absolute truncated"));
                    }
                    for k in 0..n {
                        let idx = pixels[i + k] as usize;
                        let color = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                        if x < w && y < h {
                            put(rgba, w, h, x, y, top_down, color);
                        }
                        x += 1;
                    }
                    i += n;
                    if n % 2 == 1 {
                        i += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

fn decode_rle4(
    pixels: &[u8],
    w: usize,
    h: usize,
    palette: &[[u8; 4]],
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let mut i = 0;
    let mut x = 0;
    let mut y = 0;
    while i < pixels.len() && y < h {
        let a = pixels[i];
        i += 1;
        if a > 0 {
            if i >= pixels.len() {
                return Err(malformed("BMP RLE4 truncated"));
            }
            let pair = pixels[i];
            i += 1;
            let hi = (pair >> 4) as usize;
            let lo = (pair & 0x0f) as usize;
            for k in 0..a as usize {
                let idx = if k % 2 == 0 { hi } else { lo };
                let color = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                if x < w && y < h {
                    put(rgba, w, h, x, y, top_down, color);
                }
                x += 1;
            }
        } else {
            if i >= pixels.len() {
                return Err(malformed("BMP RLE4 truncated"));
            }
            let b = pixels[i];
            i += 1;
            match b {
                0 => {
                    x = 0;
                    y += 1;
                }
                1 => return Ok(()),
                2 => {
                    if i + 1 >= pixels.len() {
                        return Err(malformed("BMP RLE delta truncated"));
                    }
                    x += pixels[i] as usize;
                    y += pixels[i + 1] as usize;
                    i += 2;
                }
                n => {
                    let n = n as usize;
                    let bytes = n.div_ceil(2);
                    if i + bytes > pixels.len() {
                        return Err(malformed("BMP RLE4 absolute truncated"));
                    }
                    for k in 0..n {
                        let pair = pixels[i + k / 2];
                        let idx = if k % 2 == 0 {
                            (pair >> 4) as usize
                        } else {
                            (pair & 0x0f) as usize
                        };
                        let color = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                        if x < w && y < h {
                            put(rgba, w, h, x, y, top_down, color);
                        }
                        x += 1;
                    }
                    i += bytes;
                    if bytes % 2 == 1 {
                        i += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

fn put(rgba: &mut [u8], w: usize, h: usize, x: usize, y: usize, top_down: bool, color: [u8; 4]) {
    let dy = row_dst(y, h, top_down);
    let at = (dy * w + x) * 4;
    rgba[at..at + 4].copy_from_slice(&color);
}

fn decode_rgb24(
    pixels: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let stride = (w * 3).div_ceil(4) * 4;
    if pixels.len() < stride * h {
        return Err(malformed("BMP pixel data truncated"));
    }
    for y in 0..h {
        let row = &pixels[y * stride..];
        let dy = row_dst(y, h, top_down);
        for x in 0..w {
            let at = (dy * w + x) * 4;
            rgba[at] = row[x * 3 + 2];
            rgba[at + 1] = row[x * 3 + 1];
            rgba[at + 2] = row[x * 3];
            rgba[at + 3] = 255;
        }
    }
    Ok(())
}

fn decode_rgb32(
    pixels: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    use_alpha: bool,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let stride = w * 4;
    if pixels.len() < stride * h {
        return Err(malformed("BMP pixel data truncated"));
    }
    // Match image crate: 32-bit BI_RGB is RGBA when any alpha is non-zero, else RGB with alpha 255.
    let mut any_alpha = false;
    if !use_alpha {
        for px in pixels[..stride * h].chunks_exact(4) {
            if px[3] != 0 {
                any_alpha = true;
                break;
            }
        }
    }
    for y in 0..h {
        let row = &pixels[y * stride..];
        let dy = row_dst(y, h, top_down);
        for x in 0..w {
            let at = (dy * w + x) * 4;
            rgba[at] = row[x * 4 + 2];
            rgba[at + 1] = row[x * 4 + 1];
            rgba[at + 2] = row[x * 4];
            rgba[at + 3] = if use_alpha || any_alpha {
                row[x * 4 + 3]
            } else {
                255
            };
        }
    }
    Ok(())
}

fn mask_shift(mask: u32) -> (u32, u32) {
    if mask == 0 {
        return (0, 0);
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    (shift, bits)
}

fn scale_bits(v: u32, bits: u32) -> u8 {
    if bits == 0 {
        0
    } else if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        ((v * 255) / ((1 << bits) - 1)) as u8
    }
}

fn decode_rgb16(
    pixels: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    rm: u32,
    gm: u32,
    bm: u32,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let stride = (w * 2).div_ceil(4) * 4;
    if pixels.len() < stride * h {
        return Err(malformed("BMP pixel data truncated"));
    }
    let (rs, rb) = mask_shift(rm);
    let (gs, gb) = mask_shift(gm);
    let (bs, bb) = mask_shift(bm);
    for y in 0..h {
        let row = &pixels[y * stride..];
        let dy = row_dst(y, h, top_down);
        for x in 0..w {
            let v = u32::from(u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]));
            let at = (dy * w + x) * 4;
            rgba[at] = scale_bits((v & rm) >> rs, rb);
            rgba[at + 1] = scale_bits((v & gm) >> gs, gb);
            rgba[at + 2] = scale_bits((v & bm) >> bs, bb);
            rgba[at + 3] = 255;
        }
    }
    Ok(())
}

fn decode_bitfields32(
    pixels: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    rm: u32,
    gm: u32,
    bm: u32,
    am: u32,
    rgba: &mut [u8],
) -> Result<(), Error> {
    let stride = w * 4;
    if pixels.len() < stride * h {
        return Err(malformed("BMP pixel data truncated"));
    }
    let (rs, rb) = mask_shift(rm);
    let (gs, gb) = mask_shift(gm);
    let (bs, bb) = mask_shift(bm);
    let (as_, ab) = mask_shift(am);
    for y in 0..h {
        let row = &pixels[y * stride..];
        let dy = row_dst(y, h, top_down);
        for x in 0..w {
            let v = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
            let at = (dy * w + x) * 4;
            rgba[at] = scale_bits((v & rm) >> rs, rb);
            rgba[at + 1] = scale_bits((v & gm) >> gs, gb);
            rgba[at + 2] = scale_bits((v & bm) >> bs, bb);
            rgba[at + 3] = if am == 0 {
                255
            } else {
                scale_bits((v & am) >> as_, ab)
            };
        }
    }
    Ok(())
}
