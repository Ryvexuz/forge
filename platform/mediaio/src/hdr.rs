//! Radiance RGBE pictures (`.hdr`), the usual form of an environment that lights a scene.

use std::fmt;

use crate::limits::DecodeLimits;

/// Linear light, top row first.
#[derive(Debug, Clone, PartialEq)]
pub struct HdrImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HdrError {
    Decode(String),
    Unsupported(String),
    LimitsExceeded(String),
}

impl fmt::Display for HdrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(msg) => write!(f, "Radiance HDR decode error: {msg}"),
            Self::Unsupported(msg) => write!(f, "Radiance HDR is not supported: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "Radiance HDR DecodeLimits exceeded: {msg}"),
        }
    }
}

impl std::error::Error for HdrError {}

/// Decodes RGB pictures stored left to right and top to bottom, plain or run-length encoded.
///
/// `EXPOSURE` and colour primaries in the header are left alone, as other real-time tools do.
pub fn decode_hdr(bytes: &[u8], limits: &DecodeLimits) -> Result<HdrImage, HdrError> {
    let broken = |what: &str| HdrError::Decode(what.to_owned());
    let mut rest = bytes;
    let mut line = || {
        let end = rest.iter().position(|&b| b == b'\n')?;
        let text = std::str::from_utf8(&rest[..end]).ok()?;
        rest = &rest[end + 1..];
        Some(text.trim_end_matches('\r'))
    };
    if !line().is_some_and(|l| l.starts_with("#?")) {
        return Err(broken("does not start with #?"));
    }
    loop {
        match line().ok_or_else(|| broken("header has no end"))? {
            "" => break,
            l => {
                if let Some(format) = l.strip_prefix("FORMAT=")
                    && format.trim() != "32-bit_rle_rgbe"
                {
                    return Err(HdrError::Unsupported(format!("format {format}")));
                }
            }
        }
    }
    let size = line().ok_or_else(|| broken("has no size"))?;
    let words: Vec<_> = size.split_whitespace().collect();
    let ["-Y", height, "+X", width] = words[..] else {
        return Err(HdrError::Unsupported(format!("layout {size}")));
    };
    let number = |text: &str| text.parse::<u32>().map_err(|_| broken("bad size"));
    let (width, height) = (number(width)?, number(height)?);
    limits
        .check_dimensions(width, height, size_of::<[f32; 3]>())
        .map_err(HdrError::LimitsExceeded)?;

    let columns = width as usize;
    let mut pixels = Vec::new();
    let mut row = vec![[0_u8; 4]; columns];
    for _ in 0..height {
        rest = decode_row(rest, &mut row).ok_or_else(|| broken("pixels end early"))?;
        pixels.extend(row.iter().map(|&[r, g, b, e]| {
            // The mantissas stand for 0 to 1 and share one exponent. Zero means black.
            let scale = if e == 0 {
                0.0
            } else {
                2.0_f32.powi(i32::from(e) - 136)
            };
            [r, g, b].map(|c| f32::from(c) * scale)
        }));
    }
    Ok(HdrImage {
        width,
        height,
        pixels,
    })
}

