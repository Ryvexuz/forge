//! The numbers of `platform/navigation`: a 1 km by 1 km terrain with 2,000
//! objects, one tile built again, path queries and 1,000 walking agents.
//!
//! `cargo run --release -p navigation --example nav_bench -- [--dump FILE]`
//! With `--dump` it also writes the input, so that another library can be
//! measured on the same triangles, queries and agents.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use foundation::rng::Rng;
use foundation::vec::Vec3;
use navigation::{
    AgentParams, AgentShape, BuildSettings, Crowd, CrowdSettings, Filter, Geometry, NavMesh,
    NavPoint, Status, TileStore,
};
use threads::Pool;

const THREADS: usize = 4;
const SIZE: f32 = 1000.0;
const QUADS: u32 = 500;

/// Smooth hills: values on a coarse grid, blended.
fn height(knots: &[f32], x: f32, z: f32) -> f32 {
    const STEP: f32 = 62.5;
    const ACROSS: usize = 17;
    let (gx, gz) = (x / STEP, z / STEP);
    let (ix, iz) = ((gx as usize).min(ACROSS - 2), (gz as usize).min(ACROSS - 2));
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (tx, tz) = (smooth(gx - ix as f32), smooth(gz - iz as f32));
    let at = |x: usize, z: usize| knots[z * ACROSS + x];
    let near = at(ix, iz) + (at(ix + 1, iz) - at(ix, iz)) * tx;
    let far = at(ix, iz + 1) + (at(ix + 1, iz + 1) - at(ix, iz + 1)) * tx;
    near + (far - near) * tz
}

fn solid(geometry: &mut Geometry, a: Vec3, b: Vec3) {
    let first = geometry.vertices.len() as u32;
    for i in 0..8 {
        geometry.vertices.push(Vec3::new(
            if i & 1 == 0 { a.x } else { b.x },
            if i & 2 == 0 { a.y } else { b.y },
            if i & 4 == 0 { a.z } else { b.z },
        ));
    }
    for face in [
        [2, 6, 7, 3],
        [0, 1, 5, 4],
        [1, 3, 7, 5],
        [0, 4, 6, 2],
        [4, 5, 7, 6],
        [0, 2, 3, 1],
    ] {
        let [p, q, r, s] = face.map(|i| first + i);
        geometry.triangles.extend([[p, q, r], [p, r, s]]);
    }
}

fn scene() -> (Geometry, Vec<f32>) {
    let mut rng = Rng::from_seed(1);
    let knots: Vec<f32> = (0..17 * 17).map(|_| rng.range_f32(0.0, 24.0)).collect();
    let mut geometry = Geometry::default();
    let spacing = SIZE / QUADS as f32;
    for z in 0..=QUADS {
        for x in 0..=QUADS {
            let (px, pz) = (x as f32 * spacing, z as f32 * spacing);
            geometry
                .vertices
                .push(Vec3::new(px, height(&knots, px, pz), pz));
        }
    }
    let row = QUADS + 1;
    for z in 0..QUADS {
        for x in 0..QUADS {
            let a = z * row + x;
            geometry.triangles.push([a, a + row, a + row + 1]);
            geometry.triangles.push([a, a + row + 1, a + 1]);
        }
    }
    for _ in 0..2000 {
        let (x, z) = (rng.range_f32(5.0, 990.0), rng.range_f32(5.0, 990.0));
        let (w, d, h) = (
            rng.range_f32(0.8, 6.0),
            rng.range_f32(0.8, 6.0),
            rng.range_f32(0.8, 4.0),
        );
        let base = height(&knots, x, z) - 0.5;
        solid(
            &mut geometry,
            Vec3::new(x, base, z),
            Vec3::new(x + w, base + h + 0.5, z + d),
        );
    }
    (geometry, knots)
}

/// Tiles kept in memory, to see what a kept tile takes and how fast it is read.
#[derive(Debug, Default)]
struct Kept(Mutex<HashMap<[u8; 32], Vec<u8>>>);

