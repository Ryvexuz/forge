//! How fast rays find what they hit, Embree and ours in turns.
//!
//! `tracing SCENE [ROUNDS]` with SCENE one of room, hall, street, copies, slivers, bending, hair;
//! `tracing picture SCENE [SAMPLES] [ROUNDS]` for whole pictures, how far they are from Embree's, and how far
//! Embree's own are from each other with other dice; SCENE may be one of `cleaning` as well. `FORGE_THREADS` says how many threads.
//! At the end stands what somebody waits for: a tree and the rays of a picture of 1920x1080.
//! `FORGE_FILM_EMBREE` names the folder with the library of Embree 4. Times are the best and the middle of all rounds.

use std::path::PathBuf;
use std::time::Instant;

use gpu::compute_rt::{RtRenderOptions, RtRenderOutput, RtRenderParams};
use path_tracer::accel::CpuRtAccel;
use path_tracer::cpu_rt::cpu_trace_with_accel;
use path_tracer::hair::{CompactHairSegment, intersect_hair_segment};
use path_tracer::math::{Ray, Vec3};
use path_tracer::studio_bvh::StudioBvh;
use path_tracer::tree::{Ask, Tree, Use};
use path_tracer::tree_accel::TreeAccel;
use threads::Pool;

#[path = "../tests/film/embree.rs"]
mod embree;
#[path = "../tests/film/mod.rs"]
mod film;
use embree::{Embree4Accel, EmbreeApi, EmbreeDevice, EmbreeScene};
#[path = "../tests/film/stages.rs"]
mod stages;
use film::{Rays, Shot, TestRay, V};
use stages::{NAMES, Stage, stage};

/// So many rays go to a thread at once.
const PIECE: usize = 1024;

struct Times(Vec<f64>);

impl Times {
    fn best(&self) -> f64 {
        self.0.iter().copied().fold(f64::INFINITY, f64::min)
    }
    fn middle(&self) -> f64 {
        let mut all = self.0.clone();
        all.sort_by(f64::total_cmp);
        all[all.len() / 2]
    }
}

fn embree_device() -> std::sync::Arc<EmbreeDevice> {
    let api = EmbreeApi::named().expect("FORGE_FILM_EMBREE names the folder with Embree");
    let config =
        std::ffi::CString::new(format!("threads={}", Pool::shared().size())).expect("config");
    EmbreeDevice::with_config(api, &config).expect("Embree device")
}

/// Traces all rays on the shared threads. Gives seconds and a sum that must be the same for all.
fn trace(rays: &[TestRay], one: impl Fn(&TestRay) -> u64 + Sync) -> (f64, u64) {
    let begun = Instant::now();
    let sums = Pool::shared().each(rays.len().div_ceil(PIECE), |piece| {
        let rays = &rays[piece * PIECE..rays.len().min((piece + 1) * PIECE)];
        rays.iter().map(&one).sum::<u64>()
    });
    (begun.elapsed().as_secs_f64(), sums.iter().sum())
}

struct Contender {
    name: &'static str,
    build_ms: Times,
    memory: usize,
    accel: Box<dyn CpuRtAccel>,
}

fn contenders(shot: &Shot, builds: usize) -> Vec<Contender> {
    let mut all = Vec::new();
    let mut add = |name, build: &dyn Fn() -> (Box<dyn CpuRtAccel>, usize)| {
        let mut times = Vec::new();
        let mut last = None;
        for _ in 0..builds {
            // Only one of them is there at a time.
            drop(last.take());
            let begun = Instant::now();
            last = Some(build());
            times.push(begun.elapsed().as_secs_f64() * 1e3);
        }
        let (accel, memory) = last.expect("a build");
        all.push(Contender {
            name,
            build_ms: Times(times),
            memory,
            accel,
        });
    };
    add("embree", &|| {
        let device = embree_device();
        let accel = Embree4Accel::with_device(&shot.scene, device.clone()).expect("Embree tree");
        (Box::new(accel), device.memory_bytes())
    });
    for (name, to) in [("ours", Use::MANY_RAYS), ("ours quick", Use::Rays(0))] {
        add(name, &|| {
            let accel = TreeAccel::for_use(&shot.scene, to).expect("tree");
            let memory = accel.memory_bytes();
            (Box::new(accel), memory)
        });
    }
    all
}

