//! Our own blocks next to those of `ctt-bc7f`, both read back by [`crate::read`], whose BC7 is
//! checked against Pillow for every mode and shape.

use super::*;
use crate::pack::gather;
use crate::read::Blocks;
use crate::{File, Kind};
use std::time::{Duration, Instant};

struct Picture {
    name: &'static str,
    size: [usize; 2],
    rgba: Vec<u8>,
    /// What our blocks reach at least in decibels, for [`Care::Quick`] and [`Care::Good`].
    least: [f64; 2],
}

/// The same numbers every time.
struct Chance(u32);

impl Chance {
    fn next(&mut self) -> u8 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 24) as u8
    }
}

fn picture(
    name: &'static str,
    size: [usize; 2],
    least: [f64; 2],
    mut pixel: impl FnMut(usize, usize) -> [u8; 4],
) -> Picture {
    let [w, h] = size;
    let rgba = (0..w * h).flat_map(|at| pixel(at % w, at / w)).collect();
    Picture {
        name,
        size,
        rgba,
        least,
    }
}

const SIZE: [usize; 2] = [64, 64];

fn pictures() -> Vec<Picture> {
    let wave = |x: usize, y: usize, a: f32, b: f32| {
        ((x as f32 * a + y as f32 * b).sin() * 0.5 + 0.5) * 150.0 + 40.0
    };
    let soft =
        move |x, y| [(0.03, 0.01), (0.031, 0.012), (0.02, 0.02)].map(|(a, b)| wave(x, y, a, b));
    let mut chance = Chance(1);
    let mut colors = Chance(2);
    let solid: Vec<[u8; 4]> = (0..256).map(|_| [(); 4].map(|()| colors.next())).collect();
    let round = |x: usize, y: usize| (x as f32 - 31.5).hypot(y as f32 - 31.5);
    let basic = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
        [0, 0, 0, 255],
        [0, 0, 0, 0],
        [255, 255, 0, 255],
        [128, 128, 128, 255],
    ];
    let real = File::open(include_bytes!("../tests/media/Dot_C.ktx2").to_vec()).unwrap();
    let (w, h, rgba) = real.pixels(64, Kind::Color).unwrap();
    vec![
        picture("solid, pure", SIZE, [54.5, 54.5], |x, y| {
            basic[(x / 4 + y / 4) % 8]
        }),
        picture("solid, any", SIZE, [f64::INFINITY; 2], |x, y| {
            solid[y / 4 * 16 + x / 4]
        }),
        picture("grey slope", SIZE, [63.2, 63.2], |x, y| {
            let v = (x * 2 + y * 2) as u8;
            [v, v, v, 255]
        }),
        picture("colour slope", SIZE, [45.3, 45.8], |x, y| {
            [
                (x * 4) as u8,
                (y * 4) as u8,
                255 - (x * 2 + y * 2) as u8,
                255,
            ]
        }),
        picture("surface", SIZE, [52.8, 53.1], |x, y| {
            let grain = f32::from(chance.next()) / 255.0 - 0.5;
            let [r, g, b] = soft(x, y).map(|v| (v + grain * 12.0) as u8);
            [r, g, b, 255]
        }),
        picture("noise", SIZE, [17.5, 17.5], |_, _| {
            [colors.next(), colors.next(), colors.next(), 255]
        }),
        picture("noise with alpha", SIZE, [12.9, 12.9], |_, _| {
            [(); 4].map(|()| colors.next())
        }),
        picture(
            "two colours, hard edge",
            SIZE,
            [64.7, 64.7],
            |x, y| match round(x, y) < 24.0 {
                true => [220, 40, 30, 255],
                false => [20, 90, 200, 255],
            },
        ),
        picture("two slopes, hard edge", SIZE, [55.5, 57.2], |x, y| {
            let v = (x + y) as u8;
            match x * 3 + y * 5 < 250 {
                true => [200 - v, 40 + v, 30, 255],
                false => [20, 90 + v, 200 - v / 2, 255],
            }
        }),
        picture("soft alpha", SIZE, [49.8, 49.9], |x, y| {
            let [r, g, b] = soft(x, y).map(|v| v as u8);
            [r, g, b, (255.0 - round(x, y) * 5.0).max(0.0) as u8]
        }),
        picture("holes", SIZE, [52.9, 53.3], |x, y| {
            let [r, g, b] = soft(x, y).map(|v| v as u8);
            [r, g, b, if round(x, y) < 24.0 { 255 } else { 0 }]
        }),
        // Ends in the middle of blocks on both sides.
        picture("27 by 18", [27, 18], [40.5, 40.9], |x, y| {
            [(x * 9) as u8, (y * 13) as u8, 100, 255]
        }),
        picture("3 by 1", [3, 1], [48.4, 48.4], |x, _| {
            [(x * 60) as u8, 90, 200, 255]
        }),
        Picture {
            name: "Dot_C.ktx2",
            size: [w as usize, h as usize],
            rgba,
            least: [57.2, 57.2],
        },
    ]
}

