//! Integration tests for Wave 11-C chosen import/export paths, typed path
//! prompt validation, read-only target protection, and explicit overwrite
//! confirmation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use desktop_studio::cad_workspace::{OcctBrepPreset, is_occt_available};
use desktop_studio::daw_workspace::{DAW_SAMPLE_RATE, DawWorkspace};
use desktop_studio::document_undo::{DocumentKind, SimEdit};
use desktop_studio::eda_board_doc::{EdaBoardDocument, verify_fab_bundle};
use desktop_studio::path_requests::{
    AuthoringPathKind, PathKind, PathRequestKind, PathRequestOptions, PathRequestOutcome,
    PathRequestPhase, PathRequestState, check_parent_folder, check_writable_target,
    normalize_request_path, validate_read_target, write_bytes_atomic, write_new_bytes_with_link,
};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{DesktopStudioApp, VisBufferSceneSource};
use raster::layer::BlendMode;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempTestDir {
    root: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let id = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "forge_w11c_path_requests_{}_{id}_{label}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp test dir");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        make_tree_writable(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn make_tree_writable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.is_dir() {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            } else if !meta.file_type().is_symlink() {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
            }
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            make_tree_writable(&entry.path());
        }
    }
}

fn type_into_prompt(app: &mut DesktopStudioApp, text: &str) {
    for ch in text.chars() {
        assert!(app.handle_event(HostEvent::TextChar(ch)).unwrap());
    }
}

fn forge_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("desktop-studio lives under <forge_root>/host/desktop-studio")
        .to_path_buf()
}

fn minimal_cube_obj() -> &'static str {
    "\
v -1.0 -1.0 -1.0
v  1.0 -1.0 -1.0
v  1.0  1.0 -1.0
v -1.0  1.0 -1.0
v -1.0 -1.0  1.0
v  1.0 -1.0  1.0
v  1.0  1.0  1.0
v -1.0  1.0  1.0
f 1 2 3 4
f 5 6 7 8
f 1 2 6 5
f 2 3 7 6
f 3 4 8 7
f 4 1 5 8
"
}

fn set_file_readonly(path: &Path, readonly: bool) {
    let mut perms = fs::metadata(path).expect("file metadata").permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms).expect("set readonly permission");
}

#[test]
fn path_request_state_traits_and_basic_lifecycle() {
    let mut state = PathRequestState::default();
    assert!(!state.is_active());
    assert!(state.pending_overwrite().is_none());

    state.open(PathRequestKind::ExportImagePng, "out.png");
    let cloned = state.clone();
    assert!(format!("{cloned:?}").contains("ExportImagePng"));
    assert_eq!(cloned.kind(), Some(PathRequestKind::ExportImagePng));
    assert_eq!(cloned.text(), Some("out.png"));
    assert!(state.cancel());
    assert!(!state.is_active());
}

