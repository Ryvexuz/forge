//! A model-only project must open with its own artwork in a reused Studio.
use crate::scratch;

use std::{collections::BTreeMap, fs, path::PathBuf};

use asset_db::AssetKind;
use desktop_studio::{
    DesktopStudioApp as App, StudioDoc, StudioSessionData, modes_ui::ModeUiAction as Action,
    project_docs::artifact_index, studio_shell::StudioId, win32_host::HostEvent,
};

const SOURCE: &str = "textures://hero/painted_albedo.png";
const PREVIEW: &str = "dcc://hero/albedo_preview";
const INDEPENDENT: &str = "local://unrelated/keep";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "artwork-session",
        ))
    }

    fn building(&self, hidden: bool) -> PathBuf {
        let mut app = App::new_cpu_preview();
        app.run_script_text("model_new\nmodel_set floors 2")
            .unwrap();
        if hidden {
            app.run_script_text("model_hide").unwrap();
        }
        let project = app.capture_project().unwrap();
        assert!(!project.is_settings_only());
        assert!(project.to_text().contains("schema=model_scene_v1"));
        assert!(!project.to_text().contains("material=hero/base_color"));
        app.save_project_as(&self.0.join("building.bssession"))
            .unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn paint(app: &mut App) {
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Action::ImagePaintStart { u: 0.3, v: 0.7 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_some());
    assert!(!app.workspace.interactive.paint.undo_stack.is_empty());
}

#[test]
fn in_place_load_matches_fresh_open_and_does_not_save_old_paint_into_the_model() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut fresh = App::new_cpu_preview();
    fresh.open_project(&model).unwrap();
    let expected = fresh.capture_project().unwrap();
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    let saved = app
        .save_project_as(&folder.0.join("paint.bssession"))
        .unwrap();
    let original = fs::read(&saved).unwrap();
    let generation = app.material_generation;
    app.workspace.context.doc.db.upsert(
        INDEPENDENT,
        AssetKind::Generic,
        b"keep".to_vec(),
        BTreeMap::new(),
    );
    app.load_session_from_path(&model).unwrap();
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_none());
    assert_eq!(app.material_generation, generation + 1);
    assert_eq!(
        app.workspace.context.selected_uri,
        fresh.workspace.context.selected_uri
    );
    let canvas = &app.workspace.interactive.paint;
    assert!(canvas.pixels == fresh.workspace.interactive.paint.pixels);
    assert_eq!(canvas.stroke_count, 0);
    assert!(canvas.undo_stack.is_empty() && canvas.redo_stack.is_empty());
    assert!(app.capture_project().unwrap() == expected);
    assert!(!app.dirty_documents().contains(&StudioDoc::Material));
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(INDEPENDENT)
            .unwrap()
            .payload
            .as_slice(),
        b"keep"
    );
    app.save_project().unwrap();
    assert!(StudioSessionData::load_from_path(&model).unwrap() == expected);
    assert_eq!(fs::read(&saved).unwrap(), original);
    app.load_session_from_path(&saved).unwrap();
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_some());
    assert!(!app.workspace.interactive.paint.undo_stack.is_empty());
}

#[test]
fn a_model_without_material_retires_the_graph_preview_and_can_bind_anew() {
    let folder = Folder::new();
    let model = folder.building(true);
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Action::ImageApplyProcGraph)
        .unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    app.load_hero_mesh_to_visbuffer().unwrap();
    assert!(app.hero_mesh_active);
    assert!(app.workspace.context.doc.db.get_by_uri(PREVIEW).is_some());
    app.save_project_as(&folder.0.join("graph.bssession"))
        .unwrap();
    app.load_session_from_path(&model).unwrap();
    assert!(!app.hero_mesh_active);
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_none());
    assert!(app.workspace.context.doc.db.get_by_uri(PREVIEW).is_none());
    app.step_and_render().unwrap();
    assert!(
        app.workspace
            .interactive
            .paint
            .dcc_preview_error()
            .is_none()
    );
    let mut fresh = App::new_cpu_preview();
    fresh.open_project(&model).unwrap();
    assert!(app.capture_project().unwrap() == fresh.capture_project().unwrap());
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    paint(&mut app);
    let db = &app.workspace.context.doc.db;
    let source = db.get_by_uri(SOURCE).unwrap();
    let preview = db.get_by_uri(PREVIEW).unwrap();
    assert!(db.dependencies(preview.id).contains(&source.id));
    assert!(preview.payload == source.payload);
    assert_eq!(
        preview.metadata["source_generation"],
        app.material_generation.to_string()
    );
}

