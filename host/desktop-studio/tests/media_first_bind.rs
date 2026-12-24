//! File identity through the public Media host, including a reused split id.
mod scratch;
use compositor::ColorWheelsGrade;
use desktop_studio::{
    DesktopStudioApp as App,
    media_workspace::{MediaWorkspaceConfig, workspace_from_studio},
    project_docs::media_ws,
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use mediaio::{
    codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig},
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "media-bind"))
    }

    fn picture(&self, tag: u8) -> PathBuf {
        let file = self.0.join(format!("source-{tag}.mkv"));
        let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, 128, 72, 24);
        config.time_base = Rational::new(1, 24);
        config.color = Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(false),
        });
        let mut writer = MediaStreamWriter::create_with_registry(
            &CodecRegistry::royalty_free_only(),
            &file,
            Some("matroska"),
            Some(&config),
            None,
        )
        .unwrap();
        for n in 0..48 {
            let [r, g, b] = marker(tag, n);
            let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
            writer
                .write_video_frame(&VideoFrame {
                    width: 128,
                    height: 72,
                    y: vec![y; 128 * 72],
                    u: vec![u; 64 * 36],
                    v: vec![v; 64 * 36],
                    pts: i64::from(n),
                })
                .unwrap();
        }
        writer.finish().unwrap();
        file
    }

    fn wave(&self) -> (PathBuf, Vec<[i16; 2]>) {
        // Place the existing stereo fixture after a half-second of silence.
        let (rate, pcm) = daw::decode_pcm16_wav(include_bytes!(
            "../../../domains/audio/daw/tests/fixtures/v2_project.master.wav"
        ))
        .unwrap();
        assert_eq!((rate, pcm.len()), (48_000, 4_800));
        let mut data = vec![0; 48_000];
        data.extend_from_slice(pcm.as_flattened());
        let file = self.0.join("stereo.wav");
        fs::write(&file, mediaio::encode_pcm16_stereo_wav_bytes(rate, &data)).unwrap();
        (file, pcm)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn marker(tag: u8, n: u8) -> [u8; 3] {
    [tag, 30 + n * 4, 220 - n * 4]
}

fn app() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let media = &mut app.workspace.interactive.media;
    media.clips.retain(|c| matches!(c.id, 1 | 3));
    for clip in &mut media.clips {
        clip.duration_sec = 2.;
        clip.gain_db = 0.;
    }
    media.scrub_to(0.);
    app
}

fn click(a: &mut App, x: i32, y: i32) {
    assert!(a.handle_event(Event::Click { x, y }).unwrap());
}

fn split(a: &mut App, at: f32) {
    a.workspace.interactive.media.scrub_to(at);
    let len = a.workspace.interactive.media.clips.len();
    click(a, 153, 154);
    assert_eq!(a.workspace.interactive.media.clips.len(), len + 1);
}

#[track_caller]
fn frame(a: &mut App, tag: u8, n: u8) {
    a.workspace.interactive.media.scrub_to(f32::from(n) / 24.);
    let f = a.media_workspace_frame().unwrap();
    assert_eq!(f.index, u64::from(n));
    let px = f.rgba[((f.height / 2) * f.width + f.width / 2) as usize];
    for (actual, want) in px[..3].iter().zip(marker(tag, n)) {
        assert!(
            actual.abs_diff(want) <= 3,
            "frame {n}: {px:?} expected {:?}",
            marker(tag, n)
        );
    }
}

fn check_halves(a: &App, file: &Path, cut: f64) {
    let b = a.media_footage();
    assert_eq!(b.len(), 2);
    assert_eq!((b[0].clip_id, b[1].clip_id), (1, 5));
    assert!(
        b.iter()
            .all(|f| f.problem.is_none() && f.footage.path == file)
    );
    assert_eq!(
        (b[0].footage.source_in_sec, b[1].footage.source_in_sec),
        (0., cut)
    );
}

