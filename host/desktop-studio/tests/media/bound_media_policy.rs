//! A document carries file names. Only the caller can authorize their use.
use crate::scratch;
use desktop_studio::{
    DesktopStudioApp as App, media_workspace::MediaWorkspaceConfig, project_docs::media_ws,
    studio_shell::StudioId,
};
use mediaio::{
    codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig},
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use nle::FrameSource;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
};

const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 128,
    height: 72,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 1 << 20,
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "media grants"))
    }
    fn audio(&self) -> PathBuf {
        let path = self.0.join("voice.wav");
        fs::write(
            &path,
            mediaio::encode_pcm16_wav_bytes(48_000, &[12_000; 48_000]),
        )
        .unwrap();
        path
    }
    fn video(&self) -> PathBuf {
        let path = self.0.join("garden.mkv");
        let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, 128, 72, 24);
        config.time_base = Rational::new(1, 24);
        config.color = Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(false),
        });
        let registry = CodecRegistry::royalty_free_only();
        let mut writer = MediaStreamWriter::create_with_registry(
            &registry,
            &path,
            Some("matroska"),
            Some(&config),
            None,
        )
        .unwrap();
        for i in 0..6 {
            let (y, u, v) = rgb_to_yuv_bt709_limited(35 + i * 10, 180, 52);
            writer
                .write_video_frame(&VideoFrame {
                    width: 128,
                    height: 72,
                    y: vec![y; 128 * 72],
                    u: vec![u; 64 * 36],
                    v: vec![v; 64 * 36],
                    pts: i64::from(i),
                })
                .unwrap();
        }
        writer.finish().unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app() -> App {
    let mut a = App::new_cpu_preview();
    a.select_studio(StudioId::Media);
    a
}

fn document(id: u32, path: &Path, live: bool) -> String {
    let mut a = app();
    let media = &mut a.workspace.interactive.media;
    media.clips.retain(|clip| matches!(clip.id, 1 | 3));
    for clip in &mut media.clips {
        clip.duration_sec = 0.5;
        clip.gain_db = 0.;
    }
    media.scrub_to(0.);
    if !live {
        a.select_studio(StudioId::Dcc);
    }
    a.bind_media_clip(id, path).unwrap();
    if live {
        a.open_media_workspace_with(CONFIG).unwrap();
    } else {
        a.select_studio(StudioId::Media);
        assert!(a.media_workspace().is_none());
    }
    media_ws::capture(&a).unwrap().unwrap()
}

fn audible(a: &App) {
    let mixer = a.media_workspace().unwrap().mixer().unwrap();
    let sample = mixer.mix_pcm16(12_000, 1).0[0];
    for value in sample {
        assert!((i32::from(value) - 12_000).abs() < 30, "{sample:?}");
    }
}

#[test]
fn restored_audio_checks_every_open_and_a_denial_never_becomes_offline_silence() {
    let root = Folder::new();
    let audio = root.audio();
    let doc = document(3, &audio, true);
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let expected = audio.clone();
    let prepared = media_ws::prepare_with_check(&doc, &root.0, move |path| {
        assert_eq!(path, expected);
        observed.fetch_add(1, SeqCst);
        Ok(())
    })
    .unwrap();
    let checks = calls.load(SeqCst);
    // The set is checked before reconstruction, then the actual metadata,
    // demux probe and decoder (or WAV fallback) open each need authority.
    assert!(checks >= 4, "only {checks} checks");
    let mut restored = app();
    media_ws::install(&mut restored, prepared);
    audible(&restored);
    assert_eq!(media_ws::capture(&restored).unwrap().unwrap(), doc);

    for refuse in 0..checks {
        let next = AtomicUsize::new(0);
        let result = media_ws::prepare_with_check(&doc, &root.0, move |_| {
            if next.fetch_add(1, SeqCst) == refuse {
                Err(format!("revoked at {refuse}"))
            } else {
                Ok(())
            }
        });
        let error = result.err().expect("denied audio treated as offline");
        assert!(error.contains(&format!("revoked at {refuse}")), "{error}");
    }
    audible(&restored);
}

