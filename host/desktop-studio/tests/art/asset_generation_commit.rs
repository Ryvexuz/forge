//! The displayed, committed and packaged assets must come from the bytes
//! approved at import. Local fixtures exercise Studio's real producer boundary.
use crate::{scratch, workspace_bin};
use foundation::path::Canonical as _;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use agent_api::asset_gen::{AssetGenArtifactKind as Kind, AssetGenJobId};
use agent_api::{JsonValue, PermissionScope, mcp::json_obj, parse_json, to_json_canonical};
use asset_db::{AssetKind, AssetRecord};
use desktop_studio::{
    DesktopStudioApp as App, VisBufferSceneSource,
    agent_stdio::{AgentGrant, AgentStdioServer},
    asset_gen::{
        AssetImportRecord, MaterialTextureSlot as Slot, SavedArtifactRef,
        StudioImportTarget as Target,
    },
    modes_ui::ModeUiAction,
    studio_shell::StudioId,
    verify_portable_game_package,
};
use foundation::sha256::sha256_hex;
use mediaio::png::{PngColorType, encode_png_raw};

const HERO: &str = "textures://hero/painted_albedo.png";
const COLORS: [[u8; 4]; 4] = [
    [31, 24, 9, 66],
    [19, 23, 117, 122],
    [0, 22, 97, 204],
    [45, 3, 142, 255],
];

fn png(first: u8) -> Vec<u8> {
    let mut pixels = COLORS;
    pixels[0][0] = first;
    encode_png_raw(2, 2, 8, &PngColorType::Rgba, pixels.as_flattened()).unwrap()
}