#[test]
fn first_bind_opens_real_picture_and_reuses_neither_cache_nor_old_split_identity() {
    let files = Files::new();
    let (a, b) = (files.picture(40), files.picture(181));
    let mut edit = app();
    assert!(edit.media_workspace().is_none());
    edit.bind_media_clip(1, &a).unwrap();
    assert_eq!(
        edit.media_workspace()
            .expect("first foreground bind")
            .config(),
        MediaWorkspaceConfig::LIVE
    );
    frame(&mut edit, 40, 12);
    let original = edit.timeline_view.timeline.clone();
    split(&mut edit, 0.5);
    check_halves(&edit, &a, 0.5);
    frame(&mut edit, 40, 13);
    assert!(edit.media_timeline_undo().unwrap());
    assert_eq!(edit.timeline_view.timeline, original);
    assert_eq!(edit.media_footage().len(), 1);

    edit.bind_media_clip(1, &b).unwrap();
    assert!(!edit.media_timeline_redo().unwrap());
    assert_eq!(
        edit.media_workspace()
            .unwrap()
            .preview()
            .stats()
            .resident_bytes,
        0
    );
    frame(&mut edit, 181, 13);
    split(&mut edit, 0.5);
    check_halves(&edit, &b, 0.5);
    for n in [11, 12, 13, 28, 8] {
        frame(&mut edit, 181, n);
    }
    let driver = edit.timeline_view.timeline.clone();
    assert!(edit.media_timeline_undo().unwrap());
    assert!(edit.media_timeline_redo().unwrap());
    assert_eq!(edit.timeline_view.timeline, driver);
    check_halves(&edit, &b, 0.5);
    edit.bind_media_clip(1, &a).unwrap();
    frame(&mut edit, 40, 11);
    frame(&mut edit, 181, 12);
    assert!(edit.media_timeline_undo().unwrap());
    check_halves(&edit, &b, 0.5);
    assert!(edit.unbind_media_clip(5).unwrap());
    assert!(!edit.unbind_media_clip(5).unwrap());
    assert_eq!(edit.media_footage().len(), 1);
    assert!(edit.media_timeline_undo().unwrap());
    check_halves(&edit, &b, 0.5);
    assert!(edit.media_timeline_redo().unwrap());
    assert!(edit.media_timeline_undo().unwrap());
    check_halves(&edit, &b, 0.5);
    frame(&mut edit, 181, 23);
}

#[test]
fn trimmed_right_half_retains_grade_and_exact_offset_on_reopen() {
    let files = Files::new();
    let source = files.picture(111);
    let mut edit = app();
    edit.open_media_workspace().unwrap();
    let grade = ColorWheelsGrade {
        exposure_stops: -0.75,
        ..Default::default()
    };
    edit.media_workspace_mut()
        .unwrap()
        .set_grade(grade)
        .unwrap();
    edit.bind_media_clip(1, &source).unwrap();
    split(&mut edit, 0.75);
    click(&mut edit, 94, 150);
    click(&mut edit, 142, 176);
    assert_eq!(edit.workspace.interactive.media.clips[1].duration_sec, 0.75);
    check_halves(&edit, &source, 0.75);
    assert!(edit.media_timeline_undo().unwrap());
    assert_eq!(edit.workspace.interactive.media.clips[1].duration_sec, 1.25);
    assert!(edit.media_timeline_redo().unwrap());
    check_halves(&edit, &source, 0.75);
    assert_eq!(edit.media_workspace().unwrap().grade(), grade);
    edit.workspace.interactive.media.scrub_to(1.0);
    let before = edit.media_workspace_frame().unwrap().clone();
    let project = files.0.join("graded.bssession");
    edit.save_project_as(&project).unwrap();
    drop(edit);
    let mut cold = App::new_cpu_preview();
    cold.open_project(&project).unwrap();
    cold.select_studio(StudioId::Media);
    check_halves(&cold, &source, 0.75);
    assert_eq!(cold.media_workspace().unwrap().grade(), grade);
    assert_eq!(*cold.media_workspace_frame().unwrap(), before);
    assert!(!cold.media_timeline_undo().unwrap());
}