#[test]
fn deferred_workspace_uses_the_project_directory_and_rechecks_before_probing() {
    let root = Folder::new();
    let audio = root.audio();
    let hex = |p: &Path| {
        p.to_str()
            .unwrap()
            .bytes()
            .map(|v| format!("{v:02x}"))
            .collect::<String>()
    };
    let stored = document(3, &audio, false);
    let relative = stored.replace(&hex(&audio), &hex(Path::new("voice.wav")));
    assert_ne!(stored, relative);
    let denied = media_ws::prepare_with_check(&relative, &root.0, |_| Err("scope refused".into()));
    assert!(denied.err().unwrap().contains("scope refused"));
    let expected = audio.clone();
    let allowed = Arc::new(AtomicBool::new(true));
    let access = allowed.clone();
    let prepared = media_ws::prepare_with_check(&relative, &root.0, move |path| {
        assert_eq!(path, expected);
        if access.load(SeqCst) {
            Ok(())
        } else {
            Err("scope refused".into())
        }
    })
    .unwrap();
    let mut a = app();
    media_ws::install(&mut a, prepared);
    allowed.store(false, SeqCst);
    let moved = root.0.join("shelved.wav");
    fs::rename(&audio, &moved).unwrap();
    let problem = a.media_footage().pop().unwrap().problem.unwrap();
    assert!(problem.to_string().contains("scope refused"), "{problem}");
    let err = a.open_media_workspace_with(CONFIG).unwrap_err();
    assert!(err.contains("scope refused"), "{err}");
    assert!(a.media_workspace().is_none());
    fs::rename(moved, audio).unwrap();
    allowed.store(true, SeqCst);
    a.open_media_workspace_with(CONFIG).unwrap();
    audible(&a);
}

#[test]
fn video_checks_a_cold_clone_cache_and_worker_snapshot_and_all_can_retry() {
    let root = Folder::new();
    let movie = root.video();
    let doc = document(1, &movie, true);
    let owner = thread::current().id();
    let worker_allowed = Arc::new(AtomicBool::new(false));
    let remaining = Arc::new(Mutex::new(usize::MAX));
    let budget = remaining.clone();
    let worker = worker_allowed.clone();
    let prepared = media_ws::prepare_with_check(&doc, &root.0, move |path| {
        assert_eq!(path, movie);
        if thread::current().id() != owner && !worker.load(SeqCst) {
            return Err("worker refused".into());
        }
        let mut permits = budget.lock().unwrap();
        *permits = permits.checked_sub(1).ok_or("frame refused")?;
        Ok(())
    })
    .unwrap();
    let mut a = app();
    media_ws::install(&mut a, prepared);
    let mut cold = a.media_workspace().unwrap().source().clone();
    for permit in [0, 1] {
        *remaining.lock().unwrap() = permit;
        let err = cold.decode(1, 0, 128, 72).unwrap_err();
        assert!(err.contains("frame refused"), "{err}");
    }
    *remaining.lock().unwrap() = usize::MAX;
    let bytes = cold.decode(1, 0, 128, 72).unwrap();
    for (got, expected) in bytes[..3].iter().zip([35, 180, 52]) {
        assert!(got.abs_diff(expected) <= 3);
    }
    let frame = a.media_workspace_frame().unwrap().clone();
    assert_eq!(frame.index, 0);
    for (got, expected) in frame.rgba[0][..3].iter().zip([35, 180, 52]) {
        assert!(got.abs_diff(expected) <= 3);
    }
    *remaining.lock().unwrap() = 0;
    assert!(
        a.media_workspace_frame()
            .unwrap_err()
            .contains("frame refused")
    );
    assert!(
        a.media_workspace_mut()
            .unwrap()
            .render_frame(0)
            .unwrap_err()
            .contains("frame refused")
    );
    *remaining.lock().unwrap() = usize::MAX;
    assert_eq!(*a.media_workspace_frame().unwrap(), frame);

    let dest = root.0.join("delivery");
    let run = |a: &mut App| {
        let id = a.start_media_workspace_export(&dest).unwrap();
        let info = a.bg_pool.take_job(id).unwrap().wait();
        let result = a.poll_media_workspace_export().unwrap();
        assert_eq!(info.succeeded, result.is_ok(), "{}", info.summary);
        result
    };
    let denied = run(&mut a).unwrap_err();
    assert!(denied.contains("worker refused"), "{denied}");
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    worker_allowed.store(true, SeqCst);
    let result = run(&mut a).unwrap();
    assert_eq!(result.frames, 12);
    let png = mediaio::png::decode_png_raw(
        &fs::read(dest.join("frame_00000.png")).unwrap(),
        &mediaio::limits::DecodeLimits::standard_4k(),
    )
    .unwrap();
    assert_eq!(png.data, frame.rgba.as_flattened());
}