fn rates(what: &str, names: &[&str], count: usize, times: &[Times], hits: &[u64]) {
    for (i, name) in names.iter().enumerate() {
        let rate = |seconds: f64| count as f64 / seconds / 1e6;
        println!(
            "  {what:<10} {name:<10} best {:>7.2}  middle {:>7.2} million rays/s   hits {}",
            rate(times[i].best()),
            rate(times[i].middle()),
            hits[i],
        );
    }
}

/// Building and all rays of a picture of 1920x1080: what the camera sees, and three times on from there
/// with a ray to a light each. `seconds` are those for each ray of the three kinds, `counts` how many of
/// them a small picture has. Embree comes first, then two of ours: the second is taken where care for so
/// many `things` does not pay.
fn sums(
    names: [&str; 2],
    build_ms: &[f64; 3],
    seconds: &[[f64; 3]; 3],
    counts: [usize; 3],
    things: usize,
) {
    let hit = counts[2] as f64 / counts[0] as f64;
    let lit = counts[1] as f64 / counts[0] as f64;
    for samples in [1, 4, 64] {
        let paths = 1920.0 * 1080.0 * f64::from(samples);
        let kinds = [paths, 3.0 * paths * lit, 3.0 * paths * hit];
        let whole = |which: usize| {
            let rays: f64 = (0..3).map(|kind| kinds[kind] * seconds[kind][which]).sum();
            build_ms[which] / 1e3 + rays
        };
        let rays = kinds.iter().sum::<f64>() as u64;
        let ours = 1 + usize::from(!Use::Rays(rays).pays_care(things));
        println!(
            "  1080p x{samples:<3} embree {:>8.3} s   ours {:>8.3} s ({}), {:>5.2} times as fast   {} {:.3}, {} {:.3}",
            whole(0),
            whole(ours),
            names[ours - 1],
            whole(0) / whole(ours),
            names[0],
            whole(1),
            names[1],
            whole(2),
        );
    }
}

