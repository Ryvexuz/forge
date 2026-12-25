//! Exercise the live host event path, including the second pointer event emitted by Win32.
use desktop_studio::{
    DesktopStudioApp as App,
    studio_shell::{StudioId as Id, StudioMode as Mode},
    win32_host::HostEvent as Event,
};
use live_link::level::LevelEntityKind;
use timeline::time::TICKS_PER_SECOND;

fn app() -> App {
    let mut app = App::new();
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.paused = true;
    app
}
fn click(a: &mut App, x: i32, y: i32) {
    for event in [
        Event::Click { x, y },
        Event::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        Event::ViewportPointerUp,
    ] {
        assert!(a.handle_event(event).unwrap());
    }
}
fn check(a: &mut App, mode: Mode, id: Id) {
    assert_eq!(a.active_studio, id);
    assert_eq!(a.workspace.active_mode, mode);
    assert_eq!(a.workspace.mounted_modes(), [mode]);
    assert_eq!(a.workspace.context.core_copies, 0);
    a.step_and_render().unwrap();
}
fn go(a: &mut App, i: i32) {
    click(a, 896 + 78 * i, 691);
    let (mode, id) = [
        (Mode::Model, Id::Dcc),
        (Mode::Paint, Id::ImageTexture),
        (Mode::Engine, Id::ImageTexture),
        (Mode::Edit, Id::Media),
    ][i as usize];
    check(a, mode, id);
}
fn crop(a: &App, x: usize, y: usize, w: usize, h: usize) -> Vec<u32> {
    let fb = a.framebuffer();
    (y..y + h)
        .flat_map(|r| {
            let p = r * fb.width() + x;
            fb.pixels()[p..p + w].iter().copied()
        })
        .collect()
}
fn player(a: &App) -> Vec<u32> {
    crop(a, 773, 380, 64, 42)
}
fn camera(a: &App) -> (f32, f32, f32, [f32; 3]) {
    (
        a.orbit_yaw,
        a.orbit_pitch,
        a.camera_zoom,
        a.camera_pan_offset,
    )
}

fn capture(a: &App, label: &str) {
    let fb = a.framebuffer();
    let pixels = fb
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            [r, g, b, a]
        })
        .collect::<Vec<_>>();
    let png = mediaio::export_rgba_png_bytes(fb.width() as _, fb.height() as _, &pixels).unwrap();
    let path = desktop_studio::modes_ui::resolve_scratch_file(&format!(
        "shell-{}-{label}.png",
        std::process::id()
    ));
    std::fs::write(path, png).unwrap();
}

#[test]
fn footer_keeps_draft_camera_selection_and_material_on_the_same_document() {
    let mut a = app();
    let doc = std::ptr::addr_of!(a.workspace.context.doc);
    let id = a
        .place_entity_at_norm(0.5, 0.5, LevelEntityKind::Crystal)
        .unwrap();
    a.select_studio(Id::DevSelfHost);
    let original = a.workspace.interactive.dev.edit_lines.clone();
    click(&mut a, 153, 200);
    a.handle_event(Event::TextChar('Z')).unwrap();
    assert!(a.workspace.interactive.dev.dirty);
    let draft = a.workspace.interactive.dev.edit_lines.clone();
    assert_ne!(draft, original);
    go(&mut a, 0);
    a.run_active_preset().unwrap();
    assert!(a.hero_mesh_active);
    a.handle_event(Event::OrbitDelta {
        dyaw: 0.21,
        dpitch: 0.12,
    })
    .unwrap();
    a.handle_event(Event::ZoomFactor(0.93)).unwrap();
    a.handle_event(Event::PanDelta { dx: 2., dy: 4. }).unwrap();
    let pose = camera(&a);
    go(&mut a, 1);
    click(&mut a, 271, 260); // NODE+
    click(&mut a, 230, 155); // COLOR
    let source = "textures://hero/painted_albedo.png";
    assert_eq!(a.workspace.context.selected_uri.as_deref(), Some(source));
    let uri = a.workspace.context.doc.db.get_by_uri(source).unwrap().id;
    go(&mut a, 2);
    let runner = std::ptr::from_ref(a.game_preview().unwrap());
    let first = player(&a);
    go(&mut a, 1);
    capture(&a, "paint");
    assert!(!a.game_preview().unwrap().enabled());
    click(&mut a, 96, 208); // center dab
    let painted = a.workspace.interactive.paint.pixels.clone();
    go(&mut a, 2);
    capture(&a, "engine");
    let changed = player(&a);
    let diff = first.iter().zip(&changed).filter(|(a, b)| a != b).count();
    assert!(diff > 0, "live runner did not refresh");
    let token = a.game_preview().unwrap().material().unwrap();
    assert_eq!(token.revision().id, uri);
    assert_eq!(
        token.revision().version,
        a.workspace.context.doc.db.get(uri).unwrap().version
    );
    go(&mut a, 3);
    let before_scrub = crop(&a, 32, 198, 278, 78);
    click(&mut a, 84, 225);
    check(&mut a, Mode::Edit, Id::Media);
    let playhead = a.timeline_view.playhead;
    assert!(playhead.0 > 2 * TICKS_PER_SECOND);
    let video = a.timeline_sample.video_frame;
    capture(&a, "edit");
    let media = crop(&a, 32, 198, 278, 78);
    assert!(
        before_scrub != media,
        "the visible timeline failed to scrub"
    );
    go(&mut a, 0);
    assert!(a.hero_mesh_active);
    capture(&a, "model");
    assert_eq!(camera(&a), pose);
    assert_eq!(a.selected_entity_id, Some(id));
    assert_eq!(std::ptr::addr_of!(a.workspace.context.doc), doc);
    assert_eq!(a.workspace.context.selected_uri.as_deref(), Some(source));
    assert_eq!(a.workspace.interactive.paint.pixels, painted);
    go(&mut a, 3);
    assert_eq!(a.timeline_view.playhead, playhead);
    assert_eq!(a.timeline_sample.video_frame, video);
    assert!(
        media == crop(&a, 32, 198, 278, 78),
        "timeline changed after switching"
    );
    go(&mut a, 2);
    assert_eq!(runner, std::ptr::from_ref(a.game_preview().unwrap()));
    assert_eq!(player(&a), changed);
    a.handle_event(Event::Undo).unwrap();
    check(&mut a, Mode::Engine, Id::ImageTexture);
    assert_eq!(player(&a), first);
    go(&mut a, 1);
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.workspace.interactive.paint.pixels, painted);
    a.select_studio(Id::DevSelfHost);
    assert!(a.workspace.interactive.dev.dirty);
    assert_eq!(a.workspace.interactive.dev.edit_lines, draft);
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.workspace.interactive.dev.edit_lines, original);
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.workspace.interactive.dev.edit_lines, draft);
    println!("runner_pixels_changed={diff} preserved_video_frame={video}");
}

