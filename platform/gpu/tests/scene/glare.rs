//! What a lens and an eye spread around bright things.
use super::*;

/// The light that Khronos PBR Neutral shows as this pixel, as long as none of it is bright.
fn light_of(pixel: [u8; 3]) -> Vec3 {
    let [r, g, b] = pixel.map(|v| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let least = r.min(g).min(b);
    let x = if least < 0.04 {
        (least / 6.25).sqrt()
    } else {
        least + 0.04
    };
    [r, g, b].map(|v| v + x - least)
}

/// A small lamp in the dark, in a square picture with `side` pixels, brighter by `exposure`.
fn lamp(color: Vec3, bloom: f32, exposure: f32, side: u32) -> CapturedImage {
    let mut material = grey(0.0, 1.0);
    material.surface.emissive = color;
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([0.1; 3])],
        materials: vec![material],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let mut env = dark();
    let sky = &mut env.sky;
    for color in [
        &mut sky.zenith,
        &mut sky.horizon,
        &mut sky.below,
        &mut sky.haze,
        &mut sky.ground,
    ] {
        *color = [0.0; 3];
    }
    env.post.bloom = bloom;
    env.post.exposure = exposure;
    let frame = Frame::new(overhead(0.0, 0.0, 5.0), env);
    scene.capture(&frame, side, side).expect("render")
}

#[test]
fn glare_is_a_share_of_the_light_and_adds_none() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    for light in [0.4, 3.0, 9.0] {
        let mut shot = |bloom: f32| {
            let mut env = uniform(light);
            env.post.exposure = 0.4 / light;
            env.post.bloom = bloom;
            let frame = Frame::new(overhead(0.0, 0.0, 5.0), env);
            scene.capture(&frame, 128, 128).expect("render")
        };
        let [without, with] = [0.0, 0.3].map(|bloom| shot(bloom).pixel(64, 64));
        println!("light of {light}: {without:?} without and {with:?} with");
        assert!((0..3).all(|k| without[k].abs_diff(with[k]) <= 1), "{light}");
    }
}

#[test]
fn glare_has_the_colour_of_its_lamp_and_no_rim() {
    let _gpu = serial();
    let (side, color) = (720, [40.0, 20.0, 5.0]);
    // On a ring around the lamp: its light, by the exposure that shows it best, and how uneven it is.
    let shots = [0, 2, 4, 6, 8, 10, 12, 14].map(|stops: i32| {
        let exposure = 2.0_f32.powi(stops);
        (exposure, lamp(color, 0.1, exposure, side))
    });
    let ring = |radius: f32| {
        let mut found = None;
        for (exposure, image) in &shots {
            let lights: Vec<Vec3> = (0..24)
                .map(|i| {
                    let (s, c) = (PI * i as f32 / 12.0).sin_cos();
                    let at = |v: f32| (0.5 * side as f32 + v * radius) as u32;
                    light_of(image.pixel(at(c), at(s)))
                })
                .collect();
            let most = lights.iter().map(|l| l[0]).fold(0.0, f32::max);
            let least = lights.iter().map(|l| l[0]).fold(9.0, f32::min);
            if most > 0.7 {
                break;
            }
            let mean: Vec3 =
                std::array::from_fn(|k| lights.iter().map(|l| l[k]).sum::<f32>() / 24.0);
            found = Some((mean.map(|v| v / exposure), most / least.max(1e-6)));
        }
        found.expect("an exposure that shows it")
    };
    let mut before: Option<f32> = None;
    // The lamp reaches 14 pixels from the middle.
    for radius in [28.0, 40.0, 56.0, 80.0, 112.0, 160.0, 224.0, 320.0] {
        let ([r, g, b], uneven) = ring(radius);
        println!(
            "{radius} pixels away: {r:.6}, green {:.3} and blue {:.3} of it, {uneven:.2} uneven",
            g / r,
            b / r
        );
        assert!(
            (g / r - 0.5).abs() < 0.05 && (b / r - 0.125).abs() < 0.03,
            "at {radius}"
        );
        assert!(uneven < 1.6, "{uneven} at {radius}");
        if let Some(before) = before {
            // Between that of a line and a little steeper than what an eye has.
            let step = before / r;
            assert!((1.2..4.0).contains(&step), "{step} at {radius}");
        }
        before = Some(r);
    }
}

#[test]
fn glare_is_the_same_by_night_and_by_day() {
    let _gpu = serial();
    // A lamp far too bright for the screen, and the same with 32 times the light at a 32nd of the exposure.
    let color = [60.0, 20.0, 4.0];
    let [night, day] = [1.0, 32.0].map(|by: f32| lamp(color.map(|c| c * by), 0.05, 4.0 / by, 256));
    let gap = night
        .rgba
        .iter()
        .zip(&day.rgba)
        .map(|(a, b)| a.abs_diff(*b));
    let most = gap.max().expect("a picture");
    println!("{most} of 255 apart");
    assert!(most <= 2, "{most}");
    // Three times as far from the middle as the lamp reaches, all around it can still be seen.
    let [r, g, b] = night.pixel(128 + 15, 128);
    println!("beside the lamp {r} {g} {b}");
    assert!(r < 150, "{r}");
}
