//! Benchmark for `live-link` `LevelDocument` serialization (`to_text`) and parsing (`from_text`)
//! on a realistic 2,000-entity level with a 129x129 terrain heightfield.

use std::hint::black_box;
use std::time::Instant;

use live_link::level::TerrainHeightfield;
use live_link::level_document::{
    Asset, AssetKind, Body, Collider, Components, Entity, LevelDocument, Model, Shape, Terrain,
    Value,
};

fn bench_fn<F: FnMut() -> usize>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0usize;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk = chk.wrapping_add(black_box(f()));
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let min = times_us[0];
    let med = times_us[iters / 2];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk}");
}

fn main() {
    let mut doc = LevelDocument::new("bench_level");
    doc.assets.insert(
        "crate_mesh".into(),
        Asset {
            kind: AssetKind::Model,
            path: "assets/crate.glb".into(),
            sha256: "a".repeat(64),
            bytes: 4096,
        },
    );

    let side = 129usize;
    let heights: Vec<f32> = (0..side * side)
        .map(|i| (((i % side) as f32) * 0.1).sin() * (((i / side) as f32) * 0.1).cos() * 4.5)
        .collect();
    let mut terrain = Terrain::flat(256.0);
    terrain.heightfield = Some(TerrainHeightfield {
        ncols: side,
        nrows: side,
        heights,
    });
    doc.terrain = Some(terrain);

    for id in 1..=2_000u64 {
        let mut comp = Components::default();
        comp.model = Some(Model::new("crate_mesh"));
        comp.collider = Some(Collider {
            shape: Shape::Box([1.0, 1.0, 1.0]),
            body: Body::Static,
            friction: 0.6,
            bounce: 0.1,
            offset: [0.0, 0.5, 0.0],
        });
        comp.properties
            .insert("weight".into(), Value::Number((id as f64) * 0.5));
        comp.properties
            .insert("label".into(), Value::Text(format!("Prop #{id}")));
        let ent = Entity::new(format!("prop_{id}"), comp).at([
            (id % 50) as f32 * 2.5,
            1.0,
            (id / 50) as f32 * 2.5,
        ]);
        doc.entities.insert(id, ent);
    }

    bench_fn("level_doc_to_text_2k_hf129", 9, || {
        doc.to_text().unwrap().len()
    });
    let text = doc.to_text().unwrap();
    println!("serialized level_doc bytes={}", text.len());
    bench_fn("level_doc_from_text_2k_hf129", 9, || {
        let parsed = LevelDocument::from_text(&text).unwrap();
        parsed.entities.len()
    });
}
