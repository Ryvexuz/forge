//! IW6-E: Image/Texture <-> Lookdev PBR baker and ORM channel-packer bridge.

#[path = "../src/pbr_texture_bridge.rs"]
mod pbr_texture_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::{JsonValue, parse_json};
use pbr_texture_bridge::{
    MANIFEST_FILE_NAME, MANIFEST_SCHEMA, MAX_MATERIAL_NAME_LEN, MAX_NORMAL_STRENGTH, MAX_PANELS,
    MAX_STACK_LAYERS, MAX_TEXTURE_DIM, MAX_WEAR_GAIN, MIN_TEXTURE_DIM, PbrMapKind,
    PbrTextureBridgeError, PbrTextureBridgeReport, PbrTextureBridgeSpec, WearSpec,
    material_uri_prefix, run_pbr_texture_bridge, validate_material_name, validate_spec,
};
use texture_author::{decode_rgba8_png, linear_to_srgb_u8};

/// Fresh, empty per-test scratch directory under the system temp dir.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge_pbr_texture_bridge_{}_{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

fn run(spec: &PbrTextureBridgeSpec, tag: &str) -> (PathBuf, AssetDb, PbrTextureBridgeReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_pbr_texture_bridge(spec, &dir, &mut db).expect("bridge run");
    (dir, db, report)
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).expect("read dir") {
            let p = e.expect("dir entry").path();
            if p.is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

fn decode(report: &PbrTextureBridgeReport, kind: PbrMapKind) -> Vec<[u8; 4]> {
    let art = report.map(kind).expect("map present");
    let bytes = fs::read(&art.path).expect("read png");
    let (w, h, px) = decode_rgba8_png(&bytes).expect("decode png");
    assert_eq!((w, h), (report.width, report.height));
    px
}

/// Center pixel of the top-left panel: on the plateau, away from grooves and bevels.
fn plateau_index(spec: &PbrTextureBridgeSpec) -> usize {
    let px = spec.width / spec.panels as usize / 2;
    let py = spec.height / spec.panels as usize / 2;
    py * spec.width + px
}

#[test]
fn happy_path_writes_registers_and_reports_all_maps() {
    let spec = PbrTextureBridgeSpec::default();
    let (dir, db, report) = run(&spec, "happy");

    assert_eq!(report.material_name, spec.material_name);
    assert_eq!((report.width, report.height), (64, 64));
    assert_eq!(report.material_dir, dir.join(&spec.material_name));
    assert_eq!(report.layer_names, ["base", "grime", "smart_wear"]);
    assert!(report.layer_names.len() <= MAX_STACK_LAYERS);

    let kinds: Vec<PbrMapKind> = report.maps.iter().map(|m| m.kind).collect();
    assert_eq!(kinds, PbrMapKind::ALL);

    let prefix = material_uri_prefix(&spec.material_name);
    assert_eq!(prefix, "texture://lookdev_pbr/painted_steel");
    assert_eq!(
        report.manifest_uri,
        format!("{prefix}/{MANIFEST_FILE_NAME}")
    );
    assert_eq!(
        report.manifest_path,
        report.material_dir.join(MANIFEST_FILE_NAME)
    );

    // Exactly the four outputs, no stray temp files.
    let files: BTreeSet<String> = fs::read_dir(&report.material_dir)
        .expect("material dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    let expected: BTreeSet<String> = ["albedo.png", "normal.png", "orm.png", MANIFEST_FILE_NAME]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(files, expected);

    assert_eq!(db.asset_count(), 4);
    for art in &report.maps {
        assert_eq!(art.file_name, art.kind.file_name());
        assert_eq!(art.path, report.material_dir.join(art.kind.file_name()));
        assert_eq!(art.uri, format!("{prefix}/{}", art.kind.file_name()));
        assert_eq!((art.width, art.height), (64, 64));
        let on_disk = fs::read(&art.path).expect("read png");
        assert_eq!(on_disk, art.png);
        assert_eq!(sha256_hex(&on_disk), art.png_sha256);
        assert_eq!(&on_disk[..8], b"\x89PNG\r\n\x1a\n");

        let rec = db.get(art.asset_id).expect("texture registered");
        assert_eq!(rec.uri, art.uri);
        assert_eq!(rec.kind, AssetKind::Texture);
        assert_eq!(rec.version, 1);
        assert_eq!(rec.payload.as_slice(), on_disk.as_slice());
        let meta = &rec.metadata;
        assert_eq!(meta["sha256"], art.png_sha256);
        assert_eq!(meta["format"], "png");
        assert_eq!(meta["map"], art.kind.as_str());
        assert_eq!(meta["channels"], art.kind.channel_layout());
        assert_eq!(meta["width"], "64");
        assert_eq!(meta["height"], "64");
        assert_eq!(meta["material_name"], spec.material_name);
        assert_eq!(meta["mip_levels"], art.mip.level_count.to_string());
        assert_eq!(meta["mip_chain_sha256"], art.mip.chain_sha256);
        let cs = if art.kind == PbrMapKind::Albedo {
            "srgb"
        } else {
            "linear"
        };
        assert_eq!(meta["color_space"], cs);
        assert_eq!(art.kind.is_srgb(), art.kind == PbrMapKind::Albedo);
        assert_eq!(db.dependents(art.asset_id), vec![report.manifest_asset_id]);
    }

    let manifest = db
        .get(report.manifest_asset_id)
        .expect("manifest registered");
    assert_eq!(manifest.kind, AssetKind::Material);
    assert_eq!(manifest.uri, report.manifest_uri);
    assert_eq!(manifest.payload.as_slice(), report.manifest_json.as_bytes());
    assert_eq!(manifest.metadata["sha256"], report.manifest_sha256);
    assert_eq!(manifest.metadata["schema"], MANIFEST_SCHEMA);
    assert_eq!(manifest.metadata["format"], "json");
    let deps: BTreeSet<_> = db
        .dependencies(report.manifest_asset_id)
        .into_iter()
        .collect();
    let tex_ids: BTreeSet<_> = report.maps.iter().map(|m| m.asset_id).collect();
    assert_eq!(deps, tex_ids);
    assert_eq!(
        fs::read_to_string(&report.manifest_path).expect("manifest file"),
        report.manifest_json
    );
    assert_eq!(
        sha256_hex(report.manifest_json.as_bytes()),
        report.manifest_sha256
    );

    // Authored wear and grime actually show up in the flattened maps.
    let s = report.stats;
    assert!(s.wear_coverage > 0.0 && s.wear_coverage < 1.0, "{s:?}");
    assert!(s.max_metallic > 0.0, "edge wear should add metal: {s:?}");
    assert!(s.max_roughness > s.min_roughness, "{s:?}");
    assert!(s.min_occlusion < 0.5 && s.mean_occlusion > 0.5, "{s:?}");
    assert!(
        s.mean_albedo.iter().all(|c| (0.0..=1.0).contains(c)),
        "{s:?}"
    );
    assert!(s.mean_metallic > 0.0 && s.mean_metallic < 1.0, "{s:?}");
    assert!((0.0..=1.0).contains(&s.mean_roughness), "{s:?}");
    cleanup(&dir);
}

#[test]
fn png_round_trip_and_orm_channel_values() {
    let spec = PbrTextureBridgeSpec::default();
    let (dir, _db, report) = run(&spec, "roundtrip");

    for kind in PbrMapKind::ALL {
        let px = decode(&report, kind);
        assert_eq!(px.len(), 64 * 64);
        let art = report.map(kind).expect("map");
        assert_eq!(sha256_hex(px.as_flattened()), art.pixel_sha256, "{kind:?}");
    }

    let plateau = plateau_index(&spec);
    let orm = decode(&report, PbrMapKind::Orm);
    let albedo = decode(&report, PbrMapKind::Albedo);
    let normal = decode(&report, PbrMapKind::Normal);

    // Panel plateau: fully unoccluded, base roughness/metallic, flat normal, base color.
    let base_rough = (spec.base_roughness * 255.0).round() as u8;
    assert_eq!(orm[plateau], [255, base_rough, 0, 255]);
    assert_eq!(normal[plateau], [128, 128, 255, 255]);
    let [r, g, b] = spec.base_albedo;
    assert_eq!(
        albedo[plateau],
        [
            linear_to_srgb_u8(r),
            linear_to_srgb_u8(g),
            linear_to_srgb_u8(b),
            255
        ]
    );

    // Groove corner (0,0): occluded, rough cavity, no metal.
    let groove = orm[0];
    assert!(groove[0] < 128, "groove occlusion {groove:?}");
    assert!(groove[1] > base_rough, "groove roughness {groove:?}");
    assert_eq!(groove[2], 0);

    // Every ORM texel is opaque; some bevel texels gained metal through edge wear.
    assert!(orm.iter().all(|p| p[3] == 255));
    assert!(orm.iter().any(|p| p[2] > 0));
    assert!(albedo.iter().all(|p| p[3] == 255));
    assert!(normal.iter().all(|p| p[3] == 255 && p[2] >= 128));
    // Bevels tilt the normal off +Z in both directions.
    assert!(normal.iter().any(|p| p[0] > 140) && normal.iter().any(|p| p[0] < 116));
    assert!(normal.iter().any(|p| p[1] > 140) && normal.iter().any(|p| p[1] < 116));

    // Albedo grooves are darker than the plateau (grime + cavity wear).
    let lum = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    assert!(lum(albedo[0]) < lum(albedo[plateau]));
    cleanup(&dir);
}

#[test]
fn orm_respects_ao_strength_and_metallic_base() {
    let spec = PbrTextureBridgeSpec {
        material_name: "bare_metal".to_owned(),
        ao_strength: 0.0,
        base_metallic: 1.0,
        base_roughness: 0.2,
        grime_opacity: 0.0,
        ..PbrTextureBridgeSpec::default()
    };
    let (dir, _db, report) = run(&spec, "ao_strength");
    let orm = decode(&report, PbrMapKind::Orm);
    assert!(
        orm.iter().all(|p| p[0] == 255),
        "ao_strength 0 disables occlusion"
    );
    let plateau = plateau_index(&spec);
    assert_eq!(orm[plateau], [255, 51, 255, 255]);
    assert!((report.stats.mean_occlusion - 1.0).abs() < 1e-12);
    assert!((report.stats.min_occlusion - 1.0).abs() < 1e-12);
    // A hidden grime layer is still recorded, but disabled.
    let doc = parse_json(&report.manifest_json).expect("manifest json");
    let layers = doc
        .get("layers")
        .and_then(JsonValue::as_array)
        .expect("layers");
    assert_eq!(
        layers[1].get("name").and_then(JsonValue::as_str),
        Some("grime")
    );
    assert_eq!(layers[1].get("visible"), Some(&JsonValue::Bool(false)));
    cleanup(&dir);
}

#[test]
fn mip_chains_are_complete_and_validated() {
    let spec = PbrTextureBridgeSpec {
        material_name: "wide_panel".to_owned(),
        width: 128,
        height: 32,
        panels: 4,
        ..PbrTextureBridgeSpec::default()
    };
    let (dir, _db, report) = run(&spec, "mips");
    let expected_dims = vec![
        (128, 32),
        (64, 16),
        (32, 8),
        (16, 4),
        (8, 2),
        (4, 1),
        (2, 1),
        (1, 1),
    ];
    let expected_bytes: usize = expected_dims.iter().map(|(w, h)| w * h * 4).sum();
    for art in &report.maps {
        assert_eq!(art.mip.level_count, 8, "{:?}", art.kind);
        assert_eq!(art.mip.level_dims, expected_dims);
        assert_eq!(art.mip.total_bytes, expected_bytes);
        assert_eq!(art.mip.chain_sha256.len(), 64);
        assert_eq!(art.mip.tail_rgba[3], 255);
    }
    let orm_tail = report.map(PbrMapKind::Orm).expect("orm").mip.tail_rgba;
    // The 1x1 ORM tail averages occlusion below the plateau and stays opaque.
    assert!(orm_tail[0] < 255 && orm_tail[0] > 0, "{orm_tail:?}");
    let normal_tail = report
        .map(PbrMapKind::Normal)
        .expect("normal")
        .mip
        .tail_rgba;
    // Tileable bevels cancel out: the mean normal points straight up.
    assert!(
        (i32::from(normal_tail[0]) - 128).abs() <= 2,
        "{normal_tail:?}"
    );
    assert!(
        (i32::from(normal_tail[1]) - 128).abs() <= 2,
        "{normal_tail:?}"
    );
    cleanup(&dir);
}

#[test]
fn manifest_is_canonical_and_matches_report() {
    let spec = PbrTextureBridgeSpec::default();
    let (dir, _db, report) = run(&spec, "manifest");
    let doc = parse_json(&report.manifest_json).expect("manifest json");
    let s = |v: &JsonValue, k: &str| v.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    assert_eq!(s(&doc, "schema").as_deref(), Some(MANIFEST_SCHEMA));
    assert_eq!(s(&doc, "material_name").as_deref(), Some("painted_steel"));
    assert_eq!(doc.get("width").and_then(JsonValue::as_u32), Some(64));
    assert_eq!(doc.get("height").and_then(JsonValue::as_u32), Some(64));

    let maps = doc.get("maps").expect("maps");
    for art in &report.maps {
        let m = maps.get(art.kind.as_str()).expect("map entry");
        assert_eq!(s(m, "file").as_deref(), Some(art.file_name.as_str()));
        assert_eq!(s(m, "uri").as_deref(), Some(art.uri.as_str()));
        assert_eq!(s(m, "png_sha256").as_deref(), Some(art.png_sha256.as_str()));
        assert_eq!(
            s(m, "pixel_sha256").as_deref(),
            Some(art.pixel_sha256.as_str())
        );
        assert_eq!(s(m, "channels").as_deref(), Some(art.kind.channel_layout()));
        assert_eq!(
            m.get("png_bytes").and_then(JsonValue::as_i64),
            i64::try_from(art.png.len()).ok()
        );
        let mips = m.get("mips").expect("mips");
        assert_eq!(
            mips.get("levels").and_then(JsonValue::as_i64),
            i64::try_from(art.mip.level_count).ok()
        );
        assert_eq!(
            s(mips, "chain_sha256").as_deref(),
            Some(art.mip.chain_sha256.as_str())
        );
    }

    let look = doc.get("lookdev_material").expect("lookdev_material");
    let orm_uri = report.map(PbrMapKind::Orm).expect("orm").uri.clone();
    assert_eq!(s(look, "model").as_deref(), Some("metallic_roughness"));
    assert_eq!(s(look, "occlusion_texture"), Some(orm_uri.clone()));
    assert_eq!(s(look, "metallic_roughness_texture"), Some(orm_uri));
    assert_eq!(s(look, "occlusion_channel").as_deref(), Some("r"));
    assert_eq!(s(look, "roughness_channel").as_deref(), Some("g"));
    assert_eq!(s(look, "metallic_channel").as_deref(), Some("b"));
    assert_eq!(
        s(look, "base_color_texture"),
        Some(report.map(PbrMapKind::Albedo).expect("albedo").uri.clone())
    );
    assert_eq!(
        s(look, "normal_texture"),
        Some(report.map(PbrMapKind::Normal).expect("normal").uri.clone())
    );

    let layers = doc
        .get("layers")
        .and_then(JsonValue::as_array)
        .expect("layers");
    let names: Vec<_> = layers.iter().filter_map(|l| s(l, "name")).collect();
    assert_eq!(names, report.layer_names);
    let blends: Vec<_> = layers.iter().filter_map(|l| s(l, "blend")).collect();
    assert_eq!(blends, ["normal", "multiply", "normal"]);

    let wear = doc
        .get("authoring")
        .and_then(|a| a.get("wear"))
        .expect("wear params");
    assert_eq!(
        wear.get("edge_curvature_gain").and_then(JsonValue::as_f64),
        Some(f64::from(spec.wear.edge_curvature_gain))
    );
    let stats = doc.get("stats").expect("stats");
    let cov = stats
        .get("wear_coverage")
        .and_then(JsonValue::as_f64)
        .expect("coverage");
    assert!((cov - report.stats.wear_coverage).abs() < 1e-6);

    // Canonical: object keys are sorted at the top level.
    let keys: Vec<&str> = doc
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted);
    let first_key = report
        .manifest_json
        .find("\"authoring\"")
        .expect("authoring");
    let last_key = report.manifest_json.find("\"width\"").expect("width");
    assert!(first_key < last_key);
    cleanup(&dir);
}

#[test]
fn identical_specs_are_byte_identical() {
    let spec = PbrTextureBridgeSpec::default();
    let (dir_a, _db_a, a) = run(&spec, "det_a");
    let (dir_b, _db_b, b) = run(&spec, "det_b");
    assert_eq!(a.manifest_json, b.manifest_json);
    assert_eq!(a.manifest_sha256, b.manifest_sha256);
    assert_eq!(a.stats, b.stats);
    for (ma, mb) in a.maps.iter().zip(&b.maps) {
        assert_eq!(ma.png, mb.png);
        assert_eq!(ma.png_sha256, mb.png_sha256);
        assert_eq!(ma.pixel_sha256, mb.pixel_sha256);
        assert_eq!(ma.mip, mb.mip);
        assert_eq!(ma.uri, mb.uri);
        assert_eq!(
            fs::read(&ma.path).expect("a"),
            fs::read(&mb.path).expect("b")
        );
    }
    // The manifest does not embed the output directory.
    assert!(!a.manifest_json.contains("det_a"));
    cleanup(&dir_a);
    cleanup(&dir_b);
}

#[test]
fn rerun_is_idempotent_and_changes_bump_versions() {
    let dir = scratch("rerun");
    let mut db = AssetDb::new();
    let spec = PbrTextureBridgeSpec::default();
    let first = run_pbr_texture_bridge(&spec, &dir, &mut db).expect("first");
    let again = run_pbr_texture_bridge(&spec, &dir, &mut db).expect("again");
    assert_eq!(db.asset_count(), 4);
    assert_eq!(first.manifest_asset_id, again.manifest_asset_id);
    for (a, b) in first.maps.iter().zip(&again.maps) {
        assert_eq!(a.asset_id, b.asset_id);
        assert_eq!(db.get(b.asset_id).expect("rec").version, 1);
    }
    assert_eq!(db.get(again.manifest_asset_id).expect("rec").version, 1);

    let rougher = PbrTextureBridgeSpec {
        base_roughness: 0.9,
        ..spec.clone()
    };
    let changed = run_pbr_texture_bridge(&rougher, &dir, &mut db).expect("changed");
    assert_eq!(db.asset_count(), 4);
    assert_ne!(changed.manifest_sha256, first.manifest_sha256);
    let ver = |kind| {
        let art = changed.map(kind).expect("map");
        db.get(art.asset_id).expect("rec").version
    };
    // Roughness only lives in ORM; albedo and normal bytes are unchanged.
    assert_eq!(ver(PbrMapKind::Albedo), 1);
    assert_eq!(ver(PbrMapKind::Normal), 1);
    assert_eq!(ver(PbrMapKind::Orm), 2);
    assert_eq!(db.get(changed.manifest_asset_id).expect("rec").version, 2);
    assert_ne!(
        changed.map(PbrMapKind::Orm).expect("orm").png_sha256,
        first.map(PbrMapKind::Orm).expect("orm").png_sha256
    );
    assert_eq!(db.dependencies(changed.manifest_asset_id).len(), 3);

    // A second material lands side by side.
    let other = PbrTextureBridgeSpec {
        material_name: "rusty-iron.v2".to_owned(),
        ..spec
    };
    let second = run_pbr_texture_bridge(&other, &dir, &mut db).expect("second material");
    assert_eq!(db.asset_count(), 8);
    assert!(second.material_dir.ends_with("rusty-iron.v2"));
    assert!(second.manifest_path.is_file());
    cleanup(&dir);
}

#[test]
fn non_square_and_bounds_dimensions_are_accepted() {
    for (w, h, panels, name) in [
        (MIN_TEXTURE_DIM, MIN_TEXTURE_DIM, 1, "tiny"),
        (256, 16, 2, "strip"),
        (8, 64, 2, "tall"),
    ] {
        let spec = PbrTextureBridgeSpec {
            material_name: name.to_owned(),
            width: w,
            height: h,
            panels,
            ..PbrTextureBridgeSpec::default()
        };
        validate_spec(&spec).expect("valid");
        let (dir, db, report) = run(&spec, name);
        assert_eq!((report.width, report.height), (w, h));
        assert_eq!(db.asset_count(), 4);
        for kind in PbrMapKind::ALL {
            assert_eq!(decode(&report, kind).len(), w * h);
        }
        cleanup(&dir);
    }
}

fn expect_rejected(spec: &PbrTextureBridgeSpec, tag: &str) -> PbrTextureBridgeError {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(spec, &dir, &mut db).expect_err("must be rejected");
    assert_eq!(validate_spec(spec).err().as_ref(), Some(&err));
    assert!(
        dir_entries(&dir).is_empty(),
        "{tag}: nothing written on rejection"
    );
    assert_eq!(
        db.asset_count(),
        0,
        "{tag}: nothing registered on rejection"
    );
    assert!(!err.to_string().is_empty());
    cleanup(&dir);
    err
}

#[test]
fn unsafe_material_names_are_rejected() {
    let long = "a".repeat(MAX_MATERIAL_NAME_LEN + 1);
    let bad = [
        "",
        ".",
        "..",
        "../escape",
        "a/../../b",
        "a..b",
        "/abs",
        "a/b",
        "a\\b",
        "C:evil",
        ".hidden",
        "tab\tname",
        "nl\nname",
        "nul\0name",
        "space name",
        "m\u{e9}tal",
        "\u{202e}rtl",
        long.as_str(),
    ];
    for (i, name) in bad.iter().enumerate() {
        assert!(validate_material_name(name).is_err(), "{name:?}");
        let spec = PbrTextureBridgeSpec {
            material_name: (*name).to_owned(),
            ..PbrTextureBridgeSpec::default()
        };
        let err = expect_rejected(&spec, &format!("name_{i}"));
        assert!(
            matches!(err, PbrTextureBridgeError::InvalidMaterialName(_)),
            "{name:?}: {err:?}"
        );
    }
    let max_len = "b".repeat(MAX_MATERIAL_NAME_LEN);
    for ok in [
        "steel",
        "Steel_01",
        "rusty-iron.v2",
        max_len.as_str(),
        // Reserved device names only match as the whole stem.
        "console",
        "nul_free",
        "com10",
        "lpt0",
        "COM",
        "aux-panel.v1",
    ] {
        validate_material_name(ok).expect(ok);
    }
}

#[test]
fn bad_dimensions_are_rejected() {
    for (i, (w, h)) in [
        (0, 64),
        (64, 0),
        (2, 2),
        (3, 64),
        (48, 64),
        (64, 100),
        (MAX_TEXTURE_DIM * 2, 64),
        (64, usize::MAX),
        (usize::MAX, usize::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        let spec = PbrTextureBridgeSpec {
            width: w,
            height: h,
            ..PbrTextureBridgeSpec::default()
        };
        let err = expect_rejected(&spec, &format!("dim_{i}"));
        assert_eq!(
            err,
            PbrTextureBridgeError::InvalidDimensions {
                width: w,
                height: h
            }
        );
    }
}

#[test]
fn bad_numeric_parameters_are_rejected() {
    type Mutator = fn(&mut PbrTextureBridgeSpec);
    let cases: Vec<(&str, Mutator)> = vec![
        ("panels", |s| s.panels = 0),
        ("panels", |s| s.panels = MAX_PANELS + 1),
        ("panels", |s| s.panels = 32), // 64 / 32 = 2 px per panel
        ("base_albedo", |s| s.base_albedo = [0.2, f32::NAN, 0.2]),
        ("base_albedo", |s| s.base_albedo = [1.01, 0.2, 0.2]),
        ("base_roughness", |s| s.base_roughness = -0.01),
        ("base_roughness", |s| s.base_roughness = f32::INFINITY),
        ("base_metallic", |s| s.base_metallic = 1.5),
        ("base_metallic", |s| s.base_metallic = f32::NAN),
        ("grime_tint", |s| s.grime_tint = [0.0, 0.0, -1.0]),
        ("grime_opacity", |s| s.grime_opacity = 2.0),
        ("wear.edge_curvature_gain", |s| {
            s.wear.edge_curvature_gain = MAX_WEAR_GAIN + 1.0;
        }),
        ("wear.edge_curvature_gain", |s| {
            s.wear.edge_curvature_gain = f32::NAN;
        }),
        ("wear.cavity_ao_gain", |s| s.wear.cavity_ao_gain = -1.0),
        ("wear.wear_albedo", |s| {
            s.wear.wear_albedo = [0.5, 0.5, f32::NEG_INFINITY]
        }),
        ("wear.wear_roughness", |s| s.wear.wear_roughness = 1.0001),
        ("wear.wear_metallic", |s| s.wear.wear_metallic = -0.5),
        ("wear.cavity_albedo", |s| {
            s.wear.cavity_albedo = [2.0, 0.0, 0.0]
        }),
        ("wear.cavity_roughness", |s| {
            s.wear.cavity_roughness = f32::NAN
        }),
        ("normal_strength", |s| s.normal_strength = 0.0),
        ("normal_strength", |s| {
            s.normal_strength = MAX_NORMAL_STRENGTH * 2.0
        }),
        ("normal_strength", |s| s.normal_strength = f32::NAN),
        ("ao_strength", |s| s.ao_strength = 1.1),
    ];
    for (i, (field, mutate)) in cases.into_iter().enumerate() {
        let mut spec = PbrTextureBridgeSpec::default();
        mutate(&mut spec);
        let err = expect_rejected(&spec, &format!("param_{i}"));
        match err {
            PbrTextureBridgeError::InvalidParameter { field: f, .. } => {
                assert_eq!(f, field, "case {i}");
            }
            other => panic!("case {i} ({field}): unexpected {other:?}"),
        }
    }

    // Range edges are inclusive where documented.
    let edges = PbrTextureBridgeSpec {
        material_name: "edges".to_owned(),
        base_albedo: [0.0, 1.0, 0.0],
        base_roughness: 1.0,
        base_metallic: 1.0,
        grime_opacity: 1.0,
        normal_strength: MAX_NORMAL_STRENGTH,
        ao_strength: 0.0,
        panels: 16,
        wear: WearSpec {
            edge_curvature_gain: MAX_WEAR_GAIN,
            cavity_ao_gain: 0.0,
            ..WearSpec::default()
        },
        ..PbrTextureBridgeSpec::default()
    };
    validate_spec(&edges).expect("inclusive edges");
    let (dir, _db, report) = run(&edges, "edges");
    assert_eq!(report.maps.len(), 3);
    cleanup(&dir);
}

#[test]
fn dependency_cycle_is_refused_before_any_write() {
    let dir = scratch("cycle");
    let mut db = AssetDb::new();
    let spec = PbrTextureBridgeSpec::default();
    let prefix = material_uri_prefix(&spec.material_name);
    // Someone already made the ORM texture depend on the manifest.
    let manifest = db.upsert(
        format!("{prefix}/{MANIFEST_FILE_NAME}"),
        AssetKind::Material,
        b"{}".to_vec(),
        BTreeMap::new(),
    );
    let orm = db.upsert(
        format!("{prefix}/orm.png"),
        AssetKind::Texture,
        vec![1, 2, 3],
        BTreeMap::new(),
    );
    db.add_dependency(orm, manifest).expect("seed edge");

    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("cycle");
    assert!(matches!(err, PbrTextureBridgeError::AssetDb(_)), "{err:?}");
    assert!(err.to_string().contains("cycle"));
    assert!(dir_entries(&dir).is_empty());
    assert_eq!(db.asset_count(), 2);
    assert_eq!(db.get(manifest).expect("rec").version, 1);
    assert_eq!(db.get(orm).expect("rec").payload.as_slice(), &[1, 2, 3]);
    cleanup(&dir);
}

#[test]
fn unwritable_output_fails_without_registering() {
    let dir = scratch("io");
    let spec = PbrTextureBridgeSpec::default();
    // A regular file where the material directory must go.
    fs::write(dir.join(&spec.material_name), b"not a dir").expect("blocker");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("io");
    assert!(matches!(err, PbrTextureBridgeError::Io(_)), "{err:?}");
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);
}

#[test]
fn windows_aliasing_material_names_are_rejected() {
    let mut bad: Vec<String> = ["steel.", "a.b.", "x..", "steel...", "v2.", "a-."]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut reserved: Vec<String> = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    for d in 1..=9 {
        reserved.push(format!("COM{d}"));
        reserved.push(format!("LPT{d}"));
    }
    for r in &reserved {
        bad.push(r.clone());
        bad.push(r.to_ascii_lowercase());
        bad.push(format!("{}.v1", r.to_ascii_lowercase()));
        bad.push(format!("{r}.mat"));
    }
    bad.extend(["NUL.v1", "con.mat", "Con", "nUl.tar.gz", "lPt9.x"].map(str::to_owned));
    for (i, name) in bad.iter().enumerate() {
        let err = validate_material_name(name).expect_err(name);
        assert!(
            matches!(err, PbrTextureBridgeError::InvalidMaterialName(_)),
            "{name:?}: {err:?}"
        );
        let spec = PbrTextureBridgeSpec {
            material_name: name.clone(),
            ..PbrTextureBridgeSpec::default()
        };
        expect_rejected(&spec, &format!("winname_{i}"));
    }
}

/// Lists the material directory's entries by file name.
fn names_in(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn directory_at_target_path_fails_closed_without_partial_writes() {
    let dir = scratch("dir_target");
    let spec = PbrTextureBridgeSpec::default();
    let material_dir = dir.join(&spec.material_name);
    fs::create_dir_all(material_dir.join(MANIFEST_FILE_NAME)).expect("blocker dir");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("dir target");
    assert!(matches!(err, PbrTextureBridgeError::Io(_)), "{err:?}");
    assert!(err.to_string().contains(MANIFEST_FILE_NAME), "{err}");
    for kind in PbrMapKind::ALL {
        assert!(
            !material_dir.join(kind.file_name()).exists(),
            "{} must not be written",
            kind.file_name()
        );
    }
    // Only the pre-existing blocker remains: no staging leftovers either.
    assert_eq!(
        names_in(&material_dir),
        BTreeSet::from([MANIFEST_FILE_NAME.to_owned()])
    );
    assert!(material_dir.join(MANIFEST_FILE_NAME).is_dir());
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);
}

#[test]
fn directory_at_map_path_fails_closed_without_partial_writes() {
    let dir = scratch("dir_map_target");
    let spec = PbrTextureBridgeSpec::default();
    let material_dir = dir.join(&spec.material_name);
    // The last map is blocked, so a sequential writer would already have written the others.
    fs::create_dir_all(material_dir.join(PbrMapKind::Orm.file_name())).expect("blocker dir");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("dir target");
    assert!(matches!(err, PbrTextureBridgeError::Io(_)), "{err:?}");
    assert_eq!(
        names_in(&material_dir),
        BTreeSet::from([PbrMapKind::Orm.file_name().to_owned()])
    );
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn symlinked_material_dir_is_rejected_without_writing_outside() {
    let dir = scratch("symlink_material_dir");
    let outside = scratch("symlink_material_dir_outside");
    let spec = PbrTextureBridgeSpec::default();
    std::os::unix::fs::symlink(&outside, dir.join(&spec.material_name)).expect("symlink");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("symlink dir");
    assert!(matches!(err, PbrTextureBridgeError::Io(_)), "{err:?}");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert!(dir_entries(&outside).is_empty(), "nothing written outside");
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);
    cleanup(&outside);
}

#[cfg(unix)]
#[test]
fn symlinked_out_dir_is_rejected_without_writing_outside() {
    let parent = scratch("symlink_out_dir");
    let outside = scratch("symlink_out_dir_outside");
    let out_dir = parent.join("out");
    std::os::unix::fs::symlink(&outside, &out_dir).expect("symlink");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&PbrTextureBridgeSpec::default(), &out_dir, &mut db)
        .expect_err("symlink out dir");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert!(dir_entries(&outside).is_empty(), "nothing written outside");
    assert_eq!(db.asset_count(), 0);
    cleanup(&parent);
    cleanup(&outside);
}