#[test]
fn paths_with_spaces_and_quotes_for_project_and_all_exports() {
    let tmp = TempTestDir::new("spaces_exports");
    let spaced_dir = tmp.path().join("My Studio Assets").join("Final Exports");
    fs::create_dir_all(&spaced_dir).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.paused = true;

    // 1. Project Save As with spaces and surrounding double quotes (no extension -> .bssession).
    let project_no_ext = spaced_dir.join("Hero Scene Project");
    let project_expected = spaced_dir.join("Hero Scene Project.bssession");
    app.open_path_request(PathRequestKind::ProjectSaveAs, "");
    let plain_hash = app.framebuffer().fnv1a_hash();
    app.step_and_render().unwrap();
    assert_ne!(app.framebuffer().fnv1a_hash(), plain_hash);

    type_into_prompt(&mut app, &format!("\"{}\"", project_no_ext.display()));
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!app.path_requests.is_active(), "{:?}", app.path_requests);
    assert_eq!(
        app.project_path().as_deref(),
        Some(project_expected.as_path())
    );
    assert!(project_expected.is_file());

    // 2. Reopen that project via typed path prompt with spaces.
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_path_request(PathRequestKind::ProjectOpen, "");
    type_into_prompt(&mut reopened, &project_expected.display().to_string());
    reopened.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!reopened.path_requests.is_active());
    assert_eq!(
        reopened.project_path().as_deref(),
        Some(project_expected.as_path())
    );

    // 3. Export CAD STEP, STL, G-code, Geo SVG, Image PNG, DCC Hero GLB, Playable Level to spaced paths.
    let cases: &[(PathRequestKind, &str, &str)] = &[
        (
            PathRequestKind::ExportCadStep,
            "bracket part",
            "bracket part.step",
        ),
        (
            PathRequestKind::ExportCadStl,
            "bracket mesh",
            "bracket mesh.stl",
        ),
        (
            PathRequestKind::ExportCadGcode,
            "bracket cam",
            "bracket cam.nc",
        ),
        (
            PathRequestKind::ExportGeoSvg,
            "contour map",
            "contour map.svg",
        ),
        (
            PathRequestKind::ExportImagePng,
            "hero albedo",
            "hero albedo.png",
        ),
        (
            PathRequestKind::ExportDccHeroGlb,
            "hero rig",
            "hero rig.glb",
        ),
        (
            PathRequestKind::ExportPlayableLevel,
            "alpine level",
            "alpine level.bslevel",
        ),
    ];

    for &(kind, stem, expected_name) in cases {
        let typed = spaced_dir.join(stem);
        let expected = spaced_dir.join(expected_name);
        app.open_path_request(kind, "");
        type_into_prompt(&mut app, &typed.display().to_string());
        app.handle_event(HostEvent::TextEnter).unwrap();
        assert!(
            !app.path_requests.is_active(),
            "{kind:?} failed: {:?}",
            app.path_requests.error()
        );
        let completed = app
            .path_requests
            .last_completed()
            .expect("completed record");
        assert_eq!(completed.kind, kind);
        assert_eq!(completed.path, expected);
        assert!(!completed.overwrote_existing);
        let bytes = fs::read(&expected).expect("read exported file");
        assert!(!bytes.is_empty(), "{kind:?} wrote empty file");
        match kind {
            PathRequestKind::ExportCadStep => {
                assert!(String::from_utf8_lossy(&bytes).contains("ISO-10303-21"));
            }
            PathRequestKind::ExportCadStl => {
                assert!(bytes.len() > 84, "binary STL header + triangles");
            }
            PathRequestKind::ExportCadGcode => {
                assert!(String::from_utf8_lossy(&bytes).contains('G'));
            }
            PathRequestKind::ExportGeoSvg => {
                assert!(String::from_utf8_lossy(&bytes).contains("<svg"));
            }
            PathRequestKind::ExportImagePng => {
                assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
            }
            PathRequestKind::ExportDccHeroGlb => {
                assert!(bytes.starts_with(b"glTF"));
            }
            PathRequestKind::ExportPlayableLevel => {
                assert!(String::from_utf8_lossy(&bytes).starts_with("BSLEVEL"));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn dem_obj_and_glb_import_path_requests_including_spaces() {
    let tmp = TempTestDir::new("imports");
    let import_dir = tmp.path().join("Imported Assets Folder");
    fs::create_dir_all(&import_dir).unwrap();

    // Prepare OBJ file with spaces in its path.
    let obj_path = import_dir.join("test cube mesh.obj");
    fs::write(&obj_path, minimal_cube_obj()).unwrap();

    // Prepare real GLB file with spaces in its path by exporting hero GLB.
    let glb_path = import_dir.join("hero rigged mesh.glb");
    let mut exporter = DesktopStudioApp::new_cpu_preview();
    exporter.export_dcc_hero_glb(&glb_path).unwrap();
    assert!(glb_path.is_file());

    // Prepare real GeoTIFF DEM fixture copied into a path with spaces.
    let fixture_dem =
        forge_root().join("domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif");
    assert!(
        fixture_dem.is_file(),
        "expected Mt. Rainier DEM fixture at {}",
        fixture_dem.display()
    );
    let dem_path = import_dir.join("mt rainier patch.tif");
    fs::copy(&fixture_dem, &dem_path).unwrap();

    // 1. OBJ import via typed path prompt.
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.open_path_request(PathRequestKind::ImportObj, "");
    type_into_prompt(&mut app, &obj_path.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app.path_requests.is_active(),
        "OBJ import error: {:?}",
        app.path_requests.error()
    );
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert_eq!(
        app.path_requests
            .last_completed()
            .map(|c| (c.kind, c.path.as_path())),
        Some((PathRequestKind::ImportObj.into(), obj_path.as_path()))
    );

    // 2. GLB import via typed path prompt (wrapped in single quotes).
    let mut app_glb = DesktopStudioApp::new_cpu_preview();
    app_glb.open_path_request(PathRequestKind::ImportGlb, "");
    type_into_prompt(&mut app_glb, &format!("'{}'", glb_path.display()));
    app_glb.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app_glb.path_requests.is_active(),
        "GLB import error: {:?}",
        app_glb.path_requests.error()
    );
    assert_eq!(app_glb.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    assert_eq!(
        app_glb
            .path_requests
            .last_completed()
            .map(|c| (c.kind, c.path.as_path())),
        Some((PathRequestKind::ImportGlb.into(), glb_path.as_path()))
    );

    // 3. DEM import via typed path prompt.
    let mut app_dem = DesktopStudioApp::new_cpu_preview();
    assert!(app_dem.loaded_heightfield.is_none());
    app_dem.open_path_request(PathRequestKind::ImportDem, "");
    type_into_prompt(&mut app_dem, &dem_path.display().to_string());
    app_dem.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        !app_dem.path_requests.is_active(),
        "DEM import error: {:?}",
        app_dem.path_requests.error()
    );
    assert!(app_dem.loaded_heightfield.is_some());
    assert_eq!(
        app_dem.workspace.interactive.geo.loaded_dem_name,
        "mt_rainier_patch"
    );
    assert_eq!(
        app_dem
            .path_requests
            .last_completed()
            .map(|c| (c.kind, c.path.as_path())),
        Some((PathRequestKind::ImportDem.into(), dem_path.as_path()))
    );
}

#[test]
fn missing_parent_folders_and_invalid_inputs_report_clear_errors() {
    let tmp = TempTestDir::new("missing_parents");
    let mut app = DesktopStudioApp::new_cpu_preview();

    // 1. Default policy refuses missing parent folder without creating it.
    let missing_dir = tmp.path().join("does not exist").join("nested dir");
    let missing_png = missing_dir.join("render.png");
    app.open_path_request(
        PathRequestKind::ExportImagePng,
        missing_png.display().to_string(),
    );
    let err = app.submit_path_request().unwrap_err();
    assert!(
        err.contains("Parent folder does not exist"),
        "unexpected error: {err}"
    );
    assert!(app.path_requests.is_active());
    assert!(
        !missing_dir.exists(),
        "must not silently create missing dirs"
    );

    // 2. Explicit create_missing_parents option creates the parent hierarchy cleanly.
    app.open_path_request_with_options(
        PathRequestKind::ExportImagePng,
        missing_png.display().to_string(),
        PathRequestOptions {
            create_missing_parents: true,
        },
    );
    let outcome = app
        .submit_path_request()
        .expect("create parents and export");
    assert_eq!(
        outcome,
        PathRequestOutcome::Completed {
            kind: PathRequestKind::ExportImagePng.into(),
            path: missing_png.clone(),
            overwrote_existing: false,
        }
    );
    assert!(missing_png.is_file());

    // 3. Ancestor is a regular file (not a folder) fails cleanly even with create_missing_parents.
    let blocking_file = tmp.path().join("not_a_folder");
    fs::write(&blocking_file, b"file").unwrap();
    let impossible = blocking_file.join("sub").join("out.step");
    app.open_path_request_with_options(
        PathRequestKind::ExportCadStep,
        impossible.display().to_string(),
        PathRequestOptions {
            create_missing_parents: true,
        },
    );
    let err = app.submit_path_request().unwrap_err();
    assert!(err.contains("not a folder"), "unexpected error: {err}");

    // 4. Imports with missing parent folders and missing files fail cleanly without panicking.
    for kind in [
        PathRequestKind::ProjectOpen,
        PathRequestKind::ImportDem,
        PathRequestKind::ImportObj,
        PathRequestKind::ImportGlb,
    ] {
        let missing_import = tmp.path().join("absent_parent").join("missing.file");
        app.open_path_request(kind, missing_import.display().to_string());
        let err = app.submit_path_request().unwrap_err();
        assert!(
            err.contains("Parent folder does not exist")
                || err.contains("parent folder does not exist"),
            "{kind:?} error: {err}"
        );
        assert!(app.path_requests.is_active());
        app.cancel_path_request();

        let missing_leaf = tmp.path().join("missing_leaf.file");
        app.open_path_request(kind, missing_leaf.display().to_string());
        let err = app.submit_path_request().unwrap_err();
        assert!(err.contains("No "), "{kind:?} error: {err}");
        app.cancel_path_request();
    }

    // 5. Empty, trailing slash, and NUL inputs are rejected cleanly.
    for bad in ["", "   ", "folder/", "bad\0name.png"] {
        app.open_path_request(PathRequestKind::ExportImagePng, bad);
        assert!(
            app.submit_path_request().is_err(),
            "expected error for {bad:?}"
        );
        app.cancel_path_request();
    }

    // 6. Corrupt import payloads fail cleanly and stay in Editing phase.
    let corrupt_obj = tmp.path().join("corrupt.obj");
    fs::write(&corrupt_obj, "not valid obj geometry\n").unwrap();
    app.open_path_request(
        PathRequestKind::ImportObj,
        corrupt_obj.display().to_string(),
    );
    assert!(app.submit_path_request().is_err());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    app.cancel_path_request();

    let corrupt_glb = tmp.path().join("corrupt.glb");
    fs::write(&corrupt_glb, b"not a glb").unwrap();
    app.open_path_request(
        PathRequestKind::ImportGlb,
        corrupt_glb.display().to_string(),
    );
    assert!(app.submit_path_request().is_err());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    app.cancel_path_request();

    let corrupt_dem = tmp.path().join("corrupt.tif");
    fs::write(&corrupt_dem, b"not a geotiff").unwrap();
    app.open_path_request(
        PathRequestKind::ImportDem,
        corrupt_dem.display().to_string(),
    );
    assert!(app.submit_path_request().is_err());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    app.cancel_path_request();
}

#[test]
fn explicit_overwrite_confirmation_never_silently_overwrites() {
    let tmp = TempTestDir::new("overwrite_confirm");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.paused = true;

    // 1. Export overwrite confirmation: first submit refuses silent overwrite, Esc cancels intact,
    //    editing cancels confirmation, second Enter confirms and overwrites.
    let png_target = tmp.path().join("existing render.png");
    let sentinel = b"DO_NOT_SILENTLY_OVERWRITE_PNG";
    fs::write(&png_target, sentinel).unwrap();

    app.open_path_request(PathRequestKind::ExportImagePng, "");
    type_into_prompt(&mut app, &png_target.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();

    // Must be in pending overwrite confirmation; file must remain untouched.
    assert!(app.path_requests.is_confirming_overwrite());
    assert_eq!(
        app.path_requests.pending_overwrite(),
        Some(png_target.as_path())
    );
    assert_eq!(app.project_prompt().unwrap().0, "Confirm overwrite");
    assert_eq!(fs::read(&png_target).unwrap(), sentinel);

    // Rendering the confirmation modal must succeed without panicking.
    let hash = app.step_and_render().unwrap();
    assert_ne!(hash, 0);

    // Pressing Escape cancels without modifying the existing file.
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert!(!app.path_requests.is_active());
    assert_eq!(fs::read(&png_target).unwrap(), sentinel);

    // Re-open, trigger overwrite confirmation, then backspace to edit away from existing file.
    app.open_path_request(
        PathRequestKind::ExportImagePng,
        png_target.display().to_string(),
    );
    let outcome = app.submit_path_request().unwrap();
    assert_eq!(
        outcome,
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: PathRequestKind::ExportImagePng.into(),
            path: png_target.clone(),
        }
    );
    app.handle_event(HostEvent::TextBackspace).unwrap();
    assert!(!app.path_requests.is_confirming_overwrite());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    assert_eq!(fs::read(&png_target).unwrap(), sentinel);
    app.cancel_path_request();

    // Re-open, submit once -> pending confirmation; submit again -> overwrites with valid PNG.
    app.open_path_request(
        PathRequestKind::ExportImagePng,
        png_target.display().to_string(),
    );
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: PathRequestKind::ExportImagePng.into(),
            path: png_target.clone(),
        }
    );
    assert_eq!(fs::read(&png_target).unwrap(), sentinel);

    let confirmed = app.confirm_path_overwrite().unwrap();
    assert_eq!(confirmed, png_target);
    assert!(!app.path_requests.is_active());
    assert_eq!(
        app.path_requests
            .last_completed()
            .map(|c| c.overwrote_existing),
        Some(true)
    );
    let updated = fs::read(&png_target).unwrap();
    assert!(updated.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 2. Project Save As overwrite confirmation: first Enter refuses & waits; Esc cancels intact;
    //    confirming proceeds and updates the project file.
    let proj_target = tmp.path().join("existing project.bssession");
    let proj_sentinel = b"EXISTING_FOREIGN_PROJECT_BYTES\n";
    fs::write(&proj_target, proj_sentinel).unwrap();

    app.handle_event(HostEvent::SaveProjectAs).unwrap();
    type_into_prompt(&mut app, &proj_target.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_confirming_overwrite());
    assert!(
        app.project_prompt()
            .unwrap()
            .2
            .unwrap()
            .contains("refusing to overwrite")
    );
    assert_eq!(fs::read(&proj_target).unwrap(), proj_sentinel);

    // Cancel preserves original file.
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert!(!app.path_requests.is_active());
    assert_eq!(fs::read(&proj_target).unwrap(), proj_sentinel);

    // Confirm replaces the project file cleanly.
    app.handle_event(HostEvent::SaveProjectAs).unwrap();
    type_into_prompt(&mut app, &proj_target.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(app.path_requests.is_confirming_overwrite());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!app.path_requests.is_active());
    assert_eq!(app.project_path().as_deref(), Some(proj_target.as_path()));
    let saved_text = fs::read_to_string(&proj_target).unwrap();
    assert!(saved_text.contains("BSSESSION"));
}

#[test]
fn readonly_target_files_fail_cleanly_without_corrupt_overwrite() {
    let tmp = TempTestDir::new("readonly_file");
    let mut app = DesktopStudioApp::new_cpu_preview();

    // 1. Read-only export target (cross-platform: works on both Unix and Windows CI).
    let locked_png = tmp.path().join("locked output.png");
    let original_bytes = b"ORIGINAL_READONLY_PNG_CONTENT";
    fs::write(&locked_png, original_bytes).unwrap();
    set_file_readonly(&locked_png, true);

    app.open_path_request(
        PathRequestKind::ExportImagePng,
        locked_png.display().to_string(),
    );
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: PathRequestKind::ExportImagePng.into(),
            path: locked_png.clone(),
        }
    );
    let err = app.confirm_path_overwrite().unwrap_err();
    assert!(
        err.to_ascii_lowercase().contains("read-only"),
        "expected read-only error, got: {err}"
    );
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    assert_eq!(fs::read(&locked_png).unwrap(), original_bytes);

    // Direct export APIs also refuse read-only files cleanly with zero partial writes.
    let direct_err = app.export_image_png_to_path(&locked_png).unwrap_err();
    assert!(direct_err.to_ascii_lowercase().contains("read-only"));
    assert_eq!(fs::read(&locked_png).unwrap(), original_bytes);

    let locked_glb = tmp.path().join("locked hero.glb");
    fs::write(&locked_glb, b"LOCKED_GLB").unwrap();
    set_file_readonly(&locked_glb, true);
    assert!(
        app.export_dcc_hero_glb(&locked_glb)
            .unwrap_err()
            .to_ascii_lowercase()
            .contains("read-only")
    );
    assert_eq!(fs::read(&locked_glb).unwrap(), b"LOCKED_GLB");

    let locked_level = tmp.path().join("locked level.bslevel");
    fs::write(&locked_level, b"LOCKED_LEVEL").unwrap();
    set_file_readonly(&locked_level, true);
    assert!(
        app.export_level_to_path(&locked_level)
            .unwrap_err()
            .to_ascii_lowercase()
            .contains("read-only")
    );
    assert_eq!(fs::read(&locked_level).unwrap(), b"LOCKED_LEVEL");

    // 2. Read-only project file refused even after explicit overwrite confirmation.
    let locked_proj = tmp.path().join("locked project.bssession");
    fs::write(&locked_proj, b"LOCKED_PROJECT_BYTES").unwrap();
    set_file_readonly(&locked_proj, true);

    app.open_path_request(
        PathRequestKind::ProjectSaveAs,
        locked_proj.display().to_string(),
    );
    assert!(matches!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    let err = app.confirm_path_overwrite().unwrap_err();
    assert!(
        err.to_ascii_lowercase().contains("read-only"),
        "expected read-only error, got: {err}"
    );
    assert_eq!(fs::read(&locked_proj).unwrap(), b"LOCKED_PROJECT_BYTES");

    // Verify no leftover atomic staging temp files remain in the folder.
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp."))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "leftover staging files: {leftover_tmps:?}"
    );
}

