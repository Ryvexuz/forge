//! Cleans noise out of pictures of the path tracer with a small net, on the processor.
//!
//! The net says for each pixel how much of each neighbour to take, on six scales; it never says a colour.
//! It learned from pictures of our own tracer alone: `domains/render/path-tracer/training` has the script,
//! and `net.py` there does the same as this file, step by step.
//!
//! Followed here: Bako and others 2017, "Kernel-Predicting Convolutional Networks for Denoising Monte Carlo
//! Renderings", and Vogels and others 2018, "Denoising with Kernel Prediction and Asymmetric Loss Functions"
//! (weights on several scales).
//!
//! A product and a sum are two steps here, as not every processor has both in one: so the same picture
//! comes out everywhere, bit for bit, with any number of threads.

use std::sync::OnceLock;

use threads::Pool;

pub use crate::clean_sums::Layer;
use crate::clean_sums::{Bench, Map};

type V = [f32; 3];

/// Smaller and smaller scales, each half as wide as the one before; the first is half as wide as the picture.
pub const LEVELS: usize = 5;
const WIDTHS: [usize; LEVELS] = [64, 96, 128, 160, 160];
/// Numbers that the net is told for each pixel.
const KNOWN: usize = 14;
/// What comes back from the half as wide scale for each pixel of the picture, and what is made of it there
/// together with what was told: so thin lines are not lost.
const DETAIL: usize = 16;
const LAST: usize = 32;
/// What it says for each pixel: weights for the light of 25 around it, one for this scale, nine weights for
/// colour, one for trust.
const FINE: usize = 36;
/// For pixels of smaller scales: weights for nine around it, one for this scale.
const COARSE: usize = 10;
/// Added to the colour of surfaces, so that black ones can be divided by.
pub const NONE: f32 = 0.03;
/// Sides of a picture are filled up to whole multiples of this.
pub const WHOLE: usize = 1 << LEVELS;

/// What a path tracer knows of a picture that still has noise.
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    pub wide: usize,
    /// What the two halves of the samples saw, in linear light. With one sample there is only one.
    pub halves: (&'a [V], Option<&'a [V]>),
    pub albedo: &'a [V],
    pub normal: &'a [V],
    pub depth: &'a [f32],
    /// Whether no lens made colours and normals noisy too, as it does out of focus.
    pub sharp: bool,
}

impl Seen<'_> {
    /// How many rows there are.
    ///
    /// # Errors
    /// If the parts are not of one size.
    pub fn high(&self) -> Result<usize, String> {
        let (first, second) = self.halves;
        let (wide, pixels) = (self.wide, first.len());
        let parts = [
            second.unwrap_or(first).len(),
            self.albedo.len(),
            self.normal.len(),
            self.depth.len(),
        ];
        if wide == 0
            || pixels == 0
            || !pixels.is_multiple_of(wide)
            || parts.iter().any(|n| *n != pixels)
        {
            return Err(format!(
                "{pixels} pixels in rows of {wide}, but {parts:?} of the other parts"
            ));
        }
        Ok(pixels / wide)
    }
}

/// The net with its weights. The steps are open to those who run it elsewhere, as our graphics card does.
pub struct Net {
    pub begin: Layer,
    pub down: Vec<Layer>,
    pub up: Vec<Layer>,
    pub after: Vec<Layer>,
    pub fine: Layer,
    pub last: Layer,
    pub say: Layer,
    pub coarse: Vec<Layer>,
}

/// A number of two bytes.
fn whole(half: u16) -> f32 {
    let sign = f32::from_bits(u32::from(half & 0x8000) << 16 | 0x3F80_0000);
    let (exponent, rest) = (half >> 10 & 31, f32::from(half & 1023));
    let size = if exponent == 0 {
        rest / 16_777_216.0
    } else {
        f32::from_bits((u32::from(exponent) + 112) << 23) * (1.0 + rest / 1024.0)
    };
    sign * size
}

