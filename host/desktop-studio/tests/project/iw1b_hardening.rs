//! IW1-B / IW2-E hardening tests:
//! - O(1) restoration of `MediaStudioState::next_clip_id` for restored clip IDs
//!   greater than 4096 (including `5000`, `100_000`, `u32::MAX - 1`, and `u32::MAX`)
//!   with zero ID collisions and saturation safety on subsequent splits.
//! - Dirty-check accuracy for CAD and Media documents using streaming digests
//!   (clean after save, dirty immediately on authored edits, NOT dirty on Media
//!   playhead scrub/playback toggle, and clean again after revert or save).

use crate::scratch;

use std::collections::HashSet;
use std::path::PathBuf;

use color::{ColorPipelineSpec, ocio::WorkingSpace};
use compositor::ColorWheelsGrade;
use desktop_studio::{
    DesktopStudioApp, StudioDoc,
    cad_workspace::{
        ActiveCadPart, CadWorkspace, DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        DEFAULT_CAD_TESS_LIN_DEFLECTION_MM, DeferredCadPart, OcctBrepPreset, is_occt_available,
    },
    media_workspace::MediaWorkspaceConfig,
    project_docs,
    studio_shell::{MediaStudioState, StudioId},
};
use parametric_cad::{
    codec::encode_document,
    history::CommandHistory,
    occt::{FLANGE_SKETCH_ID, FlangedBracketParams, build_flanged_bracket_document},
    settings::ParametricConfig,
};
use timeline::{
    edit::Edit,
    time::{TICKS_PER_SECOND, Time},
};

fn test_dir(name: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
}

fn sample_pcad_v1(flange_width_mm: f64, flange_depth_mm: f64) -> String {
    let cfg = ParametricConfig::default_config().expect("default parametric config");
    let params = FlangedBracketParams {
        flange_width_mm,
        flange_depth_mm,
        flange_thickness_mm: 15.0,
        ..FlangedBracketParams::default()
    };
    let doc = build_flanged_bracket_document(params).expect("flanged bracket doc");
    let hist = CommandHistory::new();
    encode_document(&doc, &hist, &cfg).expect("encode PCAD_V1")
}

fn deferred_part(part_id: &str, flange_width_mm: f64, flange_depth_mm: f64) -> ActiveCadPart {
    let pcad = sample_pcad_v1(flange_width_mm, flange_depth_mm);
    let deferred = DeferredCadPart::from_pcad_str(
        part_id,
        Some(OcctBrepPreset::FlangedBracketBrep),
        &pcad,
        DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
        DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
    )
    .expect("deferred PCAD_V1 part");
    ActiveCadPart::deferred(deferred)
}

fn assert_all_clip_ids_unique(app: &DesktopStudioApp, context: &str) {
    let mut seen = HashSet::new();
    for clip in &app.workspace.interactive.media.clips {
        assert!(
            seen.insert(clip.id),
            "{context}: duplicate clip id {} in {:?}",
            clip.id,
            app.workspace.interactive.media.clips
        );
    }
}

fn save_and_reopen_with_max_clip_id(name: &str, max_id: u32, unsorted: bool) -> DesktopStudioApp {
    let dir = test_dir(name);
    let path = dir.join("media_high_ids.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    let media = &mut app.workspace.interactive.media;
    // Place `max_id` on an interior clip when `unsorted` is true to confirm
    // restoration finds the true maximum rather than trusting the last clip.
    if unsorted {
        media.clips[1].id = max_id;
        media.clips[3].id = 42;
    } else {
        let last_idx = media.clips.len() - 1;
        media.clips[last_idx].id = max_id;
    }
    media.selected_clip_idx = 0;
    media.clips[0].duration_sec = 8.0;
    media.playhead_sec = 4.0;

    app.save_project_as(&path).expect("save media project");
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("reopen media project");
    assert!(
        !reopened.project_is_dirty(),
        "{name}: dirty immediately after reopen: {:?}",
        reopened.dirty_documents()
    );
    assert!(
        reopened
            .workspace
            .interactive
            .media
            .clips
            .iter()
            .any(|c| c.id == max_id),
        "{name}: restored clips missing max id {max_id}: {:?}",
        reopened.workspace.interactive.media.clips
    );
    assert_all_clip_ids_unique(&reopened, name);
    reopened
}

fn open_live_media_workspace(app: &mut DesktopStudioApp) -> ColorWheelsGrade {
    let prev = app.active_studio;
    app.select_studio(StudioId::Media);
    let cfg = MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 4 << 20,
    };
    app.open_media_workspace_with(cfg)
        .expect("open live media workspace");
    let baseline_grade = app
        .media_workspace()
        .expect("live media workspace")
        .grade();
    app.select_studio(prev);
    baseline_grade
}