/// All blocks of a picture as [`crate::pack`] gives them to the encoder.
fn cells(picture: &Picture) -> Vec<u8> {
    let mut out = Vec::new();
    let mut row = Vec::new();
    for y in 0..picture.size[1].div_ceil(4) {
        gather(&mut row, &picture.rgba, picture.size, y);
        out.extend_from_slice(&row);
    }
    out
}

/// The squares of what is lost in the pixels of a picture, without those beyond its edge.
fn lost(picture: &Picture, blocks: &[u8]) -> u64 {
    let [w, h] = picture.size;
    let mut out = 0;
    for (at, block) in blocks.as_chunks::<16>().0.iter().enumerate() {
        let [left, top] = [at % w.div_ceil(4) * 4, at / w.div_ceil(4) * 4];
        for (i, got) in Blocks::Bc7.read_rgba8(block).iter().enumerate() {
            let [x, y] = [left + i % 4, top + i / 4];
            if x < w && y < h {
                let want = &picture.rgba[(y * w + x) * 4..][..4];
                let off = got.iter().zip(want).map(|(a, b)| u64::from(a.abs_diff(*b)));
                out += off.map(|off| off * off).sum::<u64>();
            }
        }
    }
    out
}

/// In decibels. Infinite if nothing is lost.
fn near(lost: u64, pixels: usize) -> f64 {
    10.0 * (255.0 * 255.0 * (pixels * 4) as f64 / lost as f64).log10()
}

type Encoder = fn(&[u8], &mut [u8], Care);

fn theirs(cells: &[u8], out: &mut [u8], care: Care) {
    ctt_bc7f::compress_blocks_into(cells, out, care.flags());
}

/// The blocks, which have to be the same the second time, on another thread and one by one.
fn blocks(encoder: Encoder, cells: &[u8], care: Care) -> (Vec<u8>, Duration) {
    let all = || {
        let mut out = vec![0; cells.len() / 4];
        encoder(cells, &mut out, care);
        out
    };
    let start = Instant::now();
    let out = all();
    let took = start.elapsed();
    let other = std::thread::scope(|scope| scope.spawn(all).join().unwrap());
    assert!(out == other, "not the same on another thread");
    let mut single = vec![0xff; out.len()];
    for (cell, out) in cells.chunks(64).zip(single.chunks_mut(16)).rev() {
        encoder(cell, out, care);
    }
    assert!(out == single, "not the same one by one");
    (out, took)
}

