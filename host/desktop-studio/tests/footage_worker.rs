//! Bound audio must first be decoded on the worker. Hold a real grant check
//! between blocks to observe UI activity, cancellation and input replacement.
#[path = "../src/live_adapters/media_delivery.rs"]
mod media_delivery;
mod scratch;

use asset_db::{AssetDb, sha256_hex};
use compositor::ColorWheelsGrade;
use desktop_studio::{
    DesktopStudioApp as App, media_workspace, nle_delivery_bridge,
    project_docs::media_ws,
    studio_shell::StudioId,
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use media_delivery::{MediaDeliveryOptions, deliver_media_workspace};
use media_workspace::MediaWorkspaceConfig;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};
use window_input::latency::FakeClock;

const TIMEOUT: Duration = Duration::from_secs(90);
const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 128,
    height: 72,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 1 << 20,
};

struct Edit(PathBuf);

impl Drop for Edit {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Edit {
    fn new() -> Self {
        let dir = Self(scratch::create_dir(std::env::temp_dir(), "footage worker"));
        fs::create_dir(dir.0.join("project")).unwrap();
        // Two seconds of the checked-in stereo master, long enough to require
        // several decoder reads and to measure programme loudness.
        let (rate, pcm) = daw::decode_pcm16_wav(include_bytes!(
            "../../../domains/audio/daw/tests/fixtures/v2_project.master.wav"
        ))
        .unwrap();
        assert_eq!((rate, pcm.len()), (48_000, 4_800));
        assert!(pcm.iter().any(|[l, r]| l != r));
        let interleaved = pcm.as_flattened().repeat(20);
        fs::write(
            dir.source(),
            mediaio::encode_pcm16_stereo_wav_bytes(rate, &interleaved),
        )
        .unwrap();
        dir
    }

    fn source(&self) -> PathBuf {
        self.0.join("bound voice.wav")
    }

    fn project(&self) -> PathBuf {
        self.0.join("project/edit.bssession")
    }

    fn app(&self, check: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static) -> App {
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Media);
        let media = &mut app.workspace.interactive.media;
        media.clips.retain(|clip| matches!(clip.id, 1 | 3));
        for clip in &mut media.clips {
            clip.start_sec = 0.;
            clip.duration_sec = 2.;
            clip.gain_db = -3.;
        }
        media.scrub_to(0.);
        app.bind_media_clip(3, &self.source()).unwrap();
        app.open_media_workspace_with(CONFIG).unwrap();
        app.media_workspace_mut()
            .unwrap()
            .set_grade(ColorWheelsGrade {
                exposure_stops: -1.,
                ..ColorWheelsGrade::default()
            })
            .unwrap();
        let doc = media_ws::capture(&app).unwrap().unwrap();
        let prepared = media_ws::prepare_with_check(&doc, &self.0, check).unwrap();
        media_ws::install(&mut app, prepared);
        // Render a different panel during the job. Its frames have no reason to
        // probe the bound file for a foreground Media preview.
        app.select_studio(StudioId::Dcc);
        app.save_project_as(&self.project()).unwrap();
        app
    }

