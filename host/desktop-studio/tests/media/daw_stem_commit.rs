//! A DAW export owns one captured render and one recoverable set of files.

use crate::scratch;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use daw::decode_pcm16_wav;
use daw::project::{Bus, Project, TrackSend};
use desktop_studio::DesktopStudioApp;
use desktop_studio::background_jobs::BackgroundComputePool;
use desktop_studio::daw_io::BounceState;
use desktop_studio::daw_workspace::{BounceExportSummary, DawWorkspace, samples_to_time};
use desktop_studio::path_requests::{AuthoringPathKind, PathRequestOutcome};
use desktop_studio::studio_shell::StudioId;
use timeline::time::Time;

const FIXTURE: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
const TRACKS: [(&str, f64); 4] = [
    ("Mix?", 0.5),
    ("Mix!", 0.25),
    ("Mix_-1", 0.125),
    ("mix?", 0.0625),
];

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "daw-stem-commit"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn song(tracks: &[(&str, f64)]) -> DawWorkspace {
    let frames = decode_pcm16_wav(FIXTURE).unwrap().1.len();
    let mut ws = DawWorkspace::with_duration(samples_to_time(frames as i64).unwrap()).unwrap();
    for &(name, gain) in tracks {
        ws.import_wav_take(name, Time(0), FIXTURE).unwrap();
        ws.set_strip_gain(name, gain).unwrap();
    }
    ws
}

fn blocked_pool() -> (BackgroundComputePool, mpsc::Sender<()>) {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let (release, wait) = mpsc::channel();
    pool.spawn_job("hold export", move |_| {
        let _ = wait.recv();
        Ok(String::new())
    })
    .unwrap();
    (pool, release)
}