#[test]
fn our_blocks_next_to_those_of_ctt() {
    let pictures = pictures();
    // It works out its tables the first time, which is not to count.
    theirs(&[0; 64], &mut [0; 16], Care::Quick);
    let mut wrong = Vec::new();
    for (which, care) in [Care::Quick, Care::Good].into_iter().enumerate() {
        println!("\n{care:?}: PSNR of all four channels in dB, ours with the share of mode 1");
        println!(
            "{:24}{:>8}{:>8}{:>8}{:>8}",
            "", "ours", "ctt", "apart", "mode 1"
        );
        let mut took = [Duration::ZERO; 2];
        let mut count = 0;
        for picture in &pictures {
            let cells = cells(picture);
            let [ours, ctt] = [compress_blocks_into, theirs].map(|it| blocks(it, &cells, care));
            took[0] += ours.1;
            took[1] += ctt.1;
            count += cells.len() / 64;
            let [w, h] = picture.size;
            let [a, b] = [&ours.0, &ctt.0].map(|blocks| near(lost(picture, blocks), w * h));
            let modes: Vec<u32> = (ours.0.chunks(16))
                .map(|it| it[0].trailing_zeros())
                .collect();
            assert!(modes.iter().all(|mode| [1, 6].contains(mode)), "{modes:?}");
            let ones = modes.iter().filter(|mode| **mode == 1).count() * 100 / modes.len();
            let apart = if a == b { 0.0 } else { a - b };
            let name = picture.name;
            println!("{name:24}{a:8.2}{b:8.2}{apart:+8.2}{ones:7}%");
            if a < picture.least[which] {
                wrong.push(format!("{care:?}, {name}: {a:.2} dB"));
            }
        }
        let [ours, ctt] = took.map(|took| took.as_secs_f64() * 1e6 / count as f64);
        println!("{count} blocks, on one thread: ours {ours:.2} µs each, ctt {ctt:.2} µs each");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What a block loses by what a graphics card reads.
fn read_lost(cell: &[u8; 64], block: &[u8; 16]) -> f32 {
    let got = Blocks::Bc7.read_rgba8(block);
    let pairs = got.as_flattened().iter().zip(cell);
    pairs.map(|(a, b)| f32::from(a.abs_diff(*b)).powi(2)).sum()
}

#[test]
fn blocks_say_what_was_meant() {
    let mut chance = Chance(3);
    for round in 0..40 {
        // From nearly plain ones to noise.
        let width = [1, 3, 20, 90, 255][round % 5];
        let mut cell: [u8; 64] = std::array::from_fn(|_| chance.next() % width);
        let (block, lost) = best(&cell, Care::Good);
        assert_eq!(block[0].trailing_zeros(), 6);
        assert_eq!(read_lost(&cell, &block), lost, "{cell:?}");
        for pixel in cell.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        for care in [Care::Quick, Care::Good] {
            let (block, lost) = best(&cell, care);
            assert_eq!(read_lost(&cell, &block), lost, "{care:?} {cell:?}");
        }
        // Every way to divide a block, whether it is a good one or not.
        for shape in 0..64 {
            let lines = halves(&cell, shape).map(|area| Line::through(&area, &ONE, Care::Quick));
            let lost = lines[0].lost + lines[1].lost;
            let block = write_one(shape, lines);
            assert_eq!(block[0], shape << 2 | 2);
            assert_eq!(read_lost(&cell, &block), lost, "shape {shape}: {cell:?}");
        }
    }
}

#[test]
fn plain_blocks_are_exact_or_off_by_one() {
    // Ends of mode 6 share their lowest bit, so 0 and 255 in one colour do not go together.
    for at in 0..=255_u8 {
        for color in [[at; 4], [at, 255 - at, 77, 255], [at, 0, 255, 255]] {
            let cell: [u8; 64] = std::array::from_fn(|i| color[i % 4]);
            let got = Blocks::Bc7.read_rgba8(&compress(&cell, Care::Quick));
            let exact = !(color.contains(&0) && color.contains(&255));
            for pixel in got {
                let off = pixel.iter().zip(&color).map(|(a, b)| a.abs_diff(*b));
                let most = off.max().unwrap();
                assert!(most <= u8::from(!exact), "{color:?}: {pixel:?}");
            }
        }
    }
}

#[test]
#[should_panic(expected = "63 bytes of a block")]
fn parts_of_blocks_are_refused() {
    compress_blocks_into(&[0; 63], &mut [], Care::Quick);
}
