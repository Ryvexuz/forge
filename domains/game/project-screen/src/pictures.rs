//! Small pictures of image files.

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use foundation::sha256::Sha256Hasher;
use image::ImageFormat;
use mediaio::exr::{ExrImage, ExrSamples, decode_exr};
use mediaio::hdr::decode_hdr;
use mediaio::image::{Image, SampleFormat};
use mediaio::jpeg::decode_jpeg;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use mediaio::tiled::{StreamingPngSource, TiledSource};

use crate::shrink::{Light, Shrink, Small, light};
use picture_blocks::Kind;
use picture_blocks::read::{self as blocks, Stored};

pub type Sum = [u8; 32];

/// Files that are read as a whole. Larger PNG files are read row by row.
const WHOLE: u64 = 256 * 1024 * 1024;
/// Pictures that take so much memory are read one at a time.
const LARGE: u64 = 8_000_000;
const LIMITS: DecodeLimits = DecodeLimits {
    max_width: 32_768,
    max_height: 32_768,
    max_pixels: 100_000_000,
    max_bytes: 1 << 30,
    ..DecodeLimits::standard_4k()
};
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The check sum of a file.
pub fn sum(path: &Path) -> Result<Sum, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256Hasher::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match file.read(&mut buffer).map_err(|e| e.to_string())? {
            0 => return Ok(hasher.finalize()),
            read => hasher.update(&buffer[..read]),
        }
    }
}

/// Reads an image file. What it is goes by its content, because endings are often wrong.
pub fn small(path: &Path, edge: usize) -> Result<Small, String> {
    let shown = |e: std::io::Error| e.to_string();
    let mut file = File::open(path).map_err(shown)?;
    let bytes = file.metadata().map_err(shown)?.len();
    let mut start = Vec::new();
    (&mut file)
        .take(32)
        .read_to_end(&mut start)
        .map_err(shown)?;

    static ONE: Mutex<()> = Mutex::new(());
    let one = || ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut _alone = None;
    if start.starts_with(PNG) {
        let side = |at: usize| {
            let four = start.get(at..at + 4)?.try_into().ok()?;
            Some(u64::from(u32::from_be_bytes(four)))
        };
        let pixels = side(16).zip(side(20)).map_or(0, |(w, h)| w * h);
        if pixels > LARGE {
            _alone = Some(one());
            // Cannot be done with interlaced ones. They have to fit as a whole.
            match streamed(path, edge) {
                Err(_) if bytes <= WHOLE => {}
                done => return done,
            }
        }
    }
    if bytes > WHOLE {
        return Err("the file is too large for a preview".to_owned());
    }
    if bytes > LARGE {
        _alone = Some(_alone.unwrap_or_else(one));
    }
    let mut data = start;
    file.read_to_end(&mut data).map_err(shown)?;
    drop(file);
    let ending = path.extension().unwrap_or_default().to_ascii_lowercase();
    match &data {
        d if d.starts_with(PNG) => plain(&decode_png(d, &LIMITS).map_err(|e| e.to_string())?, edge),
        d if d.starts_with(&[0xff, 0xd8]) => {
            plain(&decode_jpeg(d, &LIMITS).map_err(|e| e.to_string())?, edge)
        }
        d if d.starts_with(b"#?") => {
            let image = decode_hdr(d, &LIMITS).map_err(|e| e.to_string())?;
            let size = [image.width as usize, image.height as usize];
            let mut shrink = Shrink::new(size, edge);
            for row in image.pixels.chunks_exact(size[0]) {
                shrink.row(|x| [row[x][0], row[x][1], row[x][2], 1.0]);
            }
            Ok(shrink.finish(true))
        }
        d if d.starts_with(&[0x76, 0x2f, 0x31, 0x01]) => {
            exr(&decode_exr(d, &LIMITS).map_err(|e| e.to_string())?, edge)
        }
        d if d.starts_with(b"BM") => bmp(d, edge),
        d if d.starts_with(b"DDS ") => match blocks::dds(d) {
            Some(stored) => blocky(&stored?, d, edge),
            None => dds(d, edge).unwrap_or_else(|| Err("the file is damaged".to_owned())),
        },
        d if picture_blocks::File::is_one(d) => {
            let file = picture_blocks::File::open(data)?;
            // Twice as large as needed is quicker to read than all of it, and no worse.
            let most = u32::try_from(edge * 2).unwrap_or(u32::MAX);
            let (width, _, rgba) = file.pixels(most, Kind::Color)?;
            Ok(even(&rgba, width as usize, edge))
        }
        d if ending == "tga" => other(d, ImageFormat::Tga, edge),
        _ => Err("there is no preview for this kind of picture".to_owned()),
    }
}