fn measure(shot: &Shot, rounds: usize) {
    let all = contenders(shot, 7);
    println!(
        "{}: {} triangles, {} instances, {} threads",
        shot.name,
        shot.scene.logical_triangle_count(),
        shot.scene.instances.len(),
        Pool::shared().size(),
    );
    for c in &all {
        println!(
            "  build      {:<10} best {:>7.1}  middle {:>7.1} ms   {:>7.1} MB",
            c.name,
            c.build_ms.best(),
            c.build_ms.middle(),
            c.memory as f64 / 1e6,
        );
    }
    // Among slivers every ray meets thousands of boxes, so a small picture takes as long.
    let (wide, high) = if shot.name == "slivers" {
        (128, 72)
    } else {
        (640, 360)
    };
    let Rays {
        first,
        shadow,
        scattered,
    } = film::picture_rays(shot, all[0].accel.as_ref(), wide, high);
    let names: Vec<&str> = all.iter().map(|c| c.name).collect();
    let mut each = [[0.0; 3]; 3];
    for (kind, (what, rays, any)) in [
        ("first", &first, false),
        ("shadow", &shadow, true),
        ("scattered", &scattered, false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut times: Vec<Times> = all.iter().map(|_| Times(Vec::new())).collect();
        let mut hits = vec![0; all.len()];
        let one = |rays: &[TestRay], c: &Contender| {
            let accel = c.accel.as_ref();
            if any {
                trace(rays, |r| {
                    u64::from(accel.occluded(r.from, r.dir, 1e-5, r.most))
                })
            } else {
                trace(rays, |r| {
                    u64::from(
                        accel
                            .intersect_closest(r.from, r.dir, 1e-5, r.most)
                            .is_some(),
                    )
                })
            }
        };
        // Few rays are done before all threads are awake: these go around often enough for 20 ms.
        let around = (0.02 / one(rays, &all[0]).0).ceil().max(1.0) as usize;
        let many = rays.repeat(around);
        for _ in 0..rounds {
            for (i, c) in all.iter().enumerate() {
                let (seconds, sum) = one(&many, c);
                times[i].0.push(seconds);
                hits[i] = sum / around as u64;
            }
        }
        rates(what, &names, many.len(), &times, &hits);
        each[kind] = std::array::from_fn(|i| times[i].best() / many.len() as f64);
    }
    let scene = &shot.scene;
    sums(
        ["with care", "quickly"],
        &std::array::from_fn(|i| all[i].build_ms.best()),
        &each,
        [first.len(), shadow.len(), scattered.len()],
        scene.triangles.len() + scene.proto_triangles.len() + scene.instances.len(),
    );
}

/// Eight frames: bring the tree up to date, and trace what the camera sees.
fn measure_bending() {
    let shot = film::bending(0.0).expect("the figure");
    let corners = |shot: &Shot| -> Vec<V> {
        let t = shot.scene.triangles.iter();
        t.flat_map(|t| [t.p0, film::add(t.p0, t.e1), film::add(t.p0, t.e2)])
            .collect()
    };
    let start = corners(&shot);
    let faces: Vec<[u32; 3]> = (0..start.len() as u32 / 3)
        .map(|i| [3 * i, 3 * i + 1, 3 * i + 2])
        .collect();
    let device = embree_device();
    let mut tree = EmbreeScene::new(device.clone()).expect("scene");
    tree.set_bending();
    tree.add_bending_mesh(&start, &faces).expect("mesh");
    tree.commit().expect("tree");
    let mut ours = Tree::of_triangles(shot.scene.triangles.as_slice(), Use::Bends, &Pool::shared());
    println!(
        "bending: {} triangles, {} threads, 8 frames",
        faces.len(),
        Pool::shared().size()
    );
    let first = film::camera_rays(&shot.camera, 640, 360);
    let names = ["embree refit", "ours refit", "embree anew", "ours anew"];
    let mut updates = names.map(|_| Times(vec![]));
    let mut traced = names.map(|_| Times(vec![]));
    let mut hits = [0; 4];
    for frame in 1..=8 {
        let shot = film::bending(frame as f32 * 0.1).expect("the figure");
        let moved = corners(&shot);
        let mut begun = Instant::now();
        let mut lap = |which: usize| {
            updates[which].0.push(begun.elapsed().as_secs_f64() * 1e3);
            begun = Instant::now();
        };
        tree.refit(0, &moved).expect("refit");
        lap(0);
        ours.refit(shot.scene.triangles.as_slice(), &Pool::shared());
        lap(1);
        let built = Embree4Accel::with_device(&shot.scene, device.clone()).expect("tree");
        lap(2);
        let made = TreeAccel::for_use(&shot.scene, Use::Bends).expect("tree");
        lap(3);
        let answers = [
            trace(&first, |r| {
                u64::from(tree.intersect1(r.from, r.dir, 1e-5, r.most).is_some())
            }),
            trace(&first, |r| {
                u64::from(ours.closest(r.from, r.dir, 1e-5, r.most).is_some())
            }),
            trace(&first, |r| {
                u64::from(
                    built
                        .intersect_closest(r.from, r.dir, 1e-5, r.most)
                        .is_some(),
                )
            }),
            trace(&first, |r| {
                u64::from(
                    made.intersect_closest(r.from, r.dir, 1e-5, r.most)
                        .is_some(),
                )
            }),
        ];
        for (i, (seconds, sum)) in answers.into_iter().enumerate() {
            traced[i].0.push(seconds);
            hits[i] += sum;
        }
    }
    for (name, times) in names.iter().zip(&updates) {
        println!(
            "  update     {name:<13} best {:>7.1}  middle {:>7.1} ms",
            times.best(),
            times.middle()
        );
    }
    rates("first", &names, first.len(), &traced, &hits);
}

fn wide_ray(r: &TestRay) -> Ray {
    let v = |v: V| Vec3::new(v[0].into(), v[1].into(), v[2].into());
    Ray {
        origin: v(r.from),
        dir: v(r.dir),
        t_min: 1e-5,
        t_max: r.most.into(),
    }
}

/// Every hair counts, where it is exactly.
struct Hair<'a> {
    all: &'a [CompactHairSegment],
    ray: Ray,
}

impl Ask for Hair<'_> {
    fn hair(&mut self, id: u32, most: f32) -> Option<f32> {
        let r = &self.ray;
        let hit = intersect_hair_segment(
            &self.all[id as usize],
            r.origin,
            r.dir,
            r.t_min,
            most.into(),
        );
        hit.map(|hit| hit.t as f32)
    }
}