#[cfg(unix)]
#[test]
fn readonly_parent_directory_fails_cleanly_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempTestDir::new("readonly_dir_unix");
    let locked_dir = tmp.path().join("locked folder");
    fs::create_dir_all(&locked_dir).unwrap();
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o555)).unwrap();

    // If running as root (uid 0), Unix ignores directory mode bits; verify our probe first.
    let probe = locked_dir.join(".probe_write");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        return;
    }

    let mut app = DesktopStudioApp::new_cpu_preview();
    let target = locked_dir.join("new export.png");
    app.open_path_request(
        PathRequestKind::ExportImagePng,
        target.display().to_string(),
    );
    let err = app.submit_path_request().unwrap_err();
    assert!(
        err.contains("Failed to write"),
        "unexpected error for read-only dir: {err}"
    );
    assert!(!target.exists());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
}

#[test]
fn export_image_png_path_request_syncs_active_image_doc_edits() {
    let tmp = TempTestDir::new("image_doc_png_sync");
    let mut app = DesktopStudioApp::new_cpu_preview();

    // Commit an initial Habit hero source so check_source + commit_to_asset_db are exercised.
    app.workspace
        .interactive
        .paint
        .commit_to_asset_db(&mut app.workspace.context.doc.db)
        .expect("commit initial Habit canvas");
    let stale_pixels = app.workspace.interactive.paint.pixels.clone();

    // Enter multi-layer image_doc mode and author a distinct solid layer without syncing.
    let edited_rgba = [220_u8, 40, 180, 255];
    let doc = app
        .workspace
        .interactive
        .ensure_image_doc(64, 64)
        .expect("enable multi-layer image_doc");
    doc.add_solid_layer_srgb(
        "Unsynced Overlay",
        BlendMode::Normal,
        1.0,
        edited_rgba,
        0.5,
        0.0,
    )
    .expect("add unsynced solid layer");
    assert!(app.workspace.interactive.image_doc_active());
    assert_eq!(
        app.workspace.interactive.paint.pixels, stale_pixels,
        "Habit paint canvas should still be stale prior to export"
    );

    let out_png = tmp.path().join("layered export.png");
    app.open_path_request(
        PathRequestKind::ExportImagePng,
        out_png.display().to_string(),
    );
    let outcome = app
        .submit_path_request()
        .expect("chosen-path PNG export with active image_doc");
    assert_eq!(
        outcome,
        PathRequestOutcome::Completed {
            kind: PathRequestKind::ExportImagePng.into(),
            path: out_png.clone(),
            overwrote_existing: false,
        }
    );
    assert!(app.workspace.interactive.image_doc_active());

    let png_bytes = fs::read(&out_png).expect("read exported PNG");
    let decoded =
        mediaio::png::decode_png_raw(&png_bytes, &mediaio::limits::DecodeLimits::standard_4k())
            .expect("decode exported PNG");
    assert_eq!((decoded.width, decoded.height), (64, 64));
    assert_ne!(
        decoded.data.as_slice(),
        stale_pixels.as_flattened(),
        "exported PNG must not contain stale pre-edit paint pixels"
    );
    assert_eq!(
        decoded.data.as_slice(),
        app.workspace.interactive.paint.pixels.as_flattened(),
        "exported PNG must match synced Habit canvas bit-for-bit"
    );
    let (pixels, remainder) = decoded.data.as_chunks::<4>();
    assert!(remainder.is_empty());
    assert!(
        pixels.iter().all(|px| *px == edited_rgba),
        "exported PNG must reflect the unsynced multi-layer edit"
    );
}

