//! How far a picture is from the true one, as somebody sees it who flips between the two: FLIP.
//!
//! Follows Andersson, Nilsson, Akenine-Möller, Oskarsson, Åström, Fairchild 2020, "FLIP: A Difference
//! Evaluator for Alternating Images", and NVIDIA's program for it, `src/cpp/FLIP.h` of
//! <https://github.com/NVlabs/flip> (BSD-3-Clause), whose answers it gives: see `tests/cleaning.rs`.

use threads::Pool;

type V = [f32; 3];

/// How many pixels there are to a degree: somebody 70 cm from a screen of that width with 3840 pixels.
const TO_A_DEGREE: f32 = 67.020_645;
const PI: f32 = std::f32::consts::PI;
const WHITE: V = [0.950_428_55, 1.0, 1.088_900_4];

fn to_xyz(c: V) -> V {
    [
        (10_135_552.0 * c[0] + 8_788_810.0 * c[1] + 4_435_075.0 * c[2]) / 24_577_794.0,
        (2_613_072.0 * c[0] + 8_788_810.0 * c[1] + 887_015.0 * c[2]) / 12_288_897.0,
        (1_425_312.0 * c[0] + 8_788_810.0 * c[1] + 70_074_185.0 * c[2]) / 73_733_382.0,
    ]
}

fn from_xyz(c: V) -> V {
    [
        3.241_003_3 * c[0] - 1.537_398_9 * c[1] - 0.498_615_86 * c[2],
        -0.969_224_33 * c[0] + 1.875_930_1 * c[1] + 0.041_554_224 * c[2],
        0.055_639_423 * c[0] - 0.204_011_2 * c[1] + 1.057_148_9 * c[2],
    ]
}

/// Lightness and two differences of colours, straight from the light that there is.
fn opponents(linear: V) -> V {
    let c = to_xyz(linear);
    let [x, y, z] = std::array::from_fn(|i| c[i] / WHITE[i]);
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

fn from_opponents(c: V) -> V {
    let y = (c[0] + 16.0) / 116.0;
    from_xyz([
        (y + c[1] / 500.0) * WHITE[0],
        y,
        (y - c[2] / 200.0) * WHITE[2],
    ])
}

/// Lab, with less colour where it is dark.
fn seen(linear: V) -> V {
    let c = to_xyz(linear);
    let [x, y, z] = std::array::from_fn(|i| {
        let (v, d) = (c[i] / WHITE[i], 6.0_f32 / 29.0);
        if v > d * d * d {
            v.cbrt()
        } else {
            v / (3.0 * d * d) + 4.0 / 29.0
        }
    });
    let light = 116.0 * y - 16.0;
    let less = 0.01 * light;
    [light, less * 500.0 * (x - y), less * 200.0 * (y - z)]
}

fn apart(a: V, b: V) -> f32 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).hypot(a[2] - b[2])
}

/// Weights of a filter along a row or column, the middle one in the middle.
type Weights = Vec<f32>;

fn bell(a: f32, b: f32, root: bool) -> Weights {
    // The widest one, 0.04, says for all how far to look.
    let reach = (3.0 * (0.04 / (2.0 * PI * PI)).sqrt() * TO_A_DEGREE).ceil() as i32;
    let high = a * (PI / b).sqrt();
    let high = if root { high.sqrt() } else { high };
    (-reach..=reach)
        .map(|i| high * (-PI * PI * (i as f32 / TO_A_DEGREE).powi(2) / b).exp())
        .collect()
}

/// `picture` weighed along rows, then along columns.
fn weigh(picture: &[f32], wide: usize, across: &[f32], down: &[f32]) -> Vec<f32> {
    let one = |from: &[f32], weights: &[f32], step: usize| -> Vec<f32> {
        let high = from.len() / wide;
        let reach = weights.len() / 2;
        let rows = Pool::shared().each(high, |y| {
            let mut row = vec![0.0; wide];
            for (k, w) in weights.iter().enumerate() {
                if step == 1 {
                    for (x, to) in row.iter_mut().enumerate() {
                        let at = (x + k).saturating_sub(reach).min(wide - 1);
                        *to += w * from[y * wide + at];
                    }
                } else {
                    let at = (y + k).saturating_sub(reach).min(high - 1);
                    let source = &from[at * wide..(at + 1) * wide];
                    row.iter_mut().zip(source).for_each(|(to, v)| *to += w * v);
                }
            }
            row
        });
        rows.concat()
    };
    one(&one(picture, across, 1), down, wide)
}