fn finish(ws: &mut DawWorkspace) -> BounceState {
    let started = Instant::now();
    loop {
        let state = ws.poll_bounce();
        if state != BounceState::Running {
            return state;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "export stalled"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn verify_channels(path: &Path, scale: f64) {
    let (rate, source) = decode_pcm16_wav(FIXTURE).unwrap();
    let (actual_rate, actual) = decode_pcm16_wav(&fs::read(path).unwrap()).unwrap();
    assert_eq!(actual_rate, rate);
    assert_eq!(actual.len(), source.len());
    for (n, (out, input)) in actual.iter().zip(source).enumerate() {
        for channel in 0..2 {
            let expected = f64::from(input[channel]) * scale;
            assert!(
                (f64::from(out[channel]) - expected).abs() <= 1.0,
                "{} frame {n} channel {channel}: {} vs {expected}",
                path.display(),
                out[channel]
            );
        }
    }
}

fn verify_set(export: &BounceExportSummary, saved: &[u8]) {
    assert_eq!(export.stem_paths.len(), TRACKS.len());
    let mut names = HashSet::new();
    for ((name, path), (track, gain)) in export.stem_paths.iter().zip(TRACKS) {
        assert_eq!(name, track);
        assert_eq!(path.parent(), Some(export.dir.as_path()));
        let file = path.file_name().unwrap().to_str().unwrap();
        assert!(names.insert(file.to_ascii_lowercase()), "alias at {file}");
        verify_channels(path, gain);
    }
    verify_channels(&export.master_path, TRACKS.iter().map(|t| t.1).sum());
    assert_eq!(fs::read(export.daw_path.as_ref().unwrap()).unwrap(), saved);
    assert_eq!(fs::read_dir(&export.dir).unwrap().count(), TRACKS.len() + 2);
}

#[test]
fn direct_export_reserves_literal_suffixes_and_case_aliases() {
    let root = Folder::new();
    let mut ws = song(&TRACKS);
    let saved = ws.save_daw_bytes().unwrap();
    let dir = root.0.join("mix");
    let first = ws.export_bounce_wavs(&dir, true).unwrap();
    verify_set(&first, &saved);
    let second = ws.export_bounce_wavs(&dir, true).unwrap();
    assert_eq!(first, second);
    verify_set(&second, &saved);
    assert!(ws.dirty());
    assert_eq!(ws.path(), None);
}

#[test]
fn aux_returns_participate_in_naming_and_precede_master_gain() {
    let root = Folder::new();
    let mut ws = song(&TRACKS[..2]);
    let mut project = Project::load(&ws.save_daw_bytes().unwrap()).unwrap();
    project.add_aux_bus(Bus::new("MIX_-1")).unwrap();
    project
        .add_track_send(TrackSend::new("Mix?", "MIX_-1", 0.25))
        .unwrap();
    ws.load_daw_bytes(&project.save().unwrap()).unwrap();
    ws.set_master(0.5, false).unwrap();
    fs::write(root.0.join("song.daw"), b"keep").unwrap();
    let export = ws.export_bounce_wavs(&root.0, false).unwrap();
    assert!(export.daw_path.is_none());
    assert_eq!(fs::read(root.0.join("song.daw")).unwrap(), b"keep");
    assert_eq!(export.stem_paths.len(), 3);
    for ((_, path), gain) in export.stem_paths.iter().zip([0.5, 0.25, 0.125]) {
        verify_channels(path, gain);
    }
    assert_eq!(export.stem_paths[2].1, root.0.join("stem-MIX_-1.wav"));
    assert_ne!(export.stem_paths[1].1, root.0.join("stem-Mix_-1.wav"));
    verify_channels(&export.master_path, (0.5 + 0.25 + 0.125) * 0.5);
}

#[test]
fn dropping_the_workspace_does_not_abandon_the_promised_export() {
    let root = Folder::new();
    let mut ws = song(&TWO);
    let saved = ws.save_daw_bytes().unwrap();
    let (mut pool, release) = blocked_pool();
    let id = ws.start_export(&mut pool, &root.0, true).unwrap();
    let job = pool.take_job(id).unwrap();
    drop(ws);
    drop(release);
    let result = job.wait();
    assert!(result.succeeded, "{result:?}");
    assert_eq!(fs::read(root.0.join("song.daw")).unwrap(), saved);
    verify_channels(&root.0.join("stem-first.wav"), 0.5);
    verify_channels(&root.0.join("stem-last.wav"), 0.25);
    verify_channels(&root.0.join("master.wav"), 0.75);
}

#[test]
fn queued_render_preserves_each_channel_and_song_after_an_edit() {
    let root = Folder::new();
    let mut ws = song(&TRACKS);
    let saved = ws.save_daw_bytes().unwrap();
    let (mut pool, release) = blocked_pool();
    ws.start_export(&mut pool, &root.0, true).unwrap();
    ws.set_strip_mute("Mix?", true).unwrap();
    let edited = ws.bounce().unwrap().master.clone();
    drop(release);
    assert_eq!(finish(&mut ws), BounceState::Finished);
    let output = ws.last_export().unwrap();
    verify_set(output, &saved);
    assert_ne!(fs::read(&output.master_path).unwrap(), edited);
    assert_eq!(ws.last_bounce().unwrap().master, edited);
    assert!(ws.dirty());
}

const TWO: [(&str, f64); 2] = [("first", 0.5), ("last", 0.25)];

fn seed(dir: &Path) {
    for file in ["master.wav", "stem-first.wav", "song.daw", "notes"] {
        fs::write(dir.join(file), file).unwrap();
    }
}

fn verify_seed(dir: &Path) {
    for file in ["master.wav", "stem-first.wav", "song.daw", "notes"] {
        assert_eq!(fs::read(dir.join(file)).unwrap(), file.as_bytes(), "{file}");
    }
}

fn obstruct_last(worker: bool) {
    let root = Folder::new();
    let mut ws = song(&TWO);
    seed(&root.0);
    let obstacle = root.0.join("stem-last.wav");
    fs::create_dir(&obstacle).unwrap();
    if worker {
        let mut pool = BackgroundComputePool::new();
        ws.start_export(&mut pool, &root.0, true).unwrap();
        assert!(matches!(finish(&mut ws), BounceState::Failed(_)));
        assert!(ws.last_export().is_none());
    } else {
        ws.export_bounce_wavs(&root.0, true).unwrap_err();
    }
    verify_seed(&root.0);
    assert!(obstacle.is_dir());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 5);
    assert!(ws.dirty());
    fs::remove_dir(&obstacle).unwrap();
    let export = ws.export_bounce_wavs(&root.0, true).unwrap();
    verify_channels(&export.master_path, 0.75);
    verify_channels(&obstacle, 0.25);
    assert_eq!(fs::read(root.0.join("notes")).unwrap(), b"notes");
}

#[test]
fn direct_last_stem_conflict_preserves_every_incumbent() {
    obstruct_last(false);
}

#[test]
fn background_last_stem_conflict_preserves_every_incumbent() {
    obstruct_last(true);
}

#[test]
fn changed_last_output_while_queued_prevents_overwrite() {
    let root = Folder::new();
    let mut ws = song(&TWO);
    seed(&root.0);
    let path = root.0.join("stem-last.wav");
    fs::write(&path, b"before").unwrap();
    let (mut pool, release) = blocked_pool();
    ws.start_export(&mut pool, &root.0, true).unwrap();
    fs::write(&path, b"edited externally").unwrap();
    drop(release);
    let result = finish(&mut ws);
    assert_eq!(fs::read(&path).unwrap(), b"edited externally");
    assert!(matches!(result, BounceState::Failed(_)), "{result:?}");
    assert!(ws.last_export().is_none());
    verify_seed(&root.0);
}

#[test]
fn swapped_output_directory_while_queued_is_never_published_into() {
    let root = Folder::new();
    let mut ws = song(&TWO);
    let out = root.0.join("out");
    let old = root.0.join("old");
    fs::create_dir(&out).unwrap();
    let (mut pool, release) = blocked_pool();
    ws.start_export(&mut pool, &out, false).unwrap();
    fs::rename(&out, &old).unwrap();
    fs::create_dir(&out).unwrap();
    drop(release);
    assert!(matches!(finish(&mut ws), BounceState::Failed(_)));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&old).unwrap().count(), 0);
    assert!(ws.last_export().is_none());
}

