//! Exposure that follows the picture, dark and bright parts of one, and the curve that keeps colours.
use super::*;
use gpu::scene::{Adapt, Tone};

/// What a value of the picture shows, from 0 to 1.
fn shown_by(value: f32) -> f32 {
    let v = value / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// What the natural curve makes of a grey.
fn curve(light: f32) -> f32 {
    if light > 0.5 {
        let start = curve(0.5);
        let slope = GAIN * (0.25 + TOE) / (0.5 + TOE).powi(2);
        let over = 1.0 + slope * (light - 0.5) / (1.0 - start) / 1.5;
        1.0 - (1.0 - start) * over.powf(-1.5)
    } else {
        GAIN * light * light / (light + TOE)
    }
}

const TOE: f32 = 0.025;
const GAIN: f32 = 1.0 + TOE / 0.18;

/// The light that reached the curve, for a value of a grey picture.
pub(super) fn light_of(value: f32) -> f32 {
    let shown = shown_by(value);
    let (mut low, mut high) = (0.0, 4.0);
    for _ in 0..30 {
        let half = 0.5 * (low + high);
        if curve(half) < shown {
            low = half;
        } else {
            high = half;
        }
    }
    low
}

/// Boards side by side that glow with these colours and fill the view.
pub(super) fn boards(colors: &[[f32; 3]]) -> World {
    let wide = 8.0 / colors.len() as f32;
    let board = |(i, color): (usize, &[f32; 3])| {
        let mut material = grey(0.0, 1.0);
        material.surface.emissive = *color;
        let x = (i as f32 + 0.5) * wide - 4.0;
        (material, Instance::at(0, i as u32, [-x, 0.0, 2.0]))
    };
    let (materials, instances) = colors.iter().enumerate().map(board).unzip();
    World {
        meshes: vec![Mesh::cuboid([0.5 * wide, 4.0, 0.1])],
        materials,
        instances,
        ..World::default()
    }
}

pub(super) fn looking(post: impl Fn(&mut gpu::scene::Post), time: f32) -> Frame<'static> {
    let mut env = dark();
    env.post.tone = Tone::Natural;
    post(&mut env.post);
    Frame {
        time,
        ..Frame::new(Camera::look_at([0.0; 3], [0.0, 0.0, 1.0], 1.2), env)
    }
}

fn adapting(share: f32, stops: [f32; 2]) -> impl Fn(&mut gpu::scene::Post) {
    move |post| {
        post.adapt = Some(Adapt {
            share,
            stops,
            ..Adapt::default()
        });
    }
}

fn middle(scene: &mut SceneCapture, frame: &Frame) -> f32 {
    let image = scene.capture(frame, 128, 72).expect("render");
    light_of(mean(&image, 56..72, 30..42)[1])
}

#[test]
fn exposure_goes_as_far_as_it_is_told() {
    let _gpu = serial();
    for (light, share, stops, right) in [
        (0.02, 1.0, [-8.0, 8.0], 0.18),
        (3.0, 1.0, [-8.0, 8.0], 0.18),
        (0.045, 0.5, [-8.0, 8.0], 0.09),
        (0.02, 1.0, [-1.0, 2.0], 0.08),
        (1.44, 1.0, [-1.5, 2.0], 0.51),
    ] {
        let mut scene = capture(&boards(&[[light; 3]]));
        let shown = middle(&mut scene, &looking(adapting(share, stops), 0.0));
        println!("{light} by {share} within {stops:?}: {shown:.3}, {right} would be right");
        assert!((shown / right - 1.0).abs() < 0.05);
    }
}

#[test]
fn edges_are_as_smooth_in_the_dark_as_in_light() {
    let _gpu = serial();
    // The same picture twice: once bright, and once so dim that exposure has to make up for it.
    let stops = 3.5_f32;
    let shot = |scale: f32, post: &dyn Fn(&mut gpu::scene::Post)| {
        let lights =
            [0.15, 6.0, 0.3, 12.0, 0.1].map(|v: f32| [v * scale, 0.7 * v * scale, 0.4 * v * scale]);
        let mut scene = capture(&boards(&lights));
        let mut frame = looking(post, 0.0);
        // Looking up, no edge goes straight up the picture. Nothing but boards is in it.
        frame.camera = Camera::look_at([0.0; 3], [0.1, 0.45, 1.0], 1.0);
        // The first picture finds out how bright it is, and the next knows.
        scene.capture(&frame, 192, 108).expect("render");
        scene.capture(&frame, 192, 108).expect("render")
    };
    let bright = shot(1.0, &|_| {});
    let dim = shot((-stops).exp2(), &adapting(1.0, [stops; 2]));
    let (mut most, mut between) = (0, 0);
    for (a, b) in bright
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dim.rgba.as_chunks::<4>().0)
    {
        between += usize::from((90..225).contains(&a[1]));
        most = (0..3)
            .map(|k| a[k].abs_diff(b[k]))
            .max()
            .unwrap_or(0)
            .max(most);
    }
    println!("{between} pixels on edges, and up to {most} of 255 apart");
    assert!(between > 100, "nothing to see");
    assert!(most <= 4, "{most} of 255 apart");
}

