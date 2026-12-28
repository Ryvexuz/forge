//! Direct image and DCC exports separate legitimate paint edits from file
//! publication. Read the actual base-color material from each exported GLB.
use crate::scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use asset_db::{AssetDb, AssetRecord};
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction,
    path_requests::{PathRequestKind as Kind, PathRequestOutcome as Outcome, PathRequestPhase},
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use scene::gltf::import_glb;

const SOURCE: &str = "textures://hero/painted_albedo.png";
const PNG: &str = "exports://hero/painted_albedo.png";
const GLB: &str = "dcc://hero/character_rig.glb";
const BOTH: [Kind; 2] = [Kind::ExportImagePng, Kind::ExportDccHeroGlb];

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "art-export"))
    }

    fn path(&self, name: &str, kind: Kind) -> PathBuf {
        self.0.join(name).with_extension(match kind {
            Kind::ExportImagePng => "png",
            Kind::ExportDccHeroGlb => "glb",
            _ => unreachable!(),
        })
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record<'a>(app: &'a App, uri: &str) -> &'a AssetRecord {
    app.workspace.context.doc.db.get_by_uri(uri).unwrap()
}

fn same_db(app: &App, before: &AssetDb) {
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.asset_count(), before.asset_count());
    for existing in before.records() {
        assert_eq!(db.get(existing.id), Some(existing));
        assert_eq!(
            db.dependencies(existing.id),
            before.dependencies(existing.id)
        );
        assert_eq!(db.provenance(existing.id), before.provenance(existing.id));
    }
}

fn direct(app: &mut App, kind: Kind, path: &Path) -> Result<usize, String> {
    match kind {
        Kind::ExportImagePng => app.export_image_png_to_path(path).map(|(_, len)| len),
        Kind::ExportDccHeroGlb => app.export_dcc_hero_glb(path),
        _ => unreachable!(),
    }
}

fn fail_late(app: &mut App, folder: &Folder, kind: Kind) {
    // The sibling staging file is valid. Renaming it to a filename with
    // an embedded NUL is refused on every platform, even with elevated access.
    let target = folder.path("cannot-publish\0", kind);
    let err = direct(app, kind, &target).unwrap_err();
    assert!(err.contains("Failed to write"), "{err}");
}

fn verify(app: &App, kind: Kind, path: &Path, expected: &[u8]) {
    let source = record(app, SOURCE);
    assert_eq!(source.payload.as_slice(), expected);
    let pin = app
        .workspace
        .context
        .doc
        .db
        .source_revision(source.id)
        .unwrap();
    let file = fs::read(path).unwrap();
    let (uri, png) = match kind {
        Kind::ExportImagePng => {
            assert_eq!(app.workspace.interactive.paint.last_png_bytes, file.len());
            (PNG, file.clone())
        }
        Kind::ExportDccHeroGlb => {
            let doc = import_glb(&file).unwrap();
            let material = doc.meshes[0].primitives[0].material.expect("hero material");
            let texture = doc.materials[material]
                .base_color_texture
                .expect("base color");
            let image = doc.textures[texture.index].expect("embedded albedo");
            (GLB, doc.images[image].data.read().unwrap().to_vec())
        }
        _ => unreachable!(),
    };
    let output = record(app, uri);
    assert_eq!(output.payload.as_slice(), file.as_slice());
    assert_eq!(output.metadata["source_uri"], SOURCE);
    assert_eq!(output.metadata["source_id"], source.id.0.to_string());
    assert_eq!(
        output.metadata["source_version"],
        source.version.to_string()
    );
    assert_eq!(output.metadata["source_sha256"], pin.payload_sha256);
    assert_eq!(
        output.metadata["source_manifest_sha256"],
        pin.manifest_sha256
    );
    let image = decode_png_raw(&png, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((image.width, image.height, image.bit_depth), (64, 64, 8));
    assert_eq!(image.data.as_slice(), expected);
}

fn blank_failure(kind: Kind) {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    let db = &mut app.workspace.context.doc.db;
    assert!(db.get_by_uri(SOURCE).is_none());
    let observer = db.subscribe("failed export", None);
    let before = db.clone();
    let mode = app.workspace.active_mode;
    let status = app.mode_status.clone();
    let selection = app.workspace.context.selected_uri.clone();
    let paint = app.workspace.interactive.paint.clone();
    let dirty = app.project_is_dirty();
    fail_late(&mut app, &folder, kind);

    same_db(&app, &before);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .drain_events(observer)
            .is_empty()
    );
    assert_eq!(app.workspace.active_mode, mode);
    assert_eq!(app.mode_status, status);
    assert_eq!(app.workspace.context.selected_uri, selection);
    assert_eq!(app.workspace.interactive.paint.pixels, paint.pixels);
    assert_eq!(
        app.workspace.interactive.paint.last_png_bytes,
        paint.last_png_bytes
    );
    assert_eq!(app.project_is_dirty(), dirty);
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
}

