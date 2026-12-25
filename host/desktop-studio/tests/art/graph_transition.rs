//! Pending scalar edits, image drafts and the revision behind a linked-group scan.
use foundation::path::Canonical as _;
use crate::scratch;

use desktop_studio::DesktopStudioApp as App;
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "graph-transition",
        ))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn query(app: &mut App, command: &str) -> String {
    app.run_script_text(command).unwrap().queries.remove(0).1
}

const MATH: &str = "math_graph_new\nmath_graph_add math.constant 2.5\nmath_graph_export area 0";
const DRAFT: &str = "graph_new\ngraph_group_insert outer 0 0\ngraph_add image.solid 0 100 0.2\ngraph_add image.blend 200 0 0.0\ngraph_connect 0 2 a\ngraph_connect 1 2 b";

fn library(dir: &Path, value: &str) {
    fs::write(dir.join("inner.bsg"), format!("schema=1\nkind=subgraph\nnodes\n0,image.solid,0,0,width=64;height=64;value={value}\nedges\nexports\nout_0_out,0.out,out\n")).unwrap();
    fs::write(dir.join("outer.bsg"), "schema=1\nkind=subgraph\nnodes\n0,asset/inner.bsg,0,0,instance=0\nedges\nexports\nout_0_out,0.out_0_out,out\n").unwrap();
}

fn linked_draft(folder: &Folder) -> App {
    library(&folder.0, "0.25");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&folder.0);
    app.run_script_text(DRAFT).unwrap();
    app
}

fn needs_scan(app: &mut App) {
    let error = app.run_script_text("graph_linked_stale").unwrap_err();
    assert!(error.contains("graph_linked_scan"), "{error}");
}

#[test]
fn staged_math_and_dirty_math_have_distinct_lifetimes() {
    let mut app = App::new_cpu_preview();
    app.run_script_text("math_graph_new\nmath_graph_close")
        .unwrap();
    app.run_script_text(MATH).unwrap();
    let saved = query(&mut app, "query math_graph");
    app.run_script_text("math_graph_save\nmath_graph_close\nmath_graph_open")
        .unwrap();
    assert_eq!(query(&mut app, "query math_graph"), saved);
    assert!(!app.unsaved_documents().contains(&"Math graph"));
    app.run_script_text("math_graph_set 0 value 7").unwrap();
    let pending = query(&mut app, "query math_graph");
    assert_ne!(pending, saved);
    for cmd in [
        "math_graph_new",
        "graph_new kind=math",
        "math_graph_open",
        "math_graph_close",
    ] {
        let error = app.run_script_text(cmd).unwrap_err();
        assert!(error.contains("math_graph_save"), "{cmd}: {error}");
        assert_eq!(query(&mut app, "query math_graph"), pending);
        assert_eq!(
            app.project_doc("math_graph").as_deref(),
            Some(saved.as_str())
        );
    }
    app.run_script_text("math_graph_set 0 value 2.5\nmath_graph_close\nmath_graph_open")
        .unwrap();
    assert_eq!(query(&mut app, "math_graph_eval"), "area:2.5");
}

#[test]
fn unsaved_math_refuses_project_transitions_until_explicitly_saved() {
    let root = Folder::new();
    let target = root.0.join("other.bssession");
    App::new_cpu_preview().save_project_as(&target).unwrap();
    let mut app = App::new_cpu_preview();
    app.run_script_text(MATH).unwrap();
    let pending = query(&mut app, "query math_graph");
    assert!(app.unsaved_documents().contains(&"Math graph"));
    assert!(app.new_project().unwrap_err().contains("Math graph"));
    assert!(
        app.open_project(&target)
            .unwrap_err()
            .contains("Math graph")
    );
    assert_eq!(query(&mut app, "query math_graph"), pending);
    assert!(app.project_doc("math_graph").is_none());
    app.run_script_text("math_graph_save").unwrap();
    let saved = app.save_project_as(&root.0.join("here.bssession")).unwrap();
    app.open_project(&target).unwrap();
    assert!(app.run_script_text("query math_graph").is_err());
    app.open_project(&saved).unwrap();
    assert_eq!(query(&mut app, "query math_graph"), pending);
}

