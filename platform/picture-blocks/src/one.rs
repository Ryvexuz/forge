//! Compresses a single channel, which is all of a BC4 block and half of a BC5 block.
//!
//! A block has two ends of 8 bits, and for each pixel 3 bits that say how far it is between them.

/// Pixels of a block, row by row.
pub type Values = [u8; 16];

/// How far the pixels are between the ends `a` and `b` in steps of a seventh, and the squares of
/// what is lost.
fn steps(values: &[f32; 16], a: f32, b: f32) -> ([i32; 16], f32) {
    let scale = 7.0 / (b - a);
    let mut out = [0; 16];
    let mut lost = 0.0;
    for (step, value) in out.iter_mut().zip(values) {
        *step = (((value - a) * scale + 0.5) as i32).clamp(0, 7);
        let off = a + (b - a) * (*step as f32) / 7.0 - value;
        lost += off * off;
    }
    (out, lost)
}

/// The ends that lose the least when the pixels keep these steps.
fn better(values: &[f32; 16], steps: &[i32; 16]) -> Option<[f32; 2]> {
    let (mut aa, mut ab, mut bb, mut av, mut bv) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (value, step) in values.iter().zip(steps) {
        let t = *step as f32 / 7.0;
        let s = 1.0 - t;
        aa += s * s;
        ab += s * t;
        bb += t * t;
        av += s * value;
        bv += t * value;
    }
    let whole = aa * bb - ab * ab;
    (whole > 1e-4).then(|| {
        let ends = [(av * bb - bv * ab) / whole, (bv * aa - av * ab) / whole];
        ends.map(|end| end.round().clamp(0.0, 255.0))
    })
}

/// The 8 bytes for these pixels.
pub fn compress(values: &Values) -> [u8; 8] {
    let least = *values.iter().min().expect("16 values");
    let most = *values.iter().max().expect("16 values");
    if least == most {
        // Every index is 0, which is the first end.
        return [least, least, 0, 0, 0, 0, 0, 0];
    }
    let exact = values.map(f32::from);
    // The first end is the larger one, which is what says that there are eight steps.
    let mut best = [f32::from(most), f32::from(least)];
    let (mut chosen, mut lost) = steps(&exact, best[0], best[1]);
    let mut from = chosen;
    for _ in 0..3 {
        let Some([a, b]) = better(&exact, &from).filter(|[a, b]| a > b) else {
            break;
        };
        let (now, less) = steps(&exact, a, b);
        if less >= lost {
            break;
        }
        (best, chosen, lost, from) = ([a, b], now, less, now);
    }
    let index = |step: i32| match step {
        0 => 0,
        7 => 1,
        step => step as u64 + 1,
    };
    let bits =
        (chosen.iter().enumerate()).fold(0, |bits, (at, step)| bits | index(*step) << (at * 3));
    let mut out = (bits << 16).to_le_bytes();
    (out[0], out[1]) = (best[0] as u8, best[1] as u8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::Blocks;

    fn read(block: [u8; 8]) -> [f32; 16] {
        (Blocks::Bc4 { signed: false })
            .read(&block)
            .map(|pixel| pixel[0] * 255.0)
    }

    #[test]
    fn one_value_and_two_values_stay_as_they_are() {
        for (a, b) in [(0, 0), (255, 255), (7, 7), (0, 255), (12, 13), (200, 90)] {
            let values: Values = std::array::from_fn(|at| if at % 3 == 0 { a } else { b });
            for (got, want) in read(compress(&values)).iter().zip(values) {
                assert!(
                    (got - f32::from(want)).abs() < 0.01,
                    "{a} {b}: {got} {want}"
                );
            }
        }
    }

    #[test]
    fn no_pixel_is_farther_off_than_half_a_step() {
        // The least that any two ends allow for what lies evenly between them.
        for span in [16_u8, 60, 150, 240] {
            let values: Values = std::array::from_fn(|at| 10 + (at * usize::from(span) / 15) as u8);
            let worst = read(compress(&values))
                .iter()
                .zip(values)
                .map(|(got, want)| (got - f32::from(want)).abs())
                .fold(0.0, f32::max);
            assert!(worst <= f32::from(span) / 14.0 + 1.0, "{span}: {worst}");
        }
    }
}
