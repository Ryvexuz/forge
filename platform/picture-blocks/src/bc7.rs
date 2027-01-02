//! Our own compression to BC7, next to the one that [`crate::pack`] uses.
//!
//! It is written from the format as the Khronos Data Format Specification and the Direct3D 11
//! documentation describe it, and knows two of the eight modes so far:
//!
//! - Mode 6 has one line through all four channels, with ends of 7 bits, a lowest bit for each end,
//!   and 16 steps between them.
//! - Mode 1 divides the block into two areas, each with a line of its own through the three colours.
//!   Its ends have 6 bits and a lowest bit for both together, with 8 steps between them. Alpha is
//!   always 255.
//!
//! What is lost is the sum of the squares in all channels alike. All of it is worked out in whole
//! numbers that `f32` holds exactly, and the rest with operations that IEEE 754 defines to the last
//! bit, so that the same pixels give the same blocks everywhere.

use crate::pack::Care;
use crate::read::{SHARE3, SHARE4, TWO, TWO_SECOND};

/// Four numbers, one for each channel.
type Four = [f32; 4];

/// How a mode writes down the line of an area.
struct Form {
    /// Channels that the line goes through. The others are 255.
    channels: usize,
    /// Bits of each channel of an end, without the lowest one.
    bits: u32,
    /// What the lowest bits of the two ends can be.
    lows: &'static [[u8; 2]],
    /// How far each step is from the first end, in parts of 64.
    shares: &'static [u16],
}

const SIX: Form = Form {
    channels: 4,
    bits: 7,
    lows: &[[0, 0], [0, 1], [1, 0], [1, 1]],
    shares: &SHARE4,
};

const ONE: Form = Form {
    channels: 3,
    bits: 6,
    lows: &[[0, 0], [1, 1]],
    shares: &SHARE3,
};

impl Form {
    /// The 8 bits that a graphics card makes of an end.
    fn widen(&self, stored: u8, low: u8) -> u8 {
        let total = self.bits + 1;
        let whole = u32::from(stored << 1 | low) << (8 - total);
        (whole | whole >> total) as u8
    }

    /// What comes nearest to `value` with this lowest bit.
    fn narrow(&self, value: f32, low: u8) -> u8 {
        let most = (1 << self.bits) - 1;
        let steps = ((2 << self.bits) - 1) as f32;
        let about = ((value * steps / 255.0 - f32::from(low)) * 0.5 + 0.5) as i32;
        let off = |stored: u8| (f32::from(self.widen(stored, low)) - value).abs();
        let near = [about, about - 1, about + 1].map(|stored| stored.clamp(0, most) as u8);
        let nearer = |a: u8, b: u8| if off(b) < off(a) { b } else { a };
        nearer(nearer(near[0], near[1]), near[2])
    }
}

/// The pixels of an area, channel by channel. Only the first `count` are there.
struct Area {
    count: usize,
    values: [[f32; 16]; 4],
}

impl Area {
    fn new(cell: &[u8; 64], inside: impl Fn(usize) -> bool) -> Self {
        let mut out = Self {
            count: 0,
            values: [[0.0; 16]; 4],
        };
        for (at, pixel) in cell.as_chunks::<4>().0.iter().enumerate() {
            if inside(at) {
                for (values, value) in out.values.iter_mut().zip(pixel) {
                    values[out.count] = f32::from(*value);
                }
                out.count += 1;
            }
        }
        out
    }

    fn pixel(&self, at: usize) -> Four {
        self.values.map(|values| values[at])
    }

    fn is_plain(&self) -> bool {
        let same = |values: &[f32; 16]| values[..self.count].iter().all(|v| *v == values[0]);
        self.values.iter().all(same)
    }
}

/// The two areas of a block in mode 1.
fn halves(cell: &[u8; 64], shape: u8) -> [Area; 2] {
    let inside = TWO[usize::from(shape)];
    [0, 1].map(|which| Area::new(cell, |at| inside >> at & 1 == which))
}

/// How an area is written down, and the squares of what that loses.
#[derive(Clone, Copy)]
struct Line {
    ends: [[u8; 4]; 2],
    low: [u8; 2],
    steps: [u8; 16],
    lost: f32,
}