impl Net {
    /// The one that comes with Forge. `clean_net.bin` holds what it learned.
    ///
    /// # Panics
    /// Never: a test reads the same file.
    #[must_use]
    pub fn ours() -> &'static Self {
        static OURS: OnceLock<Net> = OnceLock::new();
        OURS.get_or_init(|| {
            Self::read(include_bytes!("clean_net.bin")).expect("as many weights as it has")
        })
    }

    /// Reads weights as `training/pack.py` writes them.
    ///
    /// # Errors
    /// If there are too few or too many.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut numbers = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| whole(u16::from_le_bytes(*b)));
        let net = Self::from_numbers(&mut numbers).ok_or("too few weights")?;
        if numbers.next().is_some() || !bytes.len().is_multiple_of(2) {
            return Err("too many weights".into());
        }
        Ok(net)
    }

    /// How many weights it has.
    #[must_use]
    pub fn count() -> usize {
        let mut count = 0;
        Self::from_numbers(&mut std::iter::repeat_with(|| {
            count += 1;
            0.0
        }));
        count
    }

    fn from_numbers(n: &mut impl Iterator<Item = f32>) -> Option<Self> {
        let w = WIDTHS;
        Some(Self {
            begin: Layer::read(n, 4 * KNOWN, w[0], 3)?,
            down: (0..LEVELS)
                .map(|i| Layer::read(n, w[i.max(1) - 1], w[i], 3))
                .collect::<Option<_>>()?,
            up: (0..LEVELS - 1)
                .map(|i| Layer::read(n, w[i + 1] + w[i], w[i], 3))
                .collect::<Option<_>>()?,
            after: (0..LEVELS - 1)
                .map(|i| Layer::read(n, w[i], w[i], 3))
                .collect::<Option<_>>()?,
            fine: Layer::read(n, w[0], 4 * DETAIL, 1)?,
            last: Layer::read(n, DETAIL + KNOWN, LAST, 3)?,
            say: Layer::read(n, LAST, FINE, 1)?,
            coarse: (0..LEVELS)
                .map(|i| Layer::read(n, w[i], COARSE, 1))
                .collect::<Option<_>>()?,
        })
    }

    /// What it says for each pixel of the picture, and of each smaller scale.
    fn says(&self, known: Map, bench: &Bench<'_>) -> (Map, Vec<Map>) {
        let mut kept: Vec<Map> = Vec::with_capacity(LEVELS);
        for step in &self.down {
            let x = match kept.last() {
                Some(above) => largest(above, bench),
                None => self.begin.run(&known, bench),
            };
            kept.push(step.run(&x, bench));
            bench.give(x);
        }
        let mut x = kept.pop().expect("one for each level");
        let mut says = vec![self.coarse[LEVELS - 1].run(&x, bench)];
        for i in (0..LEVELS - 1).rev() {
            let beside = kept.pop().expect("one for each level");
            let both = joined(&x, &beside, bench);
            bench.give(x);
            bench.give(beside);
            let up = self.up[i].run(&both, bench);
            bench.give(both);
            x = self.after[i].run(&up, bench);
            bench.give(up);
            says.push(self.coarse[i].run(&x, bench));
        }
        says.reverse();
        // Four pixels stand in one, each number of all four side by side.
        let four = self.fine.run(&x, bench);
        bench.give(x);
        let size = (2 * four.wide, 2 * four.high);
        let detail = Map::new(size, DETAIL + KNOWN, bench, |y, row| {
            let pixels = row.as_chunks_mut::<{ DETAIL + KNOWN }>().0;
            for (x, to) in pixels.iter_mut().enumerate() {
                let which = y % 2 * 2 + x % 2;
                let (back, told) = to.split_at_mut(DETAIL);
                let parts = [(back, &four), (told, &known)];
                for (to, from) in parts {
                    let from = from.at(x / 2, y / 2).as_chunks::<4>().0;
                    to.iter_mut().zip(from).for_each(|(to, v)| *to = v[which]);
                }
            }
        });
        bench.give(four);
        bench.give(known);
        let last = self.last.run(&detail, bench);
        bench.give(detail);
        let fine = self.say.run(&last, bench);
        bench.give(last);
        (fine, says)
    }

    /// The picture without noise. `samples` is how many each pixel had, both halves together.
    ///
    /// # Errors
    /// If the parts are not of one size.
    pub fn clean(&self, seen: &Seen<'_>, samples: u32, pool: &Pool) -> Result<Vec<V>, String> {
        let high = seen.high()?;
        let size = (
            seen.wide.next_multiple_of(WHOLE),
            high.next_multiple_of(WHOLE),
        );
        let bench = Bench::new(pool);
        let Told {
            known,
            light,
            albedo,
        } = tell(seen, high, size, samples, &bench);
        let (fine, says) = self.says(known, &bench);

        // Smaller scales of the light: means that trust some pixels more.
        let trust = Map::new(size, 1, &bench, |y, row| {
            row.iter_mut()
                .enumerate()
                .for_each(|(x, to)| *to = positive(fine.at(x, y)[FINE - 1]));
        });
        let mut scales = vec![light];
        let mut weight = trust;
        for _ in 0..LEVELS {
            let last = &scales[scales.len() - 1];
            let less = (last.wide / 2, last.high / 2);
            let four = |x: usize, y: usize| {
                [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| (2 * x + i, 2 * y + j))
            };
            let sums = Map::new(less, 1, &bench, |y, row| {
                for (x, to) in row.iter_mut().enumerate() {
                    *to = 0.25
                        * four(x, y)
                            .iter()
                            .map(|&(x, y)| weight.at(x, y)[0])
                            .sum::<f32>();
                }
            });
            let next = Map::new(less, 3, &bench, |y, row| {
                for (x, to) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let mut sum = [0.0; 3];
                    for (x, y) in four(x, y) {
                        let w = weight.at(x, y)[0];
                        sum.iter_mut()
                            .zip(last.at(x, y))
                            .for_each(|(s, v)| *s += v * w);
                    }
                    *to = sum.map(|s| 0.25 * s / sums.at(x, y)[0]);
                }
            });
            scales.push(next);
            bench.give(std::mem::replace(&mut weight, sums));
        }
        // From the smallest scale up.
        let smallest = scales.pop().expect("six scales");
        let mut out = mixed::<9>(&smallest, &bench, &says[LEVELS - 1], 0);
        for level in (0..LEVELS).rev() {
            let own = scales.pop().expect("six scales");
            let (of, near) = match level {
                0 => (&fine, 25),
                _ => (&says[level - 1], 9),
            };
            let both = Map::new((own.wide, own.high), 3, &bench, |y, row| {
                for (x, to) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let part = positive(of.at(x, y)[near]);
                    let part = part / (part + 1.0);
                    let (a, b) = (own.at(x, y), out.at(x / 2, y / 2));
                    *to = std::array::from_fn(|k| part * a[k] + (1.0 - part) * b[k]);
                }
            });
            let next = match level {
                0 => mixed::<25>(&both, &bench, of, 0),
                _ => mixed::<9>(&both, &bench, of, 0),
            };
            for map in [own, both, std::mem::replace(&mut out, next)] {
                bench.give(map);
            }
        }
        let color = mixed::<9>(&albedo, &bench, &fine, 26);
        let rows = pool.each(high, |y| {
            let one = |x: usize| {
                let (a, b) = (out.at(x, y), color.at(x, y));
                std::array::from_fn(|k| a[k] * (b[k] + NONE))
            };
            (0..seen.wide).map(one).collect::<Vec<V>>()
        });
        Ok(rows.concat())
    }
}