#[test]
fn cancelled_cached_export_leaves_originals_and_no_completion() {
    let root = Folder::new();
    seed(&root.0);
    let mut ws = song(&TWO);
    let cached = ws.bounce().unwrap().master.clone();
    let (mut pool, release) = blocked_pool();
    let id = ws.start_export(&mut pool, &root.0, true).unwrap();
    assert!(pool.request_cancel(id));
    drop(release);
    assert!(matches!(finish(&mut ws), BounceState::Failed(_)));
    assert_eq!(ws.last_bounce().unwrap().master, cached);
    assert!(ws.last_export().is_none());
    verify_seed(&root.0);
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 4);
}

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    *app.open_daw_workspace().unwrap() = song(&TWO);
    app
}

#[test]
fn confirmed_save_marks_the_written_revision_and_preserves_undo() {
    let root = Folder::new();
    let mut app = studio();
    let path = root.0.join("song.daw");
    fs::write(&path, b"incumbent").unwrap();
    app.open_path_request(AuthoringPathKind::SaveDawSong, path.display().to_string());
    assert!(matches!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    assert_eq!(fs::read(&path).unwrap(), b"incumbent");
    assert!(app.daw_workspace().unwrap().dirty());
    app.confirm_path_overwrite().unwrap();
    let ws = app.daw_workspace_mut().unwrap();
    assert_eq!(ws.path(), Some(path.as_path()));
    assert_eq!(fs::read(&path).unwrap(), ws.save_daw_bytes().unwrap());
    assert!(!ws.dirty());
    assert!(ws.undo().unwrap());
    assert!(ws.dirty());
    assert!(ws.redo().unwrap());
    assert!(!ws.dirty());
}

#[cfg(target_os = "linux")]
#[test]
fn prompt_saves_a_valid_long_name_without_republishing_the_song() {
    let root = Folder::new();
    let mut app = studio();
    // The destination fits a 255-byte component. A second staging name
    // derived from the destination would exceed that filesystem limit.
    let path = root.0.join(format!("{}.daw", "x".repeat(250)));
    app.open_path_request(AuthoringPathKind::SaveDawSong, path.display().to_string());
    app.submit_path_request().unwrap();
    let ws = app.daw_workspace().unwrap();
    assert_eq!(fs::read(&path).unwrap(), ws.save_daw_bytes().unwrap());
    assert_eq!(ws.path(), Some(path.as_path()));
    assert!(!ws.dirty());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn redirected_save_parent_is_rejected_before_any_song_is_written() {
    let root = Folder::new();
    let mut app = studio();
    let previous = root.0.join("first.daw");
    let ws = app.daw_workspace_mut().unwrap();
    ws.save_daw_file(&previous).unwrap();
    let saved = fs::read(&previous).unwrap();
    ws.set_strip_mute("first", true).unwrap();
    let real = root.0.join("other");
    fs::create_dir(&real).unwrap();
    let link = root.0.join("redirected");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    app.open_path_request(
        AuthoringPathKind::SaveDawSong,
        link.join("song.daw").display().to_string(),
    );
    app.submit_path_request().unwrap_err();
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    assert_eq!(fs::read(&previous).unwrap(), saved);
    let ws = app.daw_workspace_mut().unwrap();
    assert_eq!(ws.path(), Some(previous.as_path()));
    assert!(ws.dirty());
    assert!(ws.undo().unwrap());
    assert!(!ws.dirty());
}