#[test]
fn abort_is_explicit_scoped_and_works_for_an_incomplete_graph() {
    let mut app = App::new_cpu_preview();
    app.run_script_text(
        "graph_new\ngraph_add image.gradient 0 0\ngraph_new kind=math\nmath_graph_add math.add",
    )
    .unwrap();
    assert!(app.run_script_text("math_graph_save").is_err());
    let image = query(&mut app, "query graph");
    let math = query(&mut app, "query math_graph");
    for cmd in ["graph_abort kind=other", "graph_abort kind=math extra"] {
        assert!(app.run_script_text(cmd).is_err());
        assert_eq!(query(&mut app, "query graph"), image);
        assert_eq!(query(&mut app, "query math_graph"), math);
    }
    app.run_script_text("graph_abort kind=math").unwrap();
    assert!(app.run_script_text("query math_graph").is_err());
    assert_eq!(query(&mut app, "query graph"), image);
    app.run_script_text(MATH).unwrap();
    let pending = query(&mut app, "query math_graph");
    app.run_script_text("graph_abort").unwrap();
    assert_eq!(query(&mut app, "query math_graph"), pending);
    assert!(!app.unsaved_documents().contains(&"Graph draft"));
    let help = query(&mut app, "help graph_abort");
    assert!(
        help.contains("kind=math") && help.contains("scope mutate_document"),
        "{help}"
    );
    assert!(query(&mut app, "help math_graph_close").contains("scope view_state"));
}

#[test]
fn changed_or_missing_nested_library_cannot_replace_an_open_draft() {
    let current = Folder::new();
    let other = Folder::new();
    let mut app = linked_draft(&current);
    let draft = query(&mut app, "query graph");
    app.run_script_text("graph_linked_scan").unwrap();
    let change = format!("graph_library_dir {}", other.0.display());
    assert!(app.run_script_text(&change).is_err());
    library(&other.0, "0.85");
    assert!(app.run_script_text(&change).is_err());
    app.set_material_library_dir(&other.0);
    assert_eq!(app.material_library_dir(), current.0);
    assert_eq!(query(&mut app, "query graph"), draft);
    assert_eq!(query(&mut app, "graph_linked_stale"), "stale=none");
    library(&other.0, "0.25");
    app.run_script_text(&change).unwrap();
    assert_eq!(app.material_library_dir(), other.0);
    assert_eq!(query(&mut app, "query graph"), draft);
    needs_scan(&mut app);
    app.run_script_text("graph_assign 2 1").unwrap();
    assert!(!app.unsaved_documents().contains(&"Graph draft"));
}

#[test]
fn scan_is_bound_to_draft_history_live_assignment_and_project() {
    let root = Folder::new();
    let mut app = linked_draft(&root);
    let draft = query(&mut app, "query graph");
    app.run_script_text("graph_linked_scan\ngraph_set 1 value 0.5")
        .unwrap();
    needs_scan(&mut app);
    app.run_script_text("graph_linked_scan\ngraph_undo")
        .unwrap();
    assert_eq!(query(&mut app, "query graph"), draft);
    needs_scan(&mut app);
    app.run_script_text("graph_linked_scan\ngraph_abort")
        .unwrap();
    app.run_script_text(DRAFT).unwrap();
    assert_eq!(query(&mut app, "query graph"), draft);
    needs_scan(&mut app);
    app.run_script_text("graph_linked_scan\ngraph_assign 2 1")
        .unwrap();
    needs_scan(&mut app);
    app.run_script_text("graph_linked_scan").unwrap();
    app.save_project_as(&root.0.join("here.bssession")).unwrap();
    needs_scan(&mut app);
}

#[test]
fn rescanning_cannot_hide_a_changed_nested_resolution_or_assign_it_implicitly() {
    let root = Folder::new();
    let mut app = linked_draft(&root);
    let draft = query(&mut app, "query graph");
    let pixels = app.workspace.interactive.paint.pixels.clone();
    app.run_script_text("graph_linked_scan").unwrap();
    library(&root.0, "0.85");
    let stale = query(&mut app, "graph_linked_stale");
    assert!(
        stale.contains("inner.bsg") && stale.contains("nodes=0"),
        "{stale}"
    );
    assert!(app.run_script_text("graph_linked_scan").is_err());
    assert_eq!(query(&mut app, "graph_linked_stale"), stale);
    assert!(app.run_script_text("graph_assign 2 1").is_err());
    assert_eq!(query(&mut app, "query graph"), draft);
    assert_eq!(app.workspace.interactive.paint.pixels, pixels);
    app.run_script_text("graph_reload\ngraph_linked_scan\ngraph_assign 2 1")
        .unwrap();
    assert_ne!(app.workspace.interactive.paint.pixels, pixels);
}