fn glb(x: f32) -> Vec<u8> {
    live_link::export_glb_bytes(
        "wedge",
        &[[0., 0., 0.], [x, 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        &[[0, 1, 2]],
    )
    .unwrap()
}

fn string(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        let dir = scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "generated-commit",
        );
        fs::create_dir(dir.join("producer")).unwrap();
        Self(dir.canonical().unwrap())
    }

    fn app(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.run_script_text(&format!("graph_library_dir \"{}\"", self.0.display()))
            .unwrap();
        assert_eq!(app.material_library_dir(), self.0);
        app.asset_gen_mut()
            .set_staging_dir(Some(self.0.join("asset_gen")));
        app
    }

    fn file(&self, id: &str, filename: &str, kind: Kind, bytes: &[u8]) -> SavedArtifactRef {
        let path = self.0.join("producer").join(id);
        fs::write(&path, bytes).unwrap();
        let image = matches!(kind, Kind::ImagePng | Kind::MaskPng);
        SavedArtifactRef {
            id: id.to_owned(),
            kind,
            mime_type: match kind {
                Kind::MeshGlb => "model/gltf-binary",
                Kind::MeshObj => "text/plain",
                _ => "image/png",
            }
            .to_owned(),
            filename: filename.to_owned(),
            sha256_hex: sha256_hex(bytes),
            saved_path: path,
            width: image.then_some(2),
            height: image.then_some(2),
        }
    }

    fn save_result(&self, files: &[&SavedArtifactRef]) {
        let artifacts = files
            .iter()
            .map(|file| {
                json_obj(vec![
                    ("id", string(&file.id)),
                    ("filename", string(&file.filename)),
                    ("kind", string(file.kind.as_str())),
                    ("mime_type", string(&file.mime_type)),
                    ("saved_path", string(file.saved_path.to_str().unwrap())),
                    ("sha256_hex", string(&file.sha256_hex)),
                ])
            })
            .collect();
        let body = json_obj(vec![
            ("job_id", string("set")),
            ("artifacts", JsonValue::Array(artifacts)),
        ]);
        fs::write(
            self.0.join("result.json"),
            to_json_canonical(&body).unwrap(),
        )
        .unwrap();
    }

    fn import(
        &self,
        app: &mut App,
        job: &str,
        source: &SavedArtifactRef,
        target: Target,
    ) -> Result<AssetImportRecord, String> {
        app.asset_gen_mut().import_saved_artifact(
            &AssetGenJobId::from(job),
            &self.0.join("producer"),
            source,
            target,
        )
    }

    fn texture(&self, app: &mut App) -> AssetImportRecord {
        let source = self.file("original", "tex.png", Kind::ImagePng, &png(31));
        self.import(app, "one", &source, Target::MaterialTexture)
            .unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(app: &App, uri: &str) -> Option<AssetRecord> {
    app.workspace.context.doc.db.get_by_uri(uri).cloned()
}

#[test]
fn same_name_across_jobs_can_reuse_identical_bytes_but_cannot_retarget_an_import() {
    let site = Site::new();
    let mut app = site.app();
    let first = site.texture(&mut app);
    let same = site.file("repeat", "tex.png", Kind::ImagePng, &png(31));
    let second = site
        .import(&mut app, "two", &same, Target::MaterialTexture)
        .unwrap();
    let path = first.saved_path.unwrap();
    assert_eq!(
        first.asset_uri,
        "assetdb://generated/material_texture/tex.png"
    );
    assert_eq!(first.asset_uri, second.asset_uri);
    assert_eq!(second.saved_path.as_ref(), Some(&path));
    assert_eq!(fs::read(&path).unwrap(), png(31));
    let prior = app.asset_gen().imported_assets().to_vec();
    let new = site.file("third", "tex.png", Kind::ImagePng, &png(217));
    assert!(
        site.import(&mut app, "three", &new, Target::MaterialTexture)
            .is_err()
    );
    assert_eq!(app.asset_gen().imported_assets(), prior);
    assert_eq!(fs::read(&path).unwrap(), png(31));

    // Disappearing staging files cannot release names still in the controller.
    fs::remove_file(&path).unwrap();
    assert!(
        site.import(&mut app, "three", &new, Target::MaterialTexture)
            .is_err()
    );
    assert!(!path.exists());
    assert_eq!(app.asset_gen().imported_assets(), prior);
    site.import(&mut app, "four", &same, Target::MaterialTexture)
        .unwrap();
    assert_eq!(fs::read(path).unwrap(), png(31));
}

#[test]
fn same_content_does_not_authorize_changing_the_approved_kind() {
    let site = Site::new();
    let mut app = site.app();
    let first = site.texture(&mut app);
    let mask = site.file("mask", "tex.png", Kind::MaskPng, &png(31));
    assert!(
        site.import(&mut app, "mask", &mask, Target::MaterialTexture)
            .is_err()
    );
    assert_eq!(app.asset_gen().imported_assets(), &[first]);
}

#[test]
fn an_unrelated_existing_file_is_never_truncated_or_overwritten() {
    let site = Site::new();
    let mut app = site.app();
    let dir = site.0.join("asset_gen/material_texture");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tex.png");
    let external = site.0.join("independent");
    fs::write(&external, b"keep").unwrap();
    fs::hard_link(&external, &path).unwrap();
    let candidate = site.file("first", "tex.png", Kind::ImagePng, &png(31));
    assert!(
        site.import(&mut app, "one", &candidate, Target::MaterialTexture)
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), b"keep");
    assert_eq!(fs::read(external).unwrap(), b"keep");
    assert!(app.asset_gen().imported_assets().is_empty());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn a_bad_late_digest_blocks_the_set_before_the_selected_member_is_staged() {
    let site = Site::new();
    let mut app = site.app();
    let a = site.file("one", "a.png", Kind::ImagePng, &png(31));
    let b = site.file("two", "b.png", Kind::ImagePng, &png(44));
    site.save_result(&[&a, &b]);
    let command = format!(
        "asset_gen_import_saved \"{}\" \"{}\" 0 material_texture",
        site.0.join("producer").display(),
        site.0.join("result.json").display()
    );
    fs::write(&b.saved_path, png(45)).unwrap();
    let error = app.run_script_text(&command).unwrap_err();
    assert!(error.contains("sha256"), "{error}");
    assert!(app.asset_gen().imported_assets().is_empty());
    assert!(!site.0.join("asset_gen").exists());
    fs::write(&b.saved_path, png(44)).unwrap();
    app.run_script_text(&command).unwrap();
    let imported = app.asset_gen().imported_assets();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].artifact_id, "one");
    assert_eq!(
        fs::read(imported[0].saved_path.as_ref().unwrap()).unwrap(),
        png(31)
    );
    assert!(!site.0.join("asset_gen/material_texture/b.png").exists());
}