    fn verify_cleanup(&self, app: &App, saved: &[u8], db_count: usize) {
        assert_eq!(fs::read(self.project()).unwrap(), saved);
        let remaining: Vec<_> = fs::read_dir(self.project().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(remaining, [self.project()], "staged files survived");
        assert_eq!(app.artifact_index().unwrap().len(), 0);
        assert_eq!(app.workspace.context.doc.db.records().count(), db_count);
    }

    fn verify_delivery(&self, app: &mut App) {
        let report = app.check_project_artifacts().unwrap();
        assert!(report.is_clean(), "{report}");
        assert_eq!(report.intact, 4);
        let expected = deliver_media_workspace(
            app.media_workspace_mut().unwrap(),
            &MediaDeliveryOptions::ebu_r128("reel"),
            &self.0.join("foreground"),
            &mut AssetDb::new(),
        )
        .unwrap();

        for item in &expected.artifacts {
            let stored = self
                .0
                .join("project/edit_artifacts/live/media/reel")
                .join(item.path.file_name().unwrap());
            let bytes = fs::read(&stored).unwrap();
            assert_eq!(sha256_hex(&bytes), item.sha256, "{}", stored.display());
            assert_eq!(
                app.workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&item.uri)
                    .unwrap()
                    .payload
                    .as_slice(),
                bytes
            );
            eprintln!(
                "{} {}",
                stored.file_name().unwrap().to_string_lossy(),
                item.sha256
            );
        }
        let bytes = fs::read(
            self.0
                .join("project/edit_artifacts/live/media/reel/reel_mix.wav"),
        )
        .unwrap();
        let (rate, shipped) = daw::decode_pcm16_wav(&bytes).unwrap();
        assert_eq!((rate, shipped.len()), (48_000, 96_000));
        assert!(shipped.iter().any(|[l, r]| l.abs_diff(*r) > 500));
        let mut mixed = vec![[0_f32; 2]; shipped.len()];
        app.media_workspace()
            .unwrap()
            .mixer()
            .unwrap()
            .mix_into(0, &mut mixed);
        let gain = 10_f64.powf(expected.loudness.applied_gain_db / 20.0);
        for (i, (sample, src)) in shipped.iter().zip(mixed).enumerate() {
            for (actual, channel) in sample.iter().zip(src) {
                let wanted = f64::from(channel) * gain * 32_767.;
                assert!(
                    (f64::from(*actual) - wanted).abs() <= 1.5,
                    "sample {i}: {actual}, wanted {wanted}"
                );
            }
        }
    }
}

fn hold_pool(app: &mut App) -> Sender<()> {
    app.bg_pool.set_max_concurrent(1);
    let (release, receive) = channel();
    app.bg_pool
        .spawn_job("hold", move |_| {
            let _ = receive.recv();
            Ok("released".to_string())
        })
        .unwrap();
    release
}

/// Send the same events as typing a command into the window palette.
fn start(app: &mut App) -> u64 {
    let clock = FakeClock::new(1_000);
    let mut send = |event| assert!(app.handle_window_event(event, &clock).0);
    let hotkey = |vk, ctrl| {
        translate_key_down(HostKey {
            vk,
            ctrl,
            shift: ctrl,
            captured: !ctrl,
            ..HostKey::default()
        })
        .unwrap()
    };
    send(hotkey('P' as usize, true));
    for c in "media_live_delivery".chars() {
        send(HostEvent::TextChar(c));
    }
    send(hotkey(0x09, false)); // Tab
    for c in "reel".chars() {
        send(HostEvent::TextChar(c));
    }
    let start = Instant::now();
    send(hotkey(0x0D, false)); // Enter
    eprintln!("dispatch {:?}", start.elapsed());
    let status = &app.mode_status;
    assert!(
        status.starts_with("Started live run media/reel"),
        "{status}"
    );
    status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap()
}