/// A weight above zero out of any number. It gets small quickly, so that a pixel can leave out its neighbours.
fn positive(x: f32) -> f32 {
    let x = if x > 0.0 { 1.0 + x } else { 1.0 / (1.0 - x) };
    let x = x * x;
    x * x
}

/// The largest of each four pixels.
fn largest(x: &Map, bench: &Bench<'_>) -> Map {
    Map::new((x.wide / 2, x.high / 2), x.deep, bench, |y, out| {
        let (a, b) = (x.row(2 * y), x.row(2 * y + 1));
        for (i, to) in out.chunks_exact_mut(x.deep).enumerate() {
            let (a, b) = (
                &a[2 * i * x.deep..][..2 * x.deep],
                &b[2 * i * x.deep..][..2 * x.deep],
            );
            for (k, to) in to.iter_mut().enumerate() {
                *to = a[k].max(a[k + x.deep]).max(b[k]).max(b[k + x.deep]);
            }
        }
    })
}

/// A small map twice as large, and another behind it.
fn joined(small: &Map, other: &Map, bench: &Bench<'_>) -> Map {
    Map::new(
        (other.wide, other.high),
        small.deep + other.deep,
        bench,
        |y, out| {
            for (x, to) in out.chunks_exact_mut(small.deep + other.deep).enumerate() {
                let (a, b) = to.split_at_mut(small.deep);
                a.copy_from_slice(small.at(x / 2, y / 2));
                b.copy_from_slice(other.at(x, y));
            }
        },
    )
}