#[test]
fn a_user_chosen_temporary_name_is_never_its_own_staging_file() {
    const CHILD: &str = "FORGE_TEST_STAGING_DESTINATION";
    let Some(root) = std::env::var_os(CHILD) else {
        // Use a fresh process so other tests cannot advance the staging counter.
        let tmp = TempTestDir::new("staging_destination");
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_user_chosen_temporary_name_is_never_its_own_staging_file",
            ])
            .env(CHILD, tmp.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
        return;
    };
    let root = PathBuf::from(root);
    let pid = std::process::id();
    let path = root.join(format!(".tmp.forge_path.{pid}.0"));
    write_bytes_atomic(&path, b"mine", false, false).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"mine");

    // Also use a distinct staging name on case-insensitive filesystems.
    let alias = root.join(format!(".TMP.FORGE_PATH.{pid}.2"));
    write_new_bytes_with_link(&alias, b"other", false, |stage, target| {
        assert!(!stage.as_os_str().eq_ignore_ascii_case(target.as_os_str()));
        fs::hard_link(stage, target)
    })
    .unwrap();
    assert_eq!(fs::read(&alias).unwrap(), b"other");
    assert!(write_bytes_atomic(&path, b"replacement", false, false).is_err());
    assert_eq!(fs::read(path).unwrap(), b"mine");
}

#[test]
fn write_bytes_atomic_no_overwrite_refuses_concurrent_existing_file() {
    let tmp = TempTestDir::new("atomic_no_overwrite");

    // 1. Direct refusal when the target already exists and allow_overwrite is false.
    let existing = tmp.path().join("existing.bin");
    let original = b"EXISTING_CONCURRENT_FILE_BYTES";
    fs::write(&existing, original).unwrap();

    let err = write_bytes_atomic(&existing, b"UNCONFIRMED_REPLACEMENT", false, false)
        .expect_err("allow_overwrite = false must refuse to overwrite an existing file");
    assert!(
        err.contains("refusing to overwrite") || err.contains("Target exists"),
        "unexpected error: {err}"
    );
    assert_eq!(fs::read(&existing).unwrap(), original);

    // 2. Writing to a fresh path succeeds with allow_overwrite = false.
    let fresh = tmp.path().join("fresh.bin");
    write_bytes_atomic(&fresh, b"FRESH_PAYLOAD", false, false).expect("write fresh file");
    assert_eq!(fs::read(&fresh).unwrap(), b"FRESH_PAYLOAD");

    // 3. Explicit allow_overwrite = true replaces cleanly.
    write_bytes_atomic(&existing, b"CONFIRMED_REPLACEMENT", false, true)
        .expect("confirmed overwrite");
    assert_eq!(fs::read(&existing).unwrap(), b"CONFIRMED_REPLACEMENT");

    // 4. Concurrent race: two threads race to publish the same new path with allow_overwrite = false.
    //    Exactly one writer must win and the other must fail cleanly without overwriting the winner.
    for round in 0..16 {
        let target = tmp.path().join(format!("race_{round}.bin"));
        let barrier = Arc::new(Barrier::new(2));
        let target_a = target.clone();
        let barrier_a = Arc::clone(&barrier);
        let payload_a = b"CONCURRENT_WRITER_A_PAYLOAD".to_vec();
        let payload_b = b"CONCURRENT_WRITER_B_PAYLOAD".to_vec();

        let handle = thread::spawn(move || {
            barrier_a.wait();
            write_bytes_atomic(&target_a, &payload_a, false, false)
        });

        barrier.wait();
        let res_b = write_bytes_atomic(&target, &payload_b, false, false);
        let res_a = handle.join().expect("join concurrent writer");

        match (res_a, res_b) {
            (Ok(()), Err(err)) => {
                assert!(
                    err.contains("refusing to overwrite") || err.contains("Target exists"),
                    "round {round}: unexpected loser error: {err}"
                );
                assert_eq!(fs::read(&target).unwrap(), b"CONCURRENT_WRITER_A_PAYLOAD");
            }
            (Err(err), Ok(())) => {
                assert!(
                    err.contains("refusing to overwrite") || err.contains("Target exists"),
                    "round {round}: unexpected loser error: {err}"
                );
                assert_eq!(fs::read(&target).unwrap(), b"CONCURRENT_WRITER_B_PAYLOAD");
            }
            (other_a, other_b) => {
                panic!(
                    "round {round}: expected exactly one winner and one AlreadyExists refusal, got A={other_a:?}, B={other_b:?}"
                );
            }
        }
    }

    // Verify no leftover staging temp files remain after refusals or races.
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp."))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "leftover staging files: {leftover_tmps:?}"
    );
}

/// Submits `path` for `kind` in one step, closing the prompt again on failure.
fn request(
    app: &mut DesktopStudioApp,
    kind: impl Into<PathKind>,
    path: &Path,
) -> Result<PathRequestOutcome, String> {
    app.open_path_request(kind, path.display().to_string());
    let result = app.submit_path_request();
    if result.is_err() {
        assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
        app.cancel_path_request();
    }
    result
}

fn completed(kind: impl Into<PathKind>, path: &Path) -> PathRequestOutcome {
    PathRequestOutcome::Completed {
        kind: kind.into(),
        path: path.to_path_buf(),
        overwrote_existing: false,
    }
}

/// Exports to a fresh `path`, then checks that an existing file at that path
/// survives until the overwrite is confirmed. Returns the exported bytes.
fn export_new_then_overwrite(
    app: &mut DesktopStudioApp,
    kind: AuthoringPathKind,
    path: &Path,
) -> Vec<u8> {
    assert_eq!(request(app, kind, path).unwrap(), completed(kind, path));
    let exported = fs::read(path).unwrap();
    fs::write(path, b"SOMEONE ELSE'S FILE").unwrap();
    assert_eq!(
        request(app, kind, path).unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: kind.into(),
            path: path.to_path_buf(),
        }
    );
    assert_eq!(fs::read(path).unwrap(), b"SOMEONE ELSE'S FILE");
    assert_eq!(app.confirm_path_overwrite().unwrap(), path);
    assert_ne!(fs::read(path).unwrap(), b"SOMEONE ELSE'S FILE");
    exported
}