#[test]
fn failed_first_png_creates_no_default_source_preview_or_export() {
    blank_failure(Kind::ExportImagePng);
}

#[test]
fn failed_first_glb_creates_no_default_source_preview_or_export() {
    blank_failure(Kind::ExportDccHeroGlb);
}

#[test]
fn a_late_failure_commits_a_real_stroke_once_but_preserves_both_prior_outputs() {
    for kind in BOTH {
        let folder = Folder::new();
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        for output in BOTH {
            direct(&mut app, output, &folder.path("hero", output)).unwrap();
        }
        let old_png = record(&app, PNG).clone();
        let old_glb = record(&app, GLB).clone();
        let source_version = record(&app, SOURCE).version;
        let old_len = app.workspace.interactive.paint.last_png_bytes;
        let observer = app.workspace.context.doc.db.subscribe("edits", None);
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.1, v: 0.9 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        let edited = app.workspace.interactive.paint.pixels.clone();
        assert_ne!(
            edited.as_flattened(),
            record(&app, SOURCE).payload.as_slice()
        );
        let selection = app.workspace.context.selected_uri.clone();
        fail_late(&mut app, &folder, kind);

        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(app.workspace.interactive.paint.pixels, edited);
        assert_eq!(
            record(&app, SOURCE).payload.as_slice(),
            edited.as_flattened()
        );
        assert_eq!(record(&app, SOURCE).version, source_version + 1);
        assert_eq!(app.workspace.context.selected_uri, selection);
        assert_eq!(app.workspace.interactive.paint.last_png_bytes, old_len);
        assert_eq!(record(&app, PNG), &old_png);
        assert_eq!(record(&app, GLB), &old_glb);
        assert_eq!(
            fs::read(folder.0.join("hero.png")).unwrap(),
            *old_png.payload
        );
        assert_eq!(
            fs::read(folder.0.join("hero.glb")).unwrap(),
            *old_glb.payload
        );
        let events = app.workspace.context.doc.db.drain_events(observer);
        assert_eq!(events.iter().filter(|e| e.uri == SOURCE).count(), 1);
        assert!(events.iter().all(|e| e.uri != PNG && e.uri != GLB));

        for output in BOTH {
            let path = folder.path("hero", output);
            let bytes = direct(&mut app, output, &path).unwrap();
            assert_eq!(bytes, fs::read(&path).unwrap().len());
            verify(&app, output, &path, edited.as_flattened());
        }
        assert_eq!(record(&app, SOURCE).version, source_version + 1);
        assert_eq!(record(&app, PNG).version, old_png.version + 1);
        assert_eq!(record(&app, GLB).version, old_glb.version + 1);
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 2);
    }
}

#[test]
fn direct_glb_uses_the_active_layer_edit_even_when_exporting_before_png() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ModeUiAction::ImageCommitAssetDb)
        .unwrap();
    let old_source = record(&app, SOURCE).clone();
    app.workspace.interactive.ensure_image_doc(64, 64).unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.6, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
    let expected = doc.composite_rgba8().unwrap();
    assert_ne!(old_source.payload.as_slice(), expected);
    let undo = doc.undo_len();
    fail_late(&mut app, &folder, Kind::ExportDccHeroGlb);
    assert_eq!(record(&app, SOURCE).version, old_source.version + 1);
    assert_eq!(record(&app, SOURCE).payload.as_slice(), expected);
    assert_eq!(
        app.workspace.interactive.paint.pixels.as_flattened(),
        expected
    );
    assert!(app.workspace.context.doc.db.get_by_uri(GLB).is_none());

    for kind in [Kind::ExportDccHeroGlb, Kind::ExportImagePng] {
        let path = folder.path("layers", kind);
        direct(&mut app, kind, &path).unwrap();
        verify(&app, kind, &path, &expected);
    }
    assert_eq!(record(&app, SOURCE).version, old_source.version + 1);
    let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
    assert_eq!(doc.composite_rgba8().unwrap(), expected);
    assert_eq!(doc.undo_len(), undo);
}