/// Each pixel out of the `N` in a square around it, by weights that are made to sum up to one. They stand in
/// `says` from `first` on.
fn mixed<const N: usize>(x: &Map, bench: &Bench<'_>, says: &Map, first: usize) -> Map {
    let side = if N == 25 { 5 } else { 3 };
    // Beyond the border it goes on as at the border.
    let near = |at: usize, end: usize| -> [usize; 5] {
        std::array::from_fn(|k| (at + k).saturating_sub(side / 2).min(end - 1))
    };
    Map::new((x.wide, x.high), 3, bench, |y, out| {
        let rows = near(y, x.high).map(|y| x.row(y).as_chunks::<3>().0);
        let says = says.row(y).chunks_exact(says.deep);
        let pixels = out.as_chunks_mut::<3>().0.iter_mut().zip(says);
        #[inline(always)]
        fn all<'a, const N: usize>(
            pixels: impl Iterator<Item = (usize, (&'a mut V, &'a [f32]))>,
            rows: &[&[V]; 5],
            side: usize,
            near: impl Fn(usize) -> [usize; 5],
        ) {
            for (i, (to, says)) in pixels {
                let mut w = [0.0; N];
                w.iter_mut().zip(says).for_each(|(w, v)| *w = positive(*v));
                let columns = near(i);
                let mut sum = [0.0; 4];
                for (row, w) in rows.iter().zip(w.chunks_exact(side)) {
                    for (column, w) in columns.iter().zip(w) {
                        let [r, g, b] = row[*column];
                        sum.iter_mut()
                            .zip([r, g, b, 1.0])
                            .for_each(|(s, v)| *s += v * w);
                    }
                }
                *to = [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3]];
            }
        }
        let pixels = pixels.map(|(to, says)| (to, &says[first..])).enumerate();
        let near = |i| near(i, x.wide);
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            #[target_feature(enable = "avx2")]
            fn wide<'a, const N: usize>(
                pixels: impl Iterator<Item = (usize, (&'a mut V, &'a [f32]))>,
                rows: &[&[V]; 5],
                side: usize,
                near: impl Fn(usize) -> [usize; 5],
            ) {
                all::<N>(pixels, rows, side, near);
            }
            // SAFETY: this processor has what the function needs, as was just asked.
            return unsafe { wide::<N>(pixels, &rows, side, near) };
        }
        all::<N>(pixels, &rows, side, near);
    })
}

struct Told {
    /// What the net is told, four pixels in one.
    known: Map,
    /// Light without the colour of the surfaces.
    light: Map,
    albedo: Map,
}

/// A number that is no light or distance counts as none.
fn good(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// How bright a picture is and how far away what is seen in it.
#[derive(Clone, Copy, Debug)]
pub struct Middles {
    /// What to multiply with so that it is as bright as a wall in daylight.
    pub bright: f32,
    pub far: f32,
}

impl Middles {
    /// The middles of the logarithms of squares of eight, of a picture filled up to `size`. Nothing is seen
    /// where the depth is 0.
    #[must_use]
    pub fn of(seen: &Seen<'_>, high: usize, size: (usize, usize), pool: &Pool) -> Self {
        let (first, second) = (seen.halves.0, seen.halves.1.unwrap_or(seen.halves.0));
        let at = |x: usize, y: usize| y.min(high - 1) * seen.wide + x.min(seen.wide - 1);
        let color = |p: usize| -> V {
            std::array::from_fn(|k| 0.5 * (good(first[p][k]) + good(second[p][k])))
        };
        let (across, down) = (size.0 / 8, size.1 / 8);
        let squares = pool
            .each(down, |j| {
                let one = |i: usize| {
                    let (mut light, mut far, mut some) = (0.0_f64, 0.0_f64, 0.0_f64);
                    for y in 8 * j..8 * j + 8 {
                        for x in 8 * i..8 * i + 8 {
                            let c = color(at(x, y));
                            light += f64::from(0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]);
                            let depth = good(seen.depth[at(x, y)]);
                            far += f64::from(depth);
                            some += f64::from(u8::from(depth > 0.0));
                        }
                    }
                    (light / 64.0, (some > 0.0).then(|| far / some))
                };
                (0..across).map(one).collect::<Vec<_>>()
            })
            .concat();
        let mean = squares.iter().map(|s| s.0).sum::<f64>() / squares.len() as f64;
        let logs: f64 = squares
            .iter()
            .map(|s| doublings(s.0 + 1e-5 * mean + 1e-20))
            .sum();
        let bright = (0.2 / doubled(logs / squares.len() as f64)) as f32;
        let depths: Vec<f64> = squares
            .iter()
            .filter_map(|s| s.1)
            .map(|far| doublings(far.max(1e-6)))
            .collect();
        let far = doubled(depths.iter().sum::<f64>() / depths.len().max(1) as f64) as f32;
        Self { bright, far }
    }
}