impl TileStore for Kept {
    fn find(&self, name: &[u8; 32]) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(name).cloned()
    }

    fn keep(&self, name: &[u8; 32], file: Vec<u8>) {
        self.0.lock().unwrap().insert(*name, file);
    }
}

/// The hills of large ground, 512 m a side with a point for each metre, on one thread.
fn large_ground() {
    const SIDE: usize = 512;
    let mut geometry = Geometry::default();
    for z in 0..=SIDE {
        for x in 0..=SIDE {
            let (px, pz) = (x as f32, z as f32);
            let y = 8.0 * ((px - 256.0) / 60.0).sin() * ((pz - 256.0) / 45.0).cos();
            geometry.vertices.push(Vec3::new(px, y, pz));
        }
    }
    let row = SIDE as u32 + 1;
    for z in 0..SIDE as u32 {
        for x in 0..SIDE as u32 {
            let a = z * row + x;
            let [b, c, d] = [a + row, a + row + 1, a + 1];
            geometry.triangles.extend([[a, b, d], [b, c, d]]);
        }
    }
    let geometry = Arc::new(geometry);
    let kept = Arc::new(Kept::default());
    let build = || {
        let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
        mesh.keep_in(kept.clone());
        mesh.set_source(1, geometry.clone()).unwrap();
        let started = Instant::now();
        let report = mesh.rebuild();
        let taken = started.elapsed().as_secs_f64() * 1000.0 / report.built.max(1) as f64;
        (taken, report)
    };
    let (built, report) = build();
    let (read, again) = build();
    assert_eq!(again.found, report.built);
    let bytes: usize = kept.0.lock().unwrap().values().map(Vec::len).sum();
    let km2 = (SIDE * SIDE) as f64 / 1e6;
    println!(
        "large ground: {} tiles; built {built:.2} ms each, read from what was kept {read:.2} ms; {:.1} MiB per km2",
        report.built,
        bytes as f64 / 1_048_576.0 / km2
    );
}

/// Squares of 128 m looked at for long ways, with columns twice as wide as those of the tiles.
fn surveys(mesh: &NavMesh) {
    let surveyor = mesh.surveyor(|_| true, Filter::default());
    let cell = 2.0 * mesh.settings().cell_size;
    let (mut times, mut bytes, mut count) = (Vec::new(), 0, 0);
    for z in 0..7 {
        for x in 0..7 {
            let low = [x as f32 * 128.0, z as f32 * 128.0];
            let started = Instant::now();
            let survey = surveyor.survey(low, 128.0, cell, &[]).unwrap();
            times.push(started.elapsed().as_secs_f64() * 1000.0);
            bytes += survey.bytes();
            count += 1;
        }
    }
    println!(
        "surveys of 128 m, one thread: median {:.1} ms, slowest {:.1} ms, {} bytes each",
        percentile(&mut times, 0.5),
        percentile(&mut times, 1.0),
        bytes / count
    );
}

fn percentile(times: &mut [f64], share: f64) -> f64 {
    times.sort_by(f64::total_cmp);
    times[((times.len() - 1) as f64 * share) as usize]
}

fn load() -> String {
    std::fs::read_to_string("/proc/loadavg").unwrap_or_else(|_| "unknown".into())
}

/// A walkable point within `radius` of (x, z).
fn ground(mesh: &NavMesh, knots: &[f32], x: f32, z: f32) -> Option<NavPoint> {
    let (x, z) = (x.clamp(1.0, SIZE - 1.0), z.clamp(1.0, SIZE - 1.0));
    mesh.nearest(
        Vec3::new(x, height(knots, x, z), z),
        Vec3::new(3.0, 3.0, 3.0),
        &Filter::default(),
    )
}