#[test]
fn first_audio_bind_and_split_keep_both_channels_at_the_source_sample() {
    let files = Files::new();
    let (file, source) = files.wave();
    let mut edit = app();
    edit.bind_media_clip(3, &file).unwrap();
    let check = |edit: &App| {
        let mixer = edit
            .media_workspace()
            .expect("audio bind must open the mix")
            .mixer()
            .unwrap();
        assert_eq!(mixer.mix_pcm16(12_000, 1).0[0], [0, 0]);
        let section = mixer.mix_pcm16(24_720, 3_000).0;
        assert_eq!(section.len(), 3_000);
        assert!(section.iter().any(|[l, r]| l != r && *l != 0 && *r != 0));
        for (got, reference) in section.iter().zip(&source[720..3720]) {
            for (sample, want) in got.iter().zip(reference) {
                assert!(sample.abs_diff(*want) <= 2, "{got:?}, {reference:?}");
            }
        }
    };
    check(&edit);
    edit.workspace.interactive.media.selected_clip_idx = 1;
    split(&mut edit, 0.5);
    assert_eq!(edit.media_footage()[1].footage.source_in_sec, 0.5);
    check(&edit);
    assert!(edit.media_timeline_undo().unwrap());
    check(&edit);
    assert!(edit.media_timeline_redo().unwrap());
    check(&edit);
    assert!(edit.media_timeline_undo().unwrap());
    assert!(edit.media_timeline_undo().unwrap());
    assert!(edit.media_footage().is_empty());
    assert!(!edit.media_timeline_undo().unwrap());
    assert!(edit.media_timeline_redo().unwrap());
    check(&edit);
}

#[test]
fn missing_source_evicts_the_shown_frame_and_recovers_at_the_same_playhead() {
    let files = Files::new();
    let first = files.picture(62);
    let second = files.picture(155);
    let mut edit = app();
    edit.open_media_workspace().unwrap();
    edit.bind_media_clip(1, &first).unwrap();
    frame(&mut edit, 62, 7);
    fs::rename(&first, files.0.join("unlinked.mkv")).unwrap();
    let err = edit.media_workspace_frame().unwrap_err();
    assert!(
        err.contains("Missing media file") && err.contains("source-62"),
        "{err}"
    );
    assert!(
        edit.mode_status.contains("Missing media file"),
        "{}",
        edit.mode_status
    );
    fs::rename(&second, &first).unwrap();
    frame(&mut edit, 155, 7);
    assert!(!edit.mode_status.contains("Missing media file"));
}