#[test]
fn eyes_take_longer_to_get_used_to_the_dark() {
    let _gpu = serial();
    let (dim, bright) = (boards(&[[0.01; 3]]), boards(&[[1.0; 3]]));
    let mut scene = capture(&dim);
    // How far they have come after half a second.
    let mut half = |from: (&World, f32), to: (&World, f32)| {
        let eyes = adapting(1.0, [-8.0, 8.0]);
        scene.load(from.0).expect("load");
        middle(&mut scene, &looking(&eyes, 0.0));
        scene.load(to.0).expect("load");
        let mut last = 0.0;
        // What a screen would show at first if it could.
        let start = to.1 * 0.18 / from.1;
        for i in 1..32 {
            last = middle(&mut scene, &looking(&eyes, i as f32 / 60.0));
        }
        // From a pause on they start anew.
        let after = middle(&mut scene, &looking(&eyes, 100.0));
        assert!((after / 0.18 - 1.0).abs() < 0.05);
        println!("{start:.4} at first, {last:.4} after half a second");
        (last / start).log2() / (0.18 / start).log2()
    };
    let darker = half((&bright, 1.0), (&dim, 0.01));
    println!("{darker:.2} of the way into the dark");
    let brighter = half((&dim, 0.01), (&bright, 1.0));
    println!("{brighter:.2} of the way into the light");
    assert!(darker > 0.3 && darker < 0.6);
    assert!(brighter > darker + 0.2);
}

#[test]
fn dark_parts_come_up_and_keep_what_they_show() {
    let _gpu = serial();
    // Two dark boards that differ by a quarter, then two bright ones that do.
    let mut colors = Vec::new();
    for light in [0.01_f32, 0.0125, 0.01, 0.0125, 0.36, 0.45, 0.36, 0.45] {
        colors.push([light; 3]);
    }
    let mut scene = capture(&boards(&colors));
    let mut row = |even| {
        let frame = looking(|post| post.even = even, 0.0);
        let image = scene.capture(&frame, 256, 144).expect("render");
        let line: Vec<f32> = (0..256)
            .map(|x| light_of(mean(&image, x..x + 1, 60..84)[1]))
            .collect();
        line
    };
    let (plain, evened) = (row([0.0; 2]), row([0.5, 0.5]));
    let gain = |x: usize| (evened[x] / plain[x]).log2();
    println!("{:?}", (8..256).step_by(16).map(gain).collect::<Vec<_>>());
    // From 0.011 halfway to 0.18 is two stops, and from 0.4 down half a stop.
    assert!((gain(40) - 2.0).abs() < 0.3, "{}", gain(40));
    assert!((gain(200) + 0.55).abs() < 0.25, "{}", gain(200));
    let borders = |line: &[f32]| -> Vec<usize> {
        let far = |x: &usize| (line[*x] / line[*x - 1]).log2().abs() > 0.1;
        (1..256).filter(far).collect()
    };
    let edges = borders(&plain);
    assert!(edges.len() >= 5, "{edges:?}");
    // The steps between boards stay, and there are no new ones.
    for x in 2..254 {
        let near = edges.iter().any(|edge| edge.abs_diff(x) < 3);
        if !near {
            let step = (evened[x] / evened[x - 1]).log2().abs();
            assert!(step < 0.12, "a step of {step} at {x}");
        }
    }
    let step = |line: &[f32], edge: usize| (line[edge + 3] / line[edge - 3]).log2();
    for edge in edges.iter().filter(|edge| edge.abs_diff(128) > 8) {
        if *edge < 4 || *edge > 250 {
            continue;
        }
        let [before, after] = [&plain, &evened].map(|line| step(line, *edge));
        assert!(after / before > 0.6, "{before} became {after} at {edge}");
    }
}