fn finish(app: &mut App, id: u64) -> (bool, String) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let info = app.bg_pool.job_info(id).unwrap();
        if info.completed {
            app.step_and_render().unwrap();
            return (info.succeeded, info.summary);
        }
        assert!(Instant::now() < deadline, "{info:?}");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn live_delivery_preserves_its_own_mix_when_reused_as_bound_footage() {
    let edit = Edit(scratch::create_dir(std::env::temp_dir(), "bound mix"));
    fs::create_dir(edit.0.join("project")).unwrap();
    fs::write(
        edit.source(),
        include_bytes!("../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav"),
    )
    .unwrap();
    let mut app = edit.app(|_| Ok(()));
    app.run_script_text("media_live_delivery reel").unwrap();
    let root = edit.0.join("project/edit_artifacts/live/media");
    let mix = root.join("reel/reel_mix.wav");
    let original = fs::read(&mix).unwrap();
    app.bind_media_clip(3, &mix).unwrap();
    let index = app.artifact_index().unwrap();
    let records = |app: &App| {
        app.workspace
            .context
            .doc
            .db
            .records()
            .cloned()
            .collect::<Vec<_>>()
    };
    let before = records(&app);
    let attempt = app.run_script_text("media_live_delivery reel -30");
    assert!(
        fs::read(&mix).unwrap() == original,
        "delivery overwrote bound audio"
    );
    let error = attempt.unwrap_err();
    assert!(
        error.contains("bound") && error.contains("reel_mix.wav"),
        "{error}"
    );
    assert_eq!(app.artifact_index().unwrap(), index);
    assert!(records(&app) == before);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    assert_eq!(fs::read_dir(root.join("reel")).unwrap().count(), 4);

    app.run_script_text("media_live_delivery alternate -30")
        .unwrap();
    assert!(fs::read(&mix).unwrap() == original);
    assert!(fs::read(root.join("alternate/alternate_mix.wav")).unwrap() != original);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 8);

    #[cfg(unix)]
    {
        let alias = edit.0.join("linked.wav");
        std::os::unix::fs::symlink(&mix, &alias).unwrap();
        app.bind_media_clip(3, &alias).unwrap();
        let error = app
            .run_script_text("media_live_delivery reel -30")
            .unwrap_err();
        assert!(error.contains("bound"), "{error}");
        assert!(fs::read(&mix).unwrap() == original);
    }

    // Replacing a distinct hard link by rename leaves the bound name intact.
    let retained = edit.0.join("retained.wav");
    fs::hard_link(&mix, &retained).unwrap();
    app.bind_media_clip(3, &retained).unwrap();
    app.run_script_text("media_live_delivery reel -30").unwrap();
    assert!(fs::read(&mix).unwrap() != original);
    assert!(fs::read(&retained).unwrap() == original);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 8);
}

const VIDEO: &[u8] =
    include_bytes!("../../../platform/mediaio/tests/fixtures/codec/pattern_256x256_4f.mp4");

fn confirm_save_as(app: &mut App, path: &Path) -> Result<PathBuf, String> {
    use desktop_studio::path_requests::{PathRequestKind, PathRequestOutcome};

    app.open_path_request(PathRequestKind::ProjectSaveAs, path.display().to_string());
    assert!(matches!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    app.confirm_path_overwrite()
}

#[test]
fn save_with_footage_keeps_the_clip_and_dirty_project_after_overwrite_confirmation() {
    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "save over clip"));
    let path = dir.0.join("clip.mp4");
    let project = dir.0.join("edit.bssession");
    fs::write(&path, VIDEO).unwrap();
    let mut app = App::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    app.bind_media_clip(1, &path).unwrap();
    assert!(app.project_is_dirty());

    let result = confirm_save_as(&mut app, &path);
    assert!(fs::read(&path).unwrap() == VIDEO);
    let err = result.unwrap_err();
    assert!(
        err.contains("bound footage") && err.contains("clip.mp4"),
        "{err}"
    );
    assert_eq!(app.project_path().as_ref(), Some(&project));
    assert_eq!(fs::read(&project).unwrap(), original);
    assert!(app.project_is_dirty());
    assert!(app.cancel_path_request());
    assert_eq!(app.save_project().unwrap(), project);
    assert!(!app.project_is_dirty());
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    let clips = cold.media_footage();
    assert_eq!(clips[0].footage.path, path);
    assert_eq!(clips[0].problem, None);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[test]
