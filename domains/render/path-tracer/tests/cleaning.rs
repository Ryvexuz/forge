//! The judge of cleaned pictures says what NVIDIA's own program says.

mod film;
#[path = "film/judge.rs"]
mod judge;

/// The numbers come from `FLIP.h` as NVIDIA publishes it, compiled and run on the same two pictures.
#[test]
fn flip_answers_like_the_one_of_nvidia() {
    let (wide, high) = (64, 48);
    let mut truth = Vec::new();
    let mut other = Vec::new();
    for y in 0..high {
        for x in 0..wide {
            let red = ((x * 7 + y * 3) % 32) as f32 / 31.0;
            let green = ((x / 8 + y / 8) % 2) as f32;
            let blue = y as f32 / 47.0;
            truth.push([red, green, blue]);
            other.push([
                red,
                if (21..30).contains(&x) { 0.5 } else { green },
                if (y * wide + x) % 5 == 0 { 0.0 } else { blue },
            ]);
        }
    }
    let map = judge::flip(&truth, &other, wide);
    assert!(
        (judge::mean(&map) - 0.328344).abs() < 2e-6,
        "{}",
        judge::mean(&map)
    );
    for (at, theirs) in [
        (0, 0.019062),
        (100, 0.024717),
        (777, 0.245329),
        (1500, 0.678945),
        (1559, 0.351539),
        (2500, 0.317046),
        (3071, 0.270082),
    ] {
        assert!(
            (map[at] - theirs).abs() < 5e-6,
            "pixel {at}: {} against {theirs}",
            map[at]
        );
    }
    assert_eq!(judge::mean(&judge::flip(&truth, &truth, wide)), 0.0);
    assert_eq!(judge::off_by(&truth, &truth, 0.01), 0.0);
}
