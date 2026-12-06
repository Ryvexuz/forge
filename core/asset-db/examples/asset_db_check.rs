use std::collections::BTreeMap;

use asset_db::{AssetDb, AssetKind, migrate_manifest_v1_to_v2};

fn main() {
    let mut db = AssetDb::new();
    let engine = db.subscribe("game-engine", None);
    let dcc = db.subscribe("dcc", None);

    let tex_id = db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![10, 20, 30, 255],
        BTreeMap::new(),
    );
    let _ = (db.drain_events(engine), db.drain_events(dcc));

    // Live edit in Image Studio propagates to Engine and DCC.
    db.upsert(
        "textures/hero_albedo.png",
        AssetKind::Texture,
        vec![200, 120, 40, 255],
        BTreeMap::new(),
    );
    let eng_ev = db.drain_events(engine);
    let dcc_ev = db.drain_events(dcc);
    let migrated = migrate_manifest_v1_to_v2("schema=v1\ntextures/hero_albedo.png|Texture|2\n")
        .expect("v2 migration");
    println!(
        "asset_db_check: ok asset={} eng_ver={} dcc_ver={} migrated_lines={}",
        tex_id.0,
        eng_ev[0].version,
        dcc_ev[0].version,
        migrated.lines().count()
    );
}
