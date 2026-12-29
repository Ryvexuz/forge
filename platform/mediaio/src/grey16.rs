//! Pictures with one 16-bit number for each point, such as the heights of ground. They are read and
//! written row by row, so that a large one is in memory once at most.

use std::io::{Read, Write};

use png::{BitDepth, ColorType, Decoder, Encoder, Limits};

/// Such a picture, row by row from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grey16 {
    pub width: usize,
    pub height: usize,
    pub values: Vec<u16>,
    /// Whether the file had only 8 bits. They are spread over all of the range.
    pub coarse: bool,
}

/// Reads a PNG file with up to `most` points along a side. Of a picture with colours the red is taken,
/// which is the same as the others if it is grey.
pub fn read_png(from: impl Read, most: usize) -> Result<Grey16, String> {
    let shown = |e: png::DecodingError| e.to_string();
    let limits = Limits {
        bytes: most.saturating_mul(64).max(1 << 20),
    };
    let mut reader = Decoder::new_with_limits(from, limits)
        .read_info()
        .map_err(shown)?;
    let info = reader.info();
    let (width, height) = (info.width as usize, info.height as usize);
    if width > most || height > most {
        return Err(format!(
            "{width} x {height} points are more than {most} along a side"
        ));
    }
    let bytes = match info.bit_depth {
        BitDepth::Sixteen => 2,
        BitDepth::Eight => 1,
        _ => return Err("it has fewer than 8 bits for a point".to_owned()),
    };
    if info.color_type == ColorType::Indexed {
        return Err("its colours are in a table, and it has to be grey".to_owned());
    }
    let each = info.color_type.samples() * bytes;
    let value = |point: &[u8]| match *point {
        [high, low, ..] if bytes == 2 => u16::from_be_bytes([high, low]),
        [all, ..] => u16::from_be_bytes([all, all]),
        [] => 0,
    };
    let mut values = Vec::with_capacity(width * height);
    if info.interlaced {
        let mut all = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut all).map_err(shown)?;
        values.extend(all.chunks_exact(each).map(value));
    } else {
        while let Some(row) = reader.next_row().map_err(shown)? {
            values.extend(row.data().chunks_exact(each).map(value));
        }
    }
    if values.len() != width * height {
        return Err("it ends too early".to_owned());
    }
    Ok(Grey16 {
        width,
        height,
        values,
        coarse: bytes == 1,
    })
}

/// Writes a PNG file. `fill` gets the number of each row and the place for its values.
pub fn write_png(
    out: impl Write,
    width: usize,
    height: usize,
    mut fill: impl FnMut(usize, &mut [u16]) -> Result<(), String>,
) -> Result<(), String> {
    let shown = |e: png::EncodingError| e.to_string();
    let side = |n: usize| u32::try_from(n).map_err(|e| e.to_string());
    let mut encoder = Encoder::new(out, side(width)?, side(height)?);
    encoder.set_color(ColorType::Grayscale);
    encoder.set_depth(BitDepth::Sixteen);
    let mut writer = encoder.write_header().map_err(shown)?;
    let mut stream = writer.stream_writer().map_err(shown)?;
    let mut row = vec![0; width];
    let mut bytes = vec![0_u8; width * 2];
    for index in 0..height {
        fill(index, &mut row)?;
        for (&value, dst) in row.iter().zip(bytes.as_chunks_mut::<2>().0) {
            *dst = value.to_be_bytes();
        }
        stream.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    stream.finish().map_err(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_comes_back() {
        let value = |x: usize, y: usize| (x * 9973 + y * 251) as u16;
        let mut file = Vec::new();
        write_png(&mut file, 300, 7, |y, row| {
            for (x, to) in row.iter_mut().enumerate() {
                *to = value(x, y);
            }
            Ok(())
        })
        .unwrap();
        let back = read_png(&file[..], 300).unwrap();
        assert_eq!((back.width, back.height, back.coarse), (300, 7, false));
        let wanted = (0..7).flat_map(|y| (0..300).map(move |x| value(x, y)));
        assert!(back.values.iter().copied().eq(wanted));
        assert!(read_png(&file[..], 299).is_err());
        assert!(read_png(&file[..file.len() / 2], 300).is_err());
        assert!(read_png(&b"no picture"[..], 300).is_err());
        let no_room = write_png(Vec::new(), 2, 2, |_, _| Err("no".to_owned()));
        assert_eq!(no_room.unwrap_err(), "no");
    }

    #[test]
    fn pictures_with_colours_and_eight_bits_are_taken_too() {
        let rgba = [10, 20, 30, 255, 200, 0, 0, 255];
        let file = crate::png::export_rgba_png_bytes(2, 1, &rgba).unwrap();
        let picture = read_png(&file[..], 8).unwrap();
        assert!(picture.coarse);
        assert_eq!(picture.values, [10 * 257, 200 * 257]);
    }
}