/// A folder export fills a new or empty folder and leaves any other alone.
fn export_to_folders(app: &mut DesktopStudioApp, kind: AuthoringPathKind, parent: &Path) {
    let new = parent.join("new v1.2");
    // A trailing separator is fine for a folder.
    let typed = PathBuf::from(format!("{}/", new.display()));
    assert_eq!(request(app, kind, &typed).unwrap(), completed(kind, &new));

    let empty = parent.join("empty");
    fs::create_dir(&empty).unwrap();
    assert_eq!(request(app, kind, &empty).unwrap(), completed(kind, &empty));

    let full = parent.join("full");
    fs::create_dir(&full).unwrap();
    fs::write(full.join("notes.txt"), b"mine").unwrap();
    let error = request(app, kind, &full).unwrap_err();
    assert!(error.contains("refusing to overwrite"), "{error}");
    assert_eq!(names(&full), ["notes.txt"]);

    let file = parent.join("file");
    fs::write(&file, b"mine").unwrap();
    let error = request(app, kind, &file).unwrap_err();
    assert!(error.contains("not a folder"), "{error}");
    assert_eq!(fs::read(&file).unwrap(), b"mine");
    assert_eq!(names(parent), ["empty", "file", "full", "new v1.2"]);
}

/// Sorted names in `dir`, including hidden staging leftovers.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn wav_bytes(frames: usize) -> Vec<u8> {
    let samples: Vec<i16> = (0..frames * 2).map(|i| (i % 200) as i16 * 50).collect();
    mediaio::wav::encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, &samples)
}

#[test]
fn dots_in_a_name_are_not_taken_for_the_extension() {
    use AuthoringPathKind as A;
    use PathRequestKind as P;
    let cases: &[(PathKind, &str)] = &[
        (P::ProjectSaveAs.into(), "bssession"),
        (P::ProjectOpen.into(), "bssession"),
        (P::ExportCadStep.into(), "step"),
        (P::ExportCadStl.into(), "stl"),
        (P::ExportCadGcode.into(), "nc"),
        (P::ExportGeoSvg.into(), "svg"),
        (P::ExportImagePng.into(), "png"),
        (P::ExportDccHeroGlb.into(), "glb"),
        (P::ExportPlayableLevel.into(), "bslevel"),
        (A::ExportDawWav.into(), "wav"),
        (A::OpenDawSong.into(), "daw"),
        (A::SaveDawSong.into(), "daw"),
        (A::ExportMediaMp4.into(), "mp4"),
        (A::ExportMediaEdl.into(), "edl"),
        (A::OpenEdaBoard.into(), "bspcb2"),
        (A::SaveEdaBoard.into(), "bspcb2"),
        (A::ExportCadPartStep.into(), "step"),
        (A::ExportCadPartDxf.into(), "dxf"),
        (A::OpenModel.into(), "model"),
        (A::SaveModel.into(), "model"),
    ];
    for &(kind, ext) in cases {
        for stem in ["part v1.2", "part", "a.b.c", "/no such dir.d/part v1.2"] {
            let want = PathBuf::from(format!("{stem}.{ext}"));
            assert_eq!(normalize_request_path(kind, stem).unwrap(), want);
            // A name that already has the extension stays as typed.
            let typed = format!("{stem}.{ext}");
            assert_eq!(normalize_request_path(kind, &typed).unwrap(), want);
            let upper = format!("{stem}.{}", ext.to_uppercase());
            assert_eq!(
                normalize_request_path(kind, &upper).unwrap(),
                PathBuf::from(&upper)
            );
        }
        // One dot only after a trailing dot.
        assert_eq!(
            normalize_request_path(kind, "part.").unwrap(),
            PathBuf::from(format!("part.{ext}"))
        );
    }
    for kind in [
        PathKind::from(P::ExportCadStep),
        A::ExportCadPartStep.into(),
    ] {
        assert_eq!(
            normalize_request_path(kind, "part.stp").unwrap(),
            PathBuf::from("part.stp")
        );
    }

    // Imports and folders are used exactly as typed.
    for kind in [
        A::ImportDawWav,
        A::ImportFootage,
        A::ImportPicture,
        A::ExportDawStems,
        A::ExportEdaGerber,
        A::ExportGamePackage,
    ] {
        assert_eq!(
            normalize_request_path(kind, "take v1.2").unwrap(),
            PathBuf::from("take v1.2")
        );
    }
    assert!(normalize_request_path(A::ExportGamePackage, "/").is_err());
}

#[test]
fn dotted_names_save_export_and_reopen() {
    let tmp = TempTestDir::new("dotted_names");
    let mut app = DesktopStudioApp::new_cpu_preview();

    let typed = tmp.path().join("part v1.2");
    let stl = tmp.path().join("part v1.2.stl");
    assert_eq!(
        request(&mut app, PathRequestKind::ExportCadStl, &typed).unwrap(),
        completed(PathRequestKind::ExportCadStl, &stl)
    );

    let project = tmp.path().join("part v1.2.bssession");
    request(&mut app, PathRequestKind::ProjectSaveAs, &typed).unwrap();
    assert_eq!(app.project_path(), Some(project.clone()));
    request(&mut app, PathRequestKind::ProjectOpen, &typed).unwrap();
    assert_eq!(app.project_path(), Some(project.clone()));

    // A copy under another extension opens by its exact name.
    let backup = tmp.path().join("part v1.2.bssession.bak");
    fs::copy(&project, &backup).unwrap();
    request(&mut app, PathRequestKind::ProjectOpen, &backup).unwrap();
    assert_eq!(app.project_path(), Some(backup));
}

#[test]
fn project_names_keep_a_typed_extension() {
    use PathRequestKind as P;
    for kind in [P::ProjectSaveAs, P::ProjectOpen] {
        for name in ["it's a project.bs", "scene v1.2.bs", "scene.BS", "a.json"] {
            assert_eq!(
                normalize_request_path(kind, name).unwrap(),
                PathBuf::from(name)
            );
        }
        for name in ["scene v1.2", "scene v1.2b", "a.b.c", "Dr. Who scene"] {
            assert_eq!(
                normalize_request_path(kind, name).unwrap(),
                PathBuf::from(format!("{name}.bssession"))
            );
        }
    }
    // Exports still end in their own format.
    assert_eq!(
        normalize_request_path(P::ExportCadStl, "part.bs").unwrap(),
        PathBuf::from("part.bs.stl")
    );

    let tmp = TempTestDir::new("project_bs");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let project = tmp.path().join("it's a project.bs");
    request(&mut app, P::ProjectSaveAs, &project).unwrap();
    assert_eq!(names(tmp.path()), ["it's a project.bs"]);
    assert_eq!(app.project_path(), Some(project.clone()));

    // The exact name wins over a longer one beside it.
    fs::write(tmp.path().join("it's a project.bs.bssession"), b"other").unwrap();
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    request(&mut reopened, P::ProjectOpen, &project).unwrap();
    assert_eq!(reopened.project_path(), Some(project));
}