#[test]
fn media_restore_advances_next_clip_id_above_4096_without_collisions() {
    for (name, max_id, unsorted) in [
        ("clip-id-5000", 5_000_u32, false),
        ("clip-id-100k-unsorted", 100_000_u32, true),
    ] {
        let mut app = save_and_reopen_with_max_clip_id(name, max_id, unsorted);
        let orig_count = app.workspace.interactive.media.clips.len();

        // First split must allocate max_id + 1.
        app.workspace.interactive.media.selected_clip_idx = 0;
        app.workspace.interactive.media.playhead_sec = 4.0;
        assert!(
            app.workspace.interactive.media.split_selected_at_playhead(),
            "{name}: first split failed"
        );
        assert_eq!(app.workspace.interactive.media.clips.len(), orig_count + 1);
        let first_new_id = app.workspace.interactive.media.clips[1].id;
        assert!(
            first_new_id > max_id,
            "{name}: expected first split id > {max_id}, got {first_new_id}"
        );
        assert_eq!(first_new_id, max_id + 1);
        assert_all_clip_ids_unique(&app, name);

        // Second split must allocate max_id + 2 with no collision.
        app.workspace.interactive.media.selected_clip_idx = 0;
        app.workspace.interactive.media.playhead_sec = 2.0;
        assert!(
            app.workspace.interactive.media.split_selected_at_playhead(),
            "{name}: second split failed"
        );
        assert_eq!(app.workspace.interactive.media.clips.len(), orig_count + 2);
        let second_new_id = app.workspace.interactive.media.clips[1].id;
        assert!(
            second_new_id > first_new_id,
            "{name}: expected second split id > {first_new_id}, got {second_new_id}"
        );
        assert_eq!(second_new_id, max_id + 2);
        assert_all_clip_ids_unique(&app, name);
    }
}

#[test]
fn media_restore_handles_u32_max_minus_one_and_u32_max_without_overflow_or_collision() {
    // u32::MAX - 1: first split produces u32::MAX; second split refuses cleanly without mutation.
    let mut app = save_and_reopen_with_max_clip_id("clip-id-u32-max-minus-1", u32::MAX - 1, true);
    let count_before = app.workspace.interactive.media.clips.len();

    app.workspace.interactive.media.selected_clip_idx = 0;
    app.workspace.interactive.media.playhead_sec = 4.0;
    assert!(
        app.workspace.interactive.media.split_selected_at_playhead(),
        "split after restoring u32::MAX - 1 must produce u32::MAX"
    );
    assert_eq!(app.workspace.interactive.media.clips.len(), count_before + 1);
    let new_id = app.workspace.interactive.media.clips[1].id;
    assert_eq!(new_id, u32::MAX);
    assert!(new_id > u32::MAX - 1);
    assert_all_clip_ids_unique(&app, "after split at u32::MAX - 1");

    // A second split must NOT collide with u32::MAX or shorten the selected clip.
    let clips_snapshot = app.workspace.interactive.media.clips.clone();
    app.workspace.interactive.media.selected_clip_idx = 0;
    app.workspace.interactive.media.playhead_sec = 2.0;
    assert!(
        !app.workspace.interactive.media.split_selected_at_playhead(),
        "split must fail closed once u32::MAX is already allocated"
    );
    assert_eq!(
        app.workspace.interactive.media.clips, clips_snapshot,
        "failed split must not mutate clip durations or list"
    );

    // Restoring a workspace that already contains u32::MAX must also fail closed on split.
    let mut at_max = save_and_reopen_with_max_clip_id("clip-id-u32-max", u32::MAX, false);
    let at_max_snapshot = at_max.workspace.interactive.media.clips.clone();
    at_max.workspace.interactive.media.selected_clip_idx = 0;
    at_max.workspace.interactive.media.playhead_sec = 4.0;
    assert!(
        !at_max.workspace.interactive.media.split_selected_at_playhead(),
        "split must fail closed when u32::MAX already exists"
    );
    assert_eq!(at_max.workspace.interactive.media.clips, at_max_snapshot);
    assert_all_clip_ids_unique(&at_max, "after rejected split at u32::MAX");
}

#[test]
fn ensure_next_clip_id_above_is_monotonic() {
    let mut state = MediaStudioState::default();
    state.ensure_next_clip_id_above(10_000);
    // Calling with a smaller ID must never lower the counter.
    state.ensure_next_clip_id_above(50);
    state.clips[0].duration_sec = 8.0;
    state.selected_clip_idx = 0;
    state.playhead_sec = 4.0;
    assert!(state.split_selected_at_playhead());
    assert_eq!(state.clips[1].id, 10_001);
}