#[cfg(unix)]
#[test]
fn symlinked_target_file_is_rejected_without_overwriting() {
    let dir = scratch("symlink_target");
    let outside = scratch("symlink_target_outside");
    let victim = outside.join("victim.txt");
    fs::write(&victim, b"precious").expect("victim");
    let spec = PbrTextureBridgeSpec::default();
    let material_dir = dir.join(&spec.material_name);
    fs::create_dir_all(&material_dir).expect("material dir");
    let link = material_dir.join(PbrMapKind::Normal.file_name());
    std::os::unix::fs::symlink(&victim, &link).expect("symlink");
    let mut db = AssetDb::new();
    let err = run_pbr_texture_bridge(&spec, &dir, &mut db).expect_err("symlink target");
    assert!(matches!(err, PbrTextureBridgeError::Io(_)), "{err:?}");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(fs::read(&victim).expect("victim"), b"precious");
    assert_eq!(dir_entries(&outside), vec![victim.clone()]);
    assert!(
        fs::symlink_metadata(&link)
            .expect("link")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        names_in(&material_dir),
        BTreeSet::from([PbrMapKind::Normal.file_name().to_owned()])
    );
    assert_eq!(db.asset_count(), 0);
    cleanup(&dir);
    cleanup(&outside);
}

#[test]
fn rerun_leaves_no_staging_files() {
    let (dir, _db, report) = run(&PbrTextureBridgeSpec::default(), "no_staging");
    let mut db = AssetDb::new();
    run_pbr_texture_bridge(&PbrTextureBridgeSpec::default(), &dir, &mut db).expect("rerun");
    let mut expected: BTreeSet<String> = PbrMapKind::ALL
        .iter()
        .map(|k| k.file_name().to_owned())
        .collect();
    expected.insert(MANIFEST_FILE_NAME.to_owned());
    assert_eq!(names_in(&report.material_dir), expected);
    cleanup(&dir);
}

#[test]
fn errors_display_their_cause() {
    let cases = [
        PbrTextureBridgeError::InvalidMaterialName("x".into()),
        PbrTextureBridgeError::InvalidDimensions {
            width: 3,
            height: 5,
        },
        PbrTextureBridgeError::InvalidParameter {
            field: "f",
            reason: "r".into(),
        },
        PbrTextureBridgeError::Stack("s".into()),
        PbrTextureBridgeError::Encode("e".into()),
        PbrTextureBridgeError::Mip("m".into()),
        PbrTextureBridgeError::Manifest("j".into()),
        PbrTextureBridgeError::Io("i".into()),
        PbrTextureBridgeError::AssetDb("a".into()),
    ];
    let texts: BTreeSet<String> = cases.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), cases.len());
    assert!(cases[1].to_string().contains("3x5"));
    let boxed: Box<dyn std::error::Error> = Box::new(cases[0].clone());
    assert!(boxed.to_string().contains("material name"));
}
