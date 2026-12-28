//! The sea, lakes and rivers.
use super::models::furthest;
use super::*;
use gpu::scene::{Material, River, RiverBank, WAVES, Water, WaterShape};
use live_link::level_document::Waves;
use live_link::water::Swell;
use std::sync::Arc;

const SIZE: (u32, u32) = (640, 360);
const COLOR: Vec3 = [0.01, 0.05, 0.06];

fn lake(half: f32, height: f32) -> Water {
    Water {
        shape: WaterShape::Lake {
            middle: [0.0, height, 0.0],
            right: [1.0, 0.0],
            half: [half; 2],
        },
        waves: Default::default(),
        time: 0.0,
        flow: [0.0; 2],
        color: COLOR,
        clear: 4.0,
        foam: 0.0,
        at_eye: None,
    }
}

fn swell() -> Swell {
    Swell::new(&Waves {
        height: 1.6,
        length: 22.0,
        to: 35.0,
    })
}

/// White ground that goes down to 3 m below zero at -Z and up to 3 m above it at +Z, with things on it.
fn beach() -> World {
    let mut ground = plane(30.0);
    for vertex in &mut ground.vertices {
        vertex.position[1] = vertex.position[2] * 0.1;
    }
    let glowing = |color| {
        Surface {
            base_color: [0.0; 3],
            roughness: 1.0,
            emissive: color,
            ..Surface::default()
        }
        .into()
    };
    World {
        meshes: vec![ground, Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.8, 1.0), glowing([0.9, 0.1, 0.1])],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

fn with(waters: &[Water], camera: Camera, environment: Environment) -> Frame<'_> {
    Frame {
        waters,
        ..Frame::new(camera, environment)
    }
}

fn shot(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    scene.capture(frame, SIZE.0, SIZE.1).expect("capture")
}

fn green(color: [f32; 3]) -> f32 {
    color[1]
}

#[test]
fn the_waves_that_are_drawn_are_those_that_things_float_on() {
    let _gpu = serial();
    let swell = swell();
    let time = 4_321.25;
    // Places in a level of several kilometres, in pairs of x and z.
    let places: Vec<[f32; 2]> = (0..256)
        .map(|i| {
            let i = i as f32;
            [
                (i * 0.754_877_7).fract() * 6_000.0 - 3_000.0,
                (i * 0.569_840_3).fract() * 6_000.0 - 3_000.0,
            ]
        })
        .collect();
    let found = on_the_card(&swell.shown(time), &places);
    let shown = Water {
        waves: swell.shown(time),
        ..lake(1.0, 0.0)
    };
    let mut furthest = [0.0_f64; 3];
    for ([x, z], [up, by_x, by_z, _]) in places.iter().zip(&found) {
        let (height, slope) = swell.at(f64::from(*x), f64::from(*z), time);
        let off = [
            f64::from(*up) - height,
            (f64::from(*by_x) - slope[0]).hypot(f64::from(*by_z) - slope[1]),
            f64::from(shown.swell(*x, *z)) - height,
        ];
        for (most, off) in furthest.iter_mut().zip(off) {
            *most = most.max(off.abs());
        }
    }
    println!("off by {furthest:?}");
    assert!(found.iter().any(|v| v[0] > 0.4) && found.iter().any(|v| v[0] < -0.3));
    assert!(furthest[0] < 0.002, "{furthest:?}");
    assert!(furthest[1] < 0.002, "{furthest:?}");
    assert!(furthest[2] < 0.002, "{furthest:?}");
}