#[test]
fn unsaved_artwork_blocks_quick_script_and_direct_replacement() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut app = App::new_cpu_preview();
    let plain = app.load_session_from_path(&model).unwrap();
    paint(&mut app);
    let artwork = app.capture_project().unwrap();
    let generation = app.material_generation;
    assert!(app.dirty_documents().contains(&StudioDoc::Material));
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert!(
        app.mode_status.contains("Save your artwork"),
        "{}",
        app.mode_status
    );
    for error in [
        app.run_script_text(&format!("load_session \"{}\"", model.display()))
            .unwrap_err(),
        app.apply_session(&plain).unwrap_err(),
    ] {
        assert!(error.contains("Save your artwork"), "{error}");
    }
    assert!(app.capture_project().unwrap() == artwork);
    assert_eq!(app.material_generation, generation);
    assert!(app.dirty_documents().contains(&StudioDoc::Material));
    assert!(app.workspace.interactive.paint.undo());
}

#[test]
fn legacy_settings_keep_the_canvas_and_its_unsaved_status() {
    let folder = Folder::new();
    let model = folder.building(false);
    let legacy = folder.0.join("legacy.bssession");
    fs::write(&legacy, "BSSESSION 1\nstudio=0\naudio_bpm=152\n").unwrap();
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    let before = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(SOURCE)
        .unwrap()
        .clone();
    let generation = app.material_generation;
    assert!(
        app.load_session_from_path(&legacy)
            .unwrap()
            .is_settings_only()
    );
    assert_eq!(app.workspace.interactive.audio.bpm, 152.0);
    assert_eq!(app.material_generation, generation);
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE) == Some(&before));
    assert!(app.dirty_documents().contains(&StudioDoc::Material));
    assert!(app.load_session_from_path(&model).is_err());
    assert_eq!(app.project_path(), Some(legacy));
    assert!(app.workspace.interactive.paint.undo());
}

#[test]
fn failed_document_validation_preserves_saved_artwork_and_undo() {
    let folder = Folder::new();
    let mut broken = StudioSessionData::load_from_path(&folder.building(false)).unwrap();
    broken
        .set_studio_doc(artifact_index::DOC_KEY, "{}".into())
        .unwrap();
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    let saved = app
        .save_project_as(&folder.0.join("paint.bssession"))
        .unwrap();
    let before = app.capture_project().unwrap();
    let generation = app.material_generation;
    let error = app.apply_session(&broken).unwrap_err();
    assert!(error.contains("artifact_index"), "{error}");
    assert!(app.capture_project().unwrap() == before);
    assert_eq!(app.material_generation, generation);
    assert_eq!(app.project_path(), Some(saved));
    assert!(!app.dirty_documents().contains(&StudioDoc::Material));
    assert!(app.workspace.interactive.paint.undo());
}

#[test]
fn saving_a_standalone_copy_leaves_the_open_projects_artwork_protected() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut app = App::new_cpu_preview();
    let active = app
        .save_project_as(&folder.0.join("active.bssession"))
        .unwrap();
    paint(&mut app);
    let artwork = app.capture_project().unwrap();
    let copy = folder.0.join("copy.bssession");
    app.save_session_to_path(&copy).unwrap();
    assert!(StudioSessionData::load_from_path(&copy).unwrap() == artwork);
    let error = app.load_session_from_path(&model).unwrap_err();
    assert!(error.contains("Save your artwork"), "{error}");
    assert_eq!(app.project_path(), Some(active));
    assert!(app.capture_project().unwrap() == artwork);
    assert!(app.dirty_documents().contains(&StudioDoc::Material));
    app.save_project().unwrap();
    app.load_session_from_path(&model).unwrap();
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_none());
}

