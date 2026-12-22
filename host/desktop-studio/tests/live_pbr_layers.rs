//! W10-E: Live painted image layers -> PBR texture bridge integration tests.

use desktop_studio::pbr_texture_bridge;
use desktop_studio::studio_shell;

#[path = "../src/live_adapters/pbr_layers.rs"]
mod pbr_layers;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use foundation::json::{JsonValue, parse_json};
use pbr_layers::{
    PbrLayerExtractConfig, PbrLayersAdapterError, extract_pbr_layers_spec,
    extract_pbr_layers_spec_from_interactive, infer_layer_channel, run_pbr_layers_from_document,
    run_pbr_layers_from_interactive,
};
use pbr_texture_bridge::{
    MANIFEST_FILE_NAME, MANIFEST_SCHEMA, MAX_PAINTED_LAYERS, PaintedPbrLayer, PbrLayerChannel,
    PbrLayersBridgeSpec, PbrMapKind, PbrTextureBridgeError, PbrTextureBridgeReport,
    PbrTextureBridgeSpec, material_uri_prefix, run_pbr_texture_bridge,
    run_pbr_texture_bridge_from_layers, validate_layers_spec,
};
use raster::layer::BlendMode;
use raster::paint::{BrushOptions, StylusDab};
use studio_shell::{ImageDocument, StudioInteractiveState, TexturePaintCanvas};
use texture_author::decode_rgba8_png;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_live_pbr_layers_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn decode_map(report: &PbrTextureBridgeReport, kind: PbrMapKind) -> Vec<[u8; 4]> {
    let art = report.map(kind).expect("map artifact present");
    let bytes = fs::read(&art.path).expect("read baked png");
    assert_eq!(bytes, art.png);
    let (w, h, px) = decode_rgba8_png(&bytes).expect("decode baked png");
    assert_eq!((w, h), (report.width, report.height));
    px
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).expect("read dir") {
            let p = entry.expect("dir entry").path();
            if p.is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

#[test]
fn existing_demo_bridge_outputs_remain_unchanged_and_byte_identical() {
    let dir_a = TempDir::new("demo_a");
    let dir_b = TempDir::new("demo_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let spec = PbrTextureBridgeSpec::default();
    let report_a = run_pbr_texture_bridge(&spec, dir_a.path(), &mut db_a).expect("demo run a");

    // Also run the new live-layers path side by side in dir_b/db_b under a different name
    // to prove additive coexistence does not disturb the demo bridge path.
    let doc = ImageDocument::with_background_srgb(32, 32, [180, 120, 90, 255]).expect("doc");
    let cfg = PbrLayerExtractConfig::new("live_side_by_side");
    let live_report =
        run_pbr_layers_from_document(&doc, &cfg, dir_b.path(), &mut db_b).expect("live run");
    assert_eq!(live_report.maps.len(), 3);

    let report_b = run_pbr_texture_bridge(&spec, dir_b.path(), &mut db_b).expect("demo run b");

    assert_eq!(report_a.layer_names, ["base", "grime", "smart_wear"]);
    assert_eq!(report_a.manifest_json, report_b.manifest_json);
    assert_eq!(report_a.manifest_sha256, report_b.manifest_sha256);
    assert_eq!(report_a.stats, report_b.stats);
    for (ma, mb) in report_a.maps.iter().zip(&report_b.maps) {
        assert_eq!(ma.kind, mb.kind);
        assert_eq!(ma.png, mb.png);
        assert_eq!(ma.png_sha256, mb.png_sha256);
        assert_eq!(ma.pixel_sha256, mb.pixel_sha256);
        assert_eq!(ma.mip, mb.mip);
    }

    // Verify demo manifest still records procedural panel authoring, untouched by additive code.
    let parsed = parse_json(&report_a.manifest_json).expect("parse demo manifest");
    assert_eq!(
        parsed.get("schema").and_then(JsonValue::as_str),
        Some(MANIFEST_SCHEMA)
    );
    assert_eq!(
        parsed
            .get("authoring")
            .and_then(|a| a.get("panels"))
            .and_then(JsonValue::as_u32),
        Some(spec.panels)
    );
    assert_eq!(db_b.asset_count(), 8);
}

#[test]
fn painted_pixels_land_in_targeted_pbr_maps_and_not_unrelated_maps() {
    let w = 32_u32;
    let h = 32_u32;
    let wu = w as usize;
    let base_albedo = [100_u8, 110, 120, 255];

    let mut doc = ImageDocument::with_background_srgb(w, h, base_albedo).expect("create doc");
    doc.set_layer_pbr_params(0, 0.5, 0.0)
        .expect("set base pbr params");

    // Layer 1: Albedo-only single painted pixel at (4, 4).
    let albedo_idx = doc
        .add_layer("Albedo", BlendMode::Normal, 1.0)
        .expect("add albedo layer");
    doc.fill_layer_srgb(albedo_idx, [255, 0, 0, 255])
        .expect("fill albedo");
    doc.set_layer_mask_rect(albedo_idx, 4, 4, 1, 1, 1.0, 0.0)
        .expect("mask albedo pixel");

    // Layer 2: Roughness-only single painted pixel at (12, 4).
    let rough_idx = doc
        .add_layer("Roughness", BlendMode::Normal, 1.0)
        .expect("add roughness layer");
    doc.fill_layer_srgb(rough_idx, [230, 230, 230, 255])
        .expect("fill roughness");
    doc.set_layer_mask_rect(rough_idx, 12, 4, 1, 1, 1.0, 0.0)
        .expect("mask roughness pixel");

    // Layer 3: Metallic-only single painted pixel at (20, 4).
    let metal_idx = doc
        .add_layer("Metallic", BlendMode::Normal, 1.0)
        .expect("add metallic layer");
    doc.fill_layer_srgb(metal_idx, [255, 255, 255, 255])
        .expect("fill metallic");
    doc.set_layer_mask_rect(metal_idx, 20, 4, 1, 1, 1.0, 0.0)
        .expect("mask metallic pixel");

    // Layer 4: Normal-only single painted pixel at (28, 4), tilted toward +X.
    let normal_idx = doc
        .add_layer("Normal", BlendMode::Normal, 1.0)
        .expect("add normal layer");
    doc.fill_layer_srgb(normal_idx, [255, 128, 255, 255])
        .expect("fill normal");
    doc.set_layer_mask_rect(normal_idx, 28, 4, 1, 1, 1.0, 0.0)
        .expect("mask normal pixel");

    // Layer 5: AO/Occlusion-only single painted pixel at (4, 12).
    let ao_idx = doc
        .add_layer("AO", BlendMode::Normal, 1.0)
        .expect("add ao layer");
    doc.fill_layer_srgb(ao_idx, [64, 64, 64, 255])
        .expect("fill ao");
    doc.set_layer_mask_rect(ao_idx, 4, 12, 1, 1, 1.0, 0.0)
        .expect("mask ao pixel");

    // Layer 6: Height-only elevated pixel at (16, 16) -> tilts adjacent normals only.
    let height_idx = doc
        .add_layer("Height", BlendMode::Normal, 1.0)
        .expect("add height layer");
    doc.fill_layer_srgb(height_idx, [255, 255, 255, 255])
        .expect("fill height");
    doc.set_layer_mask_rect(height_idx, 16, 16, 1, 1, 1.0, 0.0)
        .expect("mask height pixel");

    let dir = TempDir::new("channel_isolation");
    let mut db = AssetDb::new();
    let cfg = PbrLayerExtractConfig::new("channel_isolation");
    let report =
        run_pbr_layers_from_document(&doc, &cfg, dir.path(), &mut db).expect("bake live layers");

    assert_eq!(
        report.layer_names,
        [
            "Base",
            "Albedo",
            "Roughness",
            "Metallic",
            "Normal",
            "AO",
            "Height"
        ]
    );

    let albedo = decode_map(&report, PbrMapKind::Albedo);
    let normal = decode_map(&report, PbrMapKind::Normal);
    let orm = decode_map(&report, PbrMapKind::Orm);

    let flat_normal = [128_u8, 128, 255, 255];
    let base_orm = [255_u8, 128, 0, 255];
    let idx = |x: usize, y: usize| y * wu + x;

    // Untouched corner pixel (0, 0) stays exact baseline across all three maps.
    assert_eq!(albedo[idx(0, 0)], base_albedo);
    assert_eq!(normal[idx(0, 0)], flat_normal);
    assert_eq!(orm[idx(0, 0)], base_orm);

    // 1. Albedo pixel (4, 4): changed ONLY in albedo.png.
    assert_eq!(albedo[idx(4, 4)], [255, 0, 0, 255]);
    assert_eq!(normal[idx(4, 4)], flat_normal);
    assert_eq!(orm[idx(4, 4)], base_orm);

    // 2. Roughness pixel (12, 4): changed ONLY in ORM green channel.
    assert_eq!(albedo[idx(12, 4)], base_albedo);
    assert_eq!(normal[idx(12, 4)], flat_normal);
    assert_eq!(orm[idx(12, 4)], [255, 230, 0, 255]);

    // 3. Metallic pixel (20, 4): changed ONLY in ORM blue channel.
    assert_eq!(albedo[idx(20, 4)], base_albedo);
    assert_eq!(normal[idx(20, 4)], flat_normal);
    assert_eq!(orm[idx(20, 4)], [255, 128, 255, 255]);

    // 4. Normal pixel (28, 4): changed ONLY in normal.png (+X tilt).
    assert_eq!(albedo[idx(28, 4)], base_albedo);
    assert_eq!(orm[idx(28, 4)], base_orm);
    assert!(
        normal[idx(28, 4)][0] > 200 && normal[idx(28, 4)][1].abs_diff(128) <= 1,
        "expected +X tilted normal, got {:?}",
        normal[idx(28, 4)]
    );

    // 5. AO pixel (4, 12): changed ONLY in ORM red channel.
    assert_eq!(albedo[idx(4, 12)], base_albedo);
    assert_eq!(normal[idx(4, 12)], flat_normal);
    assert_eq!(orm[idx(4, 12)], [64, 128, 0, 255]);

    // 6. Height pixel (16, 16): central differences tilt neighboring normals ONLY.
    for (x, y) in [(15, 16), (16, 16), (17, 16), (16, 15), (16, 17)] {
        assert_eq!(albedo[idx(x, y)], base_albedo);
        assert_eq!(orm[idx(x, y)], base_orm);
    }
    assert!(
        normal[idx(15, 16)][0] < 100 && normal[idx(17, 16)][0] > 155,
        "height bump must tilt X normals symmetrically: left={:?} right={:?}",
        normal[idx(15, 16)],
        normal[idx(17, 16)]
    );
    assert!(
        normal[idx(16, 15)][1] > 155 && normal[idx(16, 17)][1] < 100,
        "height bump must tilt +Y-up normals symmetrically: up={:?} down={:?}",
        normal[idx(16, 15)],
        normal[idx(16, 17)]
    );

    // Verify AssetDb registration and manifest structure.
    assert_eq!(db.asset_count(), 4);
    let prefix = material_uri_prefix("channel_isolation");
    assert_eq!(
        report.manifest_uri,
        format!("{prefix}/{MANIFEST_FILE_NAME}")
    );
    let deps: BTreeSet<_> = db
        .dependencies(report.manifest_asset_id)
        .into_iter()
        .collect();
    let tex_ids: BTreeSet<_> = report.maps.iter().map(|m| m.asset_id).collect();
    assert_eq!(deps, tex_ids);
    for art in &report.maps {
        assert_eq!(
            db.get(art.asset_id).expect("tex rec").kind,
            AssetKind::Texture
        );
    }

    let doc_json = parse_json(&report.manifest_json).expect("manifest json");
    assert_eq!(
        doc_json
            .get("authoring")
            .and_then(|a| a.get("source"))
            .and_then(JsonValue::as_str),
        Some("painted_layers")
    );
    let json_layers = doc_json
        .get("layers")
        .and_then(JsonValue::as_array)
        .expect("layers array");
    let channels: Vec<_> = json_layers
        .iter()
        .filter_map(|l| l.get("channel").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(
        channels,
        [
            "material",
            "albedo",
            "roughness",
            "metallic",
            "normal",
            "occlusion",
            "height"
        ]
    );
}

#[test]
fn hidden_layers_opacity_masks_and_blend_modes_are_respected() {
    let w = 32_u32;
    let h = 32_u32;
    let wu = w as usize;

    let mut doc = ImageDocument::with_background_srgb(w, h, [80, 120, 200, 255]).expect("doc");
    doc.set_layer_pbr_params(0, 0.8, 0.0).expect("base pbr");

    // Layer 1: Multiply tint layer over left half with 0.5 opacity.
    let mul_idx = doc
        .add_solid_layer_srgb(
            "MultiplyTint",
            BlendMode::Multiply,
            0.5,
            [200, 100, 50, 255],
            0.2,
            0.8,
        )
        .expect("add multiply layer");
    doc.set_layer_mask_rect(mul_idx, 0, 0, 16, 32, 1.0, 0.0)
        .expect("left-half mask");

    // Layer 2: Explicit roughness layer with 0.5 opacity over bottom-right quadrant.
    let rough_idx = doc
        .add_layer("Roughness_Half", BlendMode::Normal, 0.5)
        .expect("add roughness half");
    doc.fill_layer_srgb(rough_idx, [0, 0, 0, 255])
        .expect("fill roughness zero");
    doc.set_layer_mask_rect(rough_idx, 16, 16, 16, 16, 1.0, 0.0)
        .expect("bottom-right mask");

    // Layer 3: Hidden albedo layer painted bright green — must NOT appear anywhere.
    let hidden_idx = doc
        .add_layer("Albedo_Hidden", BlendMode::Normal, 1.0)
        .expect("add hidden albedo");
    doc.fill_layer_srgb(hidden_idx, [0, 255, 0, 255])
        .expect("fill green");
    doc.set_layer_visible(hidden_idx, false)
        .expect("hide green layer");

    // Layer 4: Zero-opacity metallic layer — must NOT alter ORM metallic channel.
    let zero_op_idx = doc
        .add_layer("Metallic_Zero", BlendMode::Normal, 0.0)
        .expect("add zero opacity metallic");
    doc.fill_layer_srgb(zero_op_idx, [255, 255, 255, 255])
        .expect("fill metallic");

    let dir = TempDir::new("vis_opacity");
    let mut db = AssetDb::new();
    let cfg = PbrLayerExtractConfig::new("vis_opacity");
    let report = run_pbr_layers_from_document(&doc, &cfg, dir.path(), &mut db).expect("bake");

    let albedo = decode_map(&report, PbrMapKind::Albedo);
    let orm = decode_map(&report, PbrMapKind::Orm);
    let normal = decode_map(&report, PbrMapKind::Normal);

    // Every normal pixel stays flat since no height/normal layer was added.
    assert!(normal.iter().all(|&p| p == [128, 128, 255, 255]));

    // Build an albedo-only reference doc with the same visible color layers to verify exact W3C
    // compositing parity (Multiply + 0.5 opacity + mask + hidden layer skipped).
    let mut albedo_ref =
        ImageDocument::with_background_srgb(w, h, [80, 120, 200, 255]).expect("ref doc");
    let ref_mul = albedo_ref
        .add_solid_layer_srgb(
            "MultiplyTint",
            BlendMode::Multiply,
            0.5,
            [200, 100, 50, 255],
            0.2,
            0.8,
        )
        .expect("ref mul");
    albedo_ref
        .set_layer_mask_rect(ref_mul, 0, 0, 16, 32, 1.0, 0.0)
        .expect("ref mask");
    let expected_albedo = albedo_ref.composite_rgba8_pixels().expect("ref composite");
    assert_eq!(
        albedo, expected_albedo,
        "baked albedo must match ImageDocument W3C composite bit-for-bit"
    );

    // Left-half (4, 4): MultiplyTint (opacity 0.5) blends roughness 0.8->0.2 to 0.5 (128)
    // and metallic 0.0->0.8 to 0.4 (102).
    assert_eq!(orm[4 * wu + 4], [255, 128, 102, 255]);

    // Top-right (24, 4): outside MultiplyTint mask and outside Roughness_Half mask.
    // Metallic_Zero has opacity 0.0 so metallic remains 0!
    assert_eq!(orm[4 * wu + 24], [255, 204, 0, 255]);

    // Bottom-right (24, 24): Roughness_Half (opacity 0.5, value 0.0) halves 0.8 -> 0.4 (102),
    // while metallic remains 0 and albedo remains unchanged base [80, 120, 200, 255].
    assert_eq!(orm[24 * wu + 24], [255, 102, 0, 255]);
    assert_eq!(albedo[24 * wu + 24], [80, 120, 200, 255]);

    // Manifest records the hidden layer with visible: false and visible_layer_count == 4.
    let parsed = parse_json(&report.manifest_json).expect("manifest json");
    let layers = parsed
        .get("layers")
        .and_then(JsonValue::as_array)
        .expect("layers");
    assert_eq!(
        layers[hidden_idx].get("visible"),
        Some(&JsonValue::Bool(false))
    );
    assert_eq!(
        parsed
            .get("authoring")
            .and_then(|a| a.get("visible_layer_count"))
            .and_then(JsonValue::as_u32),
        Some(4)
    );

    // Unhide the green layer -> albedo turns pure green everywhere, while ORM & normal are unchanged!
    doc.set_layer_visible(hidden_idx, true)
        .expect("show green layer");
    let report_shown =
        run_pbr_layers_from_document(&doc, &cfg, dir.path(), &mut db).expect("bake shown");
    let albedo_shown = decode_map(&report_shown, PbrMapKind::Albedo);
    let orm_shown = decode_map(&report_shown, PbrMapKind::Orm);
    let normal_shown = decode_map(&report_shown, PbrMapKind::Normal);
    assert!(albedo_shown.iter().all(|&p| p == [0, 255, 0, 255]));
    assert_eq!(orm_shown, orm, "albedo-only layer must not alter ORM");
    assert_eq!(
        normal_shown, normal,
        "albedo-only layer must not alter normal"
    );
}

#[test]
fn stylus_stroke_and_explicit_channel_overrides_and_determinism() {
    let mut doc = ImageDocument::with_background_srgb(64, 64, [40, 50, 60, 255]).expect("doc");
    doc.set_layer_pbr_params(0, 0.7, 0.0).expect("base pbr");

    // Paint a real stylus stroke on a generically named layer, then override its channel explicitly.
    let stroke_idx = doc
        .add_layer("CustomLayerName", BlendMode::Normal, 1.0)
        .expect("add custom layer");
    let dabs = [
        StylusDab::new([20.0, 20.0], 1.0, 15.0, -10.0, 0.0),
        StylusDab::new([44.0, 44.0], 1.0, 15.0, -10.0, 0.0),
    ];
    doc.paint_stylus_stroke(
        stroke_idx,
        &dabs,
        [240, 240, 240, 255],
        BrushOptions {
            size_scale: 0.6,
            hardness: 1.0,
            opacity_scale: 1.0,
            stabilize: false,
        },
    )
    .expect("paint stylus stroke");

    // Override layer 1 to Metallic -> painted stroke appears in ORM B, NOT in albedo!
    let cfg = PbrLayerExtractConfig::new("override_det")
        .with_layer_channel(stroke_idx, PbrLayerChannel::Metallic);
    let dir_a = TempDir::new("det_a");
    let dir_b = TempDir::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let rep_a = run_pbr_layers_from_document(&doc, &cfg, dir_a.path(), &mut db_a).expect("run a");
    let rep_b = run_pbr_layers_from_document(&doc, &cfg, dir_b.path(), &mut db_b).expect("run b");

    // Byte-identical outputs across independent output directories.
    assert_eq!(rep_a.manifest_json, rep_b.manifest_json);
    assert_eq!(rep_a.manifest_sha256, rep_b.manifest_sha256);
    assert!(!rep_a.manifest_json.contains("det_a"));
    for (ma, mb) in rep_a.maps.iter().zip(&rep_b.maps) {
        assert_eq!(ma.png, mb.png);
        assert_eq!(ma.png_sha256, mb.png_sha256);
        assert_eq!(ma.pixel_sha256, mb.pixel_sha256);
        assert_eq!(ma.mip, mb.mip);
    }

    let albedo = decode_map(&rep_a, PbrMapKind::Albedo);
    let orm = decode_map(&rep_a, PbrMapKind::Orm);
    let normal = decode_map(&rep_a, PbrMapKind::Normal);

    // Albedo stays solid base color everywhere (stroke was routed to Metallic only).
    assert!(albedo.iter().all(|&p| p == [40, 50, 60, 255]));
    assert!(normal.iter().all(|&p| p == [128, 128, 255, 255]));
    // Painted dab centers have high metallic in ORM B, while corner (0, 0) stays 0.
    assert_eq!(orm[0], [255, 179, 0, 255]);
    assert!(
        orm[20 * 64 + 20][2] >= 235 && orm[44 * 64 + 44][2] >= 235,
        "stylus stroke must appear in ORM metallic channel: {:?}",
        orm[20 * 64 + 20]
    );
    assert_eq!(orm[20 * 64 + 20][1], 179, "roughness channel untouched");
}

#[test]
fn interactive_state_falls_back_to_habit_canvas_and_prefers_active_image_doc() {
    let mut state = StudioInteractiveState::default();
    assert!(state.image_doc.is_none());

    // Paint a single pixel on the 64x64 Habit canvas.
    let mut canvas = TexturePaintCanvas::default();
    canvas.pixels[7 * 64 + 9] = [250, 20, 180, 255];
    state.paint = canvas.clone();

    let dir = TempDir::new("interactive");
    let mut db = AssetDb::new();
    let cfg = PbrLayerExtractConfig::new("from_habit");
    let report =
        run_pbr_layers_from_interactive(&state, &cfg, dir.path(), &mut db).expect("bake habit");
    let albedo = decode_map(&report, PbrMapKind::Albedo);
    assert_eq!(albedo, canvas.pixels);
    assert_eq!(albedo[7 * 64 + 9], [250, 20, 180, 255]);

    // Activating a multi-layer ImageDocument makes the adapter read it instead of Habit canvas.
    let active_doc =
        ImageDocument::with_background_srgb(32, 32, [12, 220, 48, 255]).expect("active doc");
    state.image_doc = Some(active_doc);
    let spec = extract_pbr_layers_spec_from_interactive(&state, &cfg).expect("extract active");
    assert_eq!((spec.width, spec.height), (32, 32));
}

#[test]
fn channel_name_inference_is_precise() {
    assert_eq!(infer_layer_channel("Base"), PbrLayerChannel::Material);
    assert_eq!(infer_layer_channel("Highlights"), PbrLayerChannel::Material);
    assert_eq!(
        infer_layer_channel("MultiplyTint"),
        PbrLayerChannel::Material
    );
    assert_eq!(
        infer_layer_channel("metallicity"),
        PbrLayerChannel::Material
    );
    assert_eq!(infer_layer_channel("Albedo"), PbrLayerChannel::Albedo);
    assert_eq!(
        infer_layer_channel("base_color:skin"),
        PbrLayerChannel::Albedo
    );
    assert_eq!(
        infer_layer_channel("Normal_Detail"),
        PbrLayerChannel::Normal
    );
    assert_eq!(
        infer_layer_channel("roughness-scratches"),
        PbrLayerChannel::Roughness
    );
    assert_eq!(
        infer_layer_channel("metallic bolts"),
        PbrLayerChannel::Metallic
    );
    assert_eq!(infer_layer_channel("height_map"), PbrLayerChannel::Height);
    assert_eq!(infer_layer_channel("AO"), PbrLayerChannel::Occlusion);
    assert_eq!(
        infer_layer_channel("ambient_occlusion"),
        PbrLayerChannel::Occlusion
    );
}

#[test]
fn invalid_inputs_fail_closed_without_disk_or_db_side_effects() {
    // 1. Non-power-of-two ImageDocument dimensions rejected fail-closed.
    let bad_dim_doc = ImageDocument::new(48, 48).expect("48x48 raster doc");
    let dir = TempDir::new("fail_closed");
    let mut db = AssetDb::new();
    let cfg = PbrLayerExtractConfig::new("bad_dims");
    let err = run_pbr_layers_from_document(&bad_dim_doc, &cfg, dir.path(), &mut db)
        .expect_err("non-pot dimensions rejected");
    assert!(matches!(
        err,
        PbrLayersAdapterError::Bridge(PbrTextureBridgeError::InvalidDimensions {
            width: 48,
            height: 48
        })
    ));
    assert!(dir_entries(dir.path()).is_empty());
    assert_eq!(db.asset_count(), 0);

    // 2. Out-of-bounds channel override index rejected.
    let valid_doc = ImageDocument::new(16, 16).expect("16x16 doc");
    let bad_idx_cfg =
        PbrLayerExtractConfig::new("bad_idx").with_layer_channel(5, PbrLayerChannel::Roughness);
    let err = extract_pbr_layers_spec(&valid_doc, &bad_idx_cfg).expect_err("oob layer index");
    assert_eq!(
        err,
        PbrLayersAdapterError::InvalidLayerIndex {
            index: 5,
            layer_count: 1
        }
    );

    // 3. Unsafe material names rejected before writing anything.
    for bad_name in ["", "../escape", "CON", "steel."] {
        let bad_cfg = PbrLayerExtractConfig::new(bad_name);
        let err = run_pbr_layers_from_document(&valid_doc, &bad_cfg, dir.path(), &mut db)
            .expect_err("unsafe material name");
        assert!(matches!(
            err,
            PbrLayersAdapterError::Bridge(PbrTextureBridgeError::InvalidMaterialName(_))
        ));
    }

    // 4. Direct bridge spec validation: empty layers, too many layers, bad pixel len, NaN pixel,
    //    out-of-range mask, degenerate zero-length normal, invalid normal_strength/ao_strength.
    let base_spec = || PbrLayersBridgeSpec {
        material_name: "valid_mat".to_owned(),
        width: 8,
        height: 8,
        layers: vec![PaintedPbrLayer::transparent(
            "base",
            PbrLayerChannel::Material,
            8,
            8,
        )],
        default_albedo: None,
        default_roughness: 0.5,
        default_metallic: 0.0,
        default_occlusion: 1.0,
        normal_strength: 2.0,
        ao_strength: 1.0,
    };

    let mut empty = base_spec();
    empty.layers.clear();
    assert!(matches!(
        validate_layers_spec(&empty),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers",
            ..
        })
    ));

    let mut too_many = base_spec();
    too_many.layers = (0..=MAX_PAINTED_LAYERS)
        .map(|i| PaintedPbrLayer::transparent(format!("l{i}"), PbrLayerChannel::Albedo, 8, 8))
        .collect();
    assert!(matches!(
        validate_layers_spec(&too_many),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers",
            ..
        })
    ));

    let mut short_px = base_spec();
    short_px.layers[0].pixels.pop();
    assert!(matches!(
        validate_layers_spec(&short_px),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers.pixels",
            ..
        })
    ));

    let mut nan_px = base_spec();
    nan_px.layers[0].pixels[0][1] = f32::NAN;
    assert!(matches!(
        validate_layers_spec(&nan_px),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers.pixels",
            ..
        })
    ));

    let mut bad_mask = base_spec();
    bad_mask.layers[0].mask = Some(vec![1.5; 64]);
    assert!(matches!(
        validate_layers_spec(&bad_mask),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers.mask",
            ..
        })
    ));

    let mut zero_normal = base_spec();
    zero_normal.layers[0].channel = PbrLayerChannel::Normal;
    zero_normal.layers[0].pixels[0] = [0.5, 0.5, 0.5, 1.0];
    assert!(matches!(
        validate_layers_spec(&zero_normal),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "layers.normal",
            ..
        })
    ));

    let mut bad_ao = base_spec();
    bad_ao.ao_strength = -0.1;
    assert!(matches!(
        run_pbr_texture_bridge_from_layers(&bad_ao, dir.path(), &mut db),
        Err(PbrTextureBridgeError::InvalidParameter {
            field: "ao_strength",
            ..
        })
    ));

    // 5. Dependency cycle in AssetDb refused before any write.
    let cycle_spec = base_spec();
    let prefix = material_uri_prefix(&cycle_spec.material_name);
    let manifest_id = db.upsert(
        format!("{prefix}/{MANIFEST_FILE_NAME}"),
        AssetKind::Material,
        b"{}".to_vec(),
        BTreeMap::new(),
    );
    let albedo_id = db.upsert(
        format!("{prefix}/albedo.png"),
        AssetKind::Texture,
        vec![9, 8, 7],
        BTreeMap::new(),
    );
    db.add_dependency(albedo_id, manifest_id)
        .expect("seed cycle");
    let err = run_pbr_texture_bridge_from_layers(&cycle_spec, dir.path(), &mut db)
        .expect_err("cycle refused");
    assert!(matches!(err, PbrTextureBridgeError::AssetDb(_)));
    assert!(dir_entries(dir.path()).is_empty());
    assert_eq!(db.asset_count(), 2);
}