/// What the shader of the water says about these places.
fn on_the_card(waves: &[[f32; 4]; WAVES], places: &[[f32; 2]]) -> Vec<[f32; 4]> {
    let ctx = capture(&World::default()).renderer().context().clone();
    let source = concat!(
        include_str!("../../shaders/scene/waves.wgsl"),
        r"
        @group(0) @binding(0) var<uniform> water: Water;
        @group(0) @binding(1) var<storage, read> places: array<vec2<f32>>;
        @group(0) @binding(2) var<storage, read_write> found: array<vec4<f32>>;
        @compute @workgroup_size(64)
        fn main(@builtin(global_invocation_id) id: vec3<u32>) {
            let swell = swell_at(places[id.x], 0.0);
            found[id.x] = vec4<f32>(swell.up, swell.slope, swell.lost.x);
        }"
    );
    let module = (ctx.device).create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("waves"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline = (ctx.device).create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("waves"),
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let buffer = |size: usize, usage| {
        ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("waves"),
            size: size as u64,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    // Only the waves of the water matter.
    let water = buffer(60 * 4, wgpu::BufferUsages::UNIFORM);
    ctx.queue
        .write_buffer(&water, 0, bytemuck::cast_slice(waves));
    let at = buffer(size_of_val(places), wgpu::BufferUsages::STORAGE);
    ctx.queue.write_buffer(&at, 0, bytemuck::cast_slice(places));
    let size = places.len() * 16;
    let found = buffer(
        size,
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    );
    let read = buffer(size, wgpu::BufferUsages::MAP_READ);
    let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("waves"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[&water, &at, &found]
            .into_iter()
            .zip(0..)
            .map(|(buffer, binding)| wgpu::BindGroupEntry {
                binding,
                resource: buffer.as_entire_binding(),
            })
            .collect::<Vec<_>>(),
    });
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(places.len().div_ceil(64) as u32, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&found, 0, &read, 0, size as u64);
    ctx.queue.submit([encoder.finish()]);
    read.slice(..).map_async(wgpu::MapMode::Read, |done| {
        done.expect("what the shader found");
    });
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("the shader ends");
    let bytes = read.slice(..).get_mapped_range().expect("mapped");
    bytemuck::cast_slice(&bytes).to_vec()
}

#[test]
fn shallow_water_shows_the_ground_and_deep_water_its_own_colour() {
    let _gpu = serial();
    let mut scene = capture(&beach());
    // Light from all sides, which the ground sends back.
    let camera = overhead(0.0, 0.0, 30.0);
    let env = uniform(0.4);
    let dry = shot(&mut scene, &Frame::new(camera, env));
    let waters = [lake(30.0, 0.0)];
    let wet = shot(&mut scene, &with(&waters, camera, env));
    // The top of the picture is deep and its bottom is dry.
    let row = |image: &CapturedImage, y: u32| green(mean(image, 300..340, y..y + 6));
    assert_eq!(row(&dry, 340), row(&wet, 340), "there is no water");
    let depths = [175, 140, 100, 60, 10].map(|y| row(&wet, y));
    println!("{depths:?} instead of {}", row(&dry, 100));
    assert!(depths[0] > row(&dry, 175) * 0.8, "{depths:?}");
    assert!(depths.is_sorted_by(|a, b| a > b), "{depths:?}");
    // It takes more red than green and blue.
    let deep = mean(&wet, 300..340, 10..16);
    assert!(deep[0] < deep[1] && deep[1] < deep[2] * 1.2, "{deep:?}");
    // Something that can be looked through for longer shows more.
    let clear = [Water {
        clear: 12.0,
        ..lake(30.0, 0.0)
    }];
    let clear = shot(&mut scene, &with(&clear, camera, uniform(0.4)));
    let (taken, less) = (row(&dry, 10) - depths[4], row(&dry, 10) - row(&clear, 10));
    assert!(less > 0.0 && less < taken * 0.5, "{less} and {taken}");
}

#[test]
fn water_mirrors_the_sky_and_what_stands_in_it() {
    let _gpu = serial();
    let mut world = beach();
    // A red wall at the far side.
    let wall = Instance::at(1, 1, [0.0, 2.0, -20.0]).scaled([8.0, 4.0, 0.2]);
    world.instances.push(wall);
    let mut scene = capture(&world);
    let camera = Camera::look_at([0.0, 1.5, 6.0], [0.0, 0.6, -14.0], 1.0);
    let waters = [lake(30.0, 0.0)];
    let red = |image: &CapturedImage, x: u32| {
        let [r, g, _] = mean(image, x..x + 10, 200..215);
        r - g
    };
    let mut env = uniform(0.3);
    let sky = shot(&mut scene, &with(&waters, camera, env));
    env.mirrors = 1.0;
    shot(&mut scene, &with(&waters, camera, env));
    let found = shot(&mut scene, &with(&waters, camera, env));
    println!(
        "{} without mirrors, {} with, {} beside it",
        red(&sky, 315),
        red(&found, 315),
        red(&found, 40)
    );
    assert!(red(&sky, 315) < 10.0);
    assert!(red(&found, 315) > red(&sky, 315) + 20.0);
    assert!(red(&found, 40) < 10.0);
    // With less quality it looks like it does without.
    scene.renderer_mut().set_quality(Quality {
        mirrors: 0,
        ..Quality::HIGH
    });
    let low = shot(&mut scene, &with(&waters, camera, env));
    assert_eq!(furthest(&low, &sky), 0);
}

#[test]
fn water_mirrors_what_is_above_the_picture() {
    let _gpu = serial();
    // A wall behind the lake that the picture is too low to show. What it should look like is in a picture that
    // goes further up.
    let mut world = beach();
    let wall = Instance::at(1, 1, [0.0, 8.0, -14.0]).scaled([9.0, 9.0, 0.5]);
    world.instances.push(wall);
    let mut scene = capture(&world);
    let lakes = [lake(12.0, 0.0)];
    let env = Environment {
        bounce: 1.0,
        mirrors: 1.0,
        ..uniform(0.2)
    };
    let eye = [0.0, 2.0, 6.0];
    let low = Camera::look_at(eye, [0.0, -1.2, -4.0], 0.5);
    let high = Camera { fov_y: 1.9, ..low };
    let mut red = |camera: Camera, outlooks: u32, rows: std::ops::Range<u32>| {
        scene.renderer_mut().set_quality(Quality {
            outlooks,
            ..Quality::HIGH
        });
        let frame = with(&lakes, camera, env);
        for _ in 0..200 {
            shot(&mut scene, &frame);
        }
        let [r, g, _] = mean(&shot(&mut scene, &frame), 310..330, rows);
        r - g
    };
    // The same part of the water in both: a little above the middle of the picture.
    let at = 180.0 - 100.0 * 0.25_f32.tan() / 0.95_f32.tan();
    let without = red(low, 0, 75..85);
    let with = red(low, 48, 75..85);
    let truth = red(high, 0, at as u32 - 1..at as u32 + 1);
    println!("{without} without outlooks, {with} with, {truth} where the picture shows the wall");
    assert!(truth > 20.0 && without < 0.4 * truth, "{without} {truth}");
    assert!((with - truth).abs() < 0.3 * truth, "{with} {truth}");
}

#[test]
fn what_stands_in_front_of_water_is_not_smeared_into_it() {
    let _gpu = serial();
    let mut world = beach();
    // Above the water, near the eye.
    world
        .instances
        .push(Instance::at(1, 1, [0.0, 3.0, -10.0]).scaled([0.6, 0.1, 0.6]));
    let mut scene = capture(&world);
    let camera = overhead(0.0, -10.0, 9.0);
    let waters = [Water {
        waves: swell().shown(3.0),
        ..lake(30.0, 0.0)
    }];
    let image = shot(&mut scene, &with(&waters, camera, uniform(0.3)));
    let red = |x: u32| {
        let [r, g, _] = mean(&image, x..x + 1, 170..190);
        r - g
    };
    let edge = (320..420).find(|&x| red(x) < 60.0).expect("an edge");
    let around: Vec<f32> = (edge + 2..edge + 40).map(red).collect();
    let most = around.iter().copied().fold(f32::MIN, f32::max);
    println!("the edge is at {edge}, {most} red beyond it");
    assert!((340..400).contains(&edge), "{edge}");
    assert!(most < 6.0, "{around:?}");
}

#[test]
fn below_the_surface_everything_takes_the_colour_of_the_water() {
    let _gpu = serial();
    let mut world = beach();
    world
        .instances
        .push(Instance::at(1, 1, [0.0, -1.5, -20.0]).scaled([20.0, 1.5, 0.2]));
    let mut scene = capture(&world);
    let look = |z: f32| Camera::look_at([0.0, -0.9, z], [0.0, -0.9, -30.0], 1.0);
    let under = Water {
        at_eye: Some(0.0),
        ..lake(40.0, 0.0)
    };
    let waters = [under];
    let red = |scene: &mut SceneCapture, z: f32, waters: &[Water]| {
        let image = shot(scene, &with(waters, look(z), uniform(0.3)));
        mean(&image, 300..340, 178..182)[0]
    };
    let far = [-18.5, -16.0, -12.0].map(|z| red(&mut scene, z, &waters));
    let dry = red(&mut scene, -12.0, &[]);
    println!("{far:?} instead of {dry}");
    assert!(far[0] > far[1] && far[1] > far[2], "{far:?}");
    assert!(far[2] < dry * 0.5, "{far:?} {dry}");
    // With the eye above it, nothing changes in the air.
    let above = Camera::look_at([0.0, 2.0, 10.0], [0.0, 4.0, -30.0], 1.0);
    let wet = shot(&mut scene, &with(&waters, above, uniform(0.3)));
    let dry = shot(&mut scene, &Frame::new(above, uniform(0.3)));
    assert_eq!(
        mean(&wet, 0..640, 0..100),
        mean(&dry, 0..640, 0..100),
        "the sky"
    );
}

#[test]
fn the_sea_is_not_seen_inside_a_deeper_lake() {
    let _gpu = serial();
    let mut world = beach();
    world.instances[0] = Instance::at(0, 0, [0.0, -6.0, 0.0]);
    let mut scene = capture(&world);
    let sea = Water {
        shape: WaterShape::Sea(-2.0),
        at_eye: Some(-2.0),
        color: [0.5, 0.0, 0.0],
        ..lake(1.0, 0.0)
    };
    let lake = Water {
        at_eye: Some(0.0),
        ..lake(25.0, 0.0)
    };
    let (both, one) = ([sea, lake.clone()], [lake]);
    // From above, below both surfaces, and between them.
    for (eye, to) in [
        ([0.0, 6.0, 4.0], [0.0, 0.0, -6.0]),
        ([0.0, -3.0, 0.0], [0.0, -2.5, -10.0]),
        ([0.0, -1.0, 0.0], [0.0, -2.5, -10.0]),
    ] {
        let camera = Camera::look_at(eye, to, 1.0);
        let truth = shot(&mut scene, &with(&one, camera, uniform(0.3)));
        let image = shot(&mut scene, &with(&both, camera, uniform(0.3)));
        let part = |image| mean(image, 200..440, 170..350);
        assert_eq!(part(&image), part(&truth), "from {eye:?}");
    }
}

#[test]
fn the_sea_reaches_the_horizon_from_any_height() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    for height in [0.4, 2.0, 60.0, 900.0] {
        let camera = Camera::look_at([5.0, height, 5.0], [5.0, height, -100.0], 1.0);
        let sea = Water {
            shape: WaterShape::Sea(0.0),
            waves: swell().shown(8.0),
            ..lake(1.0, 0.0)
        };
        let waters = [Water {
            // Low enough to stay below every eye.
            waves: if height < 1.0 {
                Default::default()
            } else {
                sea.waves
            },
            ..sea
        }];
        let dry = shot(&mut scene, &Frame::new(camera, uniform(0.5)));
        let wet = shot(&mut scene, &with(&waters, camera, uniform(0.5)));
        // It goes down by a two-hundredth of a turn at most until it ends.
        let (above, below) = (165, 196);
        assert_eq!(
            mean(&wet, 0..640, 0..above),
            mean(&dry, 0..640, 0..above),
            "sky from {height} m"
        );
        for x in [0, 200, 400, 600] {
            let sky = green(mean(&dry, x..x + 40, below..below + 4));
            let sea = green(mean(&wet, x..x + 40, below..below + 4));
            assert!(sea < sky, "{sea} at {x} from {height} m, as the sky: {sky}");
            let near = green(mean(&wet, x..x + 40, 330..350));
            assert!(near < sky * 0.6, "{near} below the eye from {height} m");
        }
    }
}