fn verb(server: &mut AgentStdioServer, verb: &str, args: &[&str]) -> Result<(), String> {
    let params = json_obj(vec![
        ("verb", string(verb)),
        (
            "args",
            JsonValue::Array(args.iter().map(|a| string(a)).collect()),
        ),
    ]);
    let request = json_obj(vec![
        ("jsonrpc", string("2.0")),
        ("id", JsonValue::Int(7)),
        ("method", string("studio.run_verb")),
        ("params", params),
    ]);
    let reply = parse_json(
        &server
            .handle_line(&to_json_canonical(&request).unwrap())
            .unwrap(),
    )
    .unwrap();
    if reply.get("result").is_some() {
        return Ok(());
    }
    Err(reply
        .get("error")
        .unwrap()
        .get("message")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned())
}

#[test]
fn late_policy_denial_must_precede_the_first_source_read_and_import() {
    let site = Site::new();
    let a = site.file("one", "a.png", Kind::ImagePng, &png(31));
    let mut b = site.file("two", "b.png", Kind::ImagePng, &png(44));
    b.saved_path = site.0.join("outside.png");
    fs::write(&b.saved_path, png(44)).unwrap();
    site.save_result(&[&a, &b]);
    let mut grant = AgentGrant {
        out_dir: Some(site.0.clone()),
        ..AgentGrant::default()
    };
    grant.scopes.insert(PermissionScope::SceneMutate);
    let mut server = AgentStdioServer::new(grant, false);
    verb(&mut server, "project_save_as", &["sample"]).unwrap();
    #[cfg(target_os = "linux")]
    let before = {
        use std::time::{Duration, SystemTime};
        let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
        fs::File::open(&a.saved_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(past))
            .unwrap();
        fs::metadata(&a.saved_path).unwrap().accessed().unwrap()
    };
    let error = verb(
        &mut server,
        "asset_gen_import_saved",
        &["producer", "result.json", "0", "material_texture"],
    )
    .unwrap_err();
    assert!(error.contains("outside source root"), "{error}");
    assert!(!site.0.join("asset_gen").exists());
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::metadata(&a.saved_path).unwrap().accessed().unwrap(),
        before
    );

    // Correct the late denial and explicitly choose the second member.
    let b = site.file("two", "b.png", Kind::ImagePng, &png(44));
    site.save_result(&[&a, &b]);
    verb(
        &mut server,
        "asset_gen_import_saved",
        &["producer", "result.json", "1", "material_texture"],
    )
    .unwrap();
    let staged = site.0.join("asset_gen/material_texture");
    assert_eq!(fs::read(staged.join("b.png")).unwrap(), png(44));
    assert!(!staged.join("a.png").exists());
    verb(
        &mut server,
        "asset_gen_apply_material",
        &["last", "roughness"],
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn neither_staging_nor_applying_can_follow_a_swapped_directory() {
    use std::os::unix::fs::symlink;
    let site = Site::new();
    let mut app = site.app();
    let foreign = site.0.join("outside");
    fs::create_dir(&foreign).unwrap();
    let dir = site.0.join("asset_gen");
    symlink(&foreign, &dir).unwrap();
    let file = site.file("first", "tex.png", Kind::ImagePng, &png(31));
    assert!(
        site.import(&mut app, "one", &file, Target::MaterialTexture)
            .is_err()
    );
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 0);
    fs::remove_file(&dir).unwrap();
    let record = site.texture(&mut app);
    let folder = dir.join("material_texture");
    fs::rename(&folder, dir.join("original")).unwrap();
    fs::write(foreign.join("tex.png"), png(31)).unwrap();
    symlink(&foreign, &folder).unwrap();
    assert!(
        app.apply_generated_texture(&record.asset_uri, Slot::Albedo)
            .is_err()
    );
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(&record.asset_uri)
            .is_none()
    );
    assert_eq!(fs::read(foreign.join("tex.png")).unwrap(), png(31));
}