#[test]
fn the_natural_curve_keeps_colours() {
    let _gpu = serial();
    let shades = [0.02, 0.05, 0.1, 0.18, 0.3, 0.45];
    let greys = shades.map(|v| [v; 3]);
    let mut scene = capture(&boards(&greys));
    let frame = looking(|_| {}, 0.0);
    let image = scene.capture(&frame, 256, 144).expect("render");
    let of = |image: &CapturedImage, i: usize, count: usize| {
        // The view is a little narrower than the boards.
        let half = 0.6_f32.tan() * 256.0 / 144.0 * 1.9;
        let x = ((i as f32 + 0.5) * 8.0 / count as f32 - 4.0) / half;
        let x = ((x * 0.5 + 0.5) * 256.0).clamp(2.0, 253.0) as u32;
        mean(image, x - 2..x + 2, 68..76).map(shown_by)
    };
    for (i, shade) in shades.iter().enumerate().skip(1).take(4) {
        let shown = of(&image, i, shades.len())[1];
        println!("{shade}: {shown:.4}, {:.4} would be right", curve(*shade));
        assert!((shown / curve(*shade) - 1.0).abs() < 0.04);
        // Middle grey is what it was.
        assert!(*shade != 0.18 || (shown / shade - 1.0).abs() < 0.02);
    }
    // Lamps and fire that get brighter: always more light, and never another colour than on the way to white.
    let strengths = [0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
    let fire = strengths.map(|v| [v, 0.4 * v, 0.1 * v]);
    let mut scene = capture(&boards(&fire));
    let image = scene.capture(&frame, 256, 144).expect("render");
    let mut last = 0.0;
    for (i, strength) in strengths.iter().enumerate().skip(1).take(4) {
        let [r, g, b] = of(&image, i, strengths.len());
        println!("{strength}: {r:.3} {g:.3} {b:.3}");
        assert!(r >= g && g >= b);
        assert!(r + g + b > last);
        last = r + g + b;
    }
    // At four times white it is still a colour.
    let [r, _, b] = of(&image, 3, strengths.len());
    assert!(b < 0.75 * r, "{r} {b}");
}

#[test]
fn strong_colours_turn_white_slowly() {
    let _gpu = serial();
    // Red cloth close to a lamp, a street lamp, a blue and a green bulb, from dim to a thousand times white.
    for color in [
        [1.0, 0.03, 0.02],
        [1.0, 0.28, 0.063],
        [0.02, 0.05, 1.0],
        [0.08, 0.45, 0.1],
    ] {
        let mut scene = capture(&boards(&[color]));
        let (mut pale, mut bright) = (Vec::new(), 0.0);
        for step in 0..=48 {
            let exposure = (0.25 * step as f32 - 2.0).exp2();
            let frame = looking(|post| post.exposure = exposure, 0.0);
            let image = scene.capture(&frame, 32, 18).expect("render");
            let shown = mean(&image, 14..18, 7..11);
            let light = dot(shown.map(shown_by), [0.2126, 0.7152, 0.0722]);
            assert!(
                light > bright - 0.004,
                "{color:?} gets darker at {exposure}"
            );
            bright = light;
            let most = shown.into_iter().fold(0.0, f32::max);
            pale.push(shown.into_iter().fold(f32::INFINITY, f32::min) / most);
        }
        let jump = pale.windows(2).map(|p| p[1] - p[0]).fold(0.0, f32::max);
        let (at_two, at_end) = (pale[12], pale[48]);
        println!(
            "{color:?}: {at_two:.2} white at twice the screen, {at_end:.2} in the end, by {jump:.3} at most"
        );
        assert!(jump < 0.052, "{jump}");
        assert!(at_two < 0.55, "{at_two}");
        assert!(at_end > 0.95, "{at_end}");
    }
}

#[test]
fn what_is_dim_shows_as_what_is_bright() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(50.0), Mesh::sphere(1.0, 24)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 1.0, 0.0]),
        ],
        ..World::default()
    };
    let camera = Camera::look_at([6.0, 5.0, 6.0], [0.0, 0.8, 0.0], 1.2);
    let shown = |scene: &mut SceneCapture, stops: i32, exposure: f32| {
        let mut env = dark();
        env.sun.direction = [0.3, 0.5, -0.4];
        env.sun.color = [0.6, 0.5, 0.4].map(|c: f32| c * 2.0_f32.powi(-stops));
        env.post.exposure = 2.0_f32.powi(stops) * exposure;
        let frame = Frame::new(camera, env);
        let image = scene.capture(&frame, 320, 240).expect("capture");
        // Below the painted sky, which is as bright as ever.
        image.rgba[4 * 320 * 80..].to_vec()
    };
    // The light of a full moon is 18 stops below that of the sun.
    let ctx = capture(&world).renderer().context().clone();
    for (detail, exposure, noises) in [
        (Detail::Full, 1.0, [0.1, 0.5, 4.0]),
        (Detail::Full, 0.1, [0.1, 0.5, 4.0]),
        // Its steps are sixteen times as wide in the dark.
        (Detail::Compact, 1.0, [0.1, 4.0, 48.0]),
    ] {
        let mut scene = SceneCapture::with_context(ctx.clone(), detail).expect("renderer");
        scene.load(&world).expect("load");
        let want = shown(&mut scene, 0, exposure);
        for (stops, noise) in [8_i32, 13, 17].into_iter().zip(noises) {
            let got = shown(&mut scene, stops, exposure);
            let off = got
                .iter()
                .zip(&want)
                .map(|(a, b)| f32::from(*a) - f32::from(*b));
            let count = want.len() as f32;
            let (sum, square) = off.fold((0.0, 0.0), |(a, b), v| (a + v, b + v * v));
            let (mean, apart) = (sum / count, (square / count).sqrt());
            println!("{detail:?}, {stops} stops, {exposure}: {mean} on average, {apart} apart");
            assert!(
                mean.abs() < 0.5 * f32::max(noise, 0.2) && apart < noise,
                "{mean} {apart}"
            );
        }
    }
}
