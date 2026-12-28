//! What colours of a finished picture go through.
use super::eyes::{boards, light_of, looking};
use super::models::furthest;
use super::*;
use gpu::scene::{Grade, Lookup, Post};

const SIZE: (u32, u32) = (320, 200);

fn shot(scene: &mut SceneCapture, time: f32, post: impl Fn(&mut Post)) -> CapturedImage {
    let frame = looking(post, time);
    scene.capture(&frame, SIZE.0, SIZE.1).expect("capture")
}

/// The mean of the middle of one of so many boards.
fn board(image: &CapturedImage, i: u32, of: u32) -> [f32; 3] {
    // They are wider than the view.
    let wide = SIZE.0 as f32 * 8.0 / (2.0 * 2.0 * 0.6_f32.tan() * 1.6) / of as f32;
    let x = 0.5 * SIZE.0 as f32 + (i as f32 + 0.5 - 0.5 * of as f32) * wide;
    mean(image, x as u32 - 4..x as u32 + 4, 80..120)
}

const COLORS: [[f32; 3]; 6] = [
    [0.02, 0.05, 0.3],
    [0.6, 0.1, 0.05],
    [0.18, 0.18, 0.18],
    [0.1, 0.5, 0.2],
    [0.9, 0.8, 0.3],
    [0.01, 0.012, 0.02],
];

#[test]
fn colours_come_from_the_table() {
    let _gpu = serial();
    let mut scene = capture(&boards(&COLORS));
    let plain = shot(&mut scene, 0.0, |_| {});
    let side = 17;
    let bent = |[r, g, b]: [f32; 3]| [g * g, 0.3 + 0.5 * r, (1.0 - b) * r.max(0.2)];
    let mut colors = Vec::new();
    for i in 0..side * side * side {
        let at = [i % side, i / side % side, i / side / side];
        colors.push(bent(at.map(|v| v as f32 / (side - 1) as f32)));
    }
    let table = Lookup::new(side, colors).unwrap();
    // Nobody has set one yet.
    assert_eq!(shot(&mut scene, 0.0, |post| post.grade.lookup = 1.0), plain);
    scene.renderer_mut().set_lookup(Some(&table)).unwrap();
    for share in [1.0, 0.4] {
        let image = shot(&mut scene, 0.0, |post| post.grade.lookup = share);
        for i in 1..5 {
            let was = board(&plain, i, 6);
            let wanted = table.at(was.map(|v| v / 255.0));
            for ((is, was), wanted) in board(&image, i, 6).iter().zip(was).zip(wanted) {
                let wanted = was + (255.0 * wanted - was) * share;
                assert!((is - wanted).abs() < 1.5, "{i} {share}: {is} {wanted}");
            }
        }
    }
    scene.renderer_mut().set_lookup(None).unwrap();
    assert_eq!(shot(&mut scene, 0.0, |_| {}), plain);
}

#[test]
fn dark_and_bright_parts_have_their_own_colour() {
    let _gpu = serial();
    // From four stops below middle grey to two above it.
    let greys = [0.18 / 16.0, 0.18 / 16.0, 0.18, 0.18, 0.72, 0.72].map(|v| [v; 3]);
    let mut scene = capture(&boards(&greys));
    let plain = shot(&mut scene, 0.0, |_| {});
    let graded = shot(&mut scene, 0.0, |post| {
        post.grade = Grade {
            dark: [2.0, 1.0, 1.0],
            middle: [1.0, 1.5, 1.0],
            bright: [1.0, 1.0, 0.5],
            ..Grade::default()
        };
    });
    let times = |i: u32| -> [f32; 3] {
        let [was, is] = [&plain, &graded].map(|image| board(image, i, 6).map(light_of));
        std::array::from_fn(|k| is[k] / was[k])
    };
    // What is as dark or bright as this is all of it: middle grey is just before the bright part begins.
    let (dark, middle, bright) = (times(1), times(2), times(4));
    println!("{dark:?} {middle:?} {bright:?}");
    assert!((dark[0] - 2.0).abs() < 0.3 && (dark[1] - 1.0).abs() < 0.1);
    assert!((middle[1] - 1.5).abs() < 0.1 && (middle[0] - 1.0).abs() < 0.05);
    assert!(bright[2] < 0.7 && bright[0] > 0.9);
}

#[test]
fn light_gets_warmer_and_colder() {
    let _gpu = serial();
    let mut scene = capture(&boards(&[[0.3; 3]; 3]));
    let mut with = |warmth, tint| {
        let image = shot(&mut scene, 0.0, |post| {
            (post.grade.warmth, post.grade.tint) = (warmth, tint);
        });
        board(&image, 1, 3)
    };
    let [warm, cold, pink] = [with(0.6, 0.0), with(-0.6, 0.0), with(0.0, 0.6)];
    println!("{warm:?} {cold:?} {pink:?}");
    assert!(warm[0] > warm[1] + 3.0 && warm[1] > warm[2] + 10.0);
    assert!(cold[2] > cold[1] + 10.0 && cold[1] > cold[0] + 3.0);
    assert!(pink[0] > pink[1] + 5.0 && pink[2] > pink[1] + 5.0);
}

#[test]
fn grain_changes_with_every_picture_of_a_film_and_has_no_colour() {
    let _gpu = serial();
    let mut scene = capture(&boards(&[[0.18; 3]; 3]));
    let plain = shot(&mut scene, 0.5, |_| {});
    let mut with = |time| shot(&mut scene, time, |post| post.grain = 0.5);
    let (first, second) = (with(0.5), with(0.6));
    assert_eq!(first, with(0.5));
    let of = |image: &CapturedImage| {
        let all: Vec<f32> = (0..SIZE.0 * 60)
            .map(|i| f32::from(image.pixel(i % SIZE.0, 70 + i / SIZE.0)[1]))
            .collect();
        let mean = all.iter().sum::<f32>() / all.len() as f32;
        let off = all.iter().map(|v| (v - mean).powi(2)).sum::<f32>();
        (mean, (off / all.len() as f32).sqrt())
    };
    let [(plain, still), (mean, spread)] = [&plain, &first].map(of);
    println!("{plain} {still} {mean} {spread}");
    assert!((plain - mean).abs() < 0.3 && still < 0.6);
    assert!((4.0..9.0).contains(&spread));
    assert!(furthest(&first, &second) > 15);
    let [r, g, b] = first.pixel(50, 100);
    assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1);
}

#[test]
fn colours_come_apart_only_towards_the_edges() {
    let _gpu = serial();
    let colors = (0..40).map(|i| [if i % 2 == 0 { 0.5 } else { 0.02 }; 3]);
    let mut scene = capture(&boards(&colors.collect::<Vec<_>>()));
    let image = shot(&mut scene, 0.0, |post| post.fringe = 1.0);
    let colour = |x: std::ops::Range<u32>| {
        let all = x.map(|x| {
            let [r, _, b] = image.pixel(x, SIZE.1 / 2);
            i32::from(r) - i32::from(b)
        });
        all.fold(0, |most, v| most.max(v.abs()))
    };
    let (middle, side) = (colour(150..170), colour(290..320));
    println!("{middle} {side}");
    assert!(middle <= 6 && side > 30);
    // Red is spread more than blue, so that it comes last on the way out of what is bright.
    let edge = |k: usize| {
        let lit = |x: &u32| image.pixel(*x, SIZE.1 / 2)[k] > 90;
        let last = (240..SIZE.0 - 1).rev().find(|x| lit(x) && !lit(&(x + 1)));
        last.unwrap()
    };
    assert!(edge(0) >= edge(2), "{} {}", edge(0), edge(2));
}