#[test]
fn rivers_lie_where_their_banks_are_and_glass_stays_in_front_of_them() {
    let _gpu = serial();
    let mut world = beach();
    world.materials.push(Material {
        surface: Surface {
            base_color: [0.9, 0.1, 0.1],
            ..Surface::default()
        },
        opacity: 0.5,
        ..Material::default()
    });
    // Half of it is over the river.
    world
        .instances
        .push(Instance::at(1, 2, [0.0, 5.0, -4.0]).scaled([1.0, 0.05, 1.0]));
    let mut scene = capture(&world);
    let bank = |i: usize| RiverBank {
        at: [i as f32 - 12.0, 0.5, -5.0],
        right: [0.0, 1.0],
        half: 2.0,
        along: i as f32,
    };
    let river = Arc::new(River::new(&(0..25).map(bank).collect::<Vec<_>>()));
    let waters = [Water {
        shape: WaterShape::River(river),
        flow: [1.0, 0.0],
        ..lake(1.0, 0.0)
    }];
    let camera = overhead(0.0, -5.0, 30.0);
    let dry = shot(&mut scene, &Frame::new(camera, uniform(0.4)));
    let wet = shot(&mut scene, &with(&waters, camera, uniform(0.4)));
    // 12.2 pixels are a metre at the height of the river.
    let shade = |image: &CapturedImage, z: f32| {
        let y = (180.0 + (z + 5.0) * 360.0 / 29.5) as u32;
        green(mean(image, 250..270, y..y + 2))
    };
    for z in [-9.0, -7.5, -2.5, 0.0] {
        assert_eq!(shade(&dry, z), shade(&wet, z), "beside it at {z}");
    }
    for z in [-6.5, -5.0, -3.5] {
        assert!(shade(&wet, z) < shade(&dry, z) - 8.0, "in it at {z}");
    }
    // The glass is there on both sides of the bank.
    let red = |z: f32| {
        let y = (180.0 + (z + 5.0) * 360.0 / 25.0) as u32;
        let [r, g, _] = mean(&wet, 316..324, y..y + 2);
        r - g
    };
    assert!(
        red(-4.7) > 15.0 && red(-3.2) > 15.0,
        "{} {}",
        red(-4.7),
        red(-3.2)
    );
}

