//! PNG decoder: IHDR, PLTE, tRNS, IDAT, Adam7, 1/2/4/8/16-bit samples.

use foundation::hash::crc32;

use crate::error::{Error, malformed, unsupported};
use crate::exif::orientation_from_exif;
use crate::inflate::zlib_inflate;
use crate::limits::Limits;
use crate::picture::{Color, Depth, Picture};

const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

struct Header {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
}

/// Decode a PNG. Palette images expand to RGB or RGBA. Sub-byte greys expand to 8-bit.
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<(Picture, Option<u16>), Error> {
    if bytes.len() < 8 || &bytes[..8] != SIG {
        return Err(malformed("missing PNG signature"));
    }
    let mut pos = 8;
    let mut header: Option<Header> = None;
    let mut palette: Vec<u8> = Vec::new();
    let mut trns: Option<Vec<u8>> = None;
    let mut idat = Vec::new();
    let mut orientation = None;
    let mut saw_iend = false;
    let mut saw_idat = false;

    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err(malformed("PNG chunk header truncated"));
        }
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
        pos += 8;
        let end = pos
            .checked_add(len)
            .and_then(|p| p.checked_add(4))
            .ok_or_else(|| malformed("PNG chunk length overflow"))?;
        if end > bytes.len() {
            return Err(malformed("PNG chunk truncated"));
        }
        let data = &bytes[pos..pos + len];
        let expect = u32::from_be_bytes(bytes[pos + len..end].try_into().unwrap());
        let mut crc_in = Vec::with_capacity(4 + len);
        crc_in.extend_from_slice(&kind);
        crc_in.extend_from_slice(data);
        if crc32(&crc_in) != expect {
            // As the old decoder did, refuse a damaged critical chunk and skip a
            // damaged ancillary one, except tRNS, which it read before the CRC.
            if kind[0] & 0x20 == 0 {
                return Err(malformed(format!(
                    "CRC mismatch in chunk {}",
                    String::from_utf8_lossy(&kind)
                )));
            }
            if kind != *b"tRNS" {
                pos = end;
                continue;
            }
        }
        pos = end;
        match &kind {
            b"IHDR" => {
                if header.is_some() || data.len() != 13 {
                    return Err(malformed("bad IHDR"));
                }
                let width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                let height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                let bit_depth = data[8];
                let color_type = data[9];
                if data[10] != 0 || data[11] != 0 {
                    return Err(malformed("unsupported PNG compression or filter method"));
                }
                if data[12] > 1 {
                    return Err(malformed("unsupported PNG interlace method"));
                }
                check_combo(bit_depth, color_type)?;
                header = Some(Header {
                    width,
                    height,
                    bit_depth,
                    color_type,
                    interlace: data[12],
                });
            }
            b"PLTE" => {
                if data.is_empty() || !data.len().is_multiple_of(3) || data.len() > 768 {
                    return Err(malformed("bad PLTE"));
                }
                palette = data.to_vec();
            }
            b"tRNS" => trns = Some(data.to_vec()),
            b"eXIf" => {
                orientation = orientation_from_exif(data).ok().flatten();
            }
            b"IDAT" => {
                if header.is_none() {
                    return Err(malformed("IDAT before IHDR"));
                }
                saw_idat = true;
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {
                if kind[0] & 0x20 == 0 && kind != *b"IHDR" {
                    // Unknown critical chunk.
                    return Err(unsupported(format!(
                        "critical chunk {}",
                        String::from_utf8_lossy(&kind)
                    )));
                }
            }
        }
    }
    if !saw_iend || !saw_idat {
        return Err(malformed("PNG missing IDAT or IEND"));
    }
    let header = header.ok_or_else(|| malformed("PNG missing IHDR"))?;
    if header.color_type == 3 && palette.is_empty() {
        return Err(malformed("indexed PNG missing PLTE"));
    }

    let channels_raw = raw_channels(header.color_type);
    let bits_pp = usize::from(header.bit_depth) * channels_raw;
    let bpp_filter = bits_pp.div_ceil(8).max(1);
    let sample_bytes = if header.bit_depth == 16 { 2 } else { 1 };

    // Native output after expand: 16-bit stays 16-bit; everything else becomes 8-bit.
    let out_bpp = planned_bpp(&header, trns.as_deref());
    limits.check(header.width, header.height, out_bpp)?;
    let inflated_cap = inflated_size(&header, channels_raw)?;
    // Each scanline also carries a filter byte, at most two per row with Adam7.
    let filter_bytes = (header.height as usize).saturating_mul(2).saturating_add(7);
    if inflated_cap > limits.max_bytes.saturating_add(filter_bytes) {
        return Err(crate::error::limit("PNG inflated size exceeds limit"));
    }

    let raw = zlib_inflate(&idat, inflated_cap.max(1))?;
    if raw.len() != inflated_cap {
        return Err(malformed(format!(
            "PNG inflated size {} != expected {inflated_cap}",
            raw.len()
        )));
    }

    let format = PassFormat {
        bits_pp,
        bpp_filter,
        bit_depth: header.bit_depth,
        channels: channels_raw,
        sample_bytes,
        full_width: header.width as usize,
    };
    let mut native =
        vec![
            0_u8;
            (header.width as usize) * (header.height as usize) * channels_raw * sample_bytes
        ];
    if header.interlace == 0 {
        decode_pass(
            &raw,
            0,
            &format,
            PassLayout {
                width: header.width as usize,
                height: header.height as usize,
                x0: 0,
                y0: 0,
                dx: 1,
                dy: 1,
            },
            &mut native,
        )?;
    } else {
        let mut offset = 0;
        const PASSES: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        for (x0, y0, dx, dy) in PASSES {
            let pw = pass_size(header.width as usize, x0, dx);
            let ph = pass_size(header.height as usize, y0, dy);
            if pw == 0 || ph == 0 {
                continue;
            }
            let row_bytes = (pw * bits_pp).div_ceil(8);
            let pass_len = ph * (1 + row_bytes);
            if offset + pass_len > raw.len() {
                return Err(malformed("Adam7 pass truncated"));
            }
            decode_pass(
                &raw[offset..offset + pass_len],
                0,
                &format,
                PassLayout {
                    width: pw,
                    height: ph,
                    x0,
                    y0,
                    dx,
                    dy,
                },
                &mut native,
            )?;
            offset += pass_len;
        }
    }

    let picture = expand(
        &header,
        &native,
        sample_bytes,
        channels_raw,
        &palette,
        trns.as_deref(),
    )?;
    Ok((picture, orientation))
}