fn save_with_footage_reserves_the_offline_name_and_allows_an_unrelated_save() {
    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "missing clip"));
    let folder = dir.0.join("media");
    let source = folder.join("clip.mp4");
    let retained = dir.0.join("retained.mp4");
    let project = dir.0.join("edit.bssession");
    fs::create_dir(&folder).unwrap();
    fs::write(&source, VIDEO).unwrap();
    let mut app = App::new_cpu_preview();
    app.bind_media_clip(1, &source).unwrap();
    fs::rename(&source, &retained).unwrap();
    let result = app.save_project_as(&source);
    assert!(!source.exists());
    let err = result.unwrap_err();
    assert!(
        err.contains("bound footage") && err.contains("clip.mp4"),
        "{err}"
    );
    assert!(app.project_path().is_none());

    // The old media directory is now a file. The offline clip must still
    // round trip and pick up the footage when its folder is restored.
    fs::remove_dir(&folder).unwrap();
    fs::write(&folder, b"placeholder").unwrap();
    app.save_project_as(&project).unwrap();
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    let offline = cold.media_footage();
    assert_eq!(offline[0].footage.path, source);
    assert_eq!(
        offline[0].problem,
        Some(desktop_studio::media_import::FootageError::Missing(
            source.clone()
        ))
    );
    assert_eq!(fs::read(&folder).unwrap(), b"placeholder");
    fs::remove_file(&folder).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::rename(&retained, &source).unwrap();
    assert_eq!(cold.media_footage()[0].problem, None);
    assert!(fs::read(&source).unwrap() == VIDEO);
}

#[cfg(unix)]
#[test]
fn save_with_footage_follows_a_source_link_and_allows_an_independent_name() {
    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "source link"));
    let clip = dir.0.join("clip.mp4");
    let alias = dir.0.join("alias.mp4");
    let separate = dir.0.join("edit.bssession");
    fs::write(&clip, VIDEO).unwrap();
    std::os::unix::fs::symlink(&clip, &alias).unwrap();
    fs::hard_link(&clip, &separate).unwrap();
    let mut app = App::new_cpu_preview();
    app.bind_media_clip(1, &alias).unwrap();
    let result = confirm_save_as(&mut app, &clip);
    assert!(fs::read(&alias).unwrap() == VIDEO);
    assert!(result.unwrap_err().contains("bound footage"));
    assert!(app.cancel_path_request());
    assert_eq!(confirm_save_as(&mut app, &separate).unwrap(), separate);
    assert!(fs::read(&clip).unwrap() == VIDEO);
    let mut cold = App::new_cpu_preview();
    cold.open_project(&separate).unwrap();
    let clips = cold.media_footage();
    assert_eq!(clips[0].footage.path, alias);
    assert_eq!(clips[0].problem, None);
}