#[test]
fn an_uncommitted_stroke_is_neither_consumed_nor_lost_on_direct_install() {
    let folder = Folder::new();
    let model = StudioSessionData::load_from_path(&folder.building(false)).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Action::ImagePaintStart { u: 0.2, v: 0.4 })
        .unwrap();
    let canvas = app.workspace.interactive.paint.pixels.clone();
    assert!(app.workspace.interactive.paint.has_pending_commit());
    let error = app.apply_session(&model).unwrap_err();
    assert!(error.contains("Save your artwork"), "{error}");
    assert!(app.workspace.interactive.paint.has_pending_commit());
    assert!(app.workspace.interactive.paint.pixels == canvas);
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let source = app.workspace.context.doc.db.get_by_uri(SOURCE).unwrap();
    assert!(source.payload.as_slice() == canvas.as_flattened());
}

#[test]
fn a_model_does_not_need_the_previous_projects_linked_graph_library() {
    let artwork = Folder::new();
    let other = Folder::new();
    let model = other.building(true);
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&artwork.0);
    fs::write(artwork.0.join("tint.bsg"),
        "schema=1\nkind=subgraph\nnodes\n0,image.solid,0,0,width=64;height=64;value=0.25\nedges\nexports\nout_0_out,0.out,out\n"
    ).unwrap();
    app.run_script_text(
        "graph_new\ngraph_add image.solid 0 0 0.1\ngraph_add image.blend 400 0 1.0\n\
         graph_connect 0 1 a\ngraph_group_insert tint 200 0\ngraph_connect 2 out_0_out 1 b\ngraph_assign 1 0",
    ).unwrap();
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("asset/tint.bsg")
    );
    let saved = app
        .save_project_as(&artwork.0.join("graph.bssession"))
        .unwrap();
    app.load_session_from_path(&model).unwrap();
    assert!(app.workspace.context.doc.db.get_by_uri(SOURCE).is_none());
    assert!(!other.0.join("tint.bsg").exists());
    assert!(!app.hero_mesh_active);
    app.load_session_from_path(&saved).unwrap();
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .contains("asset/tint.bsg")
    );
}

#[test]
fn existing_exports_and_an_unrelated_preview_record_are_not_disposable() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut app = App::new_cpu_preview();
    app.place_entity_at_norm(0.5, 0.5, live_link::level::LevelEntityKind::Crystal)
        .expect("place a crystal");
    let level = app
        .export_level_to_path(&folder.0.join("terrain.bslevel"))
        .unwrap();
    paint(&mut app);
    let png = folder.0.join("saved.png");
    let glb = folder.0.join("saved.glb");
    app.export_image_png_to_path(&png).unwrap();
    app.export_dcc_hero_glb(&glb).unwrap();
    app.save_project_as(&folder.0.join("art.bssession"))
        .unwrap();
    let db = &mut app.workspace.context.doc.db;
    db.upsert(
        PREVIEW,
        AssetKind::Generic,
        b"independent".to_vec(),
        BTreeMap::new(),
    );
    let kept = [
        PREVIEW,
        "exports://hero/painted_albedo.png",
        "dcc://hero/character_rig.glb",
    ]
    .map(|uri| db.get_by_uri(uri).unwrap().clone());
    app.load_session_from_path(&model).unwrap();
    let db = &app.workspace.context.doc.db;
    assert!(db.get_by_uri(SOURCE).is_none());
    for record in &kept {
        assert!(
            db.get_by_uri(&record.uri) == Some(record),
            "lost {}",
            record.uri
        );
    }
    assert!(fs::read(png).unwrap() == *kept[1].payload);
    assert!(fs::read(glb).unwrap() == *kept[2].payload);
    assert_eq!(app.placed_entities, level.entities);
}