#[test]
fn the_same_time_gives_the_same_water() {
    let _gpu = serial();
    let mut scene = capture(&beach());
    let camera = Camera::look_at([0.0, 2.5, 8.0], [0.0, 0.0, -10.0], 1.0);
    let at = |time: f64| {
        [Water {
            waves: swell().shown(time),
            time,
            flow: [0.4, 0.1],
            foam: 1.0,
            ..lake(30.0, -0.5)
        }]
    };
    let env = sunny([0.3, 0.8, -0.5], 3.0);
    let first = shot(&mut scene, &with(&at(50.0), camera, env));
    let other = shot(&mut scene, &with(&at(50.4), camera, env));
    let again = shot(&mut scene, &with(&at(50.0), camera, env));
    assert!(furthest(&first, &other) > 20, "nothing moves");
    assert_eq!(furthest(&first, &again), 0);
    let fresh = shot(&mut capture(&beach()), &with(&at(50.0), camera, env));
    assert_eq!(furthest(&first, &fresh), 0);
}

#[test]
fn water_that_makes_no_sense_is_refused() {
    let _gpu = serial();
    let mut scene = capture(&beach());
    let camera = overhead(0.0, 0.0, 30.0);
    let good = lake(3.0, 0.0);
    let bad = [
        Water {
            clear: 0.0,
            ..good.clone()
        },
        Water {
            color: [f32::NAN, 0.0, 0.0],
            ..good.clone()
        },
        lake(-1.0, 0.0),
        Water {
            shape: WaterShape::Sea(f32::INFINITY),
            ..good.clone()
        },
        Water {
            foam: 2.0,
            ..good.clone()
        },
    ];
    for water in bad {
        let waters = [water];
        let done = scene.capture(&with(&waters, camera, dark()), 64, 64);
        assert!(matches!(done, Err(GpuError::InvalidInput(_))), "{waters:?}");
    }
    let waters = [good];
    scene
        .capture(&with(&waters, camera, dark()), 64, 64)
        .expect("good water");
}
