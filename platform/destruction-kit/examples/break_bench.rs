//! Times cutting, breaking and stepping, on each number of threads given:
//! `cargo run --release -p destruction-kit --example break_bench -- 1 4`

#[path = "../tests/common/mod.rs"]
mod common;

use common::{sphere, v};
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Material, Mesh, Pattern, Settings,
};
use foundation::quat::Quat;
use game_physics::{BodySpec, BodyType, Config, ContactEvent, Layer, LayerMatrix, Shape, World};
use std::sync::Arc;
use std::time::Instant;
use threads::Pool;

const DT: f32 = 1.0 / 60.0;

fn cut(mesh: &Mesh, pieces: usize, threads: usize) -> Fractured {
    let settings = Settings {
        levels: vec![Pattern::Voronoi { pieces, seed: 1 }],
        pool: Pool::new(threads),
        ..Settings::default()
    };
    Fractured::new(mesh, &settings).unwrap()
}

fn ms(from: Instant) -> f64 {
    from.elapsed().as_secs_f64() * 1e3
}

fn world(threads: usize, piled: bool) -> World {
    let mut layers = LayerMatrix::default();
    layers.set(Layer(1), Layer(1), piled);
    let mut world = World::new(Config {
        layers,
        pool: Pool::new(threads),
        ..Config::default()
    })
    .unwrap();
    let ground = BodySpec::new(
        Shape::Box(v(200.0, 1.0, 200.0)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    world.add(1, &ground).unwrap();
    world
}

fn keep_everything(breaking: &mut Destruction) {
    breaking.limits.max_loose = usize::MAX;
    breaking.limits.lifetime = f32::INFINITY;
    breaking.limits.distance = f32::INFINITY;
    breaking.limits.small_lifetime = f32::INFINITY;
}

/// Walls side by side, all blown apart at once. Rubble either collides with
/// itself or only with the ground, and is all kept or held to the default
/// limits.
fn rubble(wall: &Arc<Breakable>, walls: u32, threads: usize, piled: bool, keep: bool) {
    let mut world = world(threads, piled);
    let mut breaking = Destruction::new(1000);
    if keep {
        keep_everything(&mut breaking);
    }
    if !piled {
        breaking.limits.debris_share = 1.0;
        breaking.limits.debris_layer = Some(Layer(1));
    }
    for i in 0..walls {
        let (x, z) = ((i % 5) as f32 * 5.0 - 10.0, (i / 5) as f32 * 3.0);
        let at = v(x, 1.0, z);
        breaking
            .add(&mut world, i.into(), wall.clone(), at, Quat::IDENTITY)
            .unwrap();
    }
    world.step(DT).unwrap();
    breaking.update(&mut world, DT).unwrap();
    for i in 0..walls {
        let (x, z) = ((i % 5) as f32 * 5.0 - 10.0, (i / 5) as f32 * 3.0);
        breaking.blast(v(x, 1.0, z), 4.0, 1.0e9, 3.0);
    }
    let start = Instant::now();
    breaking.update(&mut world, DT).unwrap();
    let split = ms(start);
    let bodies = breaking.clusters(&world).count();

    let (mut step, mut update) = (Vec::new(), Vec::new());
    let mut touching = 0_i64;
    let mut asleep = Vec::new();
    for n in 1..=600 {
        let start = Instant::now();
        world.step(DT).unwrap();
        step.push(ms(start));
        for event in world.events() {
            match event {
                ContactEvent::Begin { .. } => touching += 1,
                ContactEvent::End { .. } => touching -= 1,
            }
        }
        let start = Instant::now();
        breaking.update(&mut world, DT).unwrap();
        update.push(ms(start));
        if n % 300 == 0 {
            let sleeping = breaking
                .clusters(&world)
                .filter(|c| world.body(c.body).unwrap().sleeping)
                .count();
            asleep.push((sleeping, breaking.clusters(&world).count()));
        }
    }
    let report = |name: &str, times: &[f64]| {
        let mut sorted = times.to_vec();
        sorted.sort_by(f64::total_cmp);
        let mean = times.iter().sum::<f64>() / times.len() as f64;
        println!(
            "  {name}: mean {mean:.2} ms, median {:.2}, 95th {:.2}, worst {:.2}",
            sorted[sorted.len() / 2],
            sorted[sorted.len() * 95 / 100],
            sorted[sorted.len() - 1]
        );
    };
    let kind = if piled { "a pile" } else { "not piling" };
    let limits = if keep { "all kept" } else { "default limits" };
    println!(
        "{bodies} loose bodies, {kind}, {limits}: split in {split:.1} ms; {touching} pairs \
         touching at the end"
    );
    for (half, (sleeping, left)) in asleep.iter().enumerate() {
        println!("  {} s: {sleeping} of {left} asleep", 5 * (half + 1));
        let of = half * 300..half * 300 + 300;
        report("step", &step[of.clone()]);
        report("update", &update[of]);
    }
    if keep && piled && walls > 1 {
        // A small blast into the pile once it lies still.
        breaking.blast(v(0.0, 0.3, 0.0), 1.5, 1.0e6, 4.0);
        let mut after = Vec::new();
        for _ in 0..300 {
            let start = Instant::now();
            world.step(DT).unwrap();
            after.push(ms(start));
            breaking.update(&mut world, DT).unwrap();
        }
        let sleeping = breaking
            .clusters(&world)
            .filter(|c| world.body(c.body).unwrap().sleeping)
            .count();
        println!("  5 s after a small blast into it: {sleeping} asleep");
        report("step", &after);
    }
}

/// Updates until the load check is through: how many, the longest, all of
/// them together and the bonds broken.
fn settle(world: &mut World, breaking: &mut Destruction) -> (usize, f64, f64, usize) {
    let (mut updates, mut worst, mut total, mut broken) = (0, 0.0_f64, 0.0, 0);
    loop {
        world.step(DT).unwrap();
        let start = Instant::now();
        breaking.update(world, DT).unwrap();
        let took = ms(start);
        updates += 1;
        worst = worst.max(took);
        total += took;
        broken += breaking.breaks().len();
        if breaking.checking() == 0 {
            return (updates, worst, total, broken);
        }
    }
}

/// One wall standing on its foot: what it costs to check and to chip.
fn standing(shape: Fractured, threads: usize) {
    let count = shape.leaves().count();
    let material = Material {
        tension: 2.0e6,
        shear: 3.0e6,
        ..Material::default()
    };
    let wall = Arc::new(Breakable::new(shape, material, &Anchor::Below(-0.99)));
    let mut world = world(threads, true);
    let mut breaking = Destruction::new(1000);
    breaking
        .add(&mut world, 0, wall, v(0.0, 1.0, 0.0), Quat::IDENTITY)
        .unwrap();
    let (updates, worst, total, _) = settle(&mut world, &mut breaking);
    println!(
        "standing wall of {count}: load check in {updates} updates, worst {worst:.2} ms, \
         {total:.1} ms in all"
    );
    breaking.damage(v(0.0, 1.0, 0.2), 2000.0, Some(0.6));
    let (updates, worst, total, broken) = settle(&mut world, &mut breaking);
    println!(
        "  a chip of {broken} bonds and the check after it: {updates} updates, worst {worst:.2} ms, \
         {total:.1} ms in all"
    );
}

fn main() {
    let mut counts: Vec<usize> = std::env::args()
        .skip(1)
        .filter_map(|n| n.parse().ok())
        .collect();
    if counts.is_empty() {
        counts = vec![1, 4];
    }
    for threads in counts {
        measure(threads);
    }
}

fn measure(threads: usize) {
    println!("{threads} threads");

    let ball = sphere(1.0, 51, 100);
    for pieces in [100, 1000] {
        let start = Instant::now();
        let shape = cut(&ball, pieces, threads);
        println!(
            "cut {} triangles into {} pieces: {:.0} ms",
            ball.triangles.len(),
            shape.leaves().count(),
            ms(start)
        );
    }

    let wall = Mesh::cuboid(v(4.0, 2.0, 0.4));
    for pieces in [100, 1000] {
        standing(cut(&wall, pieces, threads), threads);
        let loose = Arc::new(Breakable::new(
            cut(&wall, pieces, threads),
            Material::default(),
            &Anchor::None,
        ));
        rubble(&loose, 1, threads, true, true);
    }
    let loose = Arc::new(Breakable::new(
        cut(&wall, 1000, threads),
        Material::default(),
        &Anchor::None,
    ));
    rubble(&loose, 10, threads, true, true);
    rubble(&loose, 10, threads, true, false);
    rubble(&loose, 10, threads, false, true);
    standing(cut(&wall, 10_000, threads), threads);
}
