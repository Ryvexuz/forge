//! Compresses light without an upper limit as BC6H.
//!
//! All blocks are of the kind with two ends of 10 bits and 16 steps between them. It loses little
//! with skies, which are smooth, and leaves nothing to search for. Differences count as those
//! between the bits of half floats, which are nearly those between logarithms, so that dark parts
//! are as good as bright ones.

use crate::pack::{Kind, Packed, fits};
use threads::Pool;
use threads::prelude::*;

/// How much of the second end each step means, in parts of 64.
const SHARES: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

const SHARES_T: [f32; 16] = [
    0.0,
    4.0 / 64.0,
    9.0 / 64.0,
    13.0 / 64.0,
    17.0 / 64.0,
    21.0 / 64.0,
    26.0 / 64.0,
    30.0 / 64.0,
    34.0 / 64.0,
    38.0 / 64.0,
    43.0 / 64.0,
    47.0 / 64.0,
    51.0 / 64.0,
    55.0 / 64.0,
    60.0 / 64.0,
    1.0,
];

const SHARES_S: [f32; 16] = [
    1.0,
    60.0 / 64.0,
    55.0 / 64.0,
    51.0 / 64.0,
    47.0 / 64.0,
    43.0 / 64.0,
    38.0 / 64.0,
    34.0 / 64.0,
    30.0 / 64.0,
    26.0 / 64.0,
    21.0 / 64.0,
    17.0 / 64.0,
    13.0 / 64.0,
    9.0 / 64.0,
    4.0 / 64.0,
    0.0,
];

type Color = [f32; 3];

/// The bits of the half float nearest to a value, as a number. What is below zero is zero.
#[inline]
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
    (value.to_bits() - ((127 - 15) << 23)) as f32 * (1.0 / 8192.0)
}

/// An end as it is stored.
#[inline]
fn stored(end: f32) -> i32 {
    ((end - 15.5) * (1.0 / 31.0)).round().clamp(0.0, 1023.0) as i32
}

/// What a graphics card makes of a stored end, in parts of 65536.
#[inline]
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

#[inline]
fn dist_sq(p: Color, q: Color) -> f32 {
    let d0 = p[0] - q[0];
    let d1 = p[1] - q[1];
    let d2 = p[2] - q[2];
    d0 * d0 + d1 * d1 + d2 * d2
}

/// Gives each pixel the best step between two ends.
fn attempt(pixels: &[Color; 16], ends: [Color; 2]) -> Try {
    let ends = ends.map(|end| end.map(stored));
    let [a, b] = ends.map(|end| end.map(whole));
    let mut palette = [[0.0_f32; 3]; 16];
    for (slot, &share) in palette.iter_mut().zip(&SHARES) {
        let inv = 64 - share;
        let m0 = (a[0] * inv + b[0] * share + 32) >> 6;
        let m1 = (a[1] * inv + b[1] * share + 32) >> 6;
        let m2 = (a[2] * inv + b[2] * share + 32) >> 6;
        *slot = [
            ((m0 * 31) >> 6) as f32,
            ((m1 * 31) >> 6) as f32,
            ((m2 * 31) >> 6) as f32,
        ];
    }
    let p0 = palette[0];
    let p15 = palette[15];
    let way = [p15[0] - p0[0], p15[1] - p0[1], p15[2] - p0[2]];
    let long = way[0] * way[0] + way[1] * way[1] + way[2] * way[2];
    let scale = if long > 0.0 { 15.0 / long } else { 0.0 };
    let mut lost = 0.0_f32;
    let mut steps = [0_usize; 16];
    for (step_out, &pixel) in steps.iter_mut().zip(pixels) {
        let along =
            (pixel[0] - p0[0]) * way[0] + (pixel[1] - p0[1]) * way[1] + (pixel[2] - p0[2]) * way[2];
        let near = (along * scale + 0.5).clamp(0.0, 15.0) as usize;
        // The steps are not quite even; check near - 1, near, near + 1 in order.
        let mut best_step = near;
        let mut best_off = dist_sq(pixel, palette[near]);
        if near > 0 {
            let off = dist_sq(pixel, palette[near - 1]);
            if off <= best_off {
                best_off = off;
                best_step = near - 1;
            }
        }
        if near < 15 {
            let off = dist_sq(pixel, palette[near + 1]);
            if off < best_off {
                best_off = off;
                best_step = near + 1;
            }
        }
        lost += best_off;
        *step_out = best_step;
    }
    Try { ends, steps, lost }
}

/// The ends that lose the least when the pixels keep these steps.
fn better(pixels: &[Color; 16], steps: &[usize; 16]) -> Option<[Color; 2]> {
    let (mut aa, mut ab, mut bb) = (0.0_f32, 0.0_f32, 0.0_f32);
    let (mut av0, mut av1, mut av2) = (0.0_f32, 0.0_f32, 0.0_f32);
    let (mut bv0, mut bv1, mut bv2) = (0.0_f32, 0.0_f32, 0.0_f32);
    for (pixel, &step) in pixels.iter().zip(steps) {
        let t = SHARES_T[step];
        let s = SHARES_S[step];
        aa += s * s;
        ab += s * t;
        bb += t * t;
        av0 += s * pixel[0];
        av1 += s * pixel[1];
        av2 += s * pixel[2];
        bv0 += t * pixel[0];
        bv1 += t * pixel[1];
        bv2 += t * pixel[2];
    }
    let whole = aa * bb - ab * ab;
    (whole > 1e-4).then(|| {
        let inv = 1.0 / whole;
        [
            [
                (av0 * bb - bv0 * ab) * inv,
                (av1 * bb - bv1 * ab) * inv,
                (av2 * bb - bv2 * ab) * inv,
            ],
            [
                (bv0 * aa - av0 * ab) * inv,
                (bv1 * aa - av1 * ab) * inv,
                (bv2 * aa - av2 * ab) * inv,
            ],
        ]
    })
}