/// Fifteen seconds of the walkers, timing each step of the crowd.
fn walk(surfaces: &[NavMesh], walkers: &[(Vec3, Vec3)], threads: usize) {
    let mut crowd = Crowd::new(CrowdSettings {
        pool: Pool::new(threads),
        ..CrowdSettings::default()
    });
    for (id, &(from, to)) in walkers.iter().enumerate() {
        crowd.add(id as u64, AgentParams::default(), from).unwrap();
        crowd.move_to(id as u64, to);
    }
    let filter = Filter::default();
    let ids = 0..walkers.len() as u64;
    let dt = 1.0 / 60.0;
    let mut planning = Vec::new();
    let mut times = Vec::new();
    for _ in 0..900 {
        let started = Instant::now();
        crowd.step(surfaces, dt);
        let taken = started.elapsed().as_secs_f64() * 1000.0;
        let waiting = (0..walkers.len() as u64)
            .filter(|&id| crowd.state(id).unwrap().status == Status::Planning)
            .count();
        if waiting > 0 {
            planning.push(taken);
        } else {
            times.push(taken);
        }
        for id in ids.clone() {
            let state = crowd.state(id).unwrap();
            let mut position = state.position + state.wanted * dt;
            if let Some(found) =
                surfaces[0].nearest(position, surfaces[0].default_extent(), &filter)
            {
                position.y = found.position.y;
            }
            crowd.set_state(id, position, state.wanted);
        }
    }
    let count = |wanted| {
        ids.clone()
            .filter(|&id| crowd.state(id).unwrap().status == wanted)
            .count()
    };
    println!(
        "{} agents, {threads} threads: {} steps until all had a path, slowest {:.2} ms; after that median {:.2} ms, 99% {:.2} ms, slowest {:.2} ms",
        walkers.len(),
        planning.len(),
        percentile(&mut planning, 1.0),
        percentile(&mut times, 0.5),
        percentile(&mut times, 0.99),
        percentile(&mut times, 1.0)
    );
    println!(
        "after 15 s: {} arrived, {} moving, {} unreachable, {} off the surface",
        count(Status::Arrived),
        count(Status::Moving),
        count(Status::Unreachable),
        count(Status::OffMesh)
    );
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let dump = arguments
        .iter()
        .position(|a| a == "--dump")
        .and_then(|i| arguments.get(i + 1));
    println!("load at the start: {}", load().trim());
    let (geometry, knots) = scene();
    println!("triangles: {}", geometry.triangles.len());
    let geometry = Arc::new(geometry);
    let settings = BuildSettings {
        pool: Pool::new(THREADS),
        ..BuildSettings::default()
    };

    let started = Instant::now();
    let mut mesh = NavMesh::new(AgentShape::default(), settings).unwrap();
    mesh.set_source(1, geometry.clone()).unwrap();
    let sorted = started.elapsed().as_secs_f64();
    let report = mesh.rebuild();
    let built = started.elapsed().as_secs_f64();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    println!(
        "full build, {THREADS} threads: {built:.2} s ({sorted:.2} s of it sorting triangles into {} tiles), {} polygons",
        mesh.tile_count(),
        mesh.polygon_count()
    );
    let started = Instant::now();
    let bytes = mesh.to_bytes();
    let saved = started.elapsed().as_secs_f64();
    let started = Instant::now();
    NavMesh::from_bytes(&bytes, Pool::one()).unwrap();
    println!(
        "saved: {:.1} MiB in {:.0} ms, loaded in {:.0} ms",
        bytes.len() as f64 / 1_048_576.0,
        saved * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0
    );

    surveys(&mesh);
    large_ground();

    // A crate put down and taken away again, inside one tile each time.
    let mut rng = Rng::from_seed(2);
    let tile = mesh.tile_size();
    let mut crates = Vec::new();
    let mut times = Vec::new();
    for _ in 0..100 {
        let tx = rng.gen_range_usize((SIZE / tile) as usize) as f32;
        let tz = rng.gen_range_usize((SIZE / tile) as usize) as f32;
        let (x, z) = ((tx + 0.4) * tile, (tz + 0.4) * tile);
        let base = height(&knots, x, z) - 0.5;
        let mut one = Geometry::default();
        solid(
            &mut one,
            Vec3::new(x, base, z),
            Vec3::new(x + 1.0, base + 2.0, z + 1.0),
        );
        crates.push((x, z));
        mesh.set_source(2, Arc::new(one)).unwrap();
        let started = Instant::now();
        let report = mesh.rebuild();
        times.push(started.elapsed().as_secs_f64() * 1000.0 / report.built.max(1) as f64);
        mesh.remove_source(2);
        mesh.rebuild();
    }
    println!(
        "one tile built again: median {:.2} ms, 95% {:.2} ms, slowest {:.2} ms",
        percentile(&mut times, 0.5),
        percentile(&mut times, 0.95),
        percentile(&mut times, 1.0)
    );

    let filter = Filter::default();
    let mut queries: Vec<Vec<(Vec3, Vec3)>> = Vec::new();
    for (name, reach, count) in [("within 30 m", 30.0, 4000), ("within 300 m", 300.0, 400)] {
        let mut pairs = Vec::new();
        while pairs.len() < count {
            let (x, z) = (rng.range_f32(0.0, SIZE), rng.range_f32(0.0, SIZE));
            let (dx, dz) = (rng.range_f32(-reach, reach), rng.range_f32(-reach, reach));
            if let (Some(a), Some(b)) = (
                ground(&mesh, &knots, x, z),
                ground(&mesh, &knots, x + dx, z + dz),
            ) {
                pairs.push((a.position, b.position));
            }
        }
        let started = Instant::now();
        let mut complete = 0;
        let mut length = 0.0f64;
        for &(a, b) in &pairs {
            let path = mesh.find_path(a, b, &filter).unwrap();
            if path.complete {
                complete += 1;
                length += f64::from(path.length());
            }
        }
        let seconds = started.elapsed().as_secs_f64();
        println!(
            "paths {name}, one thread: {:.0} a second, {complete} of {count} complete, {:.1} m on average",
            count as f64 / seconds,
            length / complete.max(1) as f64
        );
        queries.push(pairs);
    }

    // 1,000 agents in a 200 m square, each going somewhere within 60 m.
    let mut walkers = Vec::new();
    while walkers.len() < 1000 {
        let (x, z) = (rng.range_f32(400.0, 600.0), rng.range_f32(400.0, 600.0));
        let (dx, dz) = (rng.range_f32(-60.0, 60.0), rng.range_f32(-60.0, 60.0));
        if let (Some(a), Some(b)) = (
            ground(&mesh, &knots, x, z),
            ground(&mesh, &knots, x + dx, z + dz),
        ) {
            walkers.push((a.position, b.position));
        }
    }
    let surfaces = [mesh];
    for threads in [1, THREADS] {
        walk(&surfaces, &walkers, threads);
    }
    println!("load at the end: {}", load().trim());

    if let Some(file) = dump {
        write_input(file, &geometry, &queries, &walkers).unwrap();
    }
}

fn write_input(
    file: &str,
    geometry: &Geometry,
    queries: &[Vec<(Vec3, Vec3)>],
    walkers: &[(Vec3, Vec3)],
) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(file)?);
    out.write_all(&(geometry.vertices.len() as u32).to_le_bytes())?;
    for v in &geometry.vertices {
        for c in v.to_array() {
            out.write_all(&c.to_le_bytes())?;
        }
    }
    out.write_all(&(geometry.triangles.len() as u32).to_le_bytes())?;
    for i in geometry.triangles.iter().flatten() {
        out.write_all(&i.to_le_bytes())?;
    }
    for pairs in queries.iter().map(Vec::as_slice).chain([walkers]) {
        out.write_all(&(pairs.len() as u32).to_le_bytes())?;
        for (a, b) in pairs {
            for c in a.to_array().into_iter().chain(b.to_array()) {
                out.write_all(&c.to_le_bytes())?;
            }
        }
    }
    out.flush()
}