/// Pictures as graphics cards keep them.
fn blocky(stored: &Stored, data: &[u8], edge: usize) -> Result<Small, String> {
    let mut shrink = Shrink::new(stored.size, edge);
    stored.rows(data, |row| shrink.row(|x| light(row[x])))?;
    Ok(shrink.finish(false))
}

/// A DDS file without compression. `None` if it is of another kind.
fn dds(data: &[u8], edge: usize) -> Option<Result<Small, String>> {
    let number = |at: usize| {
        let four = data.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(four))
    };
    const WITH_ALPHA: u32 = 0x1;
    const COLORS: u32 = 0x40;
    const GREY: u32 = 0x2_0000;
    let flags = number(80)?;
    let bytes = number(88)? as usize / 8;
    if flags & (COLORS | GREY) == 0 || !(1..=4).contains(&bytes) {
        return None;
    }
    let mut masks = [number(92)?, number(96)?, number(100)?, number(104)?];
    if flags & GREY != 0 {
        masks = [masks[0], masks[0], masks[0], masks[3]];
    }
    if flags & WITH_ALPHA == 0 {
        masks[3] = 0;
    }
    let [height, width] = [number(12)? as usize, number(16)? as usize];
    if width == 0 || height == 0 || width.max(height) > LIMITS.max_width as usize {
        return Some(Err("the picture has an unusual size".to_owned()));
    }
    let Some(pixels) = data.get(128..128 + width * height * bytes) else {
        return Some(Err("the end of the file is missing".to_owned()));
    };
    let mut shrink = Shrink::new([width, height], edge);
    for row in pixels.chunks_exact(width * bytes) {
        shrink.row(|x| {
            let mut pixel = [0; 4];
            pixel[..bytes].copy_from_slice(&row[x * bytes..(x + 1) * bytes]);
            let pixel = u32::from_le_bytes(pixel);
            let part = |mask: u32, none: f32| match mask {
                0 => none,
                mask => (pixel & mask) as f32 / mask as f32,
            };
            light([
                part(masks[0], 0.0),
                part(masks[1], 0.0),
                part(masks[2], 0.0),
                part(masks[3], 1.0),
            ])
        });
    }
    Some(Ok(shrink.finish(false)))
}

fn streamed(path: &Path, edge: usize) -> Result<Small, String> {
    let limits = DecodeLimits {
        max_width: 65_536,
        max_height: 65_536,
        max_pixels: 1 << 32,
        max_bytes: usize::MAX,
        ..LIMITS
    };
    const ROWS: u32 = 16;
    let shown = |e: mediaio::tiled::TiledError| e.to_string();
    let mut source = StreamingPngSource::open(path, &limits, ROWS as usize).map_err(shown)?;
    let [width, height] = [source.width(), source.height()];
    let across = width as usize * 4;
    let mut shrink = Shrink::new([width as usize, height as usize], edge);
    let mut rows = vec![0.0; across * ROWS as usize];
    for start in (0..height).step_by(ROWS as usize) {
        let count = ROWS.min(height - start);
        let rows = &mut rows[..across * count as usize];
        source
            .read_rows_rgba32f(start, count, rows)
            .map_err(shown)?;
        for row in rows.chunks_exact(across) {
            shrink.row(|x| light([row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]));
        }
    }
    Ok(shrink.finish(false))
}

/// Grey, grey with alpha, RGB or RGBA with 8 or 16 bits.
fn plain(image: &Image, edge: usize) -> Result<Small, String> {
    let size = [image.width as usize, image.height as usize];
    let channels = usize::from(image.channels);
    let wide = match image.sample {
        SampleFormat::U8 => false,
        SampleFormat::U16 => true,
        _ => return Err("the picture has an unusual format".to_owned()),
    };
    if !(1..=4).contains(&channels) {
        return Err("the picture has an unusual format".to_owned());
    }
    let sample = |at: usize| match wide {
        true => {
            f32::from(u16::from_ne_bytes([
                image.data[at * 2],
                image.data[at * 2 + 1],
            ])) / 65535.0
        }
        false => f32::from(image.data[at]) / 255.0,
    };
    let mut shrink = Shrink::new(size, edge);
    for y in 0..size[1] {
        shrink.row(|x| {
            let at = (y * size[0] + x) * channels;
            let first = sample(at);
            light(match channels {
                1 => [first, first, first, 1.0],
                2 => [first, first, first, sample(at + 1)],
                3 => [first, sample(at + 1), sample(at + 2), 1.0],
                _ => [first, sample(at + 1), sample(at + 2), sample(at + 3)],
            })
        });
    }
    Ok(shrink.finish(false))
}