#[test]
fn script_and_game_button_mount_the_visible_provider() {
    let mut a = app();
    a.run_script_text("switch_mode engine").unwrap();
    check(&mut a, Mode::Engine, Id::ImageTexture);
    assert!(
        a.game_preview().unwrap().error().is_some(),
        "missing material must be explicit"
    );
    click(&mut a, 271, 260);
    check(&mut a, Mode::Engine, Id::ImageTexture);
    assert!(a.game_preview().unwrap().material().is_some());
    click(&mut a, 260, 282);
    check(&mut a, Mode::Paint, Id::ImageTexture);
    click(&mut a, 260, 282);
    check(&mut a, Mode::Engine, Id::ImageTexture);
    a.run_script_text("switch_mode edit").unwrap();
    check(&mut a, Mode::Edit, Id::Media);
    a.run_script_text("switch_mode paint").unwrap();
    check(&mut a, Mode::Paint, Id::ImageTexture);
    assert!(!a.game_preview().unwrap().enabled());
    let history = a.workspace.switch_history.clone();
    click(&mut a, 935, 691); // in the gap
    assert!(a.run_script_text("switch_mode unknown").is_err());
    assert_eq!(a.workspace.switch_history, history);
}

#[test]
fn media_split_undo_restores_the_edit_list_and_driver_across_switches() {
    let mut a = app();
    a.select_studio(Id::Media);
    click(&mut a, 84, 225);
    let time = a.timeline_view.playhead;
    let original = a.timeline_view.timeline.clone();
    let duration = a.workspace.interactive.media.clips[0].duration_sec;
    let count = a.workspace.interactive.media.clips.len();
    click(&mut a, 153, 154); // split
    let split = a.timeline_view.timeline.clone();
    assert_eq!(
        split.tracks[2].clips.len(),
        original.tracks[2].clips.len() + 1
    );
    assert_eq!(a.workspace.interactive.media.clips.len(), count + 1);
    a.select_studio(Id::Dcc);
    a.select_studio(Id::Media);
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.timeline_view.timeline, original);
    assert_eq!(
        a.workspace.interactive.media.clips.len(),
        count,
        "edit list still split after driver undo"
    );
    assert_eq!(
        a.workspace.interactive.media.clips[0].duration_sec,
        duration
    );
    go(&mut a, 3);
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.timeline_view.timeline, split);
    assert_eq!(a.workspace.interactive.media.clips.len(), count + 1);
    let gain = a.workspace.interactive.media.clips[0].gain_db;
    click(&mut a, 294, 179);
    assert!(a.workspace.interactive.media.clips[0].gain_db > gain);
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.workspace.interactive.media.clips[0].gain_db, gain);
    assert_eq!(a.timeline_view.timeline, split);
    a.handle_event(Event::Undo).unwrap();
    click(&mut a, 145, 181); // trim creates a new branch, discards redo
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.timeline_view.timeline, original);
    assert_eq!(a.workspace.interactive.media.clips.len(), count);
    assert!(a.workspace.interactive.media.clips[0].duration_sec < duration);
    assert_eq!(a.timeline_view.playhead, time);
}