impl Line {
    /// The best steps for these ends.
    fn new(area: &Area, form: &Form, ends: [[u8; 4]; 2], low: [u8; 2]) -> Self {
        let wide: [[i32; 4]; 2] = std::array::from_fn(|end| {
            std::array::from_fn(|channel| match channel < form.channels {
                true => i32::from(form.widen(ends[end][channel], low[end])),
                false => 255,
            })
        });
        let mut least = [f32::MAX; 16];
        let mut steps = [0_i32; 16];
        for (step, share) in form.shares.iter().enumerate() {
            let share = i32::from(*share);
            let mut lost = [0.0_f32; 16];
            for (channel, values) in area.values.iter().enumerate() {
                let [a, b] = [wide[0][channel], wide[1][channel]];
                let here = ((a * (64 - share) + b * share + 32) >> 6) as f32;
                for (lost, value) in lost.iter_mut().zip(values) {
                    *lost += (value - here) * (value - here);
                }
            }
            for ((least, best), lost) in least.iter_mut().zip(&mut steps).zip(lost) {
                let better = lost < *least;
                *best = if better { step as i32 } else { *best };
                *least = if better { lost } else { *least };
            }
        }
        Self {
            ends,
            low,
            steps: steps.map(|step| step as u8),
            lost: least[..area.count].iter().sum(),
        }
    }

    /// The best of all lowest bits for a line between two points.
    fn between(area: &Area, form: &Form, points: [Four; 2]) -> Self {
        let tries = form.lows.iter().map(|low| {
            let end = |end: usize| points[end].map(|value| form.narrow(value, low[end]));
            Self::new(area, form, [end(0), end(1)], *low)
        });
        least(tries).expect("there are lowest bits")
    }

    /// An area with a single colour. Between two ends there are values that no end can have, so
    /// every channel takes the pair that comes nearest at the same step.
    fn plain(area: &Area, form: &Form) -> Self {
        let color = area.pixel(0);
        let mut best = None;
        for low in form.lows {
            for (step, share) in form.shares[..form.shares.len() / 2].iter().enumerate() {
                let share = i32::from(*share);
                let mut ends = [[0_u8; 4]; 2];
                let mut lost = 0.0;
                for channel in 0..form.channels {
                    let want = color[channel];
                    let near = low.map(|low| {
                        let middle = i32::from(form.narrow(want, low));
                        let most = (1 << form.bits) - 1;
                        [0, -1, 1].map(|by| (middle + by).clamp(0, most) as u8)
                    });
                    let mut least = f32::MAX;
                    for (a, b) in near[0].iter().flat_map(|a| near[1].map(|b| (*a, b))) {
                        let [x, y] = [form.widen(a, low[0]), form.widen(b, low[1])].map(i32::from);
                        let off = ((x * (64 - share) + y * share + 32) >> 6) as f32 - want;
                        if off * off < least {
                            least = off * off;
                            [ends[0][channel], ends[1][channel]] = [a, b];
                        }
                    }
                    lost += least;
                }
                let lost = lost * area.count as f32;
                if best.is_none_or(|best: Self| lost < best.lost) {
                    best = Some(Self {
                        ends,
                        low: *low,
                        steps: [step as u8; 16],
                        lost,
                    });
                }
            }
        }
        best.expect("there are lowest bits")
    }

    /// Finds a good line through an area.
    fn through(area: &Area, form: &Form, care: Care) -> Self {
        if area.is_plain() {
            return Self::plain(area, form);
        }
        let (rounds, walks) = match care {
            Care::Quick => (2, 0),
            Care::Good => (6, 8),
        };
        let mut best = Self::between(area, form, along(area, form));
        for _ in 0..rounds {
            let Some(points) = best.fitted(area, form) else {
                break;
            };
            let next = Self::between(area, form, points);
            if next.lost >= best.lost {
                break;
            }
            best = next;
        }
        for _ in 0..walks {
            if best.lost == 0.0 || !best.walk(area, form) {
                break;
            }
        }
        best
    }

    /// The ends that lose the least when all pixels keep their steps.
    fn fitted(&self, area: &Area, form: &Form) -> Option<[Four; 2]> {
        let [mut aa, mut ab, mut bb] = [0.0_f32; 3];
        let mut sums = [[0.0_f32; 4]; 2];
        for (at, step) in self.steps[..area.count].iter().enumerate() {
            let b = f32::from(form.shares[usize::from(*step)]) / 64.0;
            let a = 1.0 - b;
            aa += a * a;
            ab += a * b;
            bb += b * b;
            for (channel, value) in area.pixel(at).into_iter().enumerate() {
                sums[0][channel] += a * value;
                sums[1][channel] += b * value;
            }
        }
        let size = aa * bb - ab * ab;
        // All pixels have the same step, and any line through that point is as good.
        if size < 1e-4 {
            return None;
        }
        let solve = |x: f32, y: f32, with: usize, less: usize| -> Four {
            std::array::from_fn(|channel| {
                let value = (sums[with][channel] * x - sums[less][channel] * y) / size;
                value.clamp(0.0, 255.0)
            })
        };
        Some([solve(bb, ab, 0, 1), solve(aa, ab, 1, 0)])
    }

