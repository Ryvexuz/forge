//! Judges the walkable surfaces that this crate builds, from outside.
//!
//! `cargo run --release -p navigation --example yardstick -- [--own] [--time | --rough] [--levels DIR] [NAME…]`
//!
//! With `--own` the surfaces are built our way, and not Recast's. It says how good they are, see
//! `judge.rs`; with `--time` how long they take, and with `--rough` how good and how quick the rough
//! map of each place is. `DIR` holds levels written by `game-runtime`'s example `walk_ground`. Names choose among the places.

mod ground_file;
mod judge;
mod scenes;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use foundation::rng::Rng;
use foundation::vec::Vec3;
use navigation::{Filter, Geometry, Method, NavMesh, Survey};
use threads::Pool;

use judge::{Ground, Truth};
use scenes::Scene;

fn main() {
    let (mut time, mut rough) = (false, false);
    let mut method = Method::Recast;
    let mut levels = None;
    let mut names = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--time" => time = true,
            "--rough" => rough = true,
            "--own" => method = Method::Own,
            "--levels" => levels = args.next().map(PathBuf::from),
            _ => names.push(arg),
        }
    }
    let wanted = |name: &str| names.is_empty() || names.iter().any(|n| name.contains(n.as_str()));
    let mut scenes: Vec<Scene> = scenes::small();
    scenes.retain(|scene| wanted(&scene.name));
    if wanted("hills of 1 km") {
        scenes.push(scenes::hills());
    }
    if let Some(folder) = levels {
        let entries = std::fs::read_dir(folder).unwrap();
        let mut files: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).collect();
        files.sort();
        files.retain(|file| wanted(&file.file_stem().unwrap().to_string_lossy()));
        scenes.extend(files.iter().map(|file| scenes::level(file)));
    }
    for scene in &mut scenes {
        scene.settings.method = method;
    }
    if time {
        tell_times(&scenes);
    } else if rough {
        tell_rough(&scenes);
    } else {
        tell_quality(&scenes);
    }
}

fn tell_quality(scenes: &[Scene]) {
    let pool = Pool::new(4);
    println!(
        "{:<18}| covered  roomy | none   close  too close deepest | off mean   99%   most | ways   wrong  length  worst | polygons",
        "place"
    );
    for scene in scenes {
        let mut mesh = scene.mesh();
        let report = mesh.rebuild();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let sources: Vec<&Geometry> = scene.sources.iter().map(|(_, all)| &**all).collect();
        let volumes: Vec<_> = scene.volumes.iter().map(|(_, volume)| volume).collect();
        let truth =
            |low, high, step| Truth::new(&sources, &volumes, scene.shape, low, high, step, &pool);
        let mut all = Ground::default();
        for &(low, high) in &scene.windows {
            let one = judge::ground(&truth(low, high, scene.step), &mesh, low, high, 3, &pool);
            all.off = (all.off * all.covered as f64 + one.off * one.covered as f64)
                / (all.covered + one.covered).max(1) as f64;
            all.off_99 = all.off_99.max(one.off_99);
            all.worst_off = all.worst_off.max(one.worst_off);
            all.deepest = all.deepest.max(one.deepest);
            all.places += one.places;
            all.covered += one.covered;
            all.roomy += one.roomy;
            all.roomy_covered += one.roomy_covered;
            all.claims += one.claims;
            all.empty += one.empty;
            all.close += one.close;
            all.too_close += one.too_close;
        }
        let (low, high) = scene.range;
        let ways = judge::ways(
            &truth(low, high, scene.range_step),
            &mesh,
            200,
            64,
            scene.whole,
            &pool,
        );
        println!(
            "{:<18}| {:6.2} {:6.2} | {:5.2} {:5.2} {:5.2} {:7.3} | {:7.3} {:7.3} {:6.3} | {:3}/{:3} {:3}/{:3} {:.4} {:.4} | {}",
            scene.name,
            Ground::share(all.covered, all.places),
            Ground::share(all.roomy_covered, all.roomy),
            Ground::share(all.empty, all.claims),
            Ground::share(all.close, all.claims),
            Ground::share(all.too_close, all.claims),
            all.deepest,
            all.off,
            all.off_99,
            all.worst_off,
            ways.found,
            ways.pairs,
            ways.wrong,
            ways.apart,
            ways.longer,
            ways.longest,
            mesh.polygon_count(),
        );
    }
}

