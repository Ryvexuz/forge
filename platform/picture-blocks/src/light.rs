//! Compresses light without an upper limit as BC6H.
//!
//! All blocks are of the kind with two ends of 10 bits and 16 steps between them. It loses little
//! with skies, which are smooth, and leaves nothing to search for. Differences count as those
//! between the bits of half floats, which are nearly those between logarithms, so that dark parts
//! are as good as bright ones.

use crate::pack::{Kind, Packed, fits};

/// How much of the second end each step means, in parts of 64.
const SHARES: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

type Color = [f32; 3];

/// The bits of the half float nearest to a value, as a number. What is below zero is zero.
fn half(value: f32) -> f32 {
    // Its largest number.
    let value = value.clamp(0.0, 65504.0);
    // Below this the steps are even.
    const SMALL: f32 = 1.0 / 16384.0;
    if value.is_nan() || value < SMALL {
        return if value > 0.0 {
            value * 16_777_216.0
        } else {
            0.0
        };
    }
    // Between two powers of two the bits count evenly, as those of any float do.
    (value.to_bits() - ((127 - 15) << 23)) as f32 / 8192.0
}

/// An end as it is stored.
fn stored(end: f32) -> i32 {
    ((end - 15.5) / 31.0).round().clamp(0.0, 1023.0) as i32
}

/// What a graphics card makes of a stored end, in parts of 65536.
fn whole(end: i32) -> i32 {
    match end {
        0 => 0,
        1023 => 0xffff,
        end => ((end << 16) + 0x8000) >> 10,
    }
}

struct Try {
    ends: [[i32; 3]; 2],
    steps: [usize; 16],
    lost: f32,
}

/// Gives each pixel the best step between two ends.
fn attempt(pixels: &[Color; 16], ends: [Color; 2]) -> Try {
    let ends = ends.map(|end| end.map(stored));
    let [a, b] = ends.map(|end| end.map(whole));
    let palette: [Color; 16] = SHARES.map(|share| {
        std::array::from_fn(|c| {
            let mixed = (a[c] * (64 - share) + b[c] * share + 32) >> 6;
            ((mixed * 31) >> 6) as f32
        })
    });
    let way: Color = std::array::from_fn(|c| palette[15][c] - palette[0][c]);
    let long = way.iter().map(|v| v * v).sum::<f32>();
    let scale = if long > 0.0 { 15.0 / long } else { 0.0 };
    let mut lost = 0.0;
    let steps = std::array::from_fn(|at| {
        let pixel = &pixels[at];
        let along: f32 = (0..3).map(|c| (pixel[c] - palette[0][c]) * way[c]).sum();
        let near = (along * scale + 0.5).clamp(0.0, 15.0) as usize;
        let off = |step: usize| {
            (0..3)
                .map(|c| (pixel[c] - palette[step][c]).powi(2))
                .sum::<f32>()
        };
        // The steps are not quite even.
        let around = near.saturating_sub(1)..=(near + 1).min(15);
        let best = around
            .map(|step| (off(step), step))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let (off, step) = best.expect("there is at least one");
        lost += off;
        step
    });
    Try { ends, steps, lost }
}

/// The ends that lose the least when the pixels keep these steps.
fn better(pixels: &[Color; 16], steps: &[usize; 16]) -> Option<[Color; 2]> {
    let (mut aa, mut ab, mut bb) = (0.0, 0.0, 0.0);
    let (mut av, mut bv) = ([0.0; 3], [0.0; 3]);
    for (pixel, step) in pixels.iter().zip(steps) {
        let t = SHARES[*step] as f32 / 64.0;
        let s = 1.0 - t;
        aa += s * s;
        ab += s * t;
        bb += t * t;
        for c in 0..3 {
            av[c] += s * pixel[c];
            bv[c] += t * pixel[c];
        }
    }
    let whole = aa * bb - ab * ab;
    (whole > 1e-4).then(|| {
        [
            std::array::from_fn(|c| (av[c] * bb - bv[c] * ab) / whole),
            std::array::from_fn(|c| (bv[c] * aa - av[c] * ab) / whole),
        ]
    })
}

/// The ends of the line that the pixels lie along.
fn line(pixels: &[Color; 16]) -> [Color; 2] {
    let middle: Color = std::array::from_fn(|c| pixels.iter().map(|p| p[c]).sum::<f32>() / 16.0);
    let mut spread = [[0.0_f32; 3]; 3];
    for pixel in pixels {
        let off: Color = std::array::from_fn(|c| pixel[c] - middle[c]);
        for (row, a) in spread.iter_mut().zip(off) {
            for (sum, b) in row.iter_mut().zip(off) {
                *sum += a * b;
            }
        }
    }
    // Turns toward the direction in which they differ most. The start is one that they do differ
    // in.
    let most = (0..3).max_by(|&a, &b| spread[a][a].total_cmp(&spread[b][b]));
    let mut way = spread[most.expect("three channels")];
    for _ in 0..4 {
        let next = spread.map(|row| (0..3).map(|c| row[c] * way[c]).sum::<f32>());
        let size = next.iter().fold(0.0_f32, |most, v| most.max(v.abs()));
        if size == 0.0 {
            return [middle; 2];
        }
        way = next.map(|v| v / size);
    }
    let long = way.iter().map(|v| v * v).sum::<f32>();
    let along = pixels.map(|p| (0..3).map(|c| (p[c] - middle[c]) * way[c]).sum::<f32>() / long);
    let [least, most] = [
        along.iter().copied().fold(f32::MAX, f32::min),
        along.iter().copied().fold(f32::MIN, f32::max),
    ];
    [least, most].map(|at| std::array::from_fn(|c| middle[c] + way[c] * at))
}