    /// Moves each channel of each end by one wherever that helps. Says whether it did anywhere.
    fn walk(&mut self, area: &Area, form: &Form) -> bool {
        let before = self.lost;
        let most = (1 << form.bits) - 1;
        for end in 0..2 {
            for channel in 0..form.channels {
                for by in [-1, 1] {
                    let to = i32::from(self.ends[end][channel]) + by;
                    if (0..=most).contains(&to) {
                        let mut ends = self.ends;
                        ends[end][channel] = to as u8;
                        let next = Self::new(area, form, ends, self.low);
                        if next.lost < self.lost {
                            *self = next;
                        }
                    }
                }
            }
        }
        self.lost < before
    }

    /// The same line with its ends the other way round if `pixel` is nearer to the second one. The
    /// highest bit of its step is not written down, and has to be 0.
    fn turned(mut self, form: &Form, pixel: usize) -> Self {
        let last = form.shares.len() as u8 - 1;
        if self.steps[pixel] > last / 2 {
            self.ends.swap(0, 1);
            self.low.swap(0, 1);
            self.steps = self.steps.map(|step| last - step);
        }
        self
    }
}

/// The first of those that lose the least.
fn least(lines: impl Iterator<Item = Line>) -> Option<Line> {
    lines.reduce(|best, line| if line.lost < best.lost { line } else { best })
}

/// How pixels are spread around their middle: the sums of the products of every two channels.
type Spread = [Four; 4];

/// The direction in which pixels are spread the most, not of any particular length. Zero if they
/// are not spread at all.
fn direction(spread: &Spread) -> Four {
    let widest = (1..4).fold(0, |best, channel| {
        if spread[channel][channel] > spread[best][best] {
            channel
        } else {
            best
        }
    });
    let mut out = spread[widest];
    // Every time, what is not in that direction becomes less.
    for _ in 0..6 {
        let most = out.iter().fold(0.0_f32, |most, v| most.max(v.abs()));
        if most <= 0.0 {
            return [0.0; 4];
        }
        let unit = out.map(|v| v / most);
        out = spread.map(|row| dot(&row, &unit));
    }
    out
}

fn dot(a: &Four, b: &Four) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Where the pixels of an area begin and end along the direction in which they are spread the most.
fn along(area: &Area, form: &Form) -> [Four; 2] {
    let count = area.count as f32;
    let middle = area
        .values
        .map(|values| values[..area.count].iter().sum::<f32>() / count);
    let from_middle = |at: usize| -> Four {
        let pixel = area.pixel(at);
        std::array::from_fn(|channel| match channel < form.channels {
            true => pixel[channel] - middle[channel],
            false => 0.0,
        })
    };
    let mut spread = [[0.0; 4]; 4];
    for off in (0..area.count).map(from_middle) {
        for (row, a) in spread.iter_mut().zip(off) {
            for (sum, b) in row.iter_mut().zip(off) {
                *sum += a * b;
            }
        }
    }
    let way = direction(&spread);
    let size = dot(&way, &way);
    if size <= 0.0 {
        return [middle; 2];
    }
    let (from, to) = (0..area.count)
        .map(|at| dot(&from_middle(at), &way) / size)
        .fold((0.0_f32, 0.0_f32), |(from, to), v| (from.min(v), to.max(v)));
    [from, to].map(|far| {
        std::array::from_fn(|channel| (middle[channel] + way[channel] * far).clamp(0.0, 255.0))
    })
}

/// The ways to divide a block in two, the most promising ones first: those where the pixels of both
/// areas are close to a line.
fn shapes(cell: &[u8; 64]) -> [u8; 64] {
    // For each pixel that it is 1, its colour, and the products of every two channels. Sums of
    // these are whole numbers that `f32` holds exactly.
    type Sums = [f32; 10];
    let pixels: [Sums; 16] = std::array::from_fn(|at| {
        let [r, g, b] = [0, 1, 2].map(|channel| f32::from(cell[at * 4 + channel]));
        [1.0, r, g, b, r * r, g * g, b * b, r * g, r * b, g * b]
    });
    let add = |mut sums: Sums, pixel: &Sums| {
        sums.iter_mut().zip(pixel).for_each(|(sum, v)| *sum += v);
        sums
    };
    let all = pixels.iter().fold([0.0; 10], add);
    let lost = |[count, r, g, b, rr, gg, bb, rg, rb, gb]: Sums| {
        let off = |product: f32, a: f32, b: f32| product - a * b / count;
        let [rr, gg, bb] = [off(rr, r, r), off(gg, g, g), off(bb, b, b)];
        let [rg, rb, gb] = [off(rg, r, g), off(rb, r, b), off(gb, g, b)];
        let spread = [
            [rr, rg, rb, 0.0],
            [rg, gg, gb, 0.0],
            [rb, gb, bb, 0.0],
            [0.0; 4],
        ];
        let way = direction(&spread);
        let size = dot(&way, &way);
        if size <= 0.0 {
            return 0.0;
        }
        let on_line = dot(&spread.map(|row| dot(&row, &way)), &way) / size;
        // There are 7 steps on the line, which lose some as well.
        (rr + gg + bb - on_line).max(0.0) + on_line / 49.0
    };
    let mut order: [(f32, u8); 64] = std::array::from_fn(|shape| {
        let inside = (0..16).filter(|at| TWO[shape] >> at & 1 == 1);
        let second = inside.fold([0.0; 10], |sums, at| add(sums, &pixels[at]));
        let first = std::array::from_fn(|at| all[at] - second[at]);
        (lost(first) + lost(second), shape as u8)
    });
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    order.map(|(_, shape)| shape)
}