/// The rough maps with columns twice as wide as those of the surface, as the game asks for them.
fn tell_rough(scenes: &[Scene]) {
    let pool = Pool::new(4);
    println!("{:<18}| ways   wrong | ms       a km\u{b2} | KiB", "place");
    for scene in scenes {
        let sources: Vec<&Geometry> = scene.sources.iter().map(|(_, all)| &**all).collect();
        let volumes: Vec<_> = scene.volumes.iter().map(|(_, volume)| volume).collect();
        let (low, high) = scene.range;
        let step = scene.range_step;
        let truth = Truth::new(&sources, &volumes, scene.shape, low, high, step, &pool);
        let mesh = scene.mesh();
        let surveyor = mesh.surveyor(|_| true, Filter::default());
        let side = (high[0] - low[0]).max(high[1] - low[1]);
        let mut best = f64::MAX;
        let mut map = Survey::default();
        for _ in 0..10 {
            let started = Instant::now();
            let cell = 2.0 * scene.settings.cell_size;
            map = surveyor.survey(low, side, cell, &[]).unwrap();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        let ways = judge::parts(&truth, &map, judge::smallest(&mesh), 400, scene.whole);
        println!(
            "{:<18}| {:3}/{:3} {:3}/{:3} | {:7.3} {:7.1} | {:7.1}",
            scene.name,
            ways.found,
            ways.pairs,
            ways.wrong,
            ways.apart,
            best,
            best / f64::from(side * side) * 1.0e6,
            map.bytes() as f64 / 1024.0,
        );
    }
}

fn middle(times: &mut [f64]) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

/// The most memory this program has held, in MiB, since the last call.
fn most_memory() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    let kib = line.and_then(|line| line.trim().trim_end_matches(" kB").parse::<f64>().ok());
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    kib.unwrap_or_default() / 1024.0
}

fn tell_times(scenes: &[Scene]) {
    println!(
        "{:<18}| tiles | one thread: all  a tile | 4 threads | a crate: middle  most | a way 30 m | saved MiB  held MiB  most MiB | same bits",
        "place"
    );
    for scene in scenes {
        let ms = |since: Instant| since.elapsed().as_secs_f64() * 1000.0;
        let build = |pool: Pool| {
            let mut mesh = scene.mesh_in(pool);
            let started = Instant::now();
            let report = mesh.rebuild();
            (ms(started), report.built, mesh)
        };
        // Large places once, small ones often enough to mean something.
        most_memory();
        let (mut one, tiles, mut mesh) = build(Pool::one());
        let peak = most_memory();
        let (mut four, _, other) = build(Pool::new(4));
        for _ in 0..(1500.0 / (one + four)) as usize {
            one = one.min(build(Pool::one()).0);
            four = four.min(build(Pool::new(4)).0);
        }
        let same = mesh.to_bytes() == other.to_bytes();

        let mut rng = Rng::from_seed(11);
        let filter = Filter::default();
        let mut changes = Vec::new();
        let chooser = chooser(scene);
        for _ in 0..60 {
            let Some(at) = chooser.random_point(&mut rng, &filter) else {
                break;
            };
            let mut thing = Geometry::default();
            let base = at.position - Vec3::new(0.5, 0.1, 0.5);
            scenes::put_box(&mut thing, base, base + Vec3::new(1.0, 1.2, 1.0));
            let thing = Arc::new(thing);
            for change in [Some(thing), None] {
                let started = Instant::now();
                match change {
                    Some(thing) => mesh.set_source(1 << 40, thing).unwrap(),
                    None => assert!(mesh.remove_source(1 << 40)),
                }
                mesh.rebuild();
                changes.push(ms(started));
            }
        }
        let most = changes.iter().copied().fold(0.0, f64::max);
        let ways = way_time(&chooser, &mesh, &mut rng);
        println!(
            "{:<18}| {tiles:5} | {one:14.1} {:7.3} | {four:9.1} | {:13.3} {most:6.3} | {ways:7.1} us | {:9.2} {:9.2} {peak:9.1} | {same}",
            scene.name,
            one / tiles.max(1) as f64,
            middle(&mut changes),
            mesh.to_bytes().len() as f64 / 1_048_576.0,
            mesh.bytes() as f64 / 1_048_576.0,
        );
    }
}

/// The surface whose places crates and ways are put at: Recast's, so that every surface gets the
/// same ones and none the harder ones for having more of them.
fn chooser(scene: &Scene) -> NavMesh {
    let mut settings = scene.settings.clone();
    settings.method = Method::Recast;
    let mut chooser = scene.mesh_with(settings, Pool::new(4));
    chooser.rebuild();
    chooser
}

/// Microseconds for a way to somewhere within 30 m.
fn way_time(chooser: &NavMesh, mesh: &NavMesh, rng: &mut Rng) -> f64 {
    let filter = Filter::default();
    let pairs: Vec<_> = (0..1000)
        .filter_map(|_| {
            let from = chooser.random_point(rng, &filter)?;
            let to = chooser.random_reachable_point(from, 30.0, rng, &filter)?;
            Some((from.position, to.position))
        })
        .collect();
    let mut best = f64::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        for &(from, to) in &pairs {
            std::hint::black_box(mesh.find_path(from, to, &filter).unwrap());
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    best * 1.0e6 / pairs.len().max(1) as f64
}