#[cfg(unix)]
#[test]
fn changed_link_on_offline_retry_refuses_metadata_and_preserves_bindings() {
    use desktop_studio::media_import::FootageError;
    let root = Folder::new();
    let original = root.audio();
    let outside = Folder::new();
    let external = outside.audio();
    let doc = document(3, &original, true);
    let relocated = root.0.join("retained.wav");
    fs::rename(&original, &relocated).unwrap();
    let prepared = media_ws::prepare_with_check(&doc, &root.0, |path| {
        if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            Err("redirected".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    let mut a = app();
    media_ws::install(&mut a, prepared);
    assert!(matches!(
        a.media_footage()[0].problem,
        Some(FootageError::Missing(_))
    ));
    let prior = media_ws::capture(&a).unwrap();
    let status = a.mode_status.clone();
    std::os::unix::fs::symlink(&external, &original).unwrap();
    let err = a.media_workspace_frame().unwrap_err();
    assert!(err.contains("redirected"), "{err}");
    assert!(
        a.media_workspace()
            .unwrap()
            .mixer()
            .err()
            .unwrap()
            .contains("redirected")
    );
    assert!(
        a.media_footage()[0]
            .problem
            .as_ref()
            .unwrap()
            .to_string()
            .contains("redirected")
    );
    assert!(
        a.bind_media_clip(1, &root.video())
            .unwrap_err()
            .contains("redirected")
    );
    assert_eq!(media_ws::capture(&a).unwrap(), prior);
    assert_eq!(a.mode_status, status);
    fs::remove_file(&original).unwrap();
    fs::rename(relocated, &original).unwrap();
    a.media_workspace_frame().unwrap();
    audible(&a);
    // Normal interactive binding remains independent of the guarded caller.
    let mut ui = app();
    ui.bind_media_clip(3, &external).unwrap();
    assert!(ui.media_footage()[0].problem.is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn refuses_the_whole_binding_set_before_opening_either_track() {
    let root = Folder::new();
    let outside = Folder::new();
    let permitted = root.audio();
    let denied = outside.audio();
    let mut author = app();
    author.bind_media_clip(3, &permitted).unwrap();
    author.bind_media_clip(4, &denied).unwrap();
    author.open_media_workspace_with(CONFIG).unwrap();
    let payload = media_ws::capture(&author).unwrap().unwrap();
    for path in [&permitted, &denied] {
        fs::File::open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH))
            .unwrap();
    }
    let blocked = denied.clone();
    let result = media_ws::prepare_with_check(&payload, &root.0, move |path| {
        if path == blocked {
            Err("second clip refused".into())
        } else {
            Ok(())
        }
    });
    assert!(result.err().unwrap().contains("second clip refused"));
    for path in [&permitted, &denied] {
        assert_eq!(
            fs::metadata(path).unwrap().accessed().unwrap(),
            std::time::UNIX_EPOCH,
            "unexpected read of {}",
            path.display()
        );
    }
}