fn tell(
    seen: &Seen<'_>,
    high: usize,
    size: (usize, usize),
    samples: u32,
    bench: &Bench<'_>,
) -> Told {
    let (first, second) = (seen.halves.0, seen.halves.1.unwrap_or(seen.halves.0));
    // Outside the picture it goes on as at its border.
    let at = |x: usize, y: usize| y.min(high - 1) * seen.wide + x.min(seen.wide - 1);
    let color =
        |p: usize| -> V { std::array::from_fn(|k| 0.5 * (good(first[p][k]) + good(second[p][k]))) };

    let Middles {
        bright,
        far: middle,
    } = Middles::of(seen, high, size, bench.pool);
    let many = doublings(f64::from(samples.max(1))) as f32 / 8.0;

    let albedo = Map::new(size, 3, bench, |y, row| {
        for (x, to) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            *to = seen.albedo[at(x, y)].map(good);
        }
    });
    let light = Map::new(size, 3, bench, |y, row| {
        for (x, to) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (c, a) = (color(at(x, y)), albedo.at(x, y));
            *to = std::array::from_fn(|k| c[k] / (a[k] + NONE));
        }
    });
    let squash = |v: f32| v / (v + 1.0);
    let grey = |c: V| (good(c[0]) + good(c[1]) + good(c[2])) / 3.0;
    let known = Map::new((size.0 / 2, size.1 / 2), 4 * KNOWN, bench, |j, row| {
        for (i, to) in row
            .as_chunks_mut::<{ 4 * KNOWN }>()
            .0
            .iter_mut()
            .enumerate()
        {
            for four in 0..4 {
                let (x, y) = (2 * i + four % 2, 2 * j + four / 2);
                let p = at(x, y);
                let (l, a) = (light.at(x, y), albedo.at(x, y));
                let (g, h) = (grey(first[p]), grey(second[p]));
                let n = seen.normal[p].map(|v| if v.is_finite() { v } else { 0.0 });
                let far = good(seen.depth[p]);
                let all: [f32; KNOWN] = [
                    squash(l[0] * bright),
                    squash(l[1] * bright),
                    squash(l[2] * bright),
                    squash(0.5 * (g + h) * bright),
                    (g - h).abs() / (g + h + 0.02 / bright),
                    a[0],
                    a[1],
                    a[2],
                    n[0],
                    n[1],
                    n[2],
                    far / (far + middle),
                    many,
                    f32::from(u8::from(seen.sharp)),
                ];
                all.iter()
                    .enumerate()
                    .for_each(|(k, v)| to[4 * k + four] = *v);
            }
        }
    });
    Told {
        known,
        light,
        albedo,
    }
}

/// How often 1 is doubled to give this, for normal numbers above zero. Made of sums and products alone, so it
/// is the same on every computer.
fn doublings(v: f64) -> f64 {
    let bits = v.to_bits();
    let mut whole = (bits >> 52) as i64 - 1023;
    let mut rest = f64::from_bits(bits & ((1 << 52) - 1) | 1023 << 52);
    if rest > std::f64::consts::SQRT_2 {
        rest *= 0.5;
        whole += 1;
    }
    // The logarithm is twice the area tangent of this.
    let t = (rest - 1.0) / (rest + 1.0);
    let sum = (0..12)
        .rev()
        .fold(0.0, |sum, k| sum * t * t + 1.0 / f64::from(2 * k + 1));
    whole as f64 + 2.0 * t * sum * std::f64::consts::LOG2_E
}

/// 1 doubled so often, for up to a thousand times or halves.
fn doubled(times: f64) -> f64 {
    let whole = times.clamp(-1000.0, 1000.0).round();
    let rest = (times - whole) * std::f64::consts::LN_2;
    let sum = (1..16)
        .rev()
        .fold(1.0, |sum, k| 1.0 + sum * rest / f64::from(k));
    sum * f64::from_bits(((whole as i64 + 1023) as u64) << 52)
}

#[cfg(test)]
mod tests {
    use super::{doubled, doublings};

    #[test]
    fn logarithms_and_powers_are_right() {
        for i in -400..400 {
            let v = 1.07_f64.powi(i) * 1.3;
            assert!(
                (doublings(v) - v.log2()).abs() < 1e-13 * v.log2().abs().max(1.0),
                "{v}"
            );
            let x = f64::from(i) * 0.37;
            assert!((doubled(x) / x.exp2() - 1.0).abs() < 1e-14, "{x}");
        }
    }
}