#[test]
fn open_project_is_not_a_viewport_export_target_even_after_confirmation() {
    use desktop_studio::path_requests::AuthoringPathKind;

    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "movie project"));
    // Project Save As preserves explicit extensions.
    let path = dir.0.join("edit.mp4");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.save_project_as(&path).unwrap();
    let original = fs::read(&path).unwrap();
    let count = app.workspace.context.doc.db.asset_count();
    fs::create_dir(dir.0.join("elsewhere")).unwrap();
    let alias = dir.0.join("elsewhere/../edit.mp4");
    let check = |err: String| {
        assert!(err.contains("project") && err.contains("edit.mp4"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    };
    check(app.export_media_mp4(&alias, 1).unwrap_err());
    check(app.start_mp4_export(&path, 1).unwrap_err());
    app.set_background_ui_actions(false);
    app.open_path_request(
        AuthoringPathKind::ExportMediaMp4,
        path.display().to_string(),
    );
    app.submit_path_request().unwrap();
    check(app.confirm_path_overwrite().unwrap_err());
    assert_eq!(app.workspace.context.doc.db.asset_count(), count);
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    App::new_cpu_preview().open_project(&path).unwrap();
}

#[test]
fn open_project_survives_delivery_of_bound_footage_to_the_session_name() {
    let dir = Edit(scratch::create_dir(
        std::env::temp_dir(),
        "project and footage",
    ));
    let project = dir.0.join("editor.bssession");
    let source = dir.0.join("source.mp4");
    fs::write(&source, VIDEO).unwrap();
    let mut app = App::new_cpu_preview();
    app.bind_media_clip(1, &source).unwrap();
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    let result = app.run_script_text(&format!("media_deliver '{}' 0 1", project.display()));
    assert!(fs::read(&project).unwrap() == original);
    let err = result.unwrap_err();
    assert!(
        err.contains("project") && err.contains("editor.bssession"),
        "{err}"
    );
    assert!(!dir.0.join("editor.manifest.json").exists());
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    assert_eq!(cold.media_footage()[0].footage.path, source);
}

#[test]
fn open_project_survives_a_generated_delivery_manifest_collision() {
    let dir = Edit(scratch::create_dir(
        std::env::temp_dir(),
        "manifest and project",
    ));
    let project = dir.0.join("final.manifest.json");
    let output = dir.0.join("final.mp4");
    let mut app = App::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    let result = app.run_script_text(&format!("media_deliver '{}' 0 1", output.display()));
    assert!(fs::read(&project).unwrap() == original);
    let err = result.unwrap_err();
    assert!(
        err.contains("project") && err.contains("final.manifest.json"),
        "{err}"
    );
    assert!(!output.exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    App::new_cpu_preview().open_project(&project).unwrap();
}

#[test]
fn open_project_saved_after_movie_dispatch_keeps_the_new_file_and_save_status() {
    let dir = Edit(scratch::create_dir(
        std::env::temp_dir(),
        "movie then save as",
    ));
    let path = dir.0.join("new.mp4");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let job = app.start_mp4_export(&path, 1).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    assert!(info.succeeded, "{info:?}");
    app.save_project_as(&path).unwrap();
    let original = fs::read(&path).unwrap();
    let status = app.mode_status.clone();
    app.step_and_render().unwrap();
    assert!(fs::read(&path).unwrap() == original);
    assert_eq!(app.mode_status, status);
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    App::new_cpu_preview().open_project(&path).unwrap();
}

#[test]
fn bound_footage_survives_direct_and_confirmed_movie_overwrites() {
    use desktop_studio::path_requests::AuthoringPathKind;

    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "bound video"));
    let path = dir.0.join("shot.mp4");
    fs::write(&path, VIDEO).unwrap();
    fs::create_dir(dir.0.join("elsewhere")).unwrap();
    let spelled = dir.0.join("elsewhere/../shot.mp4");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.bind_media_clip(1, &spelled).unwrap();
    let before = app.workspace.context.doc.db.asset_count();
    let check = |err: String| {
        assert!(err.contains("bound") && err.contains("shot.mp4"), "{err}");
        assert!(fs::read(&path).unwrap() == VIDEO);
    };
    check(app.export_media_mp4(&path, 1).unwrap_err());
    check(app.start_mp4_export(&path, 1).unwrap_err());
    check(app.deliver_media_4k(&path, Some(0..1)).unwrap_err());
    check(
        app.run_script_text(&format!("media_deliver '{}' 0 1", path.display()))
            .unwrap_err(),
    );
    app.set_background_ui_actions(false);
    app.open_path_request(
        AuthoringPathKind::ExportMediaMp4,
        path.display().to_string(),
    );
    app.submit_path_request().unwrap();
    check(app.confirm_path_overwrite().unwrap_err());
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn a_delivery_manifest_cannot_replace_bound_footage_through_a_link() {
    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "bound manifest"));
    let path = dir.0.join("shot.mp4");
    let manifest = dir.0.join("shot.manifest.json");
    let alias = dir.0.join("source.mp4");
    fs::write(&manifest, VIDEO).unwrap();
    std::os::unix::fs::symlink(&manifest, &alias).unwrap();
    let mut app = App::new_cpu_preview();
    app.bind_media_clip(1, &alias).unwrap();
    let error = app
        .run_script_text(&format!("media_deliver '{}' 0 1", path.display()))
        .unwrap_err();
    assert!(
        error.contains("bound") && error.contains("shot.manifest.json"),
        "{error}"
    );
    assert!(!path.exists());
    assert!(fs::read(&alias).unwrap() == VIDEO);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[test]