fn measure_hair(rounds: usize) {
    let hair = film::hair(20_000);
    let device = embree_device();
    let names = ["embree", "ours", "studio"];
    let mut builds = names.map(|_| Times(vec![]));
    let mut made = None;
    for _ in 0..7 {
        drop(made.take());
        let mut begun = Instant::now();
        let mut lap = |which: usize| {
            builds[which].0.push(begun.elapsed().as_secs_f64() * 1e3);
            begun = Instant::now();
        };
        let mut tree = EmbreeScene::new(device.clone()).expect("scene");
        tree.add_hair(&hair).expect("hair");
        tree.commit().expect("tree");
        lap(0);
        let none = &[][..] as &[[V; 3]];
        let ours = Tree::of_hair_and_triangles(&hair, none, Use::MANY_RAYS, &Pool::shared());
        lap(1);
        let studio = StudioBvh::build(Vec::new(), hair.clone(), 1e4).expect("tree");
        lap(2);
        made = Some((tree, ours, studio));
    }
    let (tree, ours, studio) = made.expect("trees");
    println!(
        "hair: {} pieces, {} threads",
        hair.len(),
        Pool::shared().size()
    );
    let memory = [
        device.memory_bytes(),
        ours.memory_bytes() + size_of_val(&*hair),
        studio.memory_bytes(),
    ];
    for ((name, times), bytes) in names.iter().zip(&builds).zip(memory) {
        println!(
            "  build      {name:<10} best {:>7.1}  middle {:>7.1} ms   {:>7.1} MB",
            times.best(),
            times.middle(),
            bytes as f64 / 1e6
        );
    }
    let camera = gpu::compute_rt::RtCamera::look_at(
        [0.25, 1.75, 0.45],
        [0.0, 1.68, 0.0],
        [0.0, 1.0, 0.0],
        0.7,
        0.0,
        1.0,
    );
    let first = film::camera_rays(&camera, 640, 360);
    let mut rng = foundation::rng::Rng::from_seed(4);
    let (mut shadow, mut scattered) = (Vec::new(), Vec::new());
    for r in &first {
        if let Some(hit) = tree.intersect1(r.from, r.dir, 1e-5, r.most) {
            let from = film::sub(
                film::add(r.from, film::times(r.dir, hit.t)),
                film::times(r.dir, 2e-4),
            );
            let sun = film::unit(film::add(
                [0.4, 0.8, 0.4],
                film::times(film::any_direction(&mut rng), 0.05),
            ));
            shadow.push(TestRay {
                from,
                dir: sun,
                most: 1e20,
            });
            scattered.push(TestRay {
                from,
                dir: film::any_direction(&mut rng),
                most: 1e20,
            });
        }
    }
    let mut each = [[0.0; 3]; 3];
    for (kind, (what, rays)) in [
        ("first", &first),
        ("shadow", &shadow),
        ("scattered", &scattered),
    ]
    .into_iter()
    .enumerate()
    {
        let mut times = names.map(|_| Times(vec![]));
        let mut hits = [0; 3];
        for _ in 0..rounds {
            let any = what == "shadow";
            let through = |tree: &Tree| {
                trace(rays, |r| {
                    let mut ask = Hair {
                        all: &hair,
                        ray: wide_ray(r),
                    };
                    u64::from(if any {
                        tree.blocked_of(r.from, r.dir, 1e-5, r.most, &mut ask)
                    } else {
                        tree.closest_of(r.from, r.dir, 1e-5, r.most, &mut ask)
                            .is_some()
                    })
                })
            };
            let answers = [
                trace(rays, |r| {
                    u64::from(if any {
                        tree.occluded1(r.from, r.dir, 1e-5, r.most)
                    } else {
                        tree.intersect1(r.from, r.dir, 1e-5, r.most).is_some()
                    })
                }),
                through(&ours),
                trace(rays, |r| {
                    u64::from(studio.intersect(&wide_ray(r)).is_some())
                }),
            ];
            for (i, (seconds, sum)) in answers.into_iter().enumerate() {
                times[i].0.push(seconds);
                hits[i] = sum;
            }
        }
        rates(what, &names, rays.len(), &times, &hits);
        each[kind] = std::array::from_fn(|i| times[i].best() / rays.len() as f64);
    }
    sums(
        ["ours", "StudioBvh"],
        &std::array::from_fn(|i| builds[i].best()),
        &each,
        [first.len(), shadow.len(), scattered.len()],
        0,
    );
}