#[test]
fn prompts_stay_editable_after_late_failure_and_require_confirmation_for_a_competitor() {
    for kind in BOTH {
        let folder = Folder::new();
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Cad);
        let before = app.workspace.context.doc.db.clone();
        let selection = app.workspace.context.selected_uri.clone();
        let mode = app.workspace.active_mode;
        let expected = app.workspace.interactive.paint.pixels.clone();
        let long = folder.path(&"x".repeat(1024), kind);
        app.open_path_request(kind, long.display().to_string());
        let err = app.submit_path_request().unwrap_err();
        assert!(err.contains("Failed to write"), "{err}");
        assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
        assert_eq!(app.mode_status, err);
        assert_eq!(app.workspace.active_mode, mode);
        assert_eq!(app.workspace.context.selected_uri, selection);
        same_db(&app, &before);
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);

        let path = folder.path("retry", kind);
        app.path_requests.set_text(path.display().to_string());
        fs::write(&path, b"another writer").unwrap();
        assert!(matches!(
            app.submit_path_request().unwrap(),
            Outcome::NeedsOverwriteConfirmation { .. }
        ));
        assert_eq!(fs::read(&path).unwrap(), b"another writer");
        same_db(&app, &before);
        assert_eq!(app.confirm_path_overwrite().unwrap(), path);
        assert!(!app.path_requests.is_active());
        verify(&app, kind, &path, expected.as_flattened());
    }
}

#[test]
fn loaded_authored_paint_is_the_same_in_standalone_png_and_glb_base_color() {
    let folder = Folder::new();
    let path = folder.0.join("hero.bssession");
    let mut author = App::new_cpu_preview();
    author.select_studio(StudioId::ImageTexture);
    author
        .execute_mode_ui_action(ModeUiAction::ImageApplyProcGraph)
        .unwrap();
    author
        .execute_mode_ui_action(ModeUiAction::ImageCycleColor)
        .unwrap();
    author
        .execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.3, v: 0.7 })
        .unwrap();
    author.handle_event(HostEvent::ViewportPointerUp).unwrap();
    author.save_project_as(&path).unwrap();
    let expected = author.workspace.interactive.paint.pixels.clone();
    let bytes = fs::read(&path).unwrap();
    drop(author);

    let mut app = App::new_cpu_preview();
    app.open_project_checked(&path).unwrap();
    let source = record(&app, SOURCE).clone();
    assert_eq!(source.payload.as_slice(), expected.as_flattened());
    let dirty = app.project_is_dirty();
    for kind in [Kind::ExportDccHeroGlb, Kind::ExportImagePng] {
        let output = folder.path("loaded", kind);
        direct(&mut app, kind, &output).unwrap();
        verify(&app, kind, &output, expected.as_flattened());
    }
    assert_eq!(record(&app, SOURCE), &source);
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(app.project_is_dirty(), dirty);
}

#[test]
fn a_changed_source_blocks_both_layer_exports_without_losing_either_edit() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ModeUiAction::ImageCommitAssetDb)
        .unwrap();
    app.workspace.interactive.ensure_image_doc(64, 64).unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.3, v: 0.1 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let layered = app
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .unwrap()
        .composite_rgba8()
        .unwrap();
    let source = record(&app, SOURCE).clone();
    let mut external = source.payload.to_vec();
    external[0] ^= 1;
    app.workspace
        .context
        .doc
        .db
        .upsert(SOURCE, source.kind, external, source.metadata);
    let before = app.workspace.context.doc.db.clone();
    for kind in BOTH {
        let err = direct(&mut app, kind, &folder.path("stale", kind)).unwrap_err();
        assert!(err.contains("source changed"), "{err}");
        same_db(&app, &before);
        assert_eq!(
            app.workspace.interactive.paint.pixels.as_flattened(),
            source.payload.as_slice()
        );
        let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
        assert_eq!(doc.composite_rgba8().unwrap(), layered);
    }
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
}