/// Puts numbers one after the other, from the lowest bits upwards.
struct Bits {
    block: u128,
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u8, count: u32) {
        self.block |= u128::from(value) << self.used;
        self.used += count;
    }

    fn done(self) -> [u8; 16] {
        debug_assert_eq!(self.used, 128);
        self.block.to_le_bytes()
    }
}

fn write_six(line: Line) -> [u8; 16] {
    let line = line.turned(&SIX, 0);
    let mut bits = Bits { block: 0, used: 0 };
    bits.put(1 << 6, 7);
    for channel in 0..4 {
        line.ends.iter().for_each(|end| bits.put(end[channel], 7));
    }
    line.low.iter().for_each(|low| bits.put(*low, 1));
    for (at, step) in line.steps.iter().enumerate() {
        bits.put(*step, if at == 0 { 3 } else { 4 });
    }
    bits.done()
}

fn write_one(shape: u8, lines: [Line; 2]) -> [u8; 16] {
    let inside = TWO[usize::from(shape)];
    let second = usize::from(TWO_SECOND[usize::from(shape)]);
    let [first, other] = lines;
    // The bit that is missing in the second area is not always that of its first pixel.
    let place = (0..second).filter(|at| inside >> at & 1 == 1).count();
    let lines = [first.turned(&ONE, 0), other.turned(&ONE, place)];
    let mut bits = Bits { block: 0, used: 0 };
    bits.put(1 << 1, 2);
    bits.put(shape, 6);
    for channel in 0..3 {
        for end in lines.iter().flat_map(|line| &line.ends) {
            bits.put(end[channel], 6);
        }
    }
    lines.iter().for_each(|line| bits.put(line.low[0], 1));
    let mut next = [0; 2];
    for at in 0..16 {
        let area = usize::from(inside >> at & 1);
        let step = lines[area].steps[next[area]];
        next[area] += 1;
        bits.put(step, if at == 0 || at == second { 2 } else { 3 });
    }
    bits.done()
}

/// Compresses the 16 pixels of a block, row by row with four bytes each.
#[must_use]
pub fn compress(cell: &[u8; 64], care: Care) -> [u8; 16] {
    best(cell, care).0
}

/// A block, and the squares of what it loses.
fn best(cell: &[u8; 64], care: Care) -> ([u8; 16], f32) {
    let whole = Line::through(&Area::new(cell, |_| true), &SIX, care);
    let solid = cell.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255);
    if whole.lost == 0.0 || !solid {
        return (write_six(whole), whole.lost);
    }
    let tries = match care {
        Care::Quick => 2,
        Care::Good => 12,
    };
    let mut least = whole.lost;
    let mut best = None;
    for shape in &shapes(cell)[..tries] {
        let [one, two] = halves(cell, *shape);
        let first = Line::through(&one, &ONE, care);
        if first.lost >= least {
            continue;
        }
        let second = Line::through(&two, &ONE, care);
        if first.lost + second.lost < least {
            least = first.lost + second.lost;
            best = Some((*shape, [first, second]));
        }
    }
    match best {
        Some((shape, lines)) => (write_one(shape, lines), least),
        None => (write_six(whole), least),
    }
}

/// Compresses blocks of 64 bytes, each with 16 pixels row by row, into blocks of 16 bytes.
///
/// # Panics
/// If `cells` has a part of a block, or `out` is not a quarter as long.
pub fn compress_blocks_into(cells: &[u8], out: &mut [u8], care: Care) {
    let (cells, rest) = cells.as_chunks::<64>();
    assert!(rest.is_empty(), "{} bytes of a block", rest.len());
    assert_eq!(out.len(), cells.len() * 16);
    for (cell, out) in cells.iter().zip(out.as_chunks_mut::<16>().0) {
        *out = compress(cell, care);
    }
}

#[cfg(test)]
#[path = "bc7_tests.rs"]
mod tests;