#[test]
fn drives_without_hard_links_still_never_overwrite() {
    let tmp = TempTestDir::new("no_hard_links");
    let errors = [
        io::ErrorKind::Unsupported,
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::CrossesDevices,
        io::ErrorKind::TooManyLinks,
        io::ErrorKind::Other,
    ];
    let mut expected = Vec::new();
    for (i, kind) in errors.into_iter().enumerate() {
        let no_links = |_: &Path, _: &Path| Err(io::Error::from(kind));
        let path = tmp.path().join(format!("new {i}.bin"));
        write_new_bytes_with_link(&path, b"payload", false, no_links).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"payload");

        let error = write_new_bytes_with_link(&path, b"other", false, no_links).unwrap_err();
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"payload");

        // Another program creates the file after every earlier check.
        let raced = tmp.path().join(format!("raced {i}.bin"));
        let error = write_new_bytes_with_link(&raced, b"ours", false, |_, to| {
            fs::write(to, b"theirs")?;
            Err(io::Error::from(kind))
        })
        .unwrap_err();
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert_eq!(fs::read(&raced).unwrap(), b"theirs");
        expected.extend([format!("new {i}.bin"), format!("raced {i}.bin")]);
    }

    // Exactly one of several writers of the same name wins, with its whole file.
    let target = tmp.path().join("contested.bin");
    let barrier = Barrier::new(4);
    let winners: Vec<u8> = thread::scope(|scope| {
        let writers: Vec<_> = (0..4_u8)
            .map(|id| {
                let (target, barrier) = (&target, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    write_new_bytes_with_link(target, &vec![id; 100_000], false, |_, _| {
                        Err(io::ErrorKind::Unsupported.into())
                    })
                    .is_ok()
                    .then_some(id)
                })
            })
            .collect();
        writers
            .into_iter()
            .filter_map(|writer| writer.join().unwrap())
            .collect()
    });
    assert_eq!(winners.len(), 1);
    assert_eq!(fs::read(&target).unwrap(), vec![winners[0]; 100_000]);
    expected.push("contested.bin".into());
    expected.sort();
    assert_eq!(names(tmp.path()), expected, "no staging files left");
}

#[test]
fn authoring_kinds_describe_themselves_and_drive_the_prompt() {
    let mut state = PathRequestState::default();
    for kind in AuthoringPathKind::ALL {
        state.open(kind, "x");
        assert_eq!(state.path_kind(), Some(kind.into()));
        assert_eq!(state.kind(), None, "not a Studio panel request");
        assert_eq!(state.title(), Some(kind.title()));
        assert!(!kind.noun().is_empty());
        assert!(!kind.is_folder() || kind.is_write());
    }
    let mut titles: Vec<_> = AuthoringPathKind::ALL.map(AuthoringPathKind::title).into();
    titles.sort_unstable();
    titles.dedup();
    assert_eq!(titles.len(), AuthoringPathKind::ALL.len());

    // Every kind reports a missing folder or file and touches nothing.
    let tmp = TempTestDir::new("authoring_missing");
    let mut app = DesktopStudioApp::new_cpu_preview();
    for kind in AuthoringPathKind::ALL {
        let error = request(&mut app, kind, &tmp.path().join("absent/file")).unwrap_err();
        assert!(error.contains("Parent folder does not exist"), "{error}");
        if !kind.is_write() {
            let error = request(&mut app, kind, &tmp.path().join("missing")).unwrap_err();
            let want = format!("No {} file at", kind.noun());
            assert!(error.contains(&want), "{error}");
        }
    }
    assert!(names(tmp.path()).is_empty());
}

#[test]
fn daw_wav_stems_and_song_use_chosen_paths() {
    use AuthoringPathKind as A;
    let tmp = TempTestDir::new("daw");
    let take = tmp.path().join("take v1.2.wav");
    fs::write(&take, wav_bytes(DAW_SAMPLE_RATE as usize / 4)).unwrap();

    let mut app = DesktopStudioApp::new_cpu_preview();
    let wav = tmp.path().join("mix.wav");
    let error = request(&mut app, A::ExportDawWav, &wav).unwrap_err();
    assert!(error.contains("Open DAW v2 Workspace first"), "{error}");
    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap();
    let error = request(&mut app, A::ExportDawWav, &wav).unwrap_err();
    assert!(error.contains("nothing to export"), "{error}");
    assert!(!wav.exists());

    request(&mut app, A::ImportDawWav, &take).unwrap();
    assert_eq!(app.daw_workspace().unwrap().track_names(), ["take v1.2"]);

    let exported = export_new_then_overwrite(&mut app, A::ExportDawWav, &wav);
    let bounce = app.daw_workspace().unwrap().last_bounce().unwrap();
    assert_eq!(exported, bounce.master);
    assert_eq!(fs::read(&wav).unwrap(), bounce.master);

    let folders = tmp.path().join("stems");
    fs::create_dir(&folders).unwrap();
    export_to_folders(&mut app, A::ExportDawStems, &folders);
    let files = names(&folders.join("new v1.2"));
    assert_eq!(files.len(), 3, "{files:?}");
    assert!(files.contains(&"master.wav".to_owned()));
    assert!(files.contains(&"song.daw".to_owned()));

    // Saving makes the song clean, so another may be opened.
    let song = tmp.path().join("song.daw");
    assert!(app.daw_workspace().unwrap().dirty());
    let error = request(&mut app, A::OpenDawSong, &folders.join("new v1.2/song.daw")).unwrap_err();
    assert!(error.contains("Save the song"), "{error}");
    export_new_then_overwrite(&mut app, A::SaveDawSong, &song);
    let ws = app.daw_workspace().unwrap();
    assert!(!ws.dirty());
    assert_eq!(ws.path(), Some(song.as_path()));
    let mut saved = DawWorkspace::new(1.0).unwrap();
    saved.load_daw_file(&song).unwrap();
    assert_eq!(saved.track_names(), ["take v1.2"]);

    // Opening works from a closed workspace, and a bad file leaves it closed.
    let mut other = DesktopStudioApp::new_cpu_preview();
    other.select_studio(StudioId::Audio);
    let corrupt = tmp.path().join("corrupt.daw");
    fs::write(&corrupt, b"not a song").unwrap();
    assert!(request(&mut other, A::OpenDawSong, &corrupt).is_err());
    assert!(other.daw_workspace().is_none());
    request(&mut other, A::OpenDawSong, &tmp.path().join("song")).unwrap();
    assert_eq!(other.daw_workspace().unwrap().track_names(), ["take v1.2"]);
}

#[test]
fn media_footage_edl_and_mp4_use_chosen_paths() {
    use AuthoringPathKind as A;
    let tmp = TempTestDir::new("media");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);

    let edl = export_new_then_overwrite(&mut app, A::ExportMediaEdl, &tmp.path().join("cut.edl"));
    assert!(String::from_utf8(edl).unwrap().contains("INTRO_SHOT"));

    // The selected clip gets the file. Clip 3 is on an audio track.
    let sound = tmp.path().join("bed.wav");
    fs::write(&sound, wav_bytes(DAW_SAMPLE_RATE as usize)).unwrap();
    app.workspace.interactive.media.selected_clip_idx = 2;
    match request(&mut app, A::ImportFootage, &sound) {
        Ok(_) => {
            let footage = app.media_footage();
            assert_eq!(footage.len(), 1);
            assert_eq!(footage[0].clip_id, 3);
            assert_eq!(footage[0].footage.path, sound);
        }
        Err(error) => {
            assert!(error.contains("FFmpeg is unavailable"), "{error}");
            assert!(app.media_footage().is_empty());
        }
    }
    app.workspace.interactive.media.clips.clear();
    let error = request(&mut app, A::ImportFootage, &sound).unwrap_err();
    assert!(error.contains("Select a Media clip"), "{error}");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let movie = tmp.path().join("reel v1.2.mp4");
    if desktop_studio::resolve_studio_ffmpeg().is_ok() {
        let bytes = export_new_then_overwrite(&mut app, A::ExportMediaMp4, &movie);
        assert_eq!(&bytes[4..8], b"ftyp");
        assert_eq!(names(tmp.path()), ["bed.wav", "cut.edl", "reel v1.2.mp4"]);
    } else {
        let error = request(&mut app, A::ExportMediaMp4, &movie).unwrap_err();
        assert!(error.contains("ffmpeg"), "{error}");
        assert_eq!(names(tmp.path()), ["bed.wav", "cut.edl"]);
    }
}