fn planned_bpp(header: &Header, trns: Option<&[u8]>) -> usize {
    let depth = if header.bit_depth == 16 { 2 } else { 1 };
    let channels = match header.color_type {
        0 => {
            if trns.is_some_and(|t| t.len() == 2) {
                2
            } else {
                1
            }
        }
        2 => {
            if trns.is_some_and(|t| t.len() == 6) {
                4
            } else {
                3
            }
        }
        3 => {
            if trns.is_some() {
                4
            } else {
                3
            }
        }
        4 => 2,
        6 => 4,
        _ => 4,
    };
    channels * depth
}

fn check_combo(bit_depth: u8, color_type: u8) -> Result<(), Error> {
    let ok = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(malformed(format!(
            "invalid PNG bit depth {bit_depth} for color type {color_type}"
        )))
    }
}

fn raw_channels(color_type: u8) -> usize {
    match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    }
}

fn inflated_size(header: &Header, channels: usize) -> Result<usize, Error> {
    let bits_pp = usize::from(header.bit_depth) * channels;
    let w = header.width as usize;
    let h = header.height as usize;
    if header.interlace == 0 {
        let row = (w * bits_pp).div_ceil(8);
        h.checked_mul(1 + row)
            .ok_or_else(|| malformed("PNG size overflow"))
    } else {
        const PASSES: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut total = 0_usize;
        for (x0, y0, dx, dy) in PASSES {
            let pw = pass_size(w, x0, dx);
            let ph = pass_size(h, y0, dy);
            if pw == 0 || ph == 0 {
                continue;
            }
            let row = (pw * bits_pp).div_ceil(8);
            total = total
                .checked_add(ph * (1 + row))
                .ok_or_else(|| malformed("PNG size overflow"))?;
        }
        Ok(total)
    }
}

