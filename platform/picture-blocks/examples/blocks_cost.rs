//! What compressing the pictures of a folder costs, and how much is lost:
//! `cargo run --release -p picture-blocks --example blocks_cost -- FOLDER...`
//!
//! Pictures with `normal` in their name are normal maps, those with `rough` hold numbers, and all
//! others colours. Quick ones are made on several threads, the others on one.

use mediaio::image::{Image, SampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::{jpeg::decode_jpeg, png::decode_png};
use picture_blocks::read::Blocks;
use picture_blocks::{Care, Kind, Packed, fits, pack};
use std::path::{Path, PathBuf};
use std::time::Instant;

struct Picture {
    size: [u32; 2],
    rgba: Vec<u8>,
}

fn open(path: &Path) -> Option<Picture> {
    let bytes = std::fs::read(path).ok()?;
    let limits = DecodeLimits::standard_4k();
    let image = if bytes.starts_with(b"\x89PNG") {
        decode_png(&bytes, &limits).ok()?
    } else {
        decode_jpeg(&bytes, &limits).ok()?
    };
    let Image {
        width,
        height,
        channels,
        sample,
        data,
        ..
    } = image;
    let rgba = match (sample, channels) {
        (SampleFormat::U8, 1) => data.iter().flat_map(|v| [*v, *v, *v, 255]).collect(),
        (SampleFormat::U8, 3) => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|v| [v[0], v[1], v[2], 255])
            .collect(),
        (SampleFormat::U8, 4) => data,
        _ => return None,
    };
    fits(width, height).then_some(Picture {
        size: [width, height],
        rgba,
    })
}

/// Squares of what is lost in the largest level, how many numbers that is, and for normals the
/// angles by which they are off in degrees.
fn lost(picture: &Picture, packed: &Packed) -> (f64, u64, f64) {
    let blocks = match packed.kind {
        Kind::Single => Blocks::Bc4 { signed: false },
        Kind::Relief => Blocks::Bc5 { signed: false },
        _ => Blocks::Bc7,
    };
    let channels = match packed.kind {
        Kind::Single => 1,
        Kind::Relief => 3,
        _ if picture
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] < 255) =>
        {
            4
        }
        _ => 3,
    };
    let wide = picture.size[0] as usize;
    let normal = |pixel: [f32; 3]| {
        let n = pixel.map(|v| (v - 128.0) / 127.0);
        let size = n.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
        n.map(|v| v / size)
    };
    let (mut sum, mut angles) = (0.0, 0.0);
    for (at, block) in packed.levels[0]
        .chunks_exact(packed.kind.block())
        .enumerate()
    {
        let [left, top] = [at % (wide / 4) * 4, at / (wide / 4) * 4];
        for (i, got) in blocks.read(block).into_iter().enumerate() {
            let at = ((top + i / 4) * wide + left + i % 4) * 4;
            let want: [f32; 4] = std::array::from_fn(|c| f32::from(picture.rgba[at + c]));
            let mut got = got.map(|v| v * 255.0);
            let mut want = want;
            if packed.kind == Kind::Relief {
                // Shaders make the third number themselves, and stretch those of files to 1.
                let [x, y] = [got[0], got[1]].map(|v| (v - 128.0) / 127.0);
                let n = [x, y, (1.0 - x * x - y * y).max(0.0).sqrt()];
                let wanted = normal([want[0], want[1], want[2]]);
                let near: f32 = n.iter().zip(wanted).map(|(a, b)| a * b).sum();
                angles += f64::from(near.clamp(-1.0, 1.0).acos().to_degrees());
                for c in 0..3 {
                    (got[c], want[c]) = (n[c] * 127.0 + 128.0, wanted[c] * 127.0 + 128.0);
                }
            }
            for c in 0..channels {
                sum += f64::from(got[c] - want[c]).powi(2);
            }
        }
    }
    let pixels = picture.rgba.len() as u64 / 4;
    (sum, pixels * channels as u64, angles / pixels as f64)
}

fn main() {
    let mut files: Vec<PathBuf> = Vec::new();
    for folder in std::env::args().skip(1) {
        let entries = std::fs::read_dir(&folder).unwrap_or_else(|e| panic!("{folder}: {e}"));
        files.extend(entries.flatten().map(|entry| entry.path()));
    }
    files.sort();
    let decibels = |sum: f64, count: u64| 10.0 * (255.0 * 255.0 * count as f64 / sum).log10();
    println!("                      pictures   2K with all sizes      loss, worst     size");
    for (title, kind, care, named) in [
        ("colours, quick", Kind::Color, Care::Quick, ""),
        ("colours, good", Kind::Color, Care::Good, ""),
        ("numbers, quick", Kind::Numbers, Care::Quick, "rough"),
        ("numbers, good", Kind::Numbers, Care::Good, "rough"),
        ("one number", Kind::Single, Care::Good, "rough"),
        ("normals", Kind::Relief, Care::Good, "normal"),
    ] {
        let named = |path: &&PathBuf| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match named {
                "" => !name.contains("rough") && !name.contains("normal"),
                part => name.contains(part),
            }
        };
        let (mut seconds, mut pixels, mut count) = (0.0, 0, 0);
        let (mut sum, mut numbers, mut angle, mut worst) = (0.0, 0, 0.0, f64::MAX);
        let (mut before, mut after) = (0, 0);
        for picture in files.iter().filter(named).filter_map(|path| open(path)) {
            let [width, height] = picture.size;
            let start = Instant::now();
            let packed = pack(width, height, &picture.rgba, kind, care);
            seconds += start.elapsed().as_secs_f64();
            let (off, of, angles) = lost(&picture, &packed);
            (sum, numbers, angle) = (sum + off, numbers + of, angle + angles);
            worst = worst.min(decibels(off, of));
            (pixels, count) = (pixels + u64::from(width * height), count + 1);
            (before, after) = (before + picture.rgba.len() * 4 / 3, after + packed.bytes());
        }
        if count == 0 {
            continue;
        }
        println!(
            "{title:20} {count:8} {:16.0} ms   {:5.1} dB, {worst:4.1}   {:.1} of {:.1} MB{}",
            seconds * 1000.0 * f64::from(2048 * 2048) / pixels as f64,
            decibels(sum, numbers),
            after as f64 / 1e6,
            before as f64 / 1e6,
            match kind {
                Kind::Relief => format!(", {:.2} degrees off", angle / f64::from(count)),
                _ => String::new(),
            }
        );
    }
}
