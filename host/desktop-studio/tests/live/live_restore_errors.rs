//! Live publication must also roll back after every move succeeded, if Studio
//! cannot adopt the expanded artifact index.

use crate::scratch;

use std::fs;
use std::path::PathBuf;

use desktop_studio::DesktopStudioApp;
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel};

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn late_index_failure_preserves_assets_files_and_index_then_allows_retry() {
    let project = Project(scratch::create_dir(std::env::temp_dir(), "live rollback"));
    let mut app = DesktopStudioApp::new_cpu_preview();
    let mut level = PlayableLevel::new("courtyard");
    level.player_spawn = [-12.0, 0.0, 12.0];
    level.entities = vec![
        LevelEntity {
            id: 1,
            name: "spawn".into(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: level.player_spawn,
            yaw: 0.0,
            speed: 0.0,
        },
        LevelEntity {
            id: 2,
            name: "drone".into(),
            kind: LevelEntityKind::PatrolDrone,
            pos: [6.0, 1.5, 6.0],
            yaw: 0.0,
            speed: 4.5,
        },
    ];
    app.apply_playable_level(&level).unwrap();
    app.save_project_as(&project.0.join("demo.bssession"))
        .unwrap();
    app.run_script_text("dcc_live_bundle arena 30").unwrap();
    let folder = project.0.join("demo_artifacts/live/game/arena");
    let manifest = folder.join("bundle_manifest.json");
    let old_manifest = fs::read(&manifest).unwrap();
    fs::write(folder.join("notes"), b"unrelated").unwrap();

    // Retain part of the real bundle. A fresh run now makes both replacements
    // and new files and needs a larger index to describe them.
    let mut prior = app.artifact_index().unwrap();
    let tape = prior
        .records()
        .find(|record| record.path().ends_with("/input_tape.bswtape"))
        .unwrap()
        .clone();
    prior.remove(tape.uri()).unwrap();
    let tape_path = project.0.join(tape.path());
    fs::remove_file(&tape_path).unwrap();
    app.set_artifact_index(prior.clone()).unwrap();
    let db = app.workspace.context.doc.db.clone();

    // Use the actual studio-document budget. Preparation, the worker and file
    // moves can succeed. The error is from staging the new index on the app.
    let bytes: usize = app
        .capture_session()
        .studio_docs()
        .map(|(_, v)| v.len())
        .sum();
    app.set_project_doc("padding", "x".repeat((8 << 20) - bytes))
        .unwrap();
    let command = "dcc_live_bundle arena 60";
    let error = app.run_script_text(command).expect_err("full project");
    assert!(
        error.contains("studio documents exceed the project size limit"),
        "{error}"
    );
    assert_eq!(app.artifact_index().unwrap(), prior);
    assert!(app.check_project_artifacts().unwrap().is_clean());
    assert_eq!(fs::read(&manifest).unwrap(), old_manifest);
    assert!(!tape_path.exists());
    assert_eq!(fs::read(folder.join("notes")).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
    let current = &app.workspace.context.doc.db;
    assert_eq!(current.asset_count(), db.asset_count());
    for asset in db.records() {
        assert_eq!(current.get_by_uri(&asset.uri), Some(asset));
        assert_eq!(current.dependencies(asset.id), db.dependencies(asset.id));
    }

    app.remove_project_doc("padding").unwrap();
    app.run_script_text(command)
        .expect("retry after freeing space");
    let report = app.check_project_artifacts().unwrap();
    assert_eq!(report.intact, 5);
    assert!(report.is_clean());
    assert_ne!(fs::read(&manifest).unwrap(), old_manifest);
    assert!(tape_path.is_file());
    assert_eq!(fs::read(folder.join("notes")).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}