#[test]
fn failed_reload_keeps_the_draft_scan_and_undo_history() {
    let root = Folder::new();
    let mut app = linked_draft(&root);
    let original = query(&mut app, "query graph");
    app.run_script_text("graph_set 1 value 0.55\ngraph_linked_scan")
        .unwrap();
    let edited = query(&mut app, "query graph");
    let path = root.0.join("inner.bsg");
    fs::rename(&path, root.0.join("offline")).unwrap();
    assert!(app.run_script_text("graph_reload").is_err());
    fs::write(&path,"schema=1\nkind=subgraph\nnodes\n0,asset/outer.bsg,0,0,instance=0\nedges\nexports\nout_0_out,0.out_0_out,out\n").unwrap();
    assert!(app.run_script_text("graph_reload").is_err());
    assert_eq!(query(&mut app, "query graph"), edited);
    library(&root.0, "0.25");
    assert_eq!(query(&mut app, "graph_linked_stale"), "stale=none");
    app.run_script_text("graph_undo").unwrap();
    assert_eq!(query(&mut app, "query graph"), original);
}

#[test]
fn recovery_keeps_both_drafts_without_staging_or_assigning_either() {
    use desktop_studio::session::recovery::Recovery;
    let root = Folder::new();
    let project = root.0.join("saved.bssession");
    let mut app = App::new_cpu_preview();
    app.run_script_text(MATH).unwrap();
    app.run_script_text("math_graph_save").unwrap();
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    let staged = app.project_doc("math_graph").unwrap();
    app.run_script_text("math_graph_set 0 value 7\ngraph_new\ngraph_add image.gradient 0 0")
        .unwrap();
    let math = query(&mut app, "query math_graph");
    let image = query(&mut app, "query graph");
    assert_ne!(math, staged);
    assert!(app.save_project().unwrap_err().contains("math_graph_save"));
    let copy = root.0.join("copy.bssession");
    assert!(
        app.save_session_to_path(&copy)
            .unwrap_err()
            .contains("math_graph_save")
    );
    assert!(!copy.exists());
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&app).unwrap();
    let slot = recovery.path().unwrap().to_owned();
    let prior = fs::read(&slot).unwrap();
    let mut recovered = App::new_cpu_preview();
    recovered.load_session_from_path(&slot).unwrap();
    assert_eq!(query(&mut recovered, "query graph"), image);
    assert_eq!(query(&mut recovered, "query math_graph"), math);
    assert_eq!(
        app.project_doc("math_graph").as_deref(),
        Some(staged.as_str())
    );
    assert!(app.unsaved_documents().contains(&"Math graph"));
    assert!(app.unsaved_documents().contains(&"Graph draft"));

    app.run_script_text("math_graph_add math.add").unwrap();
    assert!(
        recovery
            .checkpoint(&app)
            .unwrap_err()
            .contains("Math graph")
    );
    assert_eq!(fs::read(&slot).unwrap(), prior);
    assert_eq!(fs::read(&project).unwrap(), original);
    app.run_script_text("graph_abort kind=math\nmath_graph_open")
        .unwrap();
    assert_eq!(query(&mut app, "query math_graph"), staged);
    app.save_session_to_path(&copy).unwrap();
    let mut fresh = App::new_cpu_preview();
    fresh.load_session_from_path(&copy).unwrap();
    assert_eq!(query(&mut fresh, "query graph"), image);
    assert_eq!(query(&mut fresh, "query math_graph"), staged);
}