#[test]
fn pictures_import_as_layers() {
    let tmp = TempTestDir::new("picture");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    let picture = tmp.path().join("photo.png");
    let png = mediaio::export_rgba_png_bytes(8, 4, &[200; 8 * 4 * 4]).unwrap();
    fs::write(&picture, png).unwrap();
    request(&mut app, AuthoringPathKind::ImportPicture, &picture).unwrap();
    let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
    assert!(doc.layers().iter().any(|layer| layer.name == "photo.png"));

    let layers = doc.layer_count();
    fs::write(&picture, b"not a picture").unwrap();
    assert!(request(&mut app, AuthoringPathKind::ImportPicture, &picture).is_err());
    let doc = app.workspace.interactive.image_doc.as_ref().unwrap();
    assert_eq!(doc.layer_count(), layers);
}

#[test]
fn boards_and_gerber_use_chosen_paths() {
    use AuthoringPathKind as A;
    let tmp = TempTestDir::new("eda");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    let file = tmp.path().join("board.bspcb2");
    let error = request(&mut app, A::SaveEdaBoard, &file).unwrap_err();
    assert!(error.contains("No active .bspcb2"), "{error}");

    // Without a board document the grid board is exported.
    let grid = tmp.path().join("grid");
    request(&mut app, A::ExportEdaGerber, &grid).unwrap();
    assert!(names(&grid).contains(&"top.gbr".to_owned()));

    let mut board = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    board.route().unwrap();
    let revision = board.revision_sha256().unwrap();
    app.set_eda_board_doc(Some(board));
    let folders = tmp.path().join("gerber");
    fs::create_dir(&folders).unwrap();
    export_to_folders(&mut app, A::ExportEdaGerber, &folders);
    verify_fab_bundle(&folders.join("new v1.2")).unwrap();
    verify_fab_bundle(&folders.join("empty")).unwrap();

    // An unsaved board is kept. Once saved, another may be opened.
    let small = tmp.path().join("small v1.2.bspcb2");
    let blank = EdaBoardDocument::new("small", 20.0, 10.0).unwrap();
    blank.save_new(&small).unwrap();
    let error = request(&mut app, A::OpenEdaBoard, &small).unwrap_err();
    assert!(error.contains("Save the board"), "{error}");
    let kept = app.eda_board_doc().unwrap().revision_sha256().unwrap();
    assert_eq!(kept, revision);
    export_new_then_overwrite(&mut app, A::SaveEdaBoard, &file);
    let saved = EdaBoardDocument::open(&file).unwrap();
    assert_eq!(saved.revision_sha256().unwrap(), revision);

    request(&mut app, A::OpenEdaBoard, &tmp.path().join("small v1.2")).unwrap();
    assert_eq!(app.eda_board_doc().unwrap().name, "small");
    assert!(!app.can_undo_document(DocumentKind::Eda));
}

#[test]
fn the_open_cad_part_exports_step_and_dxf() {
    use AuthoringPathKind as A;
    let tmp = TempTestDir::new("cad_part");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let step = tmp.path().join("part v1.2.step");
    let dxf = tmp.path().join("part v1.2.dxf");
    for (kind, path) in [(A::ExportCadPartStep, &step), (A::ExportCadPartDxf, &dxf)] {
        let error = request(&mut app, kind, path).unwrap_err();
        assert!(error.contains("no CAD part is open"), "{error}");
    }
    if !is_occt_available() {
        let error = app
            .create_cad_part(OcctBrepPreset::ChamferedBlock)
            .unwrap_err();
        assert!(error.contains("requires the native OCCT library"));
        return;
    }
    app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
    let id = app.active_cad_part().unwrap().part_id().to_owned();
    let bytes = export_new_then_overwrite(&mut app, A::ExportCadPartStep, &step);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("ISO-10303-21") && text.contains(&id));
    let bytes = export_new_then_overwrite(&mut app, A::ExportCadPartDxf, &dxf);
    assert!(String::from_utf8(bytes).unwrap().contains("ENTITIES"));
}

#[test]
fn models_save_and_open_at_chosen_paths() {
    use AuthoringPathKind as A;
    let tmp = TempTestDir::new("model");
    let file = tmp.path().join("tower v1.2.model");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    assert!(request(&mut app, A::SaveModel, &file).is_err());
    app.run_script_text("model_new\nmodel_set floors 4")
        .unwrap();
    let triangles = app.dag().source_tri_count;
    let error = request(&mut app, A::OpenModel, &file).unwrap_err();
    assert!(error.contains("No model file at"), "{error}");
    let bytes = export_new_then_overwrite(&mut app, A::SaveModel, &file);
    assert_eq!(fs::read(&file).unwrap(), bytes);

    // The saved model may be replaced, and later plain saves go on working.
    app.run_script_text("model_new").unwrap();
    assert_ne!(app.dag().source_tri_count, triangles);
    let error = request(&mut app, A::OpenModel, &file).unwrap_err();
    assert!(error.contains("Save your model"), "{error}");
    request(&mut app, A::SaveModel, &tmp.path().join("second")).unwrap();
    request(&mut app, A::OpenModel, &tmp.path().join("tower v1.2")).unwrap();
    assert_eq!(app.dag().source_tri_count, triangles);
}

#[test]
fn game_packages_fill_a_chosen_folder() {
    let tmp = TempTestDir::new("game");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let kind = AuthoringPathKind::ExportGamePackage;
    if desktop_studio::resolve_broadsword_game_exe(None).is_err() {
        let error = request(&mut app, kind, &tmp.path().join("game")).unwrap_err();
        assert!(error.contains("broadsword-game"), "{error}");
        assert!(names(tmp.path()).is_empty(), "no partial package is left");
        return;
    }
    export_to_folders(&mut app, kind, tmp.path());
    desktop_studio::verify_portable_game_package(&tmp.path().join("new v1.2")).unwrap();
    desktop_studio::verify_portable_game_package(&tmp.path().join("empty")).unwrap();
}

#[test]
fn loading_a_project_clears_undo_history_and_saving_keeps_it() {
    let tmp = TempTestDir::new("undo_history");
    let first = tmp.path().join("first.bssession");
    let second = tmp.path().join("second.bssession");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let kind = DocumentKind::Sim;
    let default_load = app.workspace.interactive.sim.load_kn;
    app.save_project_as(&first).unwrap();
    app.save_project_as(&second).unwrap();

    // Back at the default, the live document matches both projects, so only
    // clearing the history can drop the redo entry.
    let leave_redo = |app: &mut DesktopStudioApp| {
        app.sim_apply_undoable_edit(SimEdit::SetLoad(default_load + 5.0))
            .unwrap();
        assert!(app.undo_document(kind).unwrap());
        assert!(app.can_redo_document(kind));
    };
    leave_redo(&mut app);
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    // A project with nothing but defaults reports its settings.
    assert!(
        app.mode_status.contains("settings only imported"),
        "{}",
        app.mode_status
    );
    assert!(!app.can_redo_document(kind), "F7 reload");
    assert!(!app.any_document_is_dirty());

    leave_redo(&mut app);
    app.open_project(&first).unwrap();
    assert!(!app.can_redo_document(kind), "open");
    assert!(!app.any_document_is_dirty());

    leave_redo(&mut app);
    request(&mut app, PathRequestKind::ProjectOpen, &second).unwrap();
    assert!(!app.can_redo_document(kind), "open through the prompt");
    assert_eq!(app.workspace.interactive.sim.load_kn, default_load);

    // A failed open keeps the project and its history.
    leave_redo(&mut app);
    let corrupt = tmp.path().join("corrupt.bssession");
    fs::write(&corrupt, b"not a project").unwrap();
    assert!(request(&mut app, PathRequestKind::ProjectOpen, &corrupt).is_err());
    assert!(app.can_redo_document(kind));

    // Each way of saving marks the documents clean and keeps their undo steps.
    let overwritten = tmp.path().join("overwritten.bssession");
    fs::write(&overwritten, b"old").unwrap();
    for (step, save) in [
        (|app| app.save_project().map(drop)) as fn(&mut DesktopStudioApp) -> Result<(), String>,
        |app| app.handle_event(HostEvent::QuickSaveSession).map(drop),
    ]
    .into_iter()
    .enumerate()
    {
        app.sim_apply_undoable_edit(SimEdit::SetLoad(default_load + 10.0 + step as f32))
            .unwrap();
        assert!(app.document_is_dirty(kind));
        save(&mut app).unwrap();
        assert!(!app.document_is_dirty(kind), "save {step}");
        assert!(app.can_undo_document(kind), "save {step}");
    }
    app.sim_apply_undoable_edit(SimEdit::SetLoad(default_load + 20.0))
        .unwrap();
    app.open_path_request(
        PathRequestKind::ProjectSaveAs,
        overwritten.display().to_string(),
    );
    app.submit_path_request().unwrap();
    app.confirm_path_overwrite().unwrap();
    assert!(!app.document_is_dirty(kind));
    assert!(app.undo_document(kind).unwrap());
    assert!(
        app.document_is_dirty(kind),
        "the save point moved with the save"
    );
}