#[test]
fn empty_panel_history_never_consumes_model_undo() {
    let mut a = app();
    let id = a
        .place_entity_at_norm(0.5, 0.5, LevelEntityKind::Crystal)
        .unwrap();
    for studio in [Id::Media, Id::ImageTexture, Id::DevSelfHost] {
        a.select_studio(studio);
        a.handle_event(Event::Undo).unwrap();
        assert_eq!(
            a.selected_entity_id,
            Some(id),
            "empty {studio:?} history undid the model"
        );
    }
    a.select_studio(Id::Dcc);
    a.handle_event(Event::Undo).unwrap();
    assert!(a.placed_entities.is_empty());
    a.select_studio(Id::Media);
    a.handle_event(Event::Redo).unwrap();
    assert!(a.placed_entities.is_empty());
    a.select_studio(Id::Dcc);
    a.handle_event(Event::Redo).unwrap();
    assert_eq!(a.placed_entities[0].id, id);
}

#[test]
fn mapped_function_keys_follow_rebindings_and_preserve_active_edits() {
    let mut a = app();
    a.run_script_text("switch_mode dev").unwrap();
    click(&mut a, 153, 200);
    a.handle_event(Event::TextChar('W')).unwrap();
    let draft = a.workspace.interactive.dev.edit_lines.clone();
    assert!(a.workspace.interactive.dev.dirty);
    for (n, mode, studio) in [
        (2, Mode::Paint, Id::ImageTexture),
        (3, Mode::Engine, Id::ImageTexture),
        (4, Mode::Edit, Id::Media),
        (1, Mode::Model, Id::Dcc),
    ] {
        a.handle_event(Event::FunctionKey(n)).unwrap();
        check(&mut a, mode, studio);
        if mode == Mode::Paint {
            click(&mut a, 271, 260);
        }
        if mode == Mode::Engine || mode == Mode::Edit {
            a.run_active_preset().unwrap();
            check(&mut a, mode, studio);
        }
    }
    // Occupied function keys are refused until they are freed.
    assert!(a.run_script_text("rebind_key F1 switch_edit").is_err());
    a.unbind_shortcut("F1").unwrap();
    a.unbind_shortcut("F2").unwrap();
    a.run_script_text("rebind_key F1 switch_edit\nrebind_key F2 other_command")
        .unwrap();
    a.handle_event(Event::FunctionKey(1)).unwrap();
    check(&mut a, Mode::Edit, Id::Media);
    a.handle_event(Event::FunctionKey(2)).unwrap();
    check(&mut a, Mode::Edit, Id::Media);
    a.select_studio(Id::DevSelfHost);
    assert_eq!(draft, a.workspace.interactive.dev.edit_lines);
    assert!(a.workspace.interactive.dev.dirty);
}

#[test]
fn media_undo_keeps_transport_and_uses_actual_cut_after_snap() {
    let mut a = app();
    go(&mut a, 3);
    click(&mut a, 290, 225); // outside first selected clip
    let before = a.timeline_view.timeline.clone();
    click(&mut a, 153, 154);
    let split = &a.timeline_view.timeline.tracks[2].clips[1];
    assert_eq!(split.start.0, 9 * TICKS_PER_SECOND / 4);
    assert_eq!(a.workspace.interactive.media.clips[1].start_sec, 2.25);
    click(&mut a, 57, 225);
    let cursor = a.timeline_view.playhead;
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.timeline_view.timeline, before);
    assert_eq!(a.timeline_view.playhead, cursor);
    click(&mut a, 95, 155);
    click(&mut a, 95, 155);
    assert_eq!(a.workspace.interactive.media.clips[2].track, 1);
    click(&mut a, 153, 154);
    assert_eq!(a.timeline_view.timeline.tracks[2], before.tracks[2]);
    assert_eq!(a.timeline_view.timeline.tracks[1].clips.len(), 2);
    a.handle_event(Event::Undo).unwrap();
    assert_eq!(a.timeline_view.timeline, before);
    assert_eq!(a.workspace.interactive.media.selected_clip_idx, 2);
    // A rejected driver cut must leave the EDL and undo branch untouched.
    a.timeline_view.timeline.tracks.truncate(1);
    let len = a.workspace.interactive.media.clips.len();
    assert!(a.click_mode_ui(153, 154).is_err());
    assert_eq!(a.workspace.interactive.media.clips.len(), len);
    assert_eq!(a.timeline_sample.undo_depth, 0);
}