#[test]
fn library_checks_use_the_resolved_dependency_even_when_the_pixels_are_identical() {
    let root = Folder::new();
    let mut app = linked_draft(&root);
    // Factor one selects only the other input, so pixels cannot identify the group.
    app.run_script_text("graph_set 2 factor 1\ngraph_assign 2 1")
        .unwrap();
    let path = app.save_project_as(&root.0.join("live.bssession")).unwrap();
    let original = fs::read(&path).unwrap();
    let pixels = app.workspace.interactive.paint.pixels.clone();
    let graph = query(&mut app, "query graph");
    library(&root.0, "0.85");
    let error = app.save_project().unwrap_err();
    assert!(
        error.contains("inner.bsg") && error.contains("graph_reload"),
        "{error}"
    );
    assert_eq!(query(&mut app, "query graph"), graph);
    assert_eq!(app.workspace.interactive.paint.pixels, pixels);
    assert_eq!(fs::read(&path).unwrap(), original);
    app.run_script_text("graph_reload").unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, pixels);
    app.save_project().unwrap();
    let mut fresh = App::new_cpu_preview();
    fresh.load_session_from_path(&path).unwrap();
    assert_eq!(query(&mut fresh, "query graph"), graph);
    assert_eq!(fresh.workspace.interactive.paint.pixels, pixels);
}

#[test]
fn two_nested_instances_stay_stale_across_failed_insert_unlink_and_save() {
    use nodegraph::graph::NodeId;
    let root = Folder::new();
    library(&root.0, "0.25");
    fs::copy(root.0.join("outer.bsg"), root.0.join("material-03.bsg")).unwrap();
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&root.0);
    app.run_script_text(MATH).unwrap();
    app.run_script_text("graph_new\ngraph_group_insert outer 0 0")
        .unwrap();
    let slot = app.insert_linked_material_slot(3, None).unwrap();
    assert_eq!(slot, NodeId(1));
    let draft = query(&mut app, "query graph");
    let before = query(&mut app, "math_graph_eval");
    assert_eq!(query(&mut app, "graph_linked_scan"), "instances=2;assets=3");
    library(&root.0, "0.85");
    let stale = query(&mut app, "graph_linked_stale");
    for part in ["inner.bsg", "outer.bsg", "material-03.bsg", "nodes=0 1"] {
        assert!(stale.contains(part), "{stale}");
    }
    assert!(app.insert_linked_material_slot(3, None).is_err());
    assert!(app.insert_linked_material_group("outer", None).is_err());
    assert!(app.graph_group_unlink(slot).is_err());
    assert!(app.save_linked_material_slot(4, &[]).is_err());
    assert!(app.save_material_group("other", &[]).is_err());
    assert!(app.save_material_graph("other").is_err());
    assert_eq!(query(&mut app, "query graph"), draft);
    assert_eq!(query(&mut app, "graph_linked_stale"), stale);
    assert_eq!(query(&mut app, "math_graph_eval"), before);
    assert!(!root.0.join("material-04.bsg").exists());
    assert!(!root.0.join("other.bsgraph").exists());
    assert!(!root.0.join("other.bsg").exists());
}

#[test]
fn panel_copy_load_and_insert_keep_their_resolved_groups() {
    use desktop_studio::{studio_shell::StudioId, win32_host::HostEvent as E};
    fn click(app: &mut App, x: i32, y: i32) {
        for event in [
            E::Click { x, y },
            E::ViewportPointerDown {
                x,
                y,
                right_button: false,
                shift: false,
            },
            E::ViewportPointerUp,
        ] {
            assert!(app.handle_event(event).unwrap());
        }
    }
    let root = Folder::new();
    let mut app = linked_draft(&root);
    app.run_script_text("graph_save hero\ngraph_assign 2 1\ngraph_linked_scan")
        .unwrap();
    let live = query(&mut app, "query graph");
    app.select_studio(StudioId::ImageTexture);
    click(&mut app, 80, 283); // Material Graph
    library(&root.0, "0.85");
    click(&mut app, 400, 90); // Copy Live must refuse a stale dependency.
    assert!(!app.unsaved_documents().contains(&"Graph draft"));
    assert!(query(&mut app, "graph_linked_stale").contains("inner.bsg"));
    library(&root.0, "0.25");
    click(&mut app, 400, 90);
    assert!(app.unsaved_documents().contains(&"Graph draft"));
    assert_eq!(query(&mut app, "query graph"), live);
    needs_scan(&mut app);
    click(&mut app, 713, 90); // Discard draft.
    click(&mut app, 1050, 90); // Load named graph.
    assert!(app.unsaved_documents().contains(&"Graph draft"));
    assert_eq!(query(&mut app, "query graph"), live);
    library(&root.0, "0.85");
    assert!(app.run_script_text("graph_linked_scan").is_err());
    click(&mut app, 713, 90);
    library(&root.0, "0.25");
    click(&mut app, 438, 185); // Next group, outer.
    click(&mut app, 605, 185); // Edit group.
    let group = query(&mut app, "query graph");
    assert!(group.contains("asset/inner.bsg"), "{group}");
    library(&root.0, "0.85");
    click(&mut app, 501, 185); // Link Group refuses to mix versions.
    assert_eq!(query(&mut app, "query graph"), group);
    library(&root.0, "0.25");
    click(&mut app, 501, 185);
    assert!(query(&mut app, "query graph").contains("asset/outer.bsg"));
}

