//! How fast rays find what they hit, Embree and ours in turns.
//!
//! `tracing SCENE [ROUNDS]` with SCENE one of room, hall, street, copies, slivers, bending, hair;
//! `tracing picture SCENE [SAMPLES]` for whole pictures. `FORGE_THREADS` says how many threads.
//! `FORGE_FILM_EMBREE=folder` takes another build of Embree. Times are the best and the middle of all rounds.

use std::path::PathBuf;
use std::time::Instant;

use gpu::compute_rt::{RtRenderOptions, RtRenderParams};
use path_tracer::cpu_rt::cpu_trace_with_accel;
use path_tracer::embree_rt::{
    CpuRtAccel, Embree4Accel, EmbreeApi, EmbreeDevice, EmbreeScene, StudioBvhAccel,
};
use path_tracer::math::{Ray, Vec3};
use path_tracer::studio_bvh::StudioBvh;
use threads::Pool;

#[path = "../tests/film/mod.rs"]
mod film;
use film::{Rays, Shot, TestRay, V};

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
    let api = match std::env::var_os("FORGE_FILM_EMBREE") {
        Some(folder) => EmbreeApi::load_from_dir(&PathBuf::from(folder)),
        None => EmbreeApi::load_default(),
    };
    let config = std::ffi::CString::new(format!("threads={}", Pool::shared().size())).expect("config");
    EmbreeDevice::with_config(api.expect("Embree"), &config).expect("Embree device")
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
        all.push(Contender { name, build_ms: Times(times), memory, accel });
    };
    add("embree", &|| {
        let device = embree_device();
        let accel = Embree4Accel::with_device(&shot.scene, device.clone()).expect("Embree tree");
        (Box::new(accel), device.memory_bytes())
    });
    // It copies every instance, which takes 170 bytes for each triangle twice.
    if shot.scene.logical_triangle_count() < 4_000_000 {
        add("present", &|| {
            let accel = StudioBvhAccel::from_rt_scene(&shot.scene).expect("tree");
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

fn measure(shot: &Shot, rounds: usize) {
    let all = contenders(shot, 3);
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
    let Rays { first, shadow, scattered } = film::picture_rays(shot, all[0].accel.as_ref(), 640, 360);
    let names: Vec<&str> = all.iter().map(|c| c.name).collect();
    for (what, rays, any) in [("first", &first, false), ("shadow", &shadow, true), ("scattered", &scattered, false)] {
        let mut times: Vec<Times> = all.iter().map(|_| Times(Vec::new())).collect();
        let mut hits = vec![0; all.len()];
        for _ in 0..rounds {
            for (i, c) in all.iter().enumerate() {
                let accel = c.accel.as_ref();
                let (seconds, sum) = if any {
                    trace(rays, |r| u64::from(accel.occluded(r.from, r.dir, 1e-5, r.most)))
                } else {
                    trace(rays, |r| u64::from(accel.intersect_closest(r.from, r.dir, 1e-5, r.most).is_some()))
                };
                times[i].0.push(seconds);
                hits[i] = sum;
            }
        }
        rates(what, &names, rays.len(), &times, &hits);
    }
}

/// Eight frames: bring the tree up to date, and trace what the camera sees.
fn measure_bending() {
    let shot = film::bending(0.0).expect("the figure");
    let corners = |shot: &Shot| -> Vec<V> {
        let t = shot.scene.triangles.iter();
        t.flat_map(|t| [t.p0, film::add(t.p0, t.e1), film::add(t.p0, t.e2)]).collect()
    };
    let start = corners(&shot);
    let faces: Vec<[u32; 3]> = (0..start.len() as u32 / 3).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect();
    let device = embree_device();
    let mut tree = EmbreeScene::new(device.clone()).expect("scene");
    tree.set_bending();
    tree.add_bending_mesh(&start, &faces).expect("mesh");
    tree.commit().expect("tree");
    println!("bending: {} triangles, {} threads, 8 frames", faces.len(), Pool::shared().size());
    let first = film::camera_rays(&shot.camera, 640, 360);
    let (mut refit, mut anew, mut present) = (Times(vec![]), Times(vec![]), Times(vec![]));
    let mut traced = [Times(vec![]), Times(vec![]), Times(vec![])];
    let mut hits = [0; 3];
    for frame in 1..=8 {
        let shot = film::bending(frame as f32 * 0.1).expect("the figure");
        let moved = corners(&shot);
        let begun = Instant::now();
        tree.refit(0, &moved).expect("refit");
        refit.0.push(begun.elapsed().as_secs_f64() * 1e3);
        let begun = Instant::now();
        let built = Embree4Accel::with_device(&shot.scene, device.clone()).expect("tree");
        anew.0.push(begun.elapsed().as_secs_f64() * 1e3);
        let begun = Instant::now();
        let old = StudioBvhAccel::from_rt_scene(&shot.scene).expect("tree");
        present.0.push(begun.elapsed().as_secs_f64() * 1e3);
        let answers = [
            trace(&first, |r| u64::from(tree.intersect1(r.from, r.dir, 1e-5, r.most).is_some())),
            trace(&first, |r| u64::from(built.intersect_closest(r.from, r.dir, 1e-5, r.most).is_some())),
            trace(&first, |r| u64::from(old.intersect_closest(r.from, r.dir, 1e-5, r.most).is_some())),
        ];
        for (i, (seconds, sum)) in answers.into_iter().enumerate() {
            traced[i].0.push(seconds);
            hits[i] += sum;
        }
    }
    let names = ["embree refit", "embree anew", "present"];
    for (name, times) in names.iter().zip([&refit, &anew, &present]) {
        println!("  update     {name:<13} best {:>7.1}  middle {:>7.1} ms", times.best(), times.middle());
    }
    rates("first", &names, first.len(), &traced, &hits);
}

fn measure_hair(rounds: usize) {
    let hair = film::hair(20_000);
    let device = embree_device();
    let mut builds = [Times(vec![]), Times(vec![])];
    let mut made = None;
    for _ in 0..3 {
        drop(made.take());
        let begun = Instant::now();
        let mut tree = EmbreeScene::new(device.clone()).expect("scene");
        tree.add_hair(&hair).expect("hair");
        tree.commit().expect("tree");
        builds[0].0.push(begun.elapsed().as_secs_f64() * 1e3);
        let begun = Instant::now();
        let present = StudioBvh::build(Vec::new(), hair.clone(), 1e4).expect("tree");
        builds[1].0.push(begun.elapsed().as_secs_f64() * 1e3);
        made = Some((tree, present));
    }
    let (tree, present) = made.expect("trees");
    println!("hair: {} pieces, {} threads", hair.len(), Pool::shared().size());
    for ((name, times), bytes) in [("embree", &builds[0]), ("present", &builds[1])]
        .into_iter()
        .zip([device.memory_bytes(), present.memory_bytes()])
    {
        println!(
            "  build      {name:<10} best {:>7.1}  middle {:>7.1} ms   {:>7.1} MB",
            times.best(),
            times.middle(),
            bytes as f64 / 1e6
        );
    }
    let camera = gpu::compute_rt::RtCamera::look_at([0.25, 1.75, 0.45], [0.0, 1.68, 0.0], [0.0, 1.0, 0.0], 0.7, 0.0, 1.0);
    let first = film::camera_rays(&camera, 640, 360);
    let mut rng = foundation::rng::Rng::from_seed(4);
    let (mut shadow, mut scattered) = (Vec::new(), Vec::new());
    for r in &first {
        if let Some(hit) = tree.intersect1(r.from, r.dir, 1e-5, r.most) {
            let from = film::sub(film::add(r.from, film::times(r.dir, hit.t)), film::times(r.dir, 2e-4));
            let sun = film::unit(film::add([0.4, 0.8, 0.4], film::times(film::any_direction(&mut rng), 0.05)));
            shadow.push(TestRay { from, dir: sun, most: 1e20 });
            scattered.push(TestRay { from, dir: film::any_direction(&mut rng), most: 1e20 });
        }
    }
    let wide = |r: &TestRay| {
        let v = |v: V| Vec3::new(v[0].into(), v[1].into(), v[2].into());
        Ray { origin: v(r.from), dir: v(r.dir), t_min: 1e-5, t_max: r.most.into() }
    };
    for (what, rays) in [("first", &first), ("shadow", &shadow), ("scattered", &scattered)] {
        let mut times = [Times(vec![]), Times(vec![])];
        let mut hits = [0; 2];
        for _ in 0..rounds {
            let any = what == "shadow";
            let answers = [
                trace(rays, |r| {
                    u64::from(if any {
                        tree.occluded1(r.from, r.dir, 1e-5, r.most)
                    } else {
                        tree.intersect1(r.from, r.dir, 1e-5, r.most).is_some()
                    })
                }),
                trace(rays, |r| u64::from(present.intersect(&wide(r)).is_some())),
            ];
            for (i, (seconds, sum)) in answers.into_iter().enumerate() {
                times[i].0.push(seconds);
                hits[i] = sum;
            }
        }
        rates(what, &["embree", "present"], rays.len(), &times, &hits);
    }
}

fn picture(shot: &mut Shot, samples: u32) {
    shot.scene.ensure_lights_ready().expect("lights");
    let all = contenders(shot, 1);
    let options = RtRenderOptions {
        params: RtRenderParams { width: 640, height: 360, samples_per_dispatch: samples, max_bounces: 5, ..RtRenderParams::default() },
        output_aovs: true,
        readback_display: true,
        ..RtRenderOptions::default()
    };
    println!("{}: a picture of 640x360 with {samples} samples, {} threads", shot.name, Pool::shared().size());
    let mut times: Vec<Times> = all.iter().map(|_| Times(Vec::new())).collect();
    let mut pictures = vec![None; all.len()];
    for _ in 0..3 {
        for (i, c) in all.iter().enumerate() {
            let begun = Instant::now();
            let out = cpu_trace_with_accel(&shot.scene, c.accel.as_ref(), &shot.camera, &shot.env, None, None, &options);
            times[i].0.push(begun.elapsed().as_secs_f64() * 1e3);
            pictures[i] = Some(out.expect("a picture"));
        }
    }
    let judge = pictures[0].as_ref().and_then(|p| p.hdr_rgba32f.as_ref()).expect("a picture");
    for (i, c) in all.iter().enumerate() {
        let Some(p) = &pictures[i] else { continue };
        let ours = p.hdr_rgba32f.as_ref().expect("colours");
        let other = judge.iter().zip(ours).filter(|(a, b)| a != b).count();
        let (error, _) = gpu::compute_rt::compute_rmse_hdr(judge, ours);
        println!(
            "  picture    {:<10} best {:>8.1}  middle {:>8.1} ms   {} rays, {other} pixels other than Embree's, difference {error:.5}",
            c.name,
            times[i].best(),
            times[i].middle(),
            p.total_rays,
        );
        if let Some(folder) = std::env::var_os("FORGE_FILM_PICTURES") {
            let name = PathBuf::from(folder).join(format!("{}-{}.ppm", shot.name, c.name));
            let mut file = format!("P6\n{} {}\n255\n", p.width, p.height).into_bytes();
            file.extend(p.display_rgba8.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
            std::fs::write(name, file).expect("write a picture");
        }
    }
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
    let missing = |name: &str| println!("{name}: no such scene, or its model is not on this computer");
    match args.first().map(String::as_str) {
        Some("hair") => measure_hair(number(1, 7)),
        Some("bending") => measure_bending(),
        Some("picture") => {
            let name = args.get(1).map_or("", String::as_str);
            match shot(name) {
                Some(mut shot) => picture(&mut shot, number(2, 4) as u32),
                None => missing(name),
            }
        }
        Some(name) => match shot(name) {
            Some(shot) => measure(&shot, number(1, 7)),
            None => missing(name),
        },
        None => println!("tracing room|hall|street|copies|slivers|bending|hair, or tracing picture SCENE"),
    }
}