fn picture(stage: Stage, samples: u32, rounds: usize) {
    let Stage {
        mut shot,
        sky,
        bounces,
    } = stage;
    let shot = &mut shot;
    shot.scene.ensure_lights_ready().expect("lights");
    let all = contenders(shot, 1);
    let mut options = RtRenderOptions {
        params: RtRenderParams {
            width: 640,
            height: 360,
            samples_per_dispatch: samples,
            max_bounces: bounces,
            ..RtRenderParams::default()
        },
        output_aovs: true,
        readback_display: true,
        ..RtRenderOptions::default()
    };
    println!(
        "{}: a picture of 640x360 with {samples} samples, {} threads",
        shot.name,
        Pool::shared().size()
    );
    let mut times: Vec<Times> = all.iter().map(|_| Times(Vec::new())).collect();
    let mut pictures = vec![None; all.len()];
    let finish = |accel: &dyn CpuRtAccel, options: &RtRenderOptions| {
        cpu_trace_with_accel(
            &shot.scene,
            accel,
            &shot.camera,
            &shot.env,
            sky.as_ref(),
            None,
            options,
        )
        .expect("a picture")
    };
    for _ in 0..rounds {
        for (i, c) in all.iter().enumerate() {
            let begun = Instant::now();
            let out = finish(c.accel.as_ref(), &options);
            times[i].0.push(begun.elapsed().as_secs_f64() * 1e3);
            pictures[i] = Some(out);
        }
    }
    options.params.base_seed += 1;
    let other_dice = finish(all[0].accel.as_ref(), &options);
    let judge = pictures[0].as_ref().expect("a picture");
    for (i, c) in all.iter().enumerate() {
        let Some(p) = &pictures[i] else { continue };
        println!(
            "  picture    {:<10} best {:>8.1}  middle {:>8.1} ms   {} rays, {}",
            c.name,
            times[i].best(),
            times[i].middle(),
            p.total_rays,
            apart(judge, p),
        );
        if let Some(folder) = std::env::var_os("FORGE_FILM_PICTURES") {
            let name = PathBuf::from(folder).join(format!("{}-{}.ppm", shot.name, c.name));
            let mut file = format!("P6\n{} {}\n255\n", p.width, p.height).into_bytes();
            file.extend(
                p.display_rgba8
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2]]),
            );
            std::fs::write(name, file).expect("write a picture");
        }
    }
    println!(
        "  picture    embree with other dice: {}",
        apart(judge, &other_dice)
    );
}

/// How far a picture is from Embree's: in light, and in the 255 steps of what is shown.
fn apart(judge: &RtRenderOutput, p: &RtRenderOutput) -> String {
    let light = |p: &RtRenderOutput| p.hdr_rgba32f.clone().expect("colours");
    let (a, b) = (light(judge), light(p));
    let other = a.iter().zip(&b).filter(|(a, b)| a != b).count();
    let mut light = (0.0_f64, 0.0_f64);
    for (a, b) in a.iter().zip(&b) {
        for channel in 0..3 {
            let far = f64::from((a[channel] - b[channel]).abs());
            light = (light.0 + far, light.1.max(far));
        }
    }
    let bright: f64 = a.iter().map(|a| f64::from(a[0] + a[1] + a[2])).sum();
    let mut shown = (0_u64, 0_u8);
    for (a, b) in judge.display_rgba8.iter().zip(&p.display_rgba8) {
        shown = (
            shown.0 + u64::from(a.abs_diff(*b)),
            shown.1.max(a.abs_diff(*b)),
        );
    }
    format!(
        "{other} of {} pixels other than Embree's; light apart by {:.4} % in the mean, {:.4} at most; shown apart by {:.4} of 255 in the mean, {} at most",
        a.len(),
        100.0 * light.0 / bright,
        light.1,
        // Three of four are colours, the fourth is always the same.
        shown.0 as f64 / (3 * a.len()) as f64,
        shown.1,
    )
}

fn shot(name: &str) -> Option<Shot> {
    match name {
        "room" => Some(film::room()),
        "hall" => film::hall(),
        "street" => film::street(),
        "copies" => film::copies(),
        "slivers" => Some(film::slivers()),
        "bending" => film::bending(0.3),
        _ => None,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize, or: usize| args.get(at).and_then(|n| n.parse().ok()).unwrap_or(or);
    let missing =
        |name: &str| println!("{name}: no such scene, or its model is not on this computer");
    match args.first().map(String::as_str) {
        Some("hair") => measure_hair(number(1, 7)),
        Some("bending") => measure_bending(),
        Some("picture") => {
            let name = args.get(1).map_or("", String::as_str);
            let plain = |shot| Stage {
                shot,
                sky: None,
                bounces: 5,
            };
            match shot(name).map(plain).or_else(|| stage(name)) {
                Some(stage) => picture(stage, number(2, 4) as u32, number(3, 3)),
                None => missing(name),
            }
        }
        Some(name) => match shot(name) {
            Some(shot) => measure(&shot, number(1, 7)),
            None => missing(name),
        },
        None => println!(
            "tracing room|hall|street|copies|slivers|bending|hair, or tracing picture SCENE, which may be one of {} too",
            NAMES.join("|")
        ),
    }
}