#[test]
fn rejected_session_load_keeps_unstaged_math_and_the_previous_scan() {
    let root = Folder::new();
    let mut app = linked_draft(&root);
    app.run_script_text("graph_assign 2 1\ngraph_linked_scan")
        .unwrap();
    let image = query(&mut app, "query graph");
    let pixels = app.workspace.interactive.paint.pixels.clone();
    let source = App::new_cpu_preview();
    let target = root.0.join("other.bssession");
    source.save_session_to_path(&target).unwrap();
    let other = source.capture_project().unwrap();
    app.run_script_text(MATH).unwrap();
    let math = query(&mut app, "query math_graph");
    let mut invalid = other.clone();
    invalid
        .set_studio_doc("math_graph", "invalid".to_owned())
        .unwrap();
    assert!(
        app.apply_session(&other)
            .unwrap_err()
            .contains("math_graph_save")
    );
    assert!(
        app.load_session_from_path(&target)
            .unwrap_err()
            .contains("math_graph_save")
    );
    assert_eq!(query(&mut app, "query math_graph"), math);
    app.run_script_text("math_graph_save").unwrap();
    assert!(app.apply_session(&invalid).is_err());
    assert_eq!(query(&mut app, "query math_graph"), math);
    assert_eq!(query(&mut app, "query graph"), image);
    assert_eq!(query(&mut app, "graph_linked_stale"), "stale=none");
    assert_eq!(app.workspace.interactive.paint.pixels, pixels);
    app.apply_session(&other).unwrap();
    assert!(app.run_script_text("query math_graph").is_err());
    needs_scan(&mut app);
}

#[test]
fn restored_linked_draft_uses_the_project_library_despite_ambient_state() {
    let root = Folder::new();
    let other = Folder::new();
    let app = linked_draft(&root);
    let file = root.0.join("draft.bssession");
    app.save_session_to_path(&file).unwrap();
    library(&other.0, "0.85");
    let mut unrelated = App::new_cpu_preview();
    unrelated.set_material_library_dir(&other.0);
    let mut opened = App::new_cpu_preview();
    opened.load_session_from_path(&file).unwrap();
    unrelated.set_material_library_dir(&other.0);
    assert_eq!(
        opened.material_library_dir(),
        root.0.canonical().unwrap()
    );
    let draft = query(&mut opened, "query graph");
    library(&root.0, "0.85");
    assert!(opened.run_script_text("graph_linked_scan").is_err());
    assert!(opened.run_script_text("graph_assign 2 1").is_err());
    assert_eq!(query(&mut opened, "query graph"), draft);
    library(&root.0, "0.25");
    opened.run_script_text("graph_assign 2 1").unwrap();
}

#[test]
fn an_untitled_app_keeps_the_library_it_resolved_even_if_the_default_changes() {
    let root = Folder::new();
    let other = Folder::new();
    library(&root.0, "0.25");
    library(&other.0, "0.85");
    let mut chooser = App::new_cpu_preview();
    chooser.set_material_library_dir(&root.0);
    let mut app = App::new_cpu_preview();
    app.run_script_text(DRAFT).unwrap();
    app.run_script_text("graph_linked_scan").unwrap();
    chooser.set_material_library_dir(&other.0);
    assert_eq!(app.material_library_dir(), root.0);
    assert_eq!(query(&mut app, "graph_linked_stale"), "stale=none");
    app.run_script_text("graph_assign 2 1").unwrap();
    assert_eq!(chooser.material_library_dir(), other.0);
}
