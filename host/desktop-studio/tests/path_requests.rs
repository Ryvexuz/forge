//! Integration tests for Wave 11-C chosen import/export paths, typed path
//! prompt validation, read-only target protection, and explicit overwrite
//! confirmation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use desktop_studio::path_requests::{
    PathRequestKind, PathRequestOptions, PathRequestOutcome, PathRequestPhase, PathRequestState,
    write_bytes_atomic,
};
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
        Some((PathRequestKind::ImportObj, obj_path.as_path()))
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
        Some((PathRequestKind::ImportGlb, glb_path.as_path()))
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
        Some((PathRequestKind::ImportDem, dem_path.as_path()))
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
            kind: PathRequestKind::ExportImagePng,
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
            kind: PathRequestKind::ExportImagePng,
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
            kind: PathRequestKind::ExportImagePng,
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
            kind: PathRequestKind::ExportImagePng,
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
            kind: PathRequestKind::ExportImagePng,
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
