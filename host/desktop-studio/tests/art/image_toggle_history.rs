//! Image Studio keeps an editable source behind the Habit view. Exercise
//! actual PNG import, host undo, layer toggles, flatten and project storage.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    image_import::{ImageImportError, default_decode_limits},
    modes_ui::{IMG_LAYER_MODE_BTN, ModeUiAction as Action},
    project_docs::image_doc,
    studio_shell::{ImageDocument, ImagePreviewChannel, StudioId},
    win32_host::HostEvent as Event,
};
use mediaio::{
    image::{ColorTag, Image, SampleFormat},
    png::{decode_png, encode_png},
};
use raster::paint::{BrushOptions, StylusDab};
use std::{fs, path::PathBuf};

struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "layer-history",
        ))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png(width: u32, height: u32, blue: u8) -> Vec<u8> {
    let data = (0..width * height)
        .flat_map(|i| {
            [
                (i * 13) as u8,
                (i * 7) as u8,
                blue,
                [0, 93, 255][i as usize % 3],
            ]
        })
        .collect();
    let src = Image::new(width, height, 4, SampleFormat::U8, ColorTag::Srgb, data).unwrap();
    encode_png(&src).unwrap()
}

fn app() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app
}

fn doc(app: &App) -> &ImageDocument {
    app.workspace
        .interactive
        .image_doc
        .as_ref()
        .expect("editable layers")
}

fn import(app: &mut App, blue: u8) {
    app.import_image_bytes("Fog.png", &png(36, 20, blue), &default_decode_limits())
        .unwrap();
}

fn capture(app: &App) -> String {
    image_doc::capture(app)
        .unwrap()
        .expect("source must survive a view switch")
}

// A brush's cumulative stroke counter need not rewind. Compare every encoded
// layer, including hidden texels, masks and PBR properties, independently.
fn layers(app: &App) -> Vec<String> {
    capture(app)
        .split("layer_start\n")
        .skip(1)
        .map(|record| record.split_once("layer_end\n").unwrap().0.to_owned())
        .collect()
}

fn compare_layers(app: &App, expected: &[String]) {
    let actual = layers(app);
    assert_eq!(actual.len(), expected.len());
    for (i, (have, want)) in actual.iter().zip(expected).enumerate() {
        assert!(have == want, "changed layer {i}");
    }
}

fn event(app: &mut App, event: Event) {
    assert!(app.handle_event(event).unwrap(), "{event:?}");
}

fn toggle(app: &mut App) {
    let rect = IMG_LAYER_MODE_BTN;
    let (x, y) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    let active = app.workspace.interactive.image_doc_active();
    event(app, Event::Click { x, y });
    event(
        app,
        Event::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
    );
    event(app, Event::ViewportPointerUp);
    assert_eq!(app.workspace.interactive.image_doc_active(), !active);
}

fn paint(app: &mut App, u: f32) {
    app.execute_mode_ui_action(Action::ImagePaintStart { u, v: 0.52 })
        .unwrap();
    event(app, Event::ViewportPointerUp);
    assert!(!doc(app).has_active_stroke());
}

#[test]
fn inactive_import_survives_two_round_trips_and_a_cold_project_reopen() {
    let files = Files::new();
    let mut a = app();
    let before = a.workspace.interactive.paint.pixels.clone();
    import(&mut a, 87);
    {
        let doc = a.workspace.interactive.image_doc.as_mut().unwrap();
        doc.set_layer_mask_rect(1, 2, 1, 13, 8, 0.875, 0.25)
            .unwrap();
        doc.set_layer_pbr_params(1, 0.625, 0.375).unwrap();
        doc.set_layer_opacity(1, 0.75).unwrap();
        doc.set_layer_visible(1, false).unwrap();
    }
    a.workspace.interactive.image_stabilize = true;
    a.workspace.interactive.image_preview_channel = ImagePreviewChannel::Orm;
    let expected = capture(&a);
    let authored = layers(&a);
    assert_eq!(authored.len(), 2);
    let id = doc(&a).doc_id();
    let mut path = files.0.join("inactive layers.bssession");
    for turn in 0..2 {
        toggle(&mut a);
        assert!(a.workspace.interactive.image_doc.is_none());
        assert!(a.workspace.interactive.paint.pixels == before);
        assert!(a.workspace.interactive.paint.undo_stack.is_empty());
        assert_eq!(a.unsaved_documents().contains(&"Image layers"), turn == 0);
        assert!(capture(&a) == expected);
        if turn == 0 {
            path = a.save_project_as(&path).unwrap();
            assert!(!a.unsaved_documents().contains(&"Image layers"));
        }
        toggle(&mut a);
        assert_eq!(doc(&a).doc_id(), id);
        assert_eq!((doc(&a).width(), doc(&a).height()), (36, 20));
        assert_eq!(a.workspace.interactive.active_image_layer_index(), 1);
        assert!(capture(&a) == expected);
        assert!(!a.unsaved_documents().contains(&"Image layers"));
    }
    toggle(&mut a);
    image_doc::reset(&mut a);
    assert!(image_doc::capture(&a).unwrap().is_none());
    assert_eq!(
        a.undo_image_import().unwrap_err(),
        ImageImportError::UndoEmpty
    );
    let mut cold = app();
    cold.open_project(&path).unwrap();
    cold.select_studio(StudioId::ImageTexture);
    compare_layers(&cold, &authored);
    assert!(capture(&cold) == expected);
    assert_ne!(doc(&cold).doc_id(), id);
    assert!(!cold.unsaved_documents().contains(&"Image layers"));
    cold.workspace
        .interactive
        .image_doc
        .as_mut()
        .unwrap()
        .set_layer_visible(1, true)
        .unwrap();
    assert!(cold.unsaved_documents().contains(&"Image layers"));
    toggle(&mut cold);
    assert!(cold.unsaved_documents().contains(&"Image layers"));
    toggle(&mut cold);
    assert!(doc(&cold).layer(1).unwrap().visible);
}