#[test]
fn stale_paint_or_invalid_hero_commit_preserves_an_existing_slot_history_and_selection() {
    for stale in [false, true] {
        let site = Site::new();
        let mut app = site.app();
        let texture = site.texture(&mut app);
        let uri = &texture.asset_uri;
        app.apply_generated_texture(uri, Slot::Roughness).unwrap();
        app.select_studio(StudioId::Dcc);
        app.workspace.context.selected_uri = Some("other://selection".into());
        let db = &mut app.workspace.context.doc.db;
        let paint = &mut app.workspace.interactive.paint;
        paint.commit_to_asset_db(db).unwrap();
        if stale {
            let old = db.get_by_uri(HERO).unwrap().clone();
            let mut bytes = old.payload.to_vec();
            bytes[0] ^= 0x5a;
            db.upsert(HERO, old.kind, bytes, old.metadata);
        } else {
            paint.width = 0;
        }
        let listener = db.subscribe("generated-texture", None);
        let old = paint.clone();
        let prior = (record(&app, HERO), record(&app, uri));
        let mode = app.workspace.active_mode;
        let selected = app.workspace.context.selected_uri.clone();
        let result = app.apply_generated_texture(uri, Slot::BaseColor);
        assert!(result.is_err(), "stale={stale}: {result:?}");
        assert!(record(&app, HERO) == prior.0, "hero record changed");
        assert_eq!(record(&app, uri), prior.1, "material slot changed");
        let paint = &app.workspace.interactive.paint;
        assert!(paint.pixels == old.pixels);
        assert!(paint.undo_stack == old.undo_stack && paint.redo_stack == old.redo_stack);
        assert_eq!(paint.stroke_count, old.stroke_count);
        assert_eq!(app.workspace.active_mode, mode);
        assert_eq!(app.workspace.context.selected_uri, selected);
        assert!(
            app.workspace
                .context
                .doc
                .db
                .drain_events(listener)
                .is_empty()
        );
    }
}

#[test]
fn identical_png_may_rebind_a_slot_but_not_replace_an_unrelated_asset() {
    let site = Site::new();
    let mut app = site.app();
    let texture = site.texture(&mut app);
    let uri = &texture.asset_uri;
    let old = app.workspace.interactive.paint.pixels.clone();
    app.apply_generated_texture(uri, Slot::BaseColor).unwrap();
    let applied = record(&app, uri).unwrap();
    assert_eq!(applied.payload.as_slice(), COLORS.as_flattened());
    assert_eq!(applied.metadata["slot"], "base_color");
    assert_eq!(app.workspace.interactive.paint.pixels[0], COLORS[0]);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert!(app.workspace.interactive.paint.pixels == old);
    app.apply_generated_texture(uri, Slot::Roughness).unwrap();
    assert_eq!(record(&app, uri).unwrap().metadata["slot"], "roughness");
    let db = &mut app.workspace.context.doc.db;
    db.upsert(
        uri,
        AssetKind::Texture,
        b"someone else".to_vec(),
        BTreeMap::new(),
    );
    let other = record(&app, uri);
    assert!(app.apply_generated_texture(uri, Slot::Normal).is_err());
    assert_eq!(record(&app, uri), other);
}

#[test]
fn a_generated_glb_drives_the_display_database_and_packaged_mesh_from_the_same_bytes() {
    let site = Site::new();
    let mut app = site.app();
    let original = glb(2.);
    let file = site.file("wedge", "wedge.glb", Kind::MeshGlb, &original);
    let imported = site
        .import(&mut app, "scene", &file, Target::DccScene)
        .unwrap();
    let uri = &imported.asset_uri;
    let mut reference = App::new_cpu_preview();
    reference.load_glb_from_path(&file.saved_path).unwrap();
    app.apply_generated_mesh(uri).unwrap();
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert_eq!(
        format!("{:?}", app.imported_dag),
        format!("{:?}", reference.imported_dag)
    );
    assert!(app.imported_glb_report().is_some());
    let published = record(&app, uri).unwrap();
    assert_eq!(published.payload.as_slice(), original);
    assert_eq!(published.metadata["sha256"], sha256_hex(&original));
    let staged = imported.saved_path.unwrap();
    fs::write(&staged, glb(9.)).unwrap();
    assert!(app.apply_generated_mesh(uri).is_err());
    assert_eq!(record(&app, uri), Some(published));
    let package = site.0.join("package");
    workspace_bin::build("game-runtime", "broadsword-game");
    app.export_portable_game_package(&package, None).unwrap();
    verify_portable_game_package(&package).unwrap();
    assert_eq!(
        fs::read(package.join("assets/hero_character.glb")).unwrap(),
        original
    );
}