fn bmp(data: &[u8], edge: usize) -> Result<Small, String> {
    let limits = picture_ingress::Limits {
        max_width: LIMITS.max_width,
        max_height: LIMITS.max_height,
        max_pixels: LIMITS.max_pixels,
        max_bytes: LIMITS.max_bytes,
    };
    let picture =
        picture_ingress::decode_format(data, picture_ingress::Format::Bmp, &limits, false)
            .map_err(|e| e.to_string())?;
    Ok(even(&picture.to_rgba8(), picture.width as usize, edge))
}

fn other(data: &[u8], format: ImageFormat, edge: usize) -> Result<Small, String> {
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(LIMITS.max_width);
    limits.max_image_height = Some(LIMITS.max_height);
    limits.max_alloc = Some(LIMITS.max_bytes as u64);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?.into_rgba8();
    Ok(even(image.as_raw(), image.width() as usize, edge))
}

/// A picture of four bytes for each pixel.
fn even(rgba: &[u8], width: usize, edge: usize) -> Small {
    let mut shrink = Shrink::new([width, rgba.len() / 4 / width], edge);
    for row in rgba.chunks_exact(width * 4) {
        shrink.row(|x| {
            let pixel = [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]];
            light(pixel.map(|c| f32::from(c) / 255.0))
        });
    }
    shrink.finish(false)
}

fn exr(image: &ExrImage, edge: usize) -> Result<Small, String> {
    // The one with colours, which is the first one in most files.
    let named = |layer: &mediaio::exr::ExrLayer, name: &str| {
        let fits = |it: &mediaio::exr::ExrChannel| {
            let last = it.name.rsplit('.').next().unwrap_or(&it.name);
            last.eq_ignore_ascii_case(name)
        };
        layer.channels.iter().position(fits)
    };
    let layers = &image.layers;
    let layer = (layers.iter().find(|layer| named(layer, "R").is_some()))
        .or(layers.first())
        .ok_or("the picture is empty")?;
    let first = (!layer.channels.is_empty()).then_some(0);
    let grey = named(layer, "Y").or(first).ok_or("the picture is empty")?;
    let colours = ["R", "G", "B"].map(|name| named(layer, name).unwrap_or(grey));
    let size = [layer.width as usize, layer.height as usize];
    let value = |channel: usize, at: usize| {
        let value = match &layer.channels[channel].samples {
            ExrSamples::F16Bits(bits) => half(bits[at]),
            ExrSamples::F32Bits(bits) => f32::from_bits(bits[at]),
            ExrSamples::U32(values) => values[at] as f32,
        };
        // Broken pixels must not spoil everything around them.
        if value.is_finite() {
            value.max(0.0)
        } else {
            0.0
        }
    };
    let mut shrink = Shrink::new(size, edge);
    for y in 0..size[1] {
        shrink.row(|x| -> Light {
            let at = y * size[0] + x;
            let [r, g, b] = colours.map(|channel| value(channel, at));
            [r, g, b, 1.0]
        });
    }
    Ok(shrink.finish(true))
}

/// A number with 16 bits.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let (exponent, fraction) = (i32::from(bits >> 10 & 0x1f), f32::from(bits & 0x3ff));
    sign * match exponent {
        0 => fraction * 2.0_f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + fraction / 1024.0) * 2.0_f32.powi(exponent - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageFormat, half, other, small};

    #[test]
    fn bmp_preview_reads_without_the_image_crate() {
        let img = image::RgbImage::from_pixel(8, 6, image::Rgb([30, 180, 40]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Bmp,
            )
            .unwrap();
        // A 3x2 16-bit picture too, where the rounding of five bits shows.
        let mut words = b"BM".to_vec();
        for value in [70_u32, 0, 54, 40, 3, 2] {
            words.extend_from_slice(&value.to_le_bytes());
        }
        words.extend_from_slice(&[1, 0, 16, 0]);
        words.resize(54, 0);
        for pixel in [0x0c63_u16, 0x1ce7, 0x35ad, 0, 0x7c00, 0x03e0, 0x001f, 0] {
            words.extend_from_slice(&pixel.to_le_bytes());
        }

        let path =
            std::env::temp_dir().join(format!("project-screen-bmp-{}.bmp", std::process::id()));
        for bytes in [bytes, words] {
            std::fs::write(&path, &bytes).unwrap();
            let preview = small(&path, 8).expect("bmp preview");
            let old = other(&bytes, ImageFormat::Bmp, 8).expect("old preview");
            assert_eq!(preview.size, old.size);
            assert_eq!(preview.rgba, old.rgba);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn half_numbers() {
        for (bits, value) in [
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x3555, 0.333_251_95),
            (0x0001, 5.960_464_5e-8),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(half(bits), value);
        }
        assert!(half(0x7e00).is_nan());
    }
}