fn compress(pixels: &[Color; 16]) -> [u8; 16] {
    let mut best = attempt(pixels, line(pixels));
    for _ in 0..2 {
        let Some(ends) = better(pixels, &best.steps) else {
            break;
        };
        let next = attempt(pixels, ends);
        if next.lost >= best.lost {
            break;
        }
        best = next;
    }
    let Try {
        mut ends,
        mut steps,
        ..
    } = best;
    // The highest bit of the first step is not stored, because it is always 0.
    if steps[0] > 7 {
        ends.swap(0, 1);
        steps = steps.map(|step| 15 - step);
    }
    let mut bits = 0b00011_u128;
    let mut at = 5;
    for value in ends.as_flattened() {
        bits |= (*value as u128) << at;
        at += 10;
    }
    for (i, step) in steps.iter().enumerate() {
        bits |= (*step as u128) << at;
        at += if i == 0 { 3 } else { 4 };
    }
    bits.to_le_bytes()
}

/// Compresses a picture of light, top row first. It has no smaller sizes.
///
/// # Panics
/// If there are not as many pixels as the size says, or the size does not fit, see [`fits`].
#[must_use]
pub fn pack_light(width: u32, height: u32, pixels: &[Color]) -> Packed {
    assert!(fits(width, height), "{width} by {height} pixels");
    let wide = width as usize;
    assert_eq!(pixels.len(), wide * height as usize);
    let mut out = vec![0; pixels.len()];
    let rows = out.chunks_exact_mut(wide * 4);
    for (out, pixels) in rows.zip(pixels.chunks_exact(wide * 4)) {
        for (x, block) in out.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let cell = std::array::from_fn(|at| pixels[at / 4 * wide + x * 4 + at % 4].map(half));
            *block = compress(&cell);
        }
    }
    Packed {
        kind: Kind::Light,
        width,
        height,
        good: true,
        levels: vec![out],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads a block as the Direct3D specification says for mode 11.
    fn read(block: &[u8]) -> [Color; 16] {
        let bits = u128::from_le_bytes(block.try_into().unwrap());
        assert_eq!(bits & 31, 3);
        let end = |at: usize| -> [i32; 3] {
            std::array::from_fn(|c| whole((bits >> (5 + (at * 3 + c) * 10) & 1023) as i32))
        };
        let (a, b) = (end(0), end(1));
        std::array::from_fn(|at| {
            let step = match at {
                0 => bits >> 65 & 7,
                at => bits >> (64 + at * 4) & 15,
            };
            let share = SHARES[step as usize];
            std::array::from_fn(|c| {
                let bits = (((a[c] * (64 - share) + b[c] * share + 32) >> 6) * 31) >> 6;
                let (power, part) = (bits >> 10, (bits & 1023) as f32);
                match power {
                    0 => part / 16_777_216.0,
                    _ => (1.0 + part / 1024.0) * 2.0_f32.powi(power - 15),
                }
            })
        })
    }

    #[test]
    fn halves_are_the_ones_of_the_standard() {
        for (value, bits) in [
            (0.0, 0.0),
            (-3.0, 0.0),
            (1.0, 0x3c00 as f32),
            (2.0, 0x4000 as f32),
            (0.5, 0x3800 as f32),
            (65504.0, 0x7bff as f32),
            (1e9, 0x7bff as f32),
            (2.0_f32.powi(-24), 1.0),
            (2.0_f32.powi(-14), 0x400 as f32),
        ] {
            assert_eq!(half(value), bits, "{value}");
        }
        assert_eq!(half(f32::NAN), 0.0);
    }

    #[test]
    fn skies_from_dusk_to_the_sun_stay_within_a_few_percent() {
        let (width, height) = (128, 64);
        // Bluer above, brighter below, and a sun ten thousand times as bright as its surroundings.
        let pixels: Vec<Color> = (0..width * height)
            .map(|at| {
                let [x, y] = [at % width, at / width].map(|v| v as f32);
                let down = y / height as f32;
                let near = (x - 90.0).hypot(y - 20.0);
                let sun = 5000.0 * (-near * near / 40.0).exp();
                [
                    0.05 + down * 0.4 + sun,
                    0.1 + down * 0.4 + sun * 0.9,
                    0.5 + down * 0.1 + sun * 0.7,
                ]
            })
            .collect();
        let packed = pack_light(width as u32, height as u32, &pixels);
        assert_eq!(packed.bytes(), pixels.len());
        // Away from the sun, and where its light falls to nothing within a few pixels.
        let mut worst = [0.0_f32; 2];
        for (at, block) in packed.levels[0].as_chunks::<16>().0.iter().enumerate() {
            let [bx, by] = [at % (width / 4), at / (width / 4)];
            for (i, got) in read(block).into_iter().enumerate() {
                let [x, y] = [bx * 4 + i % 4, by * 4 + i / 4];
                let want = pixels[y * width + x];
                let near = (x as f32 - 90.0).hypot(y as f32 - 20.0) < 28.0;
                for (got, want) in got.into_iter().zip(want) {
                    let worst = &mut worst[usize::from(near)];
                    *worst = worst.max((got / want).ln().abs());
                }
            }
        }
        assert!(worst[0] < 0.03 && worst[1] < 0.3, "{worst:?}");
    }

    #[test]
    fn darkness_and_one_colour_stay_as_they_are() {
        for color in [[0.0; 3], [1.0, 0.25, 4.0], [0.01, 60000.0, 0.0]] {
            let packed = pack_light(64, 64, &[color; 64 * 64]);
            for block in packed.levels[0].as_chunks::<16>().0 {
                for got in read(block) {
                    for (got, want) in got.into_iter().zip(color) {
                        assert!((got - want).abs() <= want * 0.02 + 2e-6, "{got} {want}");
                    }
                }
            }
        }
    }
}