fn pass_size(full: usize, start: usize, step: usize) -> usize {
    if full <= start {
        0
    } else {
        (full - start).div_ceil(step)
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let ia = i32::from(a);
    let ib = i32::from(b);
    let ic = i32::from(c);
    let p = ia + ib - ic;
    let pa = (p - ia).abs();
    let pb = (p - ib).abs();
    let pc = (p - ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

struct PassFormat {
    bits_pp: usize,
    bpp_filter: usize,
    bit_depth: u8,
    channels: usize,
    sample_bytes: usize,
    full_width: usize,
}

struct PassLayout {
    width: usize,
    height: usize,
    x0: usize,
    y0: usize,
    dx: usize,
    dy: usize,
}

fn decode_pass(
    raw: &[u8],
    mut offset: usize,
    format: &PassFormat,
    pass: PassLayout,
    native: &mut [u8],
) -> Result<(), Error> {
    let &PassFormat {
        bits_pp,
        bpp_filter,
        bit_depth,
        channels,
        sample_bytes,
        full_width,
    } = format;
    let PassLayout {
        width,
        height,
        x0,
        y0,
        dx,
        dy,
    } = pass;
    let row_bytes = (width * bits_pp).div_ceil(8);
    let mut prev = vec![0_u8; row_bytes];
    let mut cur = vec![0_u8; row_bytes];
    for row in 0..height {
        if offset >= raw.len() {
            return Err(malformed("PNG scanline missing"));
        }
        let filter = raw[offset];
        offset += 1;
        if offset + row_bytes > raw.len() {
            return Err(malformed("PNG scanline truncated"));
        }
        cur.copy_from_slice(&raw[offset..offset + row_bytes]);
        offset += row_bytes;
        for i in 0..row_bytes {
            let a = if i >= bpp_filter {
                cur[i - bpp_filter]
            } else {
                0
            };
            let b = prev[i];
            let c = if i >= bpp_filter {
                prev[i - bpp_filter]
            } else {
                0
            };
            cur[i] = match filter {
                0 => cur[i],
                1 => cur[i].wrapping_add(a),
                2 => cur[i].wrapping_add(b),
                3 => cur[i].wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                4 => cur[i].wrapping_add(paeth(a, b, c)),
                _ => return Err(malformed(format!("unsupported PNG filter {filter}"))),
            };
        }
        for x in 0..width {
            let dest_x = x0 + x * dx;
            let dest_y = y0 + row * dy;
            for ch in 0..channels {
                let sample = read_sample(&cur, x * channels + ch, bit_depth);
                let di = ((dest_y * full_width + dest_x) * channels + ch) * sample_bytes;
                if sample_bytes == 2 {
                    native[di] = (sample >> 8) as u8;
                    native[di + 1] = sample as u8;
                } else {
                    native[di] = sample as u8;
                }
            }
        }
        prev.copy_from_slice(&cur);
    }
    Ok(())
}

fn read_sample(row: &[u8], index: usize, bit_depth: u8) -> u16 {
    match bit_depth {
        16 => {
            let at = index * 2;
            u16::from_be_bytes([row[at], row[at + 1]])
        }
        8 => u16::from(row[index]),
        4 => {
            let b = row[index / 2];
            let shift = if index.is_multiple_of(2) { 4 } else { 0 };
            u16::from((b >> shift) & 0x0f)
        }
        2 => {
            let b = row[index / 4];
            let shift = 6 - (index % 4) * 2;
            u16::from((b >> shift) & 0x03)
        }
        1 => {
            let b = row[index / 8];
            let shift = 7 - (index % 8);
            u16::from((b >> shift) & 0x01)
        }
        _ => 0,
    }
}

fn scale_subbyte(sample: u16, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => {
            if sample == 0 {
                0
            } else {
                255
            }
        }
        2 => (sample * 85) as u8,
        4 => (sample * 17) as u8,
        _ => sample as u8,
    }
}

fn expand(
    header: &Header,
    native: &[u8],
    sample_bytes: usize,
    channels_raw: usize,
    palette: &[u8],
    trns: Option<&[u8]>,
) -> Result<Picture, Error> {
    let w = header.width as usize;
    let h = header.height as usize;
    let n = w * h;
    let mut out_color;
    let out_depth = if header.bit_depth == 16 {
        Depth::U16
    } else {
        Depth::U8
    };
    if header.bit_depth == 16 {
        out_color = match header.color_type {
            0 => Color::Grey,
            2 => Color::Rgb,
            4 => Color::GreyAlpha,
            6 => Color::Rgba,
            _ => return Err(malformed("16-bit indexed PNG")),
        };
        // tRNS on 16-bit truecolor/grey is uncommon; image crate keeps original type unless EXPAND.
        // image PNG decoder uses EXPAND which does NOT apply tRNS to 16-bit? EXPAND expands tRNS.
        // png crate EXPAND: tRNS to alpha. For 16-bit, tRNS is 16-bit values.
        if let Some(trns) = trns {
            match header.color_type {
                0 if trns.len() == 2 => {
                    out_color = Color::GreyAlpha;
                }
                2 if trns.len() == 6 => {
                    out_color = Color::Rgba;
                }
                _ => {}
            }
        }
        let ch = out_color.channels();
        let mut data = vec![0_u8; n * ch * 2];
        let key = trns.map(|t| {
            t.as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c))
                .collect::<Vec<_>>()
        });
        for i in 0..n {
            let src = i * channels_raw;
            let read = |c: usize| {
                let at = (src + c) * 2;
                u16::from_be_bytes([native[at], native[at + 1]])
            };
            let px: Vec<u16> = match (header.color_type, out_color) {
                (0, Color::Grey) => vec![read(0)],
                (0, Color::GreyAlpha) => {
                    let y = read(0);
                    let a = if key.as_ref().is_some_and(|k| k[0] == y) {
                        0
                    } else {
                        65535
                    };
                    vec![y, a]
                }
                (2, Color::Rgb) => vec![read(0), read(1), read(2)],
                (2, Color::Rgba) => {
                    let rgb = [read(0), read(1), read(2)];
                    let a = if key.as_ref().is_some_and(|k| k.as_slice() == rgb) {
                        0
                    } else {
                        65535
                    };
                    vec![rgb[0], rgb[1], rgb[2], a]
                }
                (4, _) => vec![read(0), read(1)],
                (6, _) => vec![read(0), read(1), read(2), read(3)],
                _ => return Err(malformed("bad 16-bit PNG layout")),
            };
            for (c, v) in px.iter().enumerate() {
                let at = (i * ch + c) * 2;
                data[at..at + 2].copy_from_slice(&v.to_ne_bytes());
            }
        }
        return Picture::new(header.width, header.height, out_color, out_depth, data);
    }

    // 8-bit and below: expand to 8-bit.
    let _ = sample_bytes;
    out_color = match header.color_type {
        0 => Color::Grey,
        2 => Color::Rgb,
        3 => {
            if trns.is_some() {
                Color::Rgba
            } else {
                Color::Rgb
            }
        }
        4 => Color::GreyAlpha,
        6 => Color::Rgba,
        _ => return Err(malformed("bad color type")),
    };
    if header.color_type == 0
        && let Some(trns) = trns
        && trns.len() == 2
    {
        out_color = Color::GreyAlpha;
    }
    if header.color_type == 2
        && let Some(trns) = trns
        && trns.len() == 6
    {
        out_color = Color::Rgba;
    }
    let ch = out_color.channels();
    let mut data = vec![0_u8; n * ch];
    let tgrey = trns.and_then(|t| {
        if header.color_type == 0 && t.len() == 2 {
            Some(t[1]) // 8-bit grey tRNS is 2 bytes, low byte used after expand? PNG spec: 2 bytes even for <16
        } else {
            None
        }
    });
    // For bit depth < 16, tRNS grey/rgb samples are 2-byte and compared after scaling? Spec: sample values.
    let tgrey_raw = trns.and_then(|t| {
        if header.color_type == 0 && t.len() == 2 {
            Some(u16::from_be_bytes([t[0], t[1]]))
        } else {
            None
        }
    });
    let trgb = trns.and_then(|t| {
        if header.color_type == 2 && t.len() == 6 {
            Some([
                u16::from_be_bytes([t[0], t[1]]),
                u16::from_be_bytes([t[2], t[3]]),
                u16::from_be_bytes([t[4], t[5]]),
            ])
        } else {
            None
        }
    });
    let _ = tgrey;

    for i in 0..n {
        let src = i * channels_raw;
        match header.color_type {
            0 => {
                let raw = u16::from(native[src]);
                let y = if header.bit_depth < 8 {
                    scale_subbyte(raw, header.bit_depth)
                } else {
                    raw as u8
                };
                if out_color == Color::GreyAlpha {
                    data[i * 2] = y;
                    let key = tgrey_raw.unwrap_or(0);
                    let raw_key = if header.bit_depth < 8 {
                        key
                    } else {
                        u16::from(key as u8)
                    };
                    data[i * 2 + 1] =
                        if raw == raw_key || (header.bit_depth == 8 && u16::from(y) == key) {
                            0
                        } else {
                            255
                        };
                    // For 8-bit, tRNS low byte is the key.
                    if header.bit_depth == 8 {
                        data[i * 2 + 1] = if y == trns.unwrap()[1] { 0 } else { 255 };
                    } else {
                        data[i * 2 + 1] = if raw == tgrey_raw.unwrap_or(999) {
                            0
                        } else {
                            255
                        };
                    }
                } else {
                    data[i] = y;
                }
            }
            2 => {
                let r = native[src];
                let g = native[src + 1];
                let b = native[src + 2];
                if out_color == Color::Rgba {
                    data[i * 4] = r;
                    data[i * 4 + 1] = g;
                    data[i * 4 + 2] = b;
                    let key = trgb.unwrap();
                    data[i * 4 + 3] = if u16::from(r) == key[0]
                        && u16::from(g) == key[1]
                        && u16::from(b) == key[2]
                    {
                        0
                    } else {
                        255
                    };
                } else {
                    data[i * 3] = r;
                    data[i * 3 + 1] = g;
                    data[i * 3 + 2] = b;
                }
            }
            3 => {
                let idx = if header.bit_depth < 8 {
                    // packed indices already unpacked into native as raw index values
                    native[src] as usize
                } else {
                    native[src] as usize
                };
                // An index past the palette is opaque black.
                let (r, g, b) = match palette.get(idx * 3..idx * 3 + 3) {
                    Some(c) => (c[0], c[1], c[2]),
                    None => (0, 0, 0),
                };
                if out_color == Color::Rgba {
                    data[i * 4] = r;
                    data[i * 4 + 1] = g;
                    data[i * 4 + 2] = b;
                    // A tRNS longer than the palette is ignored as a whole.
                    data[i * 4 + 3] = trns
                        .filter(|t| t.len() <= palette.len() / 3)
                        .and_then(|t| t.get(idx).copied())
                        .unwrap_or(255);
                } else {
                    data[i * 3] = r;
                    data[i * 3 + 1] = g;
                    data[i * 3 + 2] = b;
                }
            }
            4 => {
                data[i * 2] = native[src];
                data[i * 2 + 1] = native[src + 1];
            }
            6 => {
                data[i * 4..i * 4 + 4].copy_from_slice(&native[src..src + 4]);
            }
            _ => return Err(malformed("bad color type")),
        }
    }
    Picture::new(header.width, header.height, out_color, Depth::U8, data)
}
