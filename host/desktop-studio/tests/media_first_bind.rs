//! File identity through the public Media host, including a reused split id.
mod media_fixture;
mod scratch;
use compositor::ColorWheelsGrade;
use desktop_studio::{
    DesktopStudioApp as App,
    media_workspace::{MediaWorkspaceConfig, workspace_from_studio},
    modes_ui::{MEDIA_CLIP_BTN, MEDIA_TRIM_DEC_BTN},
    project_docs::media_ws,
    studio_shell::StudioId,
};
use media_fixture::{Files, app, click, frame, split};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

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
    let (a, b) = (files.picture(40, 24), files.picture(181, 24));
    let mut edit = app();
    assert!(edit.media_workspace().is_none());
    edit.bind_media_clip(1, &a).unwrap();
    assert_eq!(
        edit.media_workspace()
            .expect("first foreground bind")
            .config(),
        MediaWorkspaceConfig::LIVE
    );
    frame(&mut edit, 40, 12, 24);
    let original = edit.timeline_view.timeline.clone();
    split(&mut edit, 0.5);
    check_halves(&edit, &a, 0.5);
    frame(&mut edit, 40, 13, 24);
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
    frame(&mut edit, 181, 13, 24);
    split(&mut edit, 0.5);
    check_halves(&edit, &b, 0.5);
    for n in [11, 12, 13, 28, 8] {
        frame(&mut edit, 181, n, 24);
    }
    let driver = edit.timeline_view.timeline.clone();
    assert!(edit.media_timeline_undo().unwrap());
    assert!(edit.media_timeline_redo().unwrap());
    assert_eq!(edit.timeline_view.timeline, driver);
    check_halves(&edit, &b, 0.5);
    edit.bind_media_clip(1, &a).unwrap();
    frame(&mut edit, 40, 11, 24);
    frame(&mut edit, 181, 12, 24);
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
    frame(&mut edit, 181, 23, 24);
}

#[test]
fn trimmed_right_half_retains_grade_and_exact_offset_on_reopen() {
    let files = Files::new();
    let source = files.picture(111, 24);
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
    click(&mut edit, MEDIA_CLIP_BTN);
    click(&mut edit, MEDIA_TRIM_DEC_BTN);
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
    let first = files.picture(62, 24);
    let second = files.picture(155, 24);
    let mut edit = app();
    edit.open_media_workspace().unwrap();
    edit.bind_media_clip(1, &first).unwrap();
    frame(&mut edit, 62, 7, 24);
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
    frame(&mut edit, 155, 7, 24);
    assert!(!edit.mode_status.contains("Missing media file"));
}

#[test]
fn history_and_edit_notices_keep_a_missing_source_visible_until_recovery() {
    use desktop_studio::{modes_ui::ModeUiAction as Action, win32_host::HostEvent};
    let files = Files::new();
    let source = files.picture(112, 24);
    let moved = files.0.join("moved.mkv");
    let mut edit = app();
    edit.bind_media_clip(1, &source).unwrap();
    edit.unbind_media_clip(1).unwrap();
    fs::rename(&source, &moved).unwrap();
    let warn = |app: &App, action: &str| {
        let status = &app.mode_status;
        assert!(
            status.starts_with("Missing media file")
                && status.contains("source-112")
                && status.contains(action),
            "{status}"
        );
    };
    assert!(edit.handle_event(HostEvent::Undo).unwrap());
    warn(&edit, "timeline undo");
    assert!(edit.media_workspace_frame().is_err());
    assert!(edit.handle_event(HostEvent::Redo).unwrap());
    assert!(edit.mode_status.starts_with("timeline redo"));
    assert!(edit.media_footage().is_empty());
    assert!(edit.handle_event(HostEvent::Undo).unwrap());
    warn(&edit, "timeline undo");
    split(&mut edit, 0.5);
    warn(&edit, "split");
    assert!(edit.handle_event(HostEvent::Undo).unwrap());
    warn(&edit, "timeline undo");
    assert!(edit.handle_event(HostEvent::Redo).unwrap());
    warn(&edit, "timeline redo");
    for (action, expected) in [
        (Action::MediaNextClip, "clip:"),
        (Action::MediaAdjustGain(-2.), "gain"),
        (Action::MediaTrimSelected(-0.5), "trim"),
        (Action::MediaScrub(0.), "playhead"),
        (Action::MediaTogglePlay, "playing"),
        (Action::MediaTogglePlay, "paused"),
    ] {
        edit.execute_mode_ui_action(action).unwrap();
        warn(&edit, expected);
    }
    fs::rename(&moved, &source).unwrap();
    frame(&mut edit, 112, 13, 24);
    assert!(!edit.mode_status.contains("Missing media file"));
    edit.execute_mode_ui_action(Action::MediaNextClip).unwrap();
    assert!(edit.mode_status.starts_with("clip:"));
}

#[test]
fn refused_undo_and_rebind_preserve_driver_selection_frame_and_redo() {
    let files = Files::new();
    let first = files.picture(31, 24);
    let second = files.picture(143, 24);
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
    frame(&mut edit, 31, 16, 24);
    denied.store(true, SeqCst);
    let why = edit.media_timeline_undo().unwrap_err();
    assert!(why.contains("grant withdrawn"), "{why}");
    assert_eq!(edit.timeline_view.timeline, split_driver);
    assert_eq!(edit.workspace.interactive.media.clips.len(), 3);
    assert_eq!(edit.workspace.interactive.media.selected_clip_idx, 0);
    denied.store(false, SeqCst);
    frame(&mut edit, 31, 16, 24);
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
    frame(&mut edit, 143, 9, 24);
    assert!(edit.media_timeline_undo().unwrap());
    frame(&mut edit, 31, 9, 24);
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