/// What is told apart by colour, and by edges and dots, of one picture.
struct Looks {
    color: Vec<V>,
    edges: Vec<f32>,
    dots: Vec<f32>,
}

fn look(linear: &[V], wide: usize) -> Looks {
    let all: Vec<V> = linear.iter().map(|c| opponents(*c)).collect();
    let [light, red, blue] = [0, 1, 2].map(|i| all.iter().map(|c| c[i]).collect::<Vec<f32>>());
    let even = |mut w: Weights| {
        let sum: f32 = w.iter().sum();
        w.iter_mut().for_each(|v| *v /= sum);
        w
    };
    let (for_light, for_red) = (
        even(bell(1.0, 0.0047, false)),
        even(bell(1.0, 0.0053, false)),
    );
    let mut for_blue = [bell(34.1, 0.04, true), bell(13.5, 0.025, true)];
    let sums = for_blue.each_ref().map(|w| w.iter().sum::<f32>());
    let sum = sums[0].hypot(sums[1]);
    for_blue.iter_mut().flatten().for_each(|v| *v /= sum);
    let [y, x] = [(&light, for_light), (&red, for_red)].map(|(p, w)| weigh(p, wide, &w, &w));
    let [z0, z1] = for_blue.map(|w| weigh(&blue, wide, &w, &w));
    let color = (0..linear.len())
        .map(|i| seen(from_opponents([y[i], x[i], z0[i] + z1[i]]).map(|v| v.clamp(0.0, 1.0))))
        .collect();

    // Edges are 0.082 degrees wide.
    let spread = 0.5 * 0.082 * TO_A_DEGREE;
    let reach = (3.0 * spread).ceil() as i32;
    let along = |f: fn(f32) -> f32| -> Weights {
        (-reach..=reach)
            .map(|i| i as f32 / spread)
            .map(|x| f(x) * (-0.5 * x * x).exp())
            .collect()
    };
    // What is added and what is taken away is one each.
    let both = |mut w: Weights| {
        let more: f32 = w.iter().filter(|v| **v > 0.0).sum();
        let less: f32 = w.iter().filter(|v| **v < 0.0).sum::<f32>().abs();
        w.iter_mut()
            .for_each(|v| *v /= if *v > 0.0 { more } else { less });
        w
    };
    let (soft, edge, dot) = (
        even(along(|_| 1.0)),
        both(along(|x| -x)),
        both(along(|x| x * x - 1.0)),
    );
    let grey: Vec<f32> = light.iter().map(|l| (l + 16.0) / 116.0).collect();
    let find = |w: &Weights| -> Vec<f32> {
        let (x, y) = (weigh(&grey, wide, w, &soft), weigh(&grey, wide, &soft, w));
        x.iter().zip(&y).map(|(x, y)| x.hypot(*y)).collect()
    };
    Looks {
        color,
        edges: find(&edge),
        dots: find(&dot),
    }
}

/// For each pixel how different it looks, from 0 to 1. Both pictures are as a screen shows them, from
/// 0 to 1, but in linear light.
pub fn flip(truth: &[V], other: &[V], wide: usize) -> Vec<f32> {
    let [a, b] = [truth, other].map(|p| look(p, wide));
    let most = apart(seen([0.0, 1.0, 0.0]), seen([0.0, 0.0, 1.0])).powf(0.7);
    let much = 0.4 * most;
    (0..truth.len())
        .map(|i| {
            let color = apart(a.color[i], b.color[i]).powf(0.7);
            let color = if color < much {
                color * 0.95 / much
            } else {
                0.95 + (color - much) / (most - much) * 0.05
            };
            let edge = (a.edges[i] - b.edges[i]).abs();
            let dot = (a.dots[i] - b.dots[i]).abs();
            color.powf(1.0 - (edge.max(dot) * std::f32::consts::FRAC_1_SQRT_2).sqrt())
        })
        .collect()
}

pub fn mean(all: &[f32]) -> f64 {
    all.iter().map(|v| f64::from(*v)).sum::<f64>() / all.len().max(1) as f64
}

/// The mean of how far each number is off, against how large both are. `dark` is what counts as black.
pub fn off_by(truth: &[V], other: &[V], dark: f32) -> f64 {
    let one = |(a, b): (&f32, &f32)| f64::from((a - b).abs() / (a.abs() + b.abs() + dark));
    let (a, b) = (truth.as_flattened(), other.as_flattened());
    2.0 * a.iter().zip(b).map(one).sum::<f64>() / a.len().max(1) as f64
}
