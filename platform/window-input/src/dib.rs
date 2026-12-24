//! Pictures in the form the Windows clipboard has always used: a bitmap header
//! followed by rows, usually from the bottom. Plain byte work, so it is tested
//! on every system.

/// Reads a `CF_DIB` or `CF_DIBV5` block with 24 or 32 bits a pixel into rows
/// from the top, as RGBA with alpha not multiplied in.
pub fn to_rgba(dib: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?))
    };
    let header = u32_at(0)? as usize;
    if header < 40 {
        return None;
    }
    let width = usize::try_from(u32_at(4)? as i32).ok()?;
    let signed_height = u32_at(8)? as i32;
    let height = signed_height.unsigned_abs() as usize;
    let bits = u32_at(12)? >> 16;
    let compression = u32_at(16)?;
    let palette = u32_at(32)? as usize;
    if width == 0 || height == 0 || width.max(height) > 32_768 {
        return None;
    }
    // Masks are part of the longer headers and follow the short one.
    let (masks, mut start) = match (bits, compression) {
        (24 | 32, 0) => ([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000], header),
        (32, 3 | 6) => {
            let alpha = if header >= 56 || compression == 6 {
                u32_at(52)?
            } else {
                0
            };
            let after = match (header, compression) {
                (40, 3) => 52,
                (40, _) => 56,
                _ => header,
            };
            ([u32_at(40)?, u32_at(44)?, u32_at(48)?, alpha], after)
        }
        _ => return None,
    };
    start += palette.checked_mul(4)?;
    let pixel = bits as usize / 8;
    let stride = (width * pixel).next_multiple_of(4);
    let rows = dib.get(start..)?.get(..stride.checked_mul(height)?)?;
    let part = |value: u32, mask: u32| -> u8 {
        if mask == 0 {
            return 255;
        }
        let shift = mask.trailing_zeros();
        let largest = u64::from(mask >> shift);
        (u64::from((value & mask) >> shift) * 255 / largest) as u8
    };
    let mut out = Vec::with_capacity(width * height * 4);
    let mut any_alpha = false;
    for row in 0..height {
        let row = if signed_height > 0 {
            height - 1 - row
        } else {
            row
        };
        for bytes in rows[row * stride..][..width * pixel].chunks_exact(pixel) {
            let value = u32::from_le_bytes([
                bytes[0],
                bytes[1],
                bytes[2],
                bytes.get(3).copied().unwrap_or(255),
            ]);
            let [r, g, b, a] = masks.map(|mask| part(value, mask));
            any_alpha |= a != 0;
            out.extend([r, g, b, a]);
        }
    }
    // Many programs leave the fourth byte empty and mean an opaque picture.
    if !any_alpha {
        out.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    }
    Some((width, height, out))
}

/// Writes a `CF_DIBV5` block with an alpha channel.
pub fn from_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let length = width.checked_mul(height)?.checked_mul(4)?;
    if length == 0 || rgba.len() != length || width.max(height) > 32_768 {
        return None;
    }
    const HEADER: usize = 124;
    let mut out = vec![0; HEADER];
    let mut put = |at: usize, value: u32| out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put(0, HEADER as u32);
    put(4, width as u32);
    put(8, height as u32);
    put(12, 1 | 32 << 16); // one plane, 32 bits
    put(16, 3); // the masks below say where the channels are
    put(20, u32::try_from(length).ok()?);
    put(40, 0x00FF_0000);
    put(44, 0x0000_FF00);
    put(48, 0x0000_00FF);
    put(52, 0xFF00_0000);
    put(56, 0x7352_4742); // "sRGB"
    put(108, 4); // meant for pictures
    out.reserve(length);
    for row in rgba.chunks_exact(width * 4).rev() {
        out.extend(
            row.as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[r, g, b, a]| [b, g, r, a]),
        );
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_we_write_reads_back_the_same() {
        let rgba: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 11) as u8).collect();
        let dib = from_rgba(3, 2, &rgba).unwrap();
        assert_eq!(dib.len(), 124 + rgba.len());
        assert_eq!(to_rgba(&dib), Some((3, 2, rgba)));
        assert_eq!(from_rgba(3, 2, &[0; 4]), None);
    }

    fn short_header(width: i32, height: i32, bits: u16, compression: u32) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend(40u32.to_le_bytes());
        dib.extend(width.to_le_bytes());
        dib.extend(height.to_le_bytes());
        dib.extend(1u16.to_le_bytes());
        dib.extend(bits.to_le_bytes());
        dib.extend(compression.to_le_bytes());
        dib.extend([0; 20]);
        dib
    }

    #[test]
    fn rows_come_from_the_bottom_and_are_padded() {
        let mut dib = short_header(1, 2, 24, 0);
        dib.extend([1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(
            to_rgba(&dib),
            Some((1, 2, vec![6, 5, 4, 255, 3, 2, 1, 255]))
        );
        let mut dib = short_header(1, -2, 24, 0);
        dib.extend([1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(
            to_rgba(&dib),
            Some((1, 2, vec![3, 2, 1, 255, 6, 5, 4, 255]))
        );
    }

    #[test]
    fn an_empty_alpha_channel_means_opaque() {
        let mut dib = short_header(2, 1, 32, 0);
        dib.extend([1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(
            to_rgba(&dib),
            Some((2, 1, vec![3, 2, 1, 255, 6, 5, 4, 255]))
        );
        // With one visible pixel the channel is real.
        let end = dib.len() - 1;
        dib[end] = 9;
        assert_eq!(to_rgba(&dib), Some((2, 1, vec![3, 2, 1, 0, 6, 5, 4, 9])));
    }

    #[test]
    fn masks_after_a_short_header_are_used() {
        let mut dib = short_header(1, 1, 32, 3);
        for mask in [0x0000_00FFu32, 0x0000_FF00, 0x00FF_0000] {
            dib.extend(mask.to_le_bytes());
        }
        dib.extend([10, 20, 30, 0]);
        assert_eq!(to_rgba(&dib), Some((1, 1, vec![10, 20, 30, 255])));
    }

    #[test]
    fn damaged_blocks_are_refused() {
        let mut dib = from_rgba(3, 2, &[7; 24]).unwrap();
        dib.pop();
        assert_eq!(to_rgba(&dib), None, "cut off");
        assert_eq!(to_rgba(&[]), None);
        assert_eq!(to_rgba(&short_header(-1, 1, 32, 0)), None);
        assert_eq!(to_rgba(&short_header(1, i32::MIN, 32, 0)), None);
        assert_eq!(to_rgba(&short_header(40_000, 1, 32, 0)), None);
        assert_eq!(to_rgba(&short_header(1, 1, 8, 0)), None);
    }
}