#[test]
fn refused_undo_and_rebind_preserve_driver_selection_frame_and_redo() {
    let files = Files::new();
    let first = files.picture(31);
    let second = files.picture(143);
    let mut edit = app();
    edit.open_media_workspace().unwrap();
    edit.bind_media_clip(1, &first).unwrap();
    let doc = media_ws::capture(&edit).unwrap().unwrap();
    let denied = Arc::new(AtomicBool::new(false));
    let flag = denied.clone();
    let policy = media_ws::prepare_with_check(&doc, &files.0, move |_| {
        if flag.load(SeqCst) {
            Err("grant withdrawn".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    media_ws::install(&mut edit, policy);
    split(&mut edit, 0.5);
    let split_driver = edit.timeline_view.timeline.clone();
    frame(&mut edit, 31, 16);
    denied.store(true, SeqCst);
    let why = edit.media_timeline_undo().unwrap_err();
    assert!(why.contains("grant withdrawn"), "{why}");
    assert_eq!(edit.timeline_view.timeline, split_driver);
    assert_eq!(edit.workspace.interactive.media.clips.len(), 3);
    assert_eq!(edit.workspace.interactive.media.selected_clip_idx, 0);
    denied.store(false, SeqCst);
    frame(&mut edit, 31, 16);
    assert!(edit.media_timeline_undo().unwrap());
    assert!(
        edit.bind_media_clip(1, &files.0.join("absent.mkv"))
            .is_err()
    );
    assert!(!edit.unbind_media_clip(3).unwrap());
    assert!(edit.media_timeline_redo().unwrap());
    assert_eq!(edit.timeline_view.timeline, split_driver);
    check_halves(&edit, &first, 0.5);
    edit.bind_media_clip(1, &second).unwrap();
    frame(&mut edit, 143, 9);
    assert!(edit.media_timeline_undo().unwrap());
    frame(&mut edit, 31, 9);
}

#[test]
fn script_binding_outside_media_stays_deferred_and_can_be_undone() {
    let files = Files::new();
    let (file, _) = files.wave();
    let mut edit = app();
    edit.select_studio(StudioId::Dcc);
    edit.run_script_text(&format!("media_bind 3 \"{}\"", file.display()))
        .unwrap();
    assert!(edit.media_workspace().is_none());
    assert_eq!(edit.active_studio, StudioId::Dcc);
    assert_eq!(edit.media_footage()[0].footage.path, file);
    assert!(edit.media_timeline_undo().unwrap());
    assert!(edit.media_footage().is_empty());
    assert!(edit.media_timeline_redo().unwrap());
    assert!(edit.media_workspace().is_none());
    assert_eq!(edit.media_footage()[0].footage.path, file);
    edit.select_studio(StudioId::Media);
    edit.open_media_workspace().unwrap();
    assert!(edit.media_workspace().unwrap().mixer().is_ok());
}

fn long_edit(edit: &mut App, above: bool) {
    let media = &mut edit.workspace.interactive.media;
    media.timeline_len_sec = 100.;
    let mut other = media.clips[1].clone();
    other.id = 4;
    other.name = "overlap".into();
    // 4194 frames at 2,000 samples/frame fit by 608 stereo samples.
    // One more frame crosses the existing 8 Mi-sample aggregate budget.
    other.duration_sec = if above { 2095. / 24. } else { 2094. / 24. };
    media.clips[1].duration_sec = 2100. / 24.;
    media.clips.push(other);
}

#[test]
fn aggregate_budget_is_checked_on_both_sides_of_the_last_whole_frame() {
    let mut edit = app();
    long_edit(&mut edit, false);
    let media = &mut edit.workspace.interactive.media;
    let config = MediaWorkspaceConfig::LIVE;
    let ok = workspace_from_studio(media, config).unwrap();
    assert_eq!(ok.frame_count(), 2100);
    drop(ok);
    media.clips[2].duration_sec = 2095. / 24.;
    let why = workspace_from_studio(media, config)
        .err()
        .expect("over aggregate limit");
    assert!(why.contains("audio buffer exceeds"), "{why}");
    assert!(
        edit.open_media_workspace()
            .unwrap_err()
            .contains("audio buffer exceeds")
    );
    assert!(edit.media_workspace().is_none());
}

#[test]
fn non_live_delivery_refuses_overlapping_lanes_before_reading_an_offline_file() {
    let files = Files::new();
    let (file, _) = files.wave();
    let mut edit = app();
    edit.select_studio(StudioId::Dcc);
    edit.bind_media_clip(3, &file).unwrap();
    let project = files.0.join("overlap.bssession");
    edit.save_project_as(&project).unwrap();
    long_edit(&mut edit, true);
    fs::remove_file(file).unwrap();
    let output = files.0.join("overlap.mov");
    for command in [
        "media_live_delivery reel".to_string(),
        format!("media_deliver \"{}\" 0 1", output.display()),
    ] {
        let error = edit.run_script_text(&command).unwrap_err();
        assert!(error.contains("audio buffer exceeds"), "{command} {error}");
        assert!(!output.exists());
        assert!(edit.media_workspace().is_none());
    }
}