#[test]
fn cad_dirty_tracking_is_accurate_across_param_part_edits_revert_and_save() {
    let dir = test_dir("cad-dirty-tracking");
    let path = dir.join("cad_dirty.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    let initial_part = deferred_part("hardening_bracket_v1", 120.0, 80.0);
    app.set_active_cad_part(Some(initial_part));
    app.save_project_as(&path).expect("save baseline");

    assert!(
        !app.project_is_dirty(),
        "expected clean immediately after save: {:?}",
        app.dirty_documents()
    );
    let saved_digest = project_docs::cad_part::state_digest(&app).expect("saved cad digest");
    let saved_dims = app.workspace.interactive.cad.dims_m;
    let saved_fillet = app.workspace.interactive.cad.fillet_r_m;
    let saved_solid = app.workspace.interactive.cad.solid_kind_idx;

    // 1. CAD dims edit -> dirty immediately -> revert -> clean immediately.
    app.workspace.interactive.cad.dims_m[0] += 0.05;
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));
    assert_ne!(
        project_docs::cad_part::state_digest(&app).expect("edited dims digest"),
        saved_digest
    );
    app.workspace.interactive.cad.dims_m = saved_dims;
    assert!(!app.dirty_documents().contains(&StudioDoc::Cad));
    assert_eq!(
        project_docs::cad_part::state_digest(&app).expect("reverted dims digest"),
        saved_digest
    );

    // 2. CAD fillet edit -> dirty immediately -> revert -> clean immediately.
    app.workspace.interactive.cad.fillet_r_m = saved_fillet + 0.004;
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));
    app.workspace.interactive.cad.fillet_r_m = saved_fillet;
    assert!(!app.dirty_documents().contains(&StudioDoc::Cad));

    // 3. CAD solid kind edit -> dirty immediately -> save -> clean.
    app.workspace.interactive.cad.solid_kind_idx = (saved_solid + 1) % 3;
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));
    app.save_project().expect("save after solid edit");
    assert!(!app.dirty_documents().contains(&StudioDoc::Cad));
    assert!(!app.project_is_dirty());

    // 4. CAD part edit (deferred PCAD_V1 replacement) -> dirty -> revert -> clean.
    let modified_part = deferred_part("hardening_bracket_v1", 148.0, 96.0);
    app.set_active_cad_part(Some(modified_part));
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));
    app.set_active_cad_part(Some(deferred_part("hardening_bracket_v1", 120.0, 80.0)));
    assert!(
        !app.dirty_documents().contains(&StudioDoc::Cad),
        "restoring saved CAD part must clear dirty flag"
    );

    // 5. Removing active CAD part -> dirty -> save -> clean.
    app.set_active_cad_part(None);
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));
    app.save_project().expect("save after clearing part");
    assert!(!app.project_is_dirty());

    // 6. Live OCCT workspace dimension edit when OCCT is available.
    if is_occt_available() {
        let ws = CadWorkspace::flanged_bracket("live_hardening", FlangedBracketParams::default())
            .expect("create live flanged bracket");
        app.set_cad_workspace(ws);
        assert!(app.dirty_documents().contains(&StudioDoc::Cad));
        app.save_project().expect("save baseline live OCCT part");
        assert!(!app.dirty_documents().contains(&StudioDoc::Cad));

        let live_digest = project_docs::cad_part::state_digest(&app).expect("live saved digest");
        let mut edited_ws =
            CadWorkspace::flanged_bracket("live_hardening", FlangedBracketParams::default())
                .expect("create live flanged bracket for edit");
        edited_ws
            .edit_dimension(FLANGE_SKETCH_ID, "flange_w", 155.0)
            .expect("edit flange_w dimension");
        app.set_cad_workspace(edited_ws);
        assert!(app.dirty_documents().contains(&StudioDoc::Cad));
        assert_ne!(
            project_docs::cad_part::state_digest(&app).expect("live edited digest"),
            live_digest
        );
        app.save_project().expect("save after live OCCT edit");
        assert!(!app.dirty_documents().contains(&StudioDoc::Cad));
        assert!(!app.project_is_dirty());
    }
}

