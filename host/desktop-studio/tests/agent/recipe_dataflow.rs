//! Run the catalog through the registered Studio commands in fresh projects.
//! Compare exact output bytes, actual AssetDb dependencies and selected values
//! independently of each step's declared produces list. Run with --nocapture
//! for the evidence. An unchanged downstream result is reported, never required.

use crate::scratch;
use crate::verb_registry_source as verb_registry;
use foundation::path::Canonical as _;

use agent_api::workflow_manifest::{WorkflowManifest, WorkflowStep};
use agent_model::workflow_catalog::builtin_studio_catalog;
use asset_db::{AssetDb, AssetKind, AssetRecord, fnv1a_64, sha256_hex};
use desktop_studio::{
    DesktopStudioApp as App,
    dcc_stage::{DccStageSession, DccStageState, default_biped_rig_project},
};
use foundation::json::{JsonValue as Json, parse_json};
use gis_core::{DemGrid, facade::GeoRaster};
use mediaio::{limits::DecodeLimits, png::decode_png_raw, wav::decode_wav};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use verb_registry::{PermissionScope, VerbArea};

const CAD: &str = "cad_to_fem_and_bom";
const PCB: &str = "pcb_thermal_verification";
const TERRAIN: &str = "terrain_to_delivery";
const CHARACTER: &str = "game_asset_lineage";

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Baseline,
    Argument(&'static str, usize, &'static str),
    Elevation,
    CharacterHeight,
}

fn record<'a>(db: &'a AssetDb, uri: &str) -> &'a AssetRecord {
    db.get_by_uri(uri)
        .unwrap_or_else(|| panic!("no asset for {uri}"))
}

fn json(bytes: &[u8]) -> Json {
    parse_json(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn key<'a>(value: &'a Json, name: &str) -> &'a Json {
    value
        .get(name)
        .unwrap_or_else(|| panic!("missing {name} in {value:?}"))
}

fn number(value: &Json, name: &str) -> f64 {
    key(value, name).as_f64().unwrap()
}

fn text<'a>(value: &'a Json, name: &str) -> &'a str {
    key(value, name).as_str().unwrap()
}

fn field<'a>(reply: &'a str, name: &str) -> &'a str {
    reply
        .split(';')
        .filter_map(|part| part.split_once('='))
        .find(|(k, _)| *k == name)
        .unwrap_or_else(|| panic!("missing {name} in {reply}"))
        .1
}

fn value(reply: &str, name: &str) -> f64 {
    field(reply, name).parse().unwrap()
}