#[test]
fn bsproject_opt_in_prompts_and_filters_validate_like_bssession() {
    use PathRequestKind as P;

    // Legacy .bssession stays the default; .bsproject is opt-in in project filters.
    for kind in [P::ProjectSaveAs, P::ProjectOpen] {
        assert_eq!(kind.default_extension(), Some("bssession"));
        assert_eq!(kind.extensions(), &["bssession", "bsproject"]);
        assert_eq!(PathKind::from(kind).extensions(), &["bssession", "bsproject"]);

        assert_eq!(
            normalize_request_path(kind, "untitled scene").unwrap(),
            PathBuf::from("untitled scene.bssession")
        );
        for typed in [
            "hero.bsproject",
            "hero.BSPROJECT",
            "part v1.2.bsproject",
            "work.v2/hero scene.bsproject",
        ] {
            assert_eq!(
                normalize_request_path(kind, typed).unwrap(),
                PathBuf::from(typed)
            );
        }
        assert_eq!(
            normalize_request_path(kind, "\"my folder/hero scene.bsproject\"").unwrap(),
            PathBuf::from("my folder/hero scene.bsproject")
        );
        assert_eq!(
            normalize_request_path(kind, "'my folder/hero scene.bsproject'").unwrap(),
            PathBuf::from("my folder/hero scene.bsproject")
        );
        for bad in ["", "   ", "dir.bsproject/", "bad\0.bsproject"] {
            assert!(normalize_request_path(kind, bad).is_err(), "{kind:?} {bad:?}");
        }
    }

    let tmp = TempTestDir::new("bsproject_validation");
    let missing_parent = tmp.path().join("absent").join("scene.bsproject");
    assert!(check_parent_folder(&missing_parent, false).is_err());
    assert!(check_parent_folder(&missing_parent, true).is_ok());

    let missing_err = validate_read_target(P::ProjectOpen, &missing_parent).unwrap_err();
    assert!(
        missing_err.contains("No project file at")
            && missing_err.contains("parent folder does not exist"),
        "{missing_err}"
    );

    let dir_target = tmp.path().join("folder.bsproject");
    fs::create_dir(&dir_target).unwrap();
    assert!(
        check_writable_target(&dir_target)
            .unwrap_err()
            .contains("directory")
    );
    assert!(
        validate_read_target(P::ProjectOpen, &dir_target)
            .unwrap_err()
            .contains("directory")
    );

    let missing_leaf = tmp.path().join("missing.bsproject");
    assert!(
        validate_read_target(P::ProjectOpen, &missing_leaf)
            .unwrap_err()
            .contains("No project file at")
    );

    let existing = tmp.path().join("existing scene.bsproject");
    let sentinel = b"EXISTING_BSPROJECT_SENTINEL";
    fs::write(&existing, sentinel).unwrap();
    assert!(validate_read_target(P::ProjectOpen, &existing).is_ok());
    assert!(check_writable_target(&existing).is_ok());

    let mut app = DesktopStudioApp::new_cpu_preview();

    // Missing parent folder is refused by Save As without creating directories.
    app.open_path_request(P::ProjectSaveAs, missing_parent.display().to_string());
    let err = app.submit_path_request().unwrap_err();
    assert!(err.contains("Parent folder does not exist"), "{err}");
    assert!(!missing_parent.parent().unwrap().exists());
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    app.cancel_path_request();

    // Existing .bsproject requires explicit overwrite confirmation and preserves bytes on cancel.
    app.open_path_request(P::ProjectSaveAs, existing.display().to_string());
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: P::ProjectSaveAs.into(),
            path: existing.clone(),
        }
    );
    assert_eq!(fs::read(&existing).unwrap(), sentinel);
    app.cancel_path_request();
    assert_eq!(fs::read(&existing).unwrap(), sentinel);

    // Read-only .bsproject is refused even after overwrite confirmation.
    let locked = tmp.path().join("locked.bsproject");
    fs::write(&locked, b"LOCKED_BSPROJECT").unwrap();
    set_file_readonly(&locked, true);
    app.open_path_request(P::ProjectSaveAs, locked.display().to_string());
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: P::ProjectSaveAs.into(),
            path: locked.clone(),
        }
    );
    let err = app.confirm_path_overwrite().unwrap_err();
    assert!(
        err.to_ascii_lowercase().contains("read-only"),
        "expected read-only error, got: {err}"
    );
    assert_eq!(fs::read(&locked).unwrap(), b"LOCKED_BSPROJECT");
    app.cancel_path_request();

    // Open prompt validates missing file and directory target just like .bssession.
    app.open_path_request(P::ProjectOpen, missing_leaf.display().to_string());
    assert!(
        app.submit_path_request()
            .unwrap_err()
            .contains("No project file at")
    );
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    app.cancel_path_request();

    app.open_path_request(P::ProjectOpen, dir_target.display().to_string());
    assert!(
        app.submit_path_request()
            .unwrap_err()
            .contains("directory")
    );
    app.cancel_path_request();

    // Opening a .bsproject while dirty asks before discarding unsaved edits.
    let default_load = app.workspace.interactive.sim.load_kn;
    app.sim_apply_undoable_edit(SimEdit::SetLoad(default_load + 5.0))
        .unwrap();
    app.open_path_request(P::ProjectOpen, existing.display().to_string());
    assert!(matches!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsDiscardConfirmation { path, .. } if path == existing
    ));
    app.cancel_path_request();

    // The in-app folder browser lists both .bssession and .bsproject and filters cleanly.
    let legacy = tmp.path().join("legacy.bssession");
    fs::write(&legacy, b"LEGACY").unwrap();
    app.open_path_request(P::ProjectOpen, tmp.path().display().to_string());
    assert!(app.open_file_browser());
    let listed: Vec<String> = app
        .file_browser()
        .unwrap()
        .rows()
        .iter()
        .map(|row| row.label.clone())
        .collect();
    assert!(listed.iter().any(|name| name == "legacy.bssession"));
    assert!(listed.iter().any(|name| name == "existing scene.bsproject"));
    for ch in ".bsproject".chars() {
        assert!(app.file_browser_event(HostEvent::TextChar(ch)));
    }
    let filtered: Vec<String> = app
        .file_browser()
        .unwrap()
        .rows()
        .iter()
        .filter(|row| row.label.ends_with(".bssession") || row.label.ends_with(".bsproject"))
        .map(|row| row.label.clone())
        .collect();
    assert!(!filtered.iter().any(|name| name == "legacy.bssession"));
    assert!(filtered.iter().any(|name| name == "existing scene.bsproject"));
    app.cancel_path_request();
}
