//! The net that comes with Forge cleans a small picture as PyTorch did with the same weights, and the same
//! bits come out with any number of threads.

use mediaio::clean_net::{Net, Seen};
use threads::Pool;

const WIDE: usize = 70;
const HIGH: usize = 45;
/// Column and row of the pixels that are looked at: corners, and both sides of where the light changes.
const PIXELS: [(usize, usize); 5] = [(0, 0), (33, 20), (36, 21), (69, 44), (12, 40)];

/// What PyTorch says there, with eight samples and with one.
const EIGHT: [[f32; 3]; 5] = [
    [0.181885, 0.124361, 0.032999],
    [0.179505, 0.124428, 0.033847],
    [1.445093, 0.976959, 0.268881],
    [0.406593, 0.499571, 2.178517],
    [0.179509, 0.120655, 0.03996],
];
const ONE: [[f32; 3]; 5] = [
    [0.181417, 0.123546, 0.033116],
    [0.192373, 0.126778, 0.034795],
    [1.49576, 0.979255, 0.255285],
    [0.407633, 0.541024, 2.179996],
    [0.157816, 0.109636, 0.082294],
];

struct Picture {
    halves: [Vec<[f32; 3]>; 2],
    albedo: Vec<[f32; 3]>,
    normal: Vec<[f32; 3]>,
    depth: Vec<f32>,
}

/// Tiles in two lights, with what looks like noise; every number is one that both programs have exactly.
fn picture() -> Picture {
    let all = |of: &dyn Fn(usize, usize) -> [f32; 3]| -> Vec<[f32; 3]> {
        (0..WIDE * HIGH).map(|p| of(p % WIDE, p / WIDE)).collect()
    };
    let albedo = |x: usize, y: usize| {
        if (x / 8 + y / 8).is_multiple_of(2) {
            [0.75, 0.5, 0.125]
        } else {
            [0.25, 0.25, 1.0]
        }
    };
    let half = |k: usize| {
        all(&|x, y| {
            let (light, color) = (if x < 35 { 0.5 } else { 4.0 }, albedo(x, y));
            std::array::from_fn(|c| {
                let noise = ((x * 7 + y * 13 + c * 5 + k * 3) % 17) as f32 / 16.0;
                light * color[c] * noise
            })
        })
    };
    Picture {
        halves: [half(0), half(1)],
        albedo: all(&albedo),
        normal: all(&|_, y| {
            if y < 20 {
                [0.0, 1.0, 0.0]
            } else {
                [0.5, 0.0, 0.5]
            }
        }),
        depth: (0..WIDE * HIGH)
            .map(|p| (p % WIDE, p / WIDE))
            .map(|(x, y)| {
                if y < 5 {
                    0.0
                } else {
                    (x + 2 * y) as f32 / 16.0 + 1.0
                }
            })
            .collect(),
    }
}

#[test]
fn it_cleans_as_it_did_where_it_learned() {
    let picture = picture();
    let [first, second] = &picture.halves;
    // Eight samples in two halves, and a single one behind a lens.
    for (samples, sharp, second, theirs) in [(8, true, Some(second), EIGHT), (1, false, None, ONE)]
    {
        let seen = Seen {
            wide: WIDE,
            halves: (first, second.map(Vec::as_slice)),
            albedo: &picture.albedo,
            normal: &picture.normal,
            depth: &picture.depth,
            sharp,
        };
        let [one, five] = [1, 5].map(|threads| {
            let pool = Pool::new(threads);
            Net::ours().clean(&seen, samples, &pool).expect("a picture")
        });
        assert_eq!(one.as_flattened().len(), WIDE * HIGH * 3);
        let bits =
            |p: &[[f32; 3]]| -> Vec<u32> { p.as_flattened().iter().map(|v| v.to_bits()).collect() };
        assert!(bits(&one) == bits(&five), "{samples} samples: threads");
        for ((x, y), theirs) in PIXELS.into_iter().zip(theirs) {
            let ours = one[y * WIDE + x];
            for (a, b) in ours.into_iter().zip(theirs) {
                assert!(
                    (a - b).abs() < 3e-6 + 1e-5 * b,
                    "{samples} samples, pixel {x} {y}: {ours:?} against {theirs:?}"
                );
            }
        }
    }
}

#[test]
fn what_does_not_fit_is_an_error() {
    let picture = picture();
    let seen = Seen {
        wide: WIDE,
        halves: (&picture.halves[0], None),
        albedo: &picture.albedo[1..],
        normal: &picture.normal,
        depth: &picture.depth,
        sharp: true,
    };
    let pool = Pool::new(1);
    assert!(Net::ours().clean(&seen, 1, &pool).is_err());
    let nothing = Seen { wide: 0, ..seen };
    assert!(Net::ours().clean(&nothing, 1, &pool).is_err());
    let few = vec![0; 2 * Net::count() - 2];
    let many = vec![0; 2 * Net::count() + 2];
    assert!(Net::read(&few).is_err() && Net::read(&many).is_err());
}