/// The ends of the line that the pixels lie along.
fn line(pixels: &[Color; 16]) -> [Color; 2] {
    let (mut m0, mut m1, mut m2) = (0.0_f32, 0.0_f32, 0.0_f32);
    for p in pixels {
        m0 += p[0];
        m1 += p[1];
        m2 += p[2];
    }
    let middle = [m0 * (1.0 / 16.0), m1 * (1.0 / 16.0), m2 * (1.0 / 16.0)];
    let (mut s00, mut s01, mut s02, mut s11, mut s12, mut s22) =
        (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    for pixel in pixels {
        let o0 = pixel[0] - middle[0];
        let o1 = pixel[1] - middle[1];
        let o2 = pixel[2] - middle[2];
        s00 += o0 * o0;
        s01 += o0 * o1;
        s02 += o0 * o2;
        s11 += o1 * o1;
        s12 += o1 * o2;
        s22 += o2 * o2;
    }
    if s00 == 0.0 && s11 == 0.0 && s22 == 0.0 {
        return [middle; 2];
    }
    let spread = [[s00, s01, s02], [s01, s11, s12], [s02, s12, s22]];
    // Turns toward the direction in which they differ most. The start is one that they do differ
    // in.
    let most = if s11 > s00 {
        if s22 > s11 { 2 } else { 1 }
    } else if s22 > s00 {
        2
    } else {
        0
    };
    let mut way = spread[most];
    for _ in 0..4 {
        let n0 = spread[0][0] * way[0] + spread[0][1] * way[1] + spread[0][2] * way[2];
        let n1 = spread[1][0] * way[0] + spread[1][1] * way[1] + spread[1][2] * way[2];
        let n2 = spread[2][0] * way[0] + spread[2][1] * way[1] + spread[2][2] * way[2];
        let size = n0.abs().max(n1.abs()).max(n2.abs());
        if size == 0.0 {
            return [middle; 2];
        }
        let inv = 1.0 / size;
        way = [n0 * inv, n1 * inv, n2 * inv];
    }
    let long = way[0] * way[0] + way[1] * way[1] + way[2] * way[2];
    let mut least = f32::MAX;
    let mut most = f32::MIN;
    for p in pixels {
        let dot =
            (p[0] - middle[0]) * way[0] + (p[1] - middle[1]) * way[1] + (p[2] - middle[2]) * way[2];
        least = least.min(dot);
        most = most.max(dot);
    }
    let inv_long = 1.0 / long;
    let lo = least * inv_long;
    let hi = most * inv_long;
    [
        [
            middle[0] + way[0] * lo,
            middle[1] + way[1] * lo,
            middle[2] + way[2] * lo,
        ],
        [
            middle[0] + way[0] * hi,
            middle[1] + way[1] * hi,
            middle[2] + way[2] * hi,
        ],
    ]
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

fn pack_light_row(wide: usize, src_rows: &[Color], out_row: &mut [u8]) {
    let r0 = &src_rows[0..wide];
    let r1 = &src_rows[wide..2 * wide];
    let r2 = &src_rows[2 * wide..3 * wide];
    let r3 = &src_rows[3 * wide..4 * wide];
    for (x, block) in out_row.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let s = x * 4;
        let cell = [
            r0[s].map(half),
            r0[s + 1].map(half),
            r0[s + 2].map(half),
            r0[s + 3].map(half),
            r1[s].map(half),
            r1[s + 1].map(half),
            r1[s + 2].map(half),
            r1[s + 3].map(half),
            r2[s].map(half),
            r2[s + 1].map(half),
            r2[s + 2].map(half),
            r2[s + 3].map(half),
            r3[s].map(half),
            r3[s + 1].map(half),
            r3[s + 2].map(half),
            r3[s + 3].map(half),
        ];
        *block = compress(&cell);
    }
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
    let row_len = wide * 4;
    if pixels.len() >= 16_384 {
        let block_rows = height as usize / 4;
        let band_rows = (block_rows / 16).clamp(2, 16);
        let band_len = band_rows * row_len;
        Pool::shared().run(|| {
            out.par_chunks_mut(band_len)
                .zip(pixels.par_chunks(band_len))
                .for_each(|(out_band, src_band)| {
                    for (out_row, src_rows) in out_band
                        .chunks_exact_mut(row_len)
                        .zip(src_band.chunks_exact(row_len))
                    {
                        pack_light_row(wide, src_rows, out_row);
                    }
                });
        });
    } else {
        for (out_row, src_rows) in out
            .chunks_exact_mut(row_len)
            .zip(pixels.chunks_exact(row_len))
        {
            pack_light_row(wide, src_rows, out_row);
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

    #[test]
    fn parallel_pack_light_matches_sequential_rows() {
        let (width, height) = (128, 128);
        let pixels: Vec<Color> = (0..width * height)
            .map(|at| {
                let x = (at % width) as f32 / width as f32;
                let y = (at / width) as f32 / height as f32;
                [0.02 + x * 4.0, 0.1 + y * 12.0, 0.5 + (x * y) * 50.0]
            })
            .collect();
        let packed = pack_light(width as u32, height as u32, &pixels);
        let mut seq = vec![0_u8; pixels.len()];
        for (out_row, src_rows) in seq
            .chunks_exact_mut(width * 4)
            .zip(pixels.chunks_exact(width * 4))
        {
            pack_light_row(width, src_rows, out_row);
        }
        assert_eq!(packed.levels[0], seq);
    }
}