fn an_mp4_worker_cannot_replace_footage_bound_after_dispatch() {
    let dir = Edit(scratch::create_dir(std::env::temp_dir(), "late binding"));
    let path = dir.0.join("shot.mp4");
    fs::write(&path, VIDEO).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let before = app.workspace.context.doc.db.asset_count();
    let job = app.start_mp4_export(&path, 1).unwrap();
    let info = app.bg_pool.take_job(job).unwrap().wait();
    assert!(info.succeeded, "{info:?}");
    app.bind_media_clip(1, &path).unwrap();
    let status = app.mode_status.clone();
    app.step_and_render().unwrap();
    assert!(fs::read(&path).unwrap() == VIDEO);
    assert_eq!(app.mode_status, status);
    assert_eq!(app.workspace.context.doc.db.asset_count(), before);
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn script_waits_for_bound_delivery_before_query_save_and_cold_reopen() {
    let edit = Edit::new();
    let mut app = edit.app(|_| Ok(()));
    let reply = app
        .run_script_text("media_live_delivery reel\nquery artifacts\nproject_save")
        .unwrap();
    assert_eq!(reply.executed_commands, 3);
    assert!(
        reply.queries.iter().any(|(k, v)| k == "media_live_delivery"
            && v.contains("events=2;frames=48;")
            && v.contains("files=4;dir=")),
        "{reply:?}"
    );
    assert!(
        reply
            .queries
            .iter()
            .any(|(k, v)| k == "artifacts" && v.contains("records=4;intact=4;bad=0")),
        "{reply:?}"
    );
    edit.verify_delivery(&mut app);
    drop(app);
    let mut reopened = App::new_cpu_preview();
    let report = reopened.open_project_checked(&edit.project()).unwrap();
    assert!(report.is_clean(), "{report}");
    assert_eq!(report.intact, 4);
}

#[test]
fn a_replacement_while_queued_is_refused_before_render_and_a_retry_reads_the_new_input() {
    let edit = Edit::new();
    let mut app = edit.app(|_| Ok(()));
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let release = hold_pool(&mut app);
    let id = start(&mut app);
    app.step_and_render().unwrap();
    assert!(!app.bg_pool.job_info(id).unwrap().completed);
    let (_, mut pcm) = daw::decode_pcm16_wav(&fs::read(edit.source()).unwrap()).unwrap();
    for sample in &mut pcm {
        sample.swap(0, 1);
    }
    fs::rename(edit.source(), edit.0.join("old.wav")).unwrap();
    fs::write(
        edit.source(),
        mediaio::encode_pcm16_stereo_wav_bytes(48_000, pcm.as_flattened()),
    )
    .unwrap();
    release.send(()).unwrap();
    let (ok, error) = finish(&mut app, id);
    assert!(!ok && error.contains("changed"), "{error}");
    edit.verify_cleanup(&app, &saved, db);

    // Refresh the foreground comparator and verify the next worker uses the
    // replacement, rather than retaining the denied revision or stale samples.
    app.bind_media_clip(3, &edit.source()).unwrap();
    let id = start(&mut app);
    let (ok, summary) = finish(&mut app, id);
    assert!(ok, "{summary}");
    edit.verify_delivery(&mut app);
}

/// Rendezvous at each authorization on the worker. A decoder checkpoint
/// follows the first chunk, so cancellation need not race a fast local disk.
struct Gate {
    entered: Receiver<()>,
    resume: Sender<()>,
    blocking: Arc<AtomicBool>,
    owner_checks: Arc<AtomicUsize>,
    worker_checks: Arc<AtomicUsize>,
}

impl Gate {
    fn setup(edit: &Edit) -> (App, Self) {
        let owner = thread::current().id();
        let (notify, entered) = channel();
        let (resume, released) = channel();
        let released = Mutex::new(released);
        let owner_checks = Arc::new(AtomicUsize::new(0));
        let worker_checks = Arc::new(AtomicUsize::new(0));
        let blocking = Arc::new(AtomicBool::new(true));
        let gate = Self {
            entered,
            resume,
            blocking: blocking.clone(),
            owner_checks: owner_checks.clone(),
            worker_checks: worker_checks.clone(),
        };
        let source = edit.source();
        let app = edit.app(move |path| {
            assert_eq!(path, source);
            if thread::current().id() == owner {
                owner_checks.fetch_add(1, SeqCst);
            } else {
                worker_checks.fetch_add(1, SeqCst);
                if blocking.load(SeqCst) {
                    notify.send(()).map_err(|e| e.to_string())?;
                    released
                        .lock()
                        .unwrap()
                        .recv_timeout(TIMEOUT)
                        .map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        });
        gate.owner_checks.store(0, SeqCst);
        (app, gate)
    }

    fn during_audio_read(&self, app: &mut App, id: u64) {
        let calls = self.owner_checks.load(SeqCst);
        // At most one dispatch metadata check and one publication guard
        // snapshot. Probing and decoding on the UI would each need more.
        assert!(calls <= 2, "unexpected file access on UI: {calls}");
        loop {
            self.entered.recv_timeout(TIMEOUT).unwrap();
            let info = app.bg_pool.job_info(id).unwrap();
            assert!(
                !info.completed && info.progress < 0.1,
                "skipped worker preparation: {info:?}"
            );
            if info.summary.contains("reading bound audio") {
                break;
            }
            self.resume.send(()).unwrap();
        }
        let frame = Instant::now();
        app.step_and_render().expect("UI frame while read is held");
        eprintln!(
            "UI frame while reading {:?}, {calls} owner checks, {} worker checks",
            frame.elapsed(),
            self.worker_checks.load(SeqCst)
        );
        assert!(!app.bg_pool.job_info(id).unwrap().completed);
    }

    fn release(&self) {
        self.blocking.store(false, SeqCst);
        self.resume.send(()).unwrap();
    }
}

#[test]
fn cancellation_during_audio_read_stops_before_the_next_block_and_cleans_staging() {
    let edit = Edit::new();
    let (mut app, gate) = Gate::setup(&edit);
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let id = start(&mut app);
    gate.during_audio_read(&mut app, id);
    let reads = gate.worker_checks.load(SeqCst);
    assert!(app.bg_pool.request_cancel(id));
    gate.release();
    assert!(!finish(&mut app, id).0);
    assert_eq!(
        gate.worker_checks.load(SeqCst),
        reads,
        "decoder kept reading after cancellation"
    );
    edit.verify_cleanup(&app, &saved, db);
}

#[test]
fn changed_source_during_audio_read_aborts_and_cleans_staging() {
    let edit = Edit::new();
    let (mut app, gate) = Gate::setup(&edit);
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let id = start(&mut app);
    gate.during_audio_read(&mut app, id);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(edit.source())
        .unwrap();
    // Keep the audio decodable so a codec failure cannot mask a stale read.
    file.set_len(file.metadata().unwrap().len() + 2).unwrap();
    drop(file);
    gate.release();
    let (ok, summary) = finish(&mut app, id);
    assert!(!ok && summary.contains("changed"), "{summary}");
    edit.verify_cleanup(&app, &saved, db);
}

fn occupied_during_read(cancel: bool, replace: bool) {
    let edit = Edit::new();
    let (mut app, gate) = Gate::setup(&edit);
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let id = start(&mut app);
    gate.during_audio_read(&mut app, id);
    let area = edit.0.join("project/edit_artifacts/live/media");
    let stage = fs::read_dir(&area).unwrap().next().unwrap().unwrap().path();
    let bridge = stage.join("bridge");
    assert_eq!(fs::read_dir(&bridge).unwrap().count(), 0);
    if replace {
        fs::rename(&bridge, edit.0.join("original")).unwrap();
        fs::create_dir(&bridge).unwrap();
    }
    let notes = bridge.join("notes.txt");
    fs::write(&notes, b"another writer").unwrap();
    if cancel {
        assert!(app.bg_pool.request_cancel(id));
    }
    gate.release();
    let (ok, summary) = finish(&mut app, id);
    assert_eq!(fs::read(&notes).unwrap(), b"another writer");
    assert_eq!(fs::read_dir(&bridge).unwrap().count(), 1, "{summary}");
    assert!(!ok, "wrote into occupied staging: {summary}");
    assert!(!area.join("reel").exists());
    assert_eq!(fs::read(edit.project()).unwrap(), saved);
    assert!(app.artifact_index().unwrap().is_empty());
    assert_eq!(app.workspace.context.doc.db.records().count(), db);
    // A blocked private directory must not reserve the final run name.
    let retry = start(&mut app);
    let (ok, summary) = finish(&mut app, retry);
    assert!(ok, "{summary}");
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    assert_eq!(fs::read(notes).unwrap(), b"another writer");
}

#[test]
fn prework_cancellation_does_not_erase_an_unclaimed_file() {
    occupied_during_read(true, false);
}

#[test]
fn prework_rechecks_the_original_directory_before_writing() {
    occupied_during_read(false, false);
}

#[test]
fn prework_never_writes_into_a_replacement_directory() {
    occupied_during_read(false, true);
}

#[test]
fn revocation_on_the_worker_takes_precedence_over_missing_file_metadata() {
    let edit = Edit::new();
    let owner = thread::current().id();
    let mut app = edit.app(move |_| {
        if thread::current().id() == owner {
            Ok(())
        } else {
            Err("workflow grant revoked".into())
        }
    });
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let release = hold_pool(&mut app);
    let id = start(&mut app);
    fs::rename(edit.source(), edit.0.join("elsewhere.wav")).unwrap();
    release.send(()).unwrap();
    let (ok, error) = finish(&mut app, id);
    assert!(!ok && error.contains("workflow grant revoked"), "{error}");
    assert!(!error.contains("Missing media file"), "{error}");
    edit.verify_cleanup(&app, &saved, db);
}

#[test]
fn oversized_deferred_edit_is_refused_before_audio_read_or_allocation() {
    let edit = Edit::new();
    let owner = thread::current().id();
    let mut app = edit.app(move |_| {
        if thread::current().id() == owner {
            Ok(())
        } else {
            Err("unexpected worker read".into())
        }
    });
    app.close_media_workspace().unwrap();
    let media = &mut app.workspace.interactive.media;
    let seconds = nle_delivery_bridge::MAX_PROGRAM_SECS;
    let fps = MediaWorkspaceConfig::LIVE.fps;
    media.timeline_len_sec = (seconds + 1) as f32;
    // Combining seconds before rounding would still fit. The NLE places
    // the clip one frame in and rounds the duration separately.
    let audio = media.clips.iter_mut().find(|clip| clip.id == 3).unwrap();
    audio.start_sec = 0.6 / fps as f32;
    audio.duration_sec = seconds as f32 - 0.4 / fps as f32;
    let saved = fs::read(edit.project()).unwrap();
    let db = app.workspace.context.doc.db.records().count();
    let error = app.run_script_text("media_live_delivery reel").unwrap_err();
    let frames = seconds * u64::from(fps) + 1;
    assert!(
        error.contains(&format!("program length {frames} frames")),
        "{error}"
    );
    edit.verify_cleanup(&app, &saved, db);
}