#[test]
fn host_undo_and_redo_cross_brush_and_import_boundaries_in_order() {
    let mut a = app();
    a.workspace.interactive.ensure_image_doc(36, 20).unwrap();
    let base = layers(&a);
    paint(&mut a, 0.25);
    let painted = layers(&a);
    assert!(base != painted);
    import(&mut a, 29);
    let first = layers(&a);
    let first_id = doc(&a).layer_id(1).unwrap();
    paint(&mut a, 0.73);
    let painted_first = layers(&a);
    assert!(first[1] != painted_first[1]);
    // A matching name must never stand in for a layer's identity.
    import(&mut a, 167);
    let both = layers(&a);
    let second_id = doc(&a).layer_id(2).unwrap();
    assert_ne!(first_id, second_id);
    assert_eq!((doc(&a).undo_len(), doc(&a).redo_len()), (2, 0));
    toggle(&mut a);
    toggle(&mut a);
    compare_layers(&a, &both);
    for (expected, active) in [(&painted_first, 1), (&first, 1), (&painted, 0), (&base, 0)] {
        event(&mut a, Event::Undo);
        compare_layers(&a, expected);
        assert_eq!(a.workspace.interactive.active_image_layer_index(), active);
    }
    toggle(&mut a);
    toggle(&mut a);
    for (expected, active) in [(&painted, 0), (&first, 1), (&painted_first, 1), (&both, 2)] {
        event(&mut a, Event::Redo);
        compare_layers(&a, expected);
        assert_eq!(a.workspace.interactive.active_image_layer_index(), active);
    }
    assert_eq!(doc(&a).layer_id(1), Some(first_id));
    assert_eq!(doc(&a).layer_id(2), Some(second_id));
    assert_eq!((doc(&a).undo_len(), doc(&a).redo_len()), (2, 0));
    a.run_script_text("image_import_undo").unwrap();
    compare_layers(&a, &painted_first);
}

#[test]
fn a_new_edit_after_undo_discards_detached_imports_and_their_redo_strokes() {
    let mut a = app();
    import(&mut a, 8);
    let original = doc(&a).layer_id(1).unwrap();
    paint(&mut a, 0.7);
    event(&mut a, Event::Undo);
    event(&mut a, Event::Undo);
    assert_eq!(doc(&a).layer_count(), 1);
    paint(&mut a, 0.21);
    let replacement = layers(&a);
    event(&mut a, Event::Redo);
    compare_layers(&a, &replacement);
    import(&mut a, 119);
    let fresh = doc(&a).layer_id(1).unwrap();
    assert_ne!(fresh, original);
    event(&mut a, Event::Undo);
    compare_layers(&a, &replacement);
    import(&mut a, 151);
    let current = layers(&a);
    event(&mut a, Event::Redo);
    compare_layers(&a, &current);
    assert_ne!(doc(&a).layer_id(1), Some(fresh));
}

#[test]
fn imports_reuse_the_inactive_source_and_fail_without_changing_it() {
    let mut a = app();
    import(&mut a, 9);
    let expected = capture(&a);
    let id = doc(&a).doc_id();
    toggle(&mut a);
    let picture = png(13, 7, 11);
    let err = a
        .import_image_bytes("x".repeat(1025), &picture, &default_decode_limits())
        .unwrap_err();
    assert!(err.to_string().contains("layer name length"), "{err}");
    assert!(!a.workspace.interactive.image_doc_active());
    assert!(capture(&a) == expected);
    a.import_image_bytes("smaller", &picture, &default_decode_limits())
        .unwrap();
    assert_eq!((doc(&a).width(), doc(&a).height()), (36, 20));
    assert_eq!(doc(&a).doc_id(), id);
    assert_eq!(doc(&a).layer_count(), 3);
    a.run_script_text("image_import_undo").unwrap();
    assert!(capture(&a) == expected);
    toggle(&mut a);
    a.run_script_text("image_import_undo").unwrap();
    assert!(!a.workspace.interactive.image_doc_active());
    toggle(&mut a);
    assert_eq!(doc(&a).layer_count(), 1);
    assert_eq!(a.workspace.interactive.active_image_layer_index(), 0);
}