#[cfg(unix)]
#[test]
fn unix_symlink_output_dir_is_refused() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink");
    let real = tmp.path().join("real");
    fs::create_dir_all(&real).expect("create real dir");
    let link = tmp.path().join("link");
    symlink(&real, &link).expect("create symlink");

    let doc = ImageDocument::with_background_srgb(16, 16, [120, 130, 140, 255]).expect("doc");
    let cfg = PbrLayerExtractConfig::new("via_symlink");
    let mut db = AssetDb::new();
    let err = run_pbr_layers_from_document(&doc, &cfg, &link, &mut db)
        .expect_err("symlink output dir refused");
    assert!(matches!(
        err,
        PbrLayersAdapterError::Bridge(PbrTextureBridgeError::Io(_))
    ));
    assert!(dir_entries(&real).is_empty());
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn all_hidden_layers_produces_valid_default_maps_with_hashes() {
    let mut doc = ImageDocument::with_background_srgb(16, 16, [255, 0, 0, 255]).expect("doc");
    doc.set_layer_visible(0, false).expect("hide only layer");

    let dir = TempDir::new("all_hidden");
    let mut db = AssetDb::new();
    let mut cfg = PbrLayerExtractConfig::new("all_hidden");
    cfg.default_roughness = 0.25;
    cfg.default_metallic = 0.75;
    cfg.default_occlusion = 0.5;
    let report = run_pbr_layers_from_document(&doc, &cfg, dir.path(), &mut db).expect("bake");

    let albedo = decode_map(&report, PbrMapKind::Albedo);
    let normal = decode_map(&report, PbrMapKind::Normal);
    let orm = decode_map(&report, PbrMapKind::Orm);
    assert!(albedo.iter().all(|&p| p == [0, 0, 0, 0]));
    assert!(normal.iter().all(|&p| p == [128, 128, 255, 255]));
    assert!(orm.iter().all(|&p| p == [128, 64, 191, 255]));

    for art in &report.maps {
        assert_eq!(sha256_hex(&art.png), art.png_sha256);
        assert_eq!(art.mip.level_count, 5);
    }
}