// Expose real inputs to both the live document and the DB at the advertised
// input URI. This provides observable revisions without adding a recipe edge
// or substituting a custom handler for any command.
fn install_source(app: &mut App, root: &Path, recipe: &str, change: Change) -> Option<AssetRecord> {
    let (uri, bytes) = match recipe {
        TERRAIN => {
            let path = root.join("ridge.tif");
            let mut grid = DemGrid {
                ncols: 8,
                nrows: 6,
                xllcorner: 595_600.0,
                yllcorner: 5_181_050.0,
                cellsize: 30.0,
                nodata: -9999.0,
                data: (0..48).map(|v| 100.0 + f64::from(v)).collect(),
            };
            if matches!(change, Change::Elevation) {
                grid.data[27] += 135.0;
            }
            GeoRaster::from_dem_grid(&grid, "EPSG:32610")
                .unwrap()
                .write_geotiff(&path)
                .unwrap();
            app.import_dem_from_path(&path).unwrap();
            let terrain = app.remembered_geo_terrain().unwrap().unwrap();
            assert_eq!(terrain.dims, (8, 6));
            assert_eq!(terrain.adapter_error, None);
            ("forge://inputs/dem_tile.bin", fs::read(path).unwrap())
        }
        CHARACTER => {
            let path = root.join("hero.rigproj");
            let (mut rig, _) = default_biped_rig_project(1.0).unwrap();
            if matches!(change, Change::CharacterHeight) {
                rig.skeleton.rest_height *= 1.25;
                for bone in &mut rig.skeleton.bones {
                    bone.rest_local_pos *= 1.25;
                    bone.length *= 1.25;
                }
            }
            fs::write(&path, rig.to_canonical_string()).unwrap();
            let session = DccStageSession::from_state(DccStageState {
                rig_asset_path: Some(path.to_str().unwrap().to_owned()),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(session.rig_project.skeleton, rig.skeleton);
            app.workspace.interactive.dcc.set_session(session);
            ("forge://inputs/hero.char", fs::read(path).unwrap())
        }
        _ => return None,
    };
    let db = &mut app.workspace.context.doc.db;
    assert!(db.get_by_uri(uri).is_none());
    db.upsert(uri, AssetKind::Generic, bytes, BTreeMap::new());
    Some(record(db, uri).clone())
}

type Revisions = BTreeMap<String, (u64, String)>;

fn dependencies(db: &AssetDb, output: &AssetRecord) -> Revisions {
    let mut revisions = Revisions::new();
    let mut pending = db.dependencies(output.id);
    while let Some(id) = pending.pop() {
        let input = db.get(id).expect("registered dependency");
        assert_ne!(id, output.id, "cycle at {}", output.uri);
        if !revisions.contains_key(&input.uri) {
            revisions.insert(
                input.uri.clone(),
                (input.version, sha256_hex(&input.payload)),
            );
            pending.extend(db.dependencies(id));
        }
    }
    revisions
}

struct Trace {
    outputs: BTreeMap<String, (AssetRecord, Revisions)>,
    source: Option<AssetRecord>,
    lineage: Option<Vec<u8>>,
}

fn verify_registry(app: &mut App, step: &WorkflowStep) {
    let spec = verb_registry::find(&step.verb).unwrap();
    assert_eq!(spec.name, step.verb);
    let scope = match spec.area {
        VerbArea::Iw5Bridge => PermissionScope::MutateDocument,
        VerbArea::Iw6Bridge | VerbArea::Iw7Bridge => PermissionScope::WriteOutput,
        other => panic!("{} unexpectedly dispatches to {other:?}", step.verb),
    };
    assert_eq!(spec.permission_scope, scope, "{}", step.id);
    assert_eq!(
        spec.usage.split_whitespace().count(),
        1 + step.args.len(),
        "{}",
        spec.usage
    );
    let help = app.run_script_text(&format!("help {}", step.verb)).unwrap();
    assert_eq!(
        help.queries[0].1,
        verb_registry::help(Some(&step.verb)).unwrap()
    );
}

fn run(id: &str, change: Change) -> Trace {
    let root = Project(scratch::create_dir(std::env::temp_dir(), "recipe-dataflow"));
    let mut catalog = builtin_studio_catalog();
    if let Change::Argument(step_id, index, new) = change {
        let recipe = catalog.recipes.iter_mut().find(|r| r.id == id).unwrap();
        let step = recipe.steps.iter_mut().find(|s| s.id == step_id).unwrap();
        assert_ne!(step.args[index], new);
        step.args[index] = new.into();
    }
    let recipe = catalog.recipe(id).unwrap();
    let manifest = catalog.compile_recipe_manifest(id).unwrap();
    let path = root.0.join("recipe.json");
    fs::write(&path, manifest.to_json()).unwrap();
    assert_eq!(WorkflowManifest::from_path(&path).unwrap(), manifest);

    let mut app = App::new_cpu_preview();
    app.save_project_as(&root.0.join("trace.bssession"))
        .unwrap();
    let source = install_source(&mut app, &root.0, id, change);
    if let Some(input) = &source {
        assert!(recipe.external_inputs.contains(&input.uri));
    }
    verb_registry::validate_unique(verb_registry::VERBS).unwrap();
    for step in &manifest.steps {
        verify_registry(&mut app, step);
        for uri in &step.produces {
            assert!(
                app.workspace.context.doc.db.get_by_uri(uri).is_none(),
                "pre-existing output {uri}"
            );
        }
    }
    let out = app
        .run_script_text(&format!("workflow_run \"{}\"", path.display()))
        .unwrap_or_else(|e| panic!("{id} {change:?}: {e}"));
    let summary = out.queries.last().unwrap();
    assert_eq!(summary.0, "workflow_run");
    assert_eq!(value(&summary.1, "steps") as usize, recipe.steps.len());
    let order = manifest.execution_order().unwrap();
    assert_eq!(out.queries.len(), order.len() + 1);
    let mut trace = Trace {
        outputs: BTreeMap::new(),
        source,
        lineage: None,
    };
    let db = &app.workspace.context.doc.db;
    let artifacts = root.0.join("trace_artifacts");
    for (step, (verb, reply)) in order.into_iter().zip(&out.queries) {
        assert_eq!(verb, &step.verb, "{} dispatch order", step.id);
        let declared = recipe.steps.iter().find(|s| s.id == step.id).unwrap();
        let uris: BTreeSet<_> = declared.output_bindings.values().collect();
        assert_eq!(uris, step.produces.iter().collect());
        if step.verb == "dev_asset_lineage" {
            trace.lineage = Some(verify_lineage(db, &artifacts, reply));
        }
        for uri in &step.produces {
            let output = record(db, uri);
            assert_eq!(output.uri, *uri);
            assert!(output.version > 0 && !output.payload.is_empty(), "{uri}");
            assert_eq!(output.content_hash, fnv1a_64(&output.payload), "{uri}");
            let hash = sha256_hex(&output.payload);
            if let Some(digest) = output.metadata.get("sha256") {
                assert_eq!(digest, &hash, "{uri}");
            }
            verify_output(db, &artifacts, step, reply, output);
            let inputs = dependencies(db, output);
            if matches!(change, Change::Baseline) {
                for (slot, input) in &declared.input_bindings {
                    let evidence = match inputs.get(input) {
                        Some((version, digest)) => format!("dependency v{version} {digest}"),
                        None if db.get_by_uri(input).is_some() => {
                            "asset present, no dependency recorded".into()
                        }
                        None => "no input asset or dependency recorded".into(),
                    };
                    eprintln!("{id}.{}.{slot} {input} -> {uri}: {evidence}", step.id);
                }
            }
            assert!(
                trace
                    .outputs
                    .insert(uri.clone(), (output.clone(), inputs))
                    .is_none()
            );
        }
    }
    assert_eq!(value(&summary.1, "produced") as usize, trace.outputs.len());
    if let Some(source) = &trace.source {
        assert_eq!(record(db, &source.uri), source);
    }
    trace
}

// Check the bridge's digest references against the independent AssetDb lookup,
// including companion outputs the catalog does not declare.
fn check_references(db: &AssetDb, doc: &Json, key_name: &str, digest_name: &str) {
    let refs = key(doc, key_name).as_array().unwrap();
    assert!(!refs.is_empty());
    for item in refs {
        let asset = record(db, text(item, "uri"));
        assert_eq!(
            text(item, digest_name),
            sha256_hex(&asset.payload),
            "{}",
            asset.uri
        );
    }
}

fn file_matches(artifacts: &Path, reply: &str, key: &str, output: &AssetRecord) {
    let path = artifacts.join(field(reply, key));
    assert!(
        path.canonical()
            .unwrap()
            .starts_with(artifacts.canonical().unwrap())
    );
    assert!(
        fs::read(&path).unwrap() == *output.payload,
        "{} differs from {}",
        path.display(),
        output.uri
    );
}

fn verify_plate(db: &AssetDb, step: &WorkflowStep, reply: &str) {
    let manifest = json(&record(db, field(reply, "manifest")).payload);
    let dims = key(&manifest, "solved_dims_mm").as_array().unwrap();
    assert_eq!(dims.len(), 3);
    for (actual, arg) in dims.iter().zip(&step.args[1..]) {
        assert!((actual.as_f64().unwrap() - arg.parse::<f64>().unwrap()).abs() < 1e-5);
    }
    check_references(db, &manifest, "artifacts", "sha256");

    let step_bytes = &record(db, field(reply, "step")).payload;
    let exchange = std::str::from_utf8(step_bytes).unwrap();
    let shape = live_link::studio_bridges::step_brep_summary(exchange);
    assert_eq!((shape.face_count, shape.vertex_count), (6, 8));
    let metres = step.args[1..]
        .iter()
        .map(|arg| format!("{:.6}", arg.parse::<f64>().unwrap() / 1000.0))
        .collect::<Vec<_>>()
        .join(",");
    assert!(exchange.contains(&format!("PARAMETRIC_DIMS_M=({metres})")));
    let program = cam::parse_gcode_rs274(
        std::str::from_utf8(&record(db, field(reply, "gcode")).payload).unwrap(),
    )
    .unwrap();
    assert!(program.metric_mm && program.absolute_mode && program.has_program_end);
    assert!(!program.moves.is_empty());
    assert_eq!(
        number(key(&manifest, "cam"), "motion_blocks"),
        value(reply, "motions")
    );
}

fn verify_assembly(db: &AssetDb, step: &WorkflowStep, reply: &str) {
    let report = json(&record(db, field(reply, "report")).payload);
    assert_eq!(text(&report, "assembly_name"), step.args[0]);
    check_references(db, &report, "artifacts", "sha256");
    let drawing = assemblies_drawings::parse_dxf_r12(
        std::str::from_utf8(&record(db, field(reply, "drawing")).payload).unwrap(),
    )
    .unwrap();
    assert!(!drawing.entities.is_empty());
    assert_eq!(
        drawing.entities.len(),
        number(key(&report, "drawing"), "entity_count") as usize
    );
    let csv = std::str::from_utf8(&record(db, field(reply, "bom")).payload).unwrap();
    let parts = key(key(&report, "bom"), "rows").as_array().unwrap();
    assert!(!parts.is_empty());
    for part in parts {
        assert!(csv.contains(text(part, "part_number")));
    }
    let shaft = step.args[1].parse::<f64>().unwrap();
    assert!(
        parts.iter().any(|part| key(part, "envelope_mm")
            .as_array()
            .unwrap()
            .iter()
            .any(|dim| dim.as_f64() == Some(shaft))),
        "missing {shaft} mm shaft"
    );
}

fn verify_output(
    db: &AssetDb,
    artifacts: &Path,
    step: &WorkflowStep,
    reply: &str,
    output: &AssetRecord,
) {
    let bytes = &output.payload;
    let name = &step.args[0];
    let scalar = || step.args[1].parse::<f64>().unwrap();
    match step.verb.as_str() {
        "cad_sketch_cam" => verify_plate(db, step, reply),
        "cad_assembly_bom" => verify_assembly(db, step, reply),
        "cad_fem_study" => {
            file_matches(artifacts, reply, "report", output);
            let doc = json(bytes);
            assert_eq!(text(&doc, "part_name"), name);
            let load = key(&doc, "loading_and_equilibrium");
            let tip = key(load, "tip_force_n").as_array().unwrap();
            assert_eq!(tip[2].as_f64(), Some(-scalar()));
            let cad = key(&doc, "cad");
            let revision = number(cad, "part_revision");
            let dims = ["length_mm", "width_mm", "height_mm"].map(|k| number(cad, k));
            assert!(dims.iter().all(|v| *v > 0.0));
            eprintln!(
                "FEM part revision {revision} dimensions {dims:?} mm with {} N",
                -scalar()
            );
        }
        "sim_matrix_sweep" => {
            file_matches(artifacts, reply, "report", output);
            let doc = json(bytes);
            assert_eq!(text(&doc, "study_name"), name);
            let steps = key(&doc, "steps").as_array().unwrap();
            assert_eq!(steps.len(), scalar() as usize);
            for row in steps {
                let value = number(row, "output_summary");
                assert!(value >= number(row, "output_min") && value <= number(row, "output_max"));
                assert!(number(row, "residual") >= 0.0);
            }
            eprintln!(
                "sweep parameter {} final residual {}",
                text(&doc, "param_name"),
                number(key(&doc, "stats"), "final_residual")
            );
        }
        "eda_thermal" => {
            assert_eq!(output.uri, field(reply, "manifest"));
            let doc = json(bytes);
            assert_eq!(text(&doc, "name"), name);
            let prefix = output.uri.rsplit_once('/').unwrap().0;
            let products = key(&doc, "artifacts").as_array().unwrap();
            assert!(!products.is_empty());
            for item in products {
                let uri = format!("{prefix}/{}", text(item, "file"));
                let asset = record(db, &uri);
                assert_eq!(number(item, "bytes") as usize, asset.payload.len());
                assert_eq!(text(item, "sha256"), sha256_hex(&asset.payload));
            }
            assert!(value(reply, "power_w") >= scalar());
            eprintln!(
                "thermal board total {} W peak {} C",
                field(reply, "power_w"),
                field(reply, "max_c")
            );
        }
        "sim_field_study" => {
            let doc = json(bytes);
            assert_eq!(text(&doc, "name"), name);
            assert_eq!(text(&doc, "kind"), field(reply, "kind"));
            let stats = key(&doc, "stats");
            assert!(number(stats, "max") > number(stats, "min"));
            eprintln!(
                "field {} consumed parameters {:?}",
                name,
                key(&doc, "params")
            );
        }
        "geo_terrain" => {
            assert_eq!(output.uri, field(reply, "mesh"));
            let obj = std::str::from_utf8(bytes).unwrap();
            let vertices = obj.lines().filter(|l| l.starts_with("v ")).count();
            let triangles = obj.lines().filter(|l| l.starts_with("f ")).count();
            assert!(vertices > 0 && triangles > 0);
            assert_eq!(triangles, value(reply, "triangles") as usize);
            assert_eq!(sha256_hex(bytes), field(reply, "mesh_sha256"));
            let source = record(db, &format!("geo://terrain/{name}/dem.asc"));
            let dem =
                DemGrid::from_ascii_grid(std::str::from_utf8(&source.payload).unwrap()).unwrap();
            assert!(db.dependencies(output.id).contains(&source.id));
            assert_eq!(dem.data.len(), dem.ncols * dem.nrows);
            eprintln!(
                "terrain mesh consumed {} v{} {}x{} sha256 {}",
                source.uri,
                source.version,
                dem.ncols,
                dem.nrows,
                sha256_hex(&source.payload)
            );
        }
        "dcc_lod_chain" => {
            file_matches(artifacts, reply, "manifest", output);
            let doc = json(bytes);
            assert_eq!(text(&doc, "name"), name);
            assert_eq!(number(&doc, "subdivision_level"), scalar());
            assert_eq!(
                key(&doc, "lods").as_array().unwrap().len(),
                value(reply, "lods") as usize
            );
            check_references(db, &doc, "lods", "sha256");
            eprintln!("LOD source {} {:?}", name, key(&doc, "base_shape"));
        }
        "texture_pbr_bake" => {
            let doc = json(bytes);
            assert_eq!(text(&doc, "material_name"), name);
            assert_eq!(number(&doc, "width"), scalar());
            assert_eq!(number(&doc, "height"), scalar());
            let maps = key(&doc, "maps").as_object().unwrap();
            assert_eq!(maps.len(), value(reply, "maps") as usize);
            assert!(!maps.is_empty());
            for map in maps.values() {
                let png = record(db, text(map, "uri"));
                assert_eq!(sha256_hex(&png.payload), text(map, "png_sha256"));
                let decoded = decode_png_raw(&png.payload, &DecodeLimits::standard_4k()).unwrap();
                assert_eq!(
                    (decoded.width, decoded.height),
                    (scalar() as u32, scalar() as u32)
                );
            }
        }
        "lookdev_turntable" | "image_color_sheet" => {
            let decoded = decode_png_raw(bytes, &DecodeLimits::standard_4k()).unwrap();
            assert!(
                decoded.width > 0
                    && decoded.height > 0
                    && decoded.data.windows(2).any(|p| p[0] != p[1])
            );
            if step.verb == "lookdev_turntable" {
                assert_eq!(field(reply, "contact_sheet"), output.uri);
                assert_eq!(value(reply, "angles"), scalar());
                assert_eq!(output.metadata["angles"], step.args[1]);
            } else {
                file_matches(artifacts, reply, "png", output);
                let report = json(&fs::read(artifacts.join(field(reply, "report"))).unwrap());
                assert_eq!(
                    number(key(&report, "color_pipeline"), "exposure_stops"),
                    scalar()
                );
                assert_eq!(number(&report, "width"), f64::from(decoded.width));
                assert_eq!(number(&report, "height"), f64::from(decoded.height));
                assert_eq!(sha256_hex(&decoded.data), field(reply, "pixel_sha256"));
            }
        }
        "media_mograph" => {
            let doc = json(bytes);
            assert_eq!(text(&doc, "title_text"), step.args[1]);
            assert_eq!(text(&doc, "sequence_name"), name);
            assert_eq!(number(&doc, "frame_count"), value(reply, "frames"));
            check_references(db, &doc, "keyframes", "png_sha256");
        }
        "audio_game_cues" => {
            let doc = json(bytes);
            assert_eq!(text(&doc, "name"), name);
            assert_eq!(
                number(key(&doc, "loudness_policy"), "target_lufs"),
                scalar()
            );
            let master = record(db, field(reply, "master"));
            assert_eq!(
                text(key(&doc, "master"), "sha256"),
                sha256_hex(&master.payload)
            );
            let audio = decode_wav(&master.payload, &DecodeLimits::standard_4k()).unwrap();
            assert_eq!(audio.frame_count(), number(&doc, "frames") as usize);
        }
        "audio_spectral" => {
            file_matches(artifacts, reply, "wav", output);
            let audio = decode_wav(bytes, &DecodeLimits::standard_4k()).unwrap();
            assert_eq!(audio.channels, 2);
            assert_eq!(audio.frame_count(), value(reply, "frames") as usize);
            assert!(audio.data.iter().any(|&s| s != 0));
        }
        "media_nle_delivery" => {
            file_matches(artifacts, reply, "manifest", output);
            let doc = json(bytes);
            assert_eq!(text(&doc, "name"), name);
            assert_eq!(number(key(&doc, "audio"), "target_lufs"), scalar());
            assert_eq!(
                number(key(&doc, "video"), "program_frames"),
                value(reply, "frames")
            );
            assert_eq!(
                key(&doc, "events").as_array().unwrap().len(),
                value(reply, "events") as usize
            );
        }
        "dcc_character_bundle" => {
            let rig = json(bytes);
            assert_eq!(text(&rig, "character_name"), name);
            assert_eq!(
                key(&rig, "bones").as_array().unwrap().len(),
                value(reply, "bones") as usize
            );
            let clip = json(&record(db, field(reply, "clip")).payload);
            assert_eq!(text(&clip, "rig_uri"), output.uri);
            assert_eq!(text(&clip, "rig_sha256"), sha256_hex(bytes));
            assert_eq!(
                key(&clip, "frames").as_array().unwrap().len(),
                scalar() as usize
            );
            eprintln!("character rig height {} m", number(&rig, "rest_height_m"));
        }
        "dcc_game_bundle" => {
            let game = json(bytes);
            assert_eq!(text(&game, "bundle_name"), name);
            assert_eq!(
                key(&game, "entities").as_array().unwrap().len(),
                value(reply, "entities") as usize
            );
            assert_eq!(value(reply, "ticks"), scalar());
            assert_eq!(field(reply, "bit_exact"), "true");
            eprintln!(
                "game bundle {} authored digest {:?}",
                name,
                key(&game, "authored_digest")
            );
        }
        other => panic!("missing output check for {other}"),
    }
}

// Lineage has no AssetDb output binding. Verify its two actual files and
// compare the reported input revisions with the live database independently.
fn verify_lineage(db: &AssetDb, artifacts: &Path, reply: &str) -> Vec<u8> {
    let bytes = fs::read(artifacts.join(field(reply, "json"))).unwrap();
    let doc = json(&bytes);
    let nodes = key(&doc, "nodes").as_array().unwrap();
    assert_eq!(nodes.len(), db.asset_count());
    let mut seen = BTreeSet::new();
    for node in nodes {
        let uri = text(node, "uri");
        assert!(seen.insert(uri));
        let asset = record(db, uri);
        assert_eq!(key(node, "version").as_u64(), Some(asset.version));
        assert_eq!(text(node, "sha256_hex"), sha256_hex(&asset.payload));
        assert_eq!(
            key(node, "payload_len").as_u64(),
            Some(asset.payload.len() as u64)
        );
        let dependencies: BTreeSet<_> = db.dependencies(asset.id).iter().map(|id| id.0).collect();
        let recorded: BTreeSet<_> = key(node, "dependency_ids")
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect();
        assert_eq!(dependencies, recorded, "{uri}");
    }
    let bundle = "game://bundles/hero_game/bundle_manifest.json";
    assert!(seen.contains(bundle) && seen.contains("forge://inputs/hero.char"));
    let dot = fs::read_to_string(artifacts.join(field(reply, "dot"))).unwrap();
    assert!(dot.contains("digraph") && dot.contains(bundle));
    let mut body = doc.as_object().unwrap().clone();
    body.remove("graph_sha256").unwrap();
    let wire = foundation::json::to_json_canonical(&Json::Object(body)).unwrap();
    assert_eq!(sha256_hex(wire.as_bytes()), field(reply, "graph_sha256"));
    assert_eq!(text(&doc, "graph_sha256"), field(reply, "graph_sha256"));
    bytes
}

fn compare(id: &str, baseline: &Trace, edit: Change, expected_direct: &[&str]) {
    let next = run(id, edit);
    if let Some(before) = &baseline.source {
        let after = next.source.as_ref().unwrap();
        assert_eq!(before.uri, after.uri);
        if matches!(edit, Change::Elevation | Change::CharacterHeight) {
            assert!(
                before.payload != after.payload,
                "{} must actually change",
                before.uri
            );
        } else {
            assert!(
                before.payload == after.payload,
                "unexpected input variation"
            );
        }
        eprintln!(
            "{id} {edit:?} source {} {} -> {}",
            before.uri,
            sha256_hex(&before.payload),
            sha256_hex(&after.payload)
        );
    }
    assert_eq!(
        baseline.outputs.keys().collect::<Vec<_>>(),
        next.outputs.keys().collect::<Vec<_>>()
    );
    let mut changed = BTreeSet::new();
    for (uri, (before, deps)) in &baseline.outputs {
        let (after, current) = &next.outputs[uri];
        let evidence = match (before.payload != after.payload, deps != current) {
            (false, false) => "unchanged bytes and recorded dependencies (no propagation observed)",
            (false, true) => "unchanged bytes, changed dependency revisions",
            (true, false) => "changed bytes, no change to recorded dependencies",
            (true, true) => "changed bytes and recorded dependency revisions",
        };
        if before.payload != after.payload {
            changed.insert(uri.as_str());
        }
        eprintln!(
            "{id} {edit:?} {uri}: {evidence}. v{} {} -> v{} {}",
            before.version,
            sha256_hex(&before.payload),
            after.version,
            sha256_hex(&after.payload)
        );
    }
    for uri in expected_direct {
        assert!(
            changed.contains(uri),
            "the direct argument edit {edit:?} must reach {uri}"
        );
    }
    if let Some(report) = &baseline.lineage {
        let revised = next.lineage.as_ref().unwrap();
        if matches!(edit, Change::CharacterHeight) {
            // Lineage enumerates every actual asset, including the revised
            // source. This is independent of what game packaging consumed.
            assert!(report != revised);
        }
        eprintln!(
            "{id} {edit:?} lineage {} -> {}",
            sha256_hex(report),
            sha256_hex(revised)
        );
    }
}

#[test]
fn plate_dimensions_and_force_are_separate_perturbations() {
    let base = run(CAD, Change::Baseline);
    compare(
        CAD,
        &base,
        Change::Argument("plate_cam", 1, "160"),
        &[
            "cad://sketch_cam/bracket/step",
            "cad://sketch_cam/bracket/gcode",
        ],
    );
    compare(
        CAD,
        &base,
        Change::Argument("fem_study", 1, "400"),
        &["cad://fem_bridge/bracket_fem/bracket_fem.structural_report.json"],
    );
}

#[test]
fn enclosure_geometry_and_component_power_are_separate_perturbations() {
    let base = run(PCB, Change::Baseline);
    compare(
        PCB,
        &base,
        Change::Argument("enclosure_plate", 1, "120"),
        &["cad://sketch_cam/enc_plate/step"],
    );
    compare(
        PCB,
        &base,
        Change::Argument("pcb_thermal", 1, "4.0"),
        &["eda://thermal_bridge/ctrl_board/manifest.json"],
    );
}

#[test]
fn imported_elevation_and_terrain_command_resolution_are_separate_perturbations() {
    let base = run(TERRAIN, Change::Baseline);
    compare(TERRAIN, &base, Change::Elevation, &[]);
    compare(
        TERRAIN,
        &base,
        Change::Argument("terrain", 1, "48"),
        &["geo://terrain/valley/terrain.obj"],
    );
}

#[test]
fn compare_a_rescaled_character_with_the_rig_game_package_and_lineage() {
    let base = run(CHARACTER, Change::Baseline);
    compare(CHARACTER, &base, Change::CharacterHeight, &[]);
}