#[test]
fn media_dirty_tracking_tracks_clip_and_effect_edits_and_ignores_playhead_scrub() {
    let dir = test_dir("media-dirty-tracking");
    let path = dir.join("media_dirty.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    let baseline_grade = open_live_media_workspace(&mut app);
    let baseline_display = app
        .media_workspace()
        .expect("live media workspace")
        .display()
        .clone();

    app.save_project_as(&path).expect("save baseline");
    assert!(
        !app.project_is_dirty(),
        "expected clean immediately after save: {:?}",
        app.dirty_documents()
    );
    let saved_digest = project_docs::media_ws::dirty_digest(&app).expect("saved media digest");
    let saved_clips = app.workspace.interactive.media.clips.clone();
    let saved_selected = app.workspace.interactive.media.selected_clip_idx;
    let saved_timeline = app.timeline_view.timeline.clone();

    // 1. Playhead scrub and playback toggle MUST NOT mark Media or Settings dirty.
    for t in [0.0_f32, 1.75, 6.5, 11.25, app.workspace.interactive.media.timeline_len_sec] {
        app.workspace.interactive.media.scrub_to(t);
        app.workspace.interactive.media.toggle_play();
        assert!(
            !app.dirty_documents().contains(&StudioDoc::Media),
            "playhead scrub to {t}s must not mark Media dirty"
        );
        assert!(
            !app.dirty_documents().contains(&StudioDoc::Settings),
            "playhead scrub to {t}s must not mark Settings dirty"
        );
        assert!(!app.project_is_dirty());
        assert_eq!(
            project_docs::media_ws::dirty_digest(&app).expect("digest after scrub"),
            saved_digest
        );
    }

    // 2. Clip trim edit -> dirty immediately -> revert -> clean immediately.
    app.workspace.interactive.media.trim_selected(0.75);
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    assert_ne!(
        project_docs::media_ws::dirty_digest(&app).expect("digest after trim"),
        saved_digest
    );
    app.workspace.interactive.media.clips = saved_clips.clone();
    assert!(!app.dirty_documents().contains(&StudioDoc::Media));
    assert_eq!(
        project_docs::media_ws::dirty_digest(&app).expect("digest after trim revert"),
        saved_digest
    );

    // 3. Clip gain edit -> dirty immediately -> revert -> clean immediately.
    app.workspace.interactive.media.adjust_gain(-3.5);
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.workspace.interactive.media.clips = saved_clips.clone();
    assert!(!app.dirty_documents().contains(&StudioDoc::Media));

    // 4. Clip split edit -> dirty immediately (and scrubbing stays dirty) -> revert -> clean.
    app.workspace.interactive.media.selected_clip_idx = 0;
    app.workspace.interactive.media.scrub_to(2.0);
    assert!(app.workspace.interactive.media.split_selected_at_playhead());
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.workspace.interactive.media.scrub_to(5.0);
    assert!(
        app.dirty_documents().contains(&StudioDoc::Media),
        "scrubbing must not clear dirty state from an authored split"
    );
    app.workspace.interactive.media.clips = saved_clips;
    app.workspace.interactive.media.selected_clip_idx = saved_selected;
    assert!(!app.dirty_documents().contains(&StudioDoc::Media));

    // 5. Effect edit: color wheels grade -> dirty immediately -> revert -> clean immediately.
    let edited_grade = ColorWheelsGrade {
        lift: [0.03, -0.01, 0.02],
        gamma: [1.1, 0.98, 0.92],
        gain: [1.05, 1.0, 0.9],
        saturation: 0.82,
        exposure_stops: 0.45,
    };
    app.media_workspace_mut()
        .expect("live media ws")
        .set_grade(edited_grade)
        .expect("set grade");
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.media_workspace_mut()
        .expect("live media ws")
        .set_grade(baseline_grade)
        .expect("revert grade");
    assert!(
        !app.dirty_documents().contains(&StudioDoc::Media),
        "reverting grade must clear dirty flag"
    );

    // 6. Effect edit: color pipeline display -> dirty immediately -> revert -> clean immediately.
    let edited_display = ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb);
    app.media_workspace_mut()
        .expect("live media ws")
        .set_display(edited_display)
        .expect("set display");
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.media_workspace_mut()
        .expect("live media ws")
        .set_display(baseline_display)
        .expect("revert display");
    assert!(
        !app.dirty_documents().contains(&StudioDoc::Media),
        "reverting display pipeline must clear dirty flag"
    );

    // 7. Timeline clip move edit -> dirty immediately -> save -> clean; revert via timeline -> clean.
    let last_vid_clip = app.timeline_view.timeline.tracks[2].clips.len() - 1;
    app.apply_timeline_edit(Edit::MoveClip {
        track: 2,
        clip: last_vid_clip,
        delta: Time(TICKS_PER_SECOND),
    })
    .expect("move timeline clip");
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.timeline_view.timeline = saved_timeline;
    assert!(
        !app.dirty_documents().contains(&StudioDoc::Media),
        "reverting timeline must clear dirty flag"
    );

    // Final save after an authored edit leaves the project completely clean.
    app.workspace.interactive.media.adjust_gain(1.5);
    assert!(app.dirty_documents().contains(&StudioDoc::Media));
    app.save_project().expect("save after final media edit");
    assert!(!app.dirty_documents().contains(&StudioDoc::Media));
    assert!(!app.project_is_dirty());
}