#[test]
fn failed_sync_keeps_the_editable_source_and_retries_without_duplicate_snapshots() {
    let mut a = app();
    import(&mut a, 3);
    paint(&mut a, 0.4);
    let authored = capture(&a);
    let id = doc(&a).doc_id();
    let previous = a.workspace.interactive.paint.pixels.clone();
    // Zero width fails while resampling. The 63×64 candidate reaches
    // publication, where the existing hero layout check rejects it.
    for width in [0, 63] {
        a.workspace.interactive.paint.width = width;
        assert!(
            a.execute_mode_ui_action(Action::ImageToggleLayerMode)
                .is_err()
        );
        assert!(a.workspace.interactive.image_doc_active());
        assert!(capture(&a) == authored);
        assert!(a.workspace.interactive.paint.pixels == previous);
        assert!(a.workspace.interactive.paint.undo_stack.is_empty());
        assert_eq!(doc(&a).undo_len(), 1);
    }
    a.workspace.interactive.paint.width = 64;
    toggle(&mut a);
    assert!(a.workspace.interactive.paint.pixels != previous);
    assert_eq!(a.workspace.interactive.paint.undo_stack.len(), 1);
    event(&mut a, Event::Undo);
    assert!(a.workspace.interactive.paint.pixels == previous);
    toggle(&mut a);
    assert_eq!(doc(&a).doc_id(), id);
    assert!(capture(&a) == authored);
    // Viewing the source again does not reapply the sync we just undid.
    toggle(&mut a);
    assert!(a.workspace.interactive.paint.pixels == previous);
    assert!(a.workspace.interactive.paint.undo_stack.is_empty());
}

#[test]
fn explicit_habit_flatten_exports_64_pixels_per_side_and_retains_the_source() {
    let files = Files::new();
    let mut a = app();
    import(&mut a, 36);
    let source = capture(&a);
    let expected = doc(&a).to_habit_canvas().unwrap().pixels;
    assert!(expected != a.workspace.interactive.paint.pixels);
    a.execute_mode_ui_action(Action::ImageSyncToHabit).unwrap();
    assert!(a.workspace.interactive.paint.pixels == expected);
    let (path, len) = a
        .export_image_png_to_path(&files.0.join("flatten.png"))
        .unwrap();
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes.len(), len);
    let pixels = decode_png(&bytes, &default_decode_limits()).unwrap();
    assert_eq!((pixels.width, pixels.height, pixels.channels), (64, 64, 4));
    assert!(pixels.data == expected.as_flattened());
    assert!(capture(&a) == source);
}

#[test]
fn invalid_tilt_preserves_pixels_and_undo_then_a_valid_stroke_replays() {
    let mut a = app();
    import(&mut a, 89);
    let before = capture(&a);
    let options = BrushOptions {
        size_scale: 0.5,
        hardness: 0.9,
        opacity_scale: 0.75,
        stabilize: false,
    };
    let valid = StylusDab::new([9.0, 10.0], 0.7, 0.25, -0.1, 0.0);
    let mut bad = valid;
    bad.tilt_x = f32::NAN;
    let doc = a.workspace.interactive.image_doc.as_mut().unwrap();
    assert!(
        doc.paint_stylus_stroke(1, &[valid, bad], [204, 31, 71, 255], options)
            .is_err()
    );
    assert_eq!((doc.undo_len(), doc.redo_len()), (0, 0));
    assert!(capture(&a) == before);
    let doc = a.workspace.interactive.image_doc.as_mut().unwrap();
    doc.paint_stylus_stroke(1, &[valid], [204, 31, 71, 255], options)
        .unwrap();
    let edited = layers(&a);
    event(&mut a, Event::Undo);
    assert!(layers(&a) != edited);
    event(&mut a, Event::Redo);
    compare_layers(&a, &edited);
}

#[test]
fn visiting_an_unedited_habit_seed_does_not_resize_the_next_picture() {
    let mut a = app();
    toggle(&mut a);
    toggle(&mut a);
    assert!(image_doc::capture(&a).unwrap().is_none());
    assert!(!a.unsaved_documents().contains(&"Image layers"));
    import(&mut a, 22);
    assert_eq!((doc(&a).width(), doc(&a).height()), (36, 20));
    let expected = capture(&a);
    event(&mut a, Event::Undo);
    assert_eq!(doc(&a).layer_count(), 1);
    // This seed looks untouched too, but it owns a pending redo.
    toggle(&mut a);
    toggle(&mut a);
    event(&mut a, Event::Redo);
    assert!(capture(&a) == expected);
}