#[test]
fn retained_asset_dependencies_survive_a_refused_artwork_removal() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    let saved = app
        .save_project_as(&folder.0.join("art.bssession"))
        .unwrap();
    let snapshot = app.capture_project().unwrap();
    let db = &mut app.workspace.context.doc.db;
    let external = db.upsert(
        INDEPENDENT,
        AssetKind::Generic,
        b"keep".to_vec(),
        BTreeMap::new(),
    );
    let source = db.get_by_uri(SOURCE).unwrap().id;
    let preview = db.get_by_uri(PREVIEW).unwrap().id;
    for input in [source, preview] {
        app.workspace
            .context
            .doc
            .db
            .add_dependency(external, input)
            .unwrap();
        let error = app.load_session_from_path(&model).unwrap_err();
        assert!(error.contains(INDEPENDENT), "{error}");
        assert_eq!(app.project_path().as_ref(), Some(&saved));
        assert!(app.capture_project().unwrap() == snapshot);
        let db = &mut app.workspace.context.doc.db;
        assert_eq!(db.dependencies(external), [input]);
        assert!(db.dependencies(preview).contains(&source));
        assert!(db.remove_dependency(external, input));
    }
    app.load_session_from_path(&model).unwrap();
    let db = &app.workspace.context.doc.db;
    assert!(db.get(source).is_none() && db.get(preview).is_none());
    assert!(db.get(external).is_some());
}

#[test]
fn a_material_with_stored_provenance_is_not_silently_discarded() {
    let folder = Folder::new();
    let model = folder.building(false);
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    let db = &mut app.workspace.context.doc.db;
    let source = db.get_by_uri(SOURCE).unwrap().id;
    let origin =
        asset_db::ProvenanceRecord::new("editor", "1", "authored", vec![], BTreeMap::new());
    db.set_provenance(source, origin.clone()).unwrap();
    app.save_project_as(&folder.0.join("art.bssession"))
        .unwrap();
    let error = app.load_session_from_path(&model).unwrap_err();
    assert!(error.contains("provenance"), "{error}");
    assert_eq!(
        app.workspace.context.doc.db.provenance(source),
        Some(&origin)
    );
}

#[test]
fn settings_preserve_preview_bindings_and_a_new_model_retires_them_once() {
    fn dcc_subscriptions(app: &App) -> usize {
        let db = &app.workspace.context.doc.db;
        (0..)
            .map_while(|i| db.subscriber_name(asset_db::SubscriberId(i)))
            .filter(|name| *name == "DCC hero albedo")
            .count()
    }
    let folder = Folder::new();
    let model = folder.building(true);
    let legacy = folder.0.join("legacy.bssession");
    fs::write(&legacy, "BSSESSION 1\nstudio=0\naudio_bpm=152\n").unwrap();
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Action::ImageToggleGamePreview)
        .unwrap();
    app.step_and_render().unwrap();
    assert!(app.game_preview().unwrap().material().is_some());
    app.save_project_as(&folder.0.join("paint.bssession"))
        .unwrap();
    let generation = app.material_generation;
    let preview = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(PREVIEW)
        .unwrap()
        .clone();
    assert_eq!(dcc_subscriptions(&app), 1);
    app.load_session_from_path(&legacy).unwrap();
    assert_eq!(generation, app.material_generation);
    assert!(app.workspace.context.doc.db.get_by_uri(PREVIEW) == Some(&preview));
    assert_eq!(dcc_subscriptions(&app), 1);
    let observer = app.workspace.context.doc.db.subscribe("document", None);
    app.load_session_from_path(&model).unwrap();
    assert!(
        app.game_preview()
            .is_none_or(|preview| preview.material().is_none())
    );
    assert_eq!(app.material_generation, generation + 1);
    let events = app.workspace.context.doc.db.drain_events(observer);
    assert!(events.iter().any(|event| event.uri == SOURCE));
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    assert_eq!(dcc_subscriptions(&app), 1);
    assert!(
        app.workspace
            .interactive
            .paint
            .dcc_preview_error()
            .is_none()
    );
}

#[test]
fn generation_exhaustion_cannot_partially_remove_the_current_canvas() {
    let folder = Folder::new();
    let model = folder.building(true);
    let mut app = App::new_cpu_preview();
    paint(&mut app);
    let saved = app
        .save_project_as(&folder.0.join("art.bssession"))
        .unwrap();
    let snapshot = app.capture_project().unwrap();
    app.material_generation = u64::MAX;
    let error = app.load_session_from_path(&model).unwrap_err();
    assert!(error.contains("generation exhausted"), "{error}");
    assert_eq!(app.project_path(), Some(saved));
    assert!(app.capture_project().unwrap() == snapshot);
    assert_eq!(app.material_generation, u64::MAX);
    assert!(app.workspace.interactive.paint.undo());
}