/// Fills one row and returns what comes after it.
fn decode_row<'a>(mut data: &'a [u8], row: &mut [[u8; 4]]) -> Option<&'a [u8]> {
    let columns = row.len();
    let packed = matches!(data, [2, 2, hi, lo, ..]
        if (8..0x8000).contains(&columns) && usize::from(*hi) << 8 | usize::from(*lo) == columns);
    if packed {
        data = &data[4..];
        for channel in 0..4 {
            let mut at = 0;
            while at < columns {
                let (&code, tail) = data.split_first()?;
                let (count, step) = if code > 128 {
                    (usize::from(code) - 128, 0)
                } else {
                    (usize::from(code), 1)
                };
                let stored = if step == 0 { 1 } else { count };
                let values = tail.get(..stored)?;
                if count == 0 {
                    return None;
                }
                for (i, texel) in row.get_mut(at..at + count)?.iter_mut().enumerate() {
                    texel[channel] = values[i * step];
                }
                at += count;
                data = &tail[stored..];
            }
        }
        return Some(data);
    }
    // Plain pixels. In the oldest form 1, 1, 1 repeats the one before.
    let mut at = 0;
    let mut shift = 0;
    while at < columns {
        let (texel, tail) = data.split_first_chunk::<4>()?;
        data = tail;
        if let [1, 1, 1, n] = *texel {
            let count = usize::from(n).checked_shl(shift)?;
            let last = *row.get(at.checked_sub(1)?)?;
            row.get_mut(at..at.checked_add(count)?)?.fill(last);
            at += count;
            shift += 8;
            if shift > 24 {
                return None;
            }
        } else {
            row[at] = *texel;
            at += 1;
            shift = 0;
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: DecodeLimits = DecodeLimits::standard_4k();

    fn file(size: &str, pixels: &[u8]) -> Vec<u8> {
        let mut out =
            format!("#?RADIANCE\n# a note\nFORMAT=32-bit_rle_rgbe\n\n{size}\n").into_bytes();
        out.extend(pixels);
        out
    }

    #[test]
    fn plain_and_repeated_pixels() {
        // One, a half and a quarter; twice more; black.
        let bytes = file("-Y 1 +X 4", &[128, 64, 32, 129, 1, 1, 1, 2, 9, 9, 9, 0]);
        let image = decode_hdr(&bytes, &LIMITS).unwrap();
        let one = [1.0, 0.5, 0.25];
        assert_eq!((image.width, image.height), (4, 1));
        assert_eq!(image.pixels, [one, one, one, [0.0; 3]]);
    }

    #[test]
    fn packed_rows() {
        let mut pixels = Vec::new();
        for _ in 0..2 {
            pixels.extend([2, 2, 0, 9]);
            pixels.extend([128 + 9, 128]);
            pixels.extend([4, 64, 64, 32, 32, 128 + 5, 16]);
            pixels.extend([128 + 9, 0]);
            pixels.extend([128 + 8, 129, 1, 136]);
        }
        let image = decode_hdr(&file("-Y 2 +X 9", &pixels), &LIMITS).unwrap();
        assert_eq!(image.pixels.len(), 18);
        assert_eq!(image.pixels[0], [1.0, 0.5, 0.0]);
        assert_eq!(image.pixels[3], [1.0, 0.25, 0.0]);
        assert_eq!(image.pixels[9 + 8], [128.0, 16.0, 0.0]);
    }

    #[test]
    fn broken_files_are_refused() {
        let whole = file(
            "-Y 1 +X 9",
            &[2, 2, 0, 9, 128 + 9, 1, 128 + 9, 1, 128 + 9, 1, 128 + 9, 1],
        );
        assert!(decode_hdr(&whole, &LIMITS).is_ok());
        for end in 0..whole.len() {
            assert!(
                decode_hdr(&whole[..end], &LIMITS).is_err(),
                "cut to {end} bytes"
            );
        }
        let refused =
            |size: &str, pixels: &[u8]| decode_hdr(&file(size, pixels), &LIMITS).unwrap_err();
        // Runs that leave the row, that repeat nothing, and that never end.
        assert!(matches!(
            refused("-Y 1 +X 9", &[2, 2, 0, 9, 128 + 10, 1]),
            HdrError::Decode(_)
        ));
        assert!(matches!(
            refused("-Y 1 +X 9", &[2, 2, 0, 9, 0, 1]),
            HdrError::Decode(_)
        ));
        assert!(matches!(
            refused("-Y 1 +X 2", &[1, 1, 1, 2]),
            HdrError::Decode(_)
        ));
        assert!(matches!(
            refused("-Y 1 +X 2", &[8, 8, 8, 8, 1, 1, 1, 9]),
            HdrError::Decode(_)
        ));
        assert!(matches!(
            refused("+Y 1 +X 1", &[]),
            HdrError::Unsupported(_)
        ));
        assert!(matches!(
            refused("-Y 90000 +X 90000", &[]),
            HdrError::LimitsExceeded(_)
        ));
    }
}
