//! W16-wire3: importing, authoring, saving and undoing documents from the
//! Studio window alone.
//!
//! Every action is a key press, typed text or a click on a drawn button, sent
//! through the same translation and entry point as the real window. The Rust
//! API is used only to write input files and to read results back.
//!
//! These tests need the native OCCT and FFmpeg libraries and the staged ffmpeg
//! tools. Without them they fail instead of passing unchecked.

use crate::scratch;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::is_occt_available;
use desktop_studio::daw_io::BounceState;
use desktop_studio::modes_ui::{
    AUDIO_DAW_V2_BTN, AUDIO_SEL_TRACK_BTN, CAD_CYCLE_BTN, EDA_CLEAR_BTN, EDA_GRID_RECT,
    EDA_LAYER_BTN, MEDIA_CLIP_BTN, MEDIA_EDL_BTN, SIM_LOAD_INC_BTN, UiRect, audio_track_mute_rect,
    authoring_path_btn, document_buttons,
};
use desktop_studio::path_requests::AuthoringPathKind;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::viewport::{STUDIO_ORDER, VIEWPORT_RECT, rgb, tab_rect};
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use window_input::latency::FakeClock;

const VK_BACKSPACE: usize = 0x08;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_F9: usize = 0x78;
const LABEL_INK: u32 = rgb(240, 245, 255);

// Buttons the DAW workspace draws itself.
const DAW_ADD_TAKE: UiRect = UiRect::new(32, 224, 134, 26);
const DAW_BOUNCE: UiRect = UiRect::new(32, 292, 134, 28);
const DAW_EXPORT: UiRect = UiRect::new(174, 492, 134, 26);
const DAW_TRACK_MUTE: UiRect = UiRect::new(32, 526, 134, 26);
const DAW_GAIN_UP: UiRect = UiRect::new(245, 526, 63, 26);
const DAW_CLOSE: UiRect = UiRect::new(32, 372, 276, 30);

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "forge authoring ui",
        ))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The app behind the key translation and event entry the window uses.
struct Window {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl Window {
    /// Opens the window on `studio` by clicking its tab.
    fn on(studio: StudioId) -> Self {
        let mut window = Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        };
        window.tab(studio);
        window
    }

    #[track_caller]
    fn send(&mut self, ev: HostEvent) {
        assert!(
            self.app.handle_window_event(ev, &self.clock).0,
            "{ev:?} closed the window"
        );
    }

    #[track_caller]
    fn press(&mut self, vk: usize, ctrl: bool, shift: bool) {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        let key = HostKey {
            vk,
            ctrl,
            shift,
            captured,
            ..HostKey::default()
        };
        let ev = translate_key_down(key).expect("the window sends this key");
        self.send(ev);
    }

    #[track_caller]
    fn key(&mut self, vk: usize) {
        self.press(vk, false, false);
    }

    #[track_caller]
    fn ctrl_z(&mut self) {
        self.press('Z' as usize, true, false);
    }

    #[track_caller]
    fn ctrl_shift_z(&mut self) {
        self.press('Z' as usize, true, true);
    }

    #[track_caller]
    fn ctrl_y(&mut self) {
        self.press('Y' as usize, true, false);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    #[track_caller]
    fn point(&mut self, x: i32, y: i32, shift: bool) {
        self.send(HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    #[track_caller]
    fn click(&mut self, rect: UiRect) {
        self.point(rect.x + rect.w / 2, rect.y + rect.h / 2, false);
    }

    #[track_caller]
    fn shift_click(&mut self, rect: UiRect) {
        self.point(rect.x + rect.w / 2, rect.y + rect.h / 2, true);
    }

    #[track_caller]
    fn tab(&mut self, studio: StudioId) {
        let index = STUDIO_ORDER.iter().position(|&s| s == studio).unwrap();
        let (x, y, w, h) = tab_rect(index);
        self.send(HostEvent::Click {
            x: x + w / 2,
            y: y + h / 2,
        });
        assert_eq!(self.app.active_studio, studio);
    }

    /// Clicks the button drawn with `label` in the current studio.
    #[track_caller]
    fn button(&mut self, label: &str) {
        let studio = self.app.active_studio;
        let button = document_buttons(studio)
            .iter()
            .find(|button| button.label == label)
            .unwrap_or_else(|| panic!("{studio:?} has no {label} button"));
        self.click(button.rect);
    }

    /// Opens the file list and clicks the entry of `kind`.
    #[track_caller]
    fn file_list(&mut self, kind: AuthoringPathKind) {
        self.key(VK_F9);
        assert!(self.app.jobs_panel.is_open());
        let rect = authoring_path_btn(self.app.active_studio, kind).expect("listed file");
        self.click(rect);
    }

    /// Replaces the text of the open path prompt and presses Enter.
    #[track_caller]
    fn enter_path(&mut self, kind: AuthoringPathKind, path: &Path) {
        let open = self.app.path_requests.path_kind();
        assert!(
            open.is_some_and(|open| open == kind),
            "{kind:?} did not open: {}",
            self.app.mode_status
        );
        let typed = self.app.path_requests.text().unwrap().chars().count();
        for _ in 0..typed {
            self.key(VK_BACKSPACE);
        }
        self.type_text(path.to_str().unwrap());
        self.key(VK_ENTER);
    }

    #[track_caller]
    fn enter_path_ok(&mut self, kind: AuthoringPathKind, path: &Path) {
        self.enter_path(kind, path);
        assert!(
            self.app.project_prompt().is_none(),
            "{kind:?}: {:?}",
            self.app.path_requests.error()
        );
    }

    /// Runs the command the palette suggests, with other arguments if given.
    #[track_caller]
    fn accept(&mut self, verb: &str, args: Option<&str>) {
        let entry = self.app.command_palette.argument_entry();
        let (open, suggested) = entry.unwrap_or_else(|| panic!("{}", self.app.mode_status));
        assert_eq!(open, verb);
        if let Some(args) = args {
            for _ in 0..suggested.chars().count() {
                self.key(VK_BACKSPACE);
            }
            self.type_text(args);
        }
        self.key(VK_ENTER);
        assert!(
            !self.app.command_palette.is_open(),
            "{verb}: {}",
            self.app.mode_status
        );
    }

    #[track_caller]
    fn status(&self, part: &str) {
        let status = &self.app.mode_status;
        assert!(status.contains(part), "expected '{part}' in '{status}'");
    }

    fn render(&mut self) {
        self.app.step_and_render().unwrap();
    }

    /// Pixels of a button's label in the last frame.
    fn label_pixels(&self, rect: UiRect) -> usize {
        let fb = self.app.framebuffer();
        let row = |y: i32| y as usize * fb.width() + rect.x as usize;
        (rect.y..rect.y + rect.h)
            .flat_map(|y| &fb.pixels()[row(y)..row(y) + rect.w as usize])
            .filter(|&&pixel| pixel == LABEL_INK)
            .count()
    }

    /// Places one object on the terrain from the Model studio.
    fn edit_terrain(&mut self) {
        self.tab(StudioId::Dcc);
        // Orbit, Sculpt, then the crystal.
        self.key('B' as usize);
        self.key('B' as usize);
        let (x, y, w, h) = VIEWPORT_RECT;
        self.point(x + w / 2, y + h / 2, false);
        assert_eq!(self.app.placed_entities.len(), 1);
    }
}

fn write_wav(path: &Path) {
    let samples = vec![6_000_i16; 48_000 * 2];
    fs::write(
        path,
        mediaio::encode_pcm16_stereo_wav_bytes(48_000, &samples),
    )
    .unwrap();
}

#[test]
fn every_studio_draws_its_document_buttons() {
    let wanted: [(StudioId, &[&str]); 9] = [
        (
            StudioId::Cad,
            &[
                "NEW PART",
                "EDIT DIM",
                "UNDO",
                "REDO",
                "CLOSE",
                "SAVE PART AS STEP",
                "SAVE PART AS DXF",
                "FILES",
            ],
        ),
        (StudioId::Audio, &["IMPORT WAV", "OPEN", "FILES"]),
        (StudioId::Media, &["IMPORT", "MP4 AS", "EDL AS", "FILES"]),
        (StudioId::ImageTexture, &["IMPORT", "FILES"]),
        (
            StudioId::Eda,
            &[
                "NEW BOARD",
                "OPEN BOARD",
                "SAVE AS",
                "ADD PART",
                "ADD NET",
                "MOVE",
                "ROTATE",
                "KEEPOUT",
                "GERBER",
                "UNDO",
                "REDO",
                "FILES",
            ],
        ),
        (StudioId::Dcc, &["OPEN", "SAVE AS", "IMPORT", "FILES"]),
        (StudioId::Geo, &["IMPORT", "FILES"]),
        (StudioId::SimAnalysis, &["FILES"]),
        (StudioId::DevSelfHost, &["FILES"]),
    ];
    let mut window = Window::on(StudioId::Dcc);
    for (studio, labels) in wanted {
        window.tab(studio);
        window.render();
        for label in labels {
            assert!(
                document_buttons(studio).iter().any(|b| b.label == *label),
                "{studio:?} has no {label} button"
            );
        }
        for button in document_buttons(studio) {
            let drawn = window.label_pixels(button.rect);
            assert!(drawn > 10, "{studio:?} {} is not drawn", button.label);
        }
        // The mouse alone reaches the file list.
        window.button("FILES");
        assert!(window.app.jobs_panel.is_open(), "{studio:?}");
        window.render();
        for kind in AuthoringPathKind::ALL {
            if let Some(rect) = authoring_path_btn(studio, kind) {
                assert!(window.label_pixels(rect) > 10, "{studio:?} {kind:?}");
            }
        }
        window.key(VK_F9);
    }
}

#[test]
fn undo_keys_edit_the_active_document_and_never_the_terrain() {
    let mut window = Window::on(StudioId::Dcc);
    window.edit_terrain();

    // CAD panel.
    window.tab(StudioId::Cad);
    let solid = window.app.workspace.interactive.cad.solid_name();
    window.click(CAD_CYCLE_BTN);
    let cycled = window.app.workspace.interactive.cad.solid_name();
    assert_ne!(cycled, solid);
    window.ctrl_z();
    assert_eq!(window.app.workspace.interactive.cad.solid_name(), solid);
    window.ctrl_shift_z();
    assert_eq!(window.app.workspace.interactive.cad.solid_name(), cycled);
    window.ctrl_z();
    window.ctrl_y();
    assert_eq!(window.app.workspace.interactive.cad.solid_name(), cycled);
    window.ctrl_z();
    window.ctrl_z();
    window.status("Nothing to undo in CAD");

    // Audio pattern. Choosing a track must not lose the earlier steps.
    window.tab(StudioId::Audio);
    let muted = window.app.workspace.interactive.audio.track_muted[1];
    let track = window.app.workspace.interactive.audio.selected_track;
    window.click(audio_track_mute_rect(1));
    window.click(AUDIO_SEL_TRACK_BTN);
    let audio = &window.app.workspace.interactive.audio;
    assert_ne!(audio.track_muted[1], muted);
    assert_ne!(audio.selected_track, track);
    window.ctrl_z();
    window.ctrl_z();
    let audio = &window.app.workspace.interactive.audio;
    assert_eq!((audio.track_muted[1], audio.selected_track), (muted, track));
    window.ctrl_shift_z();
    assert_ne!(window.app.workspace.interactive.audio.track_muted[1], muted);

    // Sim. The solved result follows the load.
    window.tab(StudioId::SimAnalysis);
    window.click(SIM_LOAD_INC_BTN);
    let first = window.app.workspace.interactive.sim.clone();
    window.click(SIM_LOAD_INC_BTN);
    let second = window.app.workspace.interactive.sim.clone();
    assert!(second.load_kn > first.load_kn);
    assert!(second.max_deflection_mm > first.max_deflection_mm);
    window.ctrl_z();
    let sim = &window.app.workspace.interactive.sim;
    assert_eq!(sim.load_kn, first.load_kn);
    assert_eq!(sim.max_deflection_mm, first.max_deflection_mm);
    window.ctrl_y();
    let sim = &window.app.workspace.interactive.sim;
    assert_eq!(sim.load_kn, second.load_kn);
    assert_eq!(sim.max_deflection_mm, second.max_deflection_mm);

    // EDA grid. Choosing a layer must not lose the earlier steps.
    window.tab(StudioId::Eda);
    let grid = window.app.workspace.interactive.eda.clone();
    window.point(
        EDA_GRID_RECT.x + 5 * 17 + 8,
        EDA_GRID_RECT.y + 4 * 13 + 6,
        false,
    );
    assert_ne!(
        window.app.workspace.interactive.eda.top_copper,
        grid.top_copper
    );
    window.click(EDA_LAYER_BTN);
    window.click(UiRect::new(176, 396, 134, 24)); // VCC BOTTOM
    let routed = window.app.workspace.interactive.eda.clone();
    assert_ne!(routed.bottom_copper, grid.bottom_copper);
    window.click(EDA_CLEAR_BTN);
    assert!(
        !window
            .app
            .workspace
            .interactive
            .eda
            .bottom_copper
            .contains(&true)
    );
    window.ctrl_z();
    let eda = &window.app.workspace.interactive.eda;
    assert_eq!(eda.bottom_copper, routed.bottom_copper);
    for _ in 0..3 {
        window.ctrl_z();
    }
    let eda = &window.app.workspace.interactive.eda;
    assert_eq!(eda.top_copper, grid.top_copper);
    assert_eq!(eda.bottom_copper, grid.bottom_copper);
    assert_eq!(eda.active_layer, grid.active_layer);
    window.ctrl_z();
    window.status("Nothing to undo in EDA");

    // None of that touched the terrain, which still has its own undo.
    assert_eq!(window.app.placed_entities.len(), 1);
    window.tab(StudioId::Dcc);
    window.ctrl_z();
    assert!(window.app.placed_entities.is_empty());
    window.ctrl_shift_z();
    assert_eq!(window.app.placed_entities.len(), 1);
}

#[test]
fn a_cad_part_is_made_edited_undone_saved_and_closed() {
    assert!(is_occt_available(), "this test needs the OCCT library");
    let dir = Dir::new();
    let mut window = Window::on(StudioId::Cad);

    // Without a part every button says what is missing.
    for label in ["EDIT DIM", "CLOSE", "SAVE PART AS STEP", "SAVE PART AS DXF"] {
        window.app.mode_status.clear();
        window.button(label);
        window.status("No CAD part is open");
        assert!(window.app.project_prompt().is_none());
    }

    window.button("NEW PART");
    window.accept("cad_new", None);
    let first = window.app.cad_part_dimensions().unwrap()[0].clone();
    window.button("NEW PART");
    window.status("Part error: Close part");

    let wanted = first.value_mm + 2.0;
    window.button("EDIT DIM");
    window.status(&first.key);
    window.accept("cad_edit", Some(&format!("{} {wanted}", first.key)));
    let value = |window: &Window| window.app.cad_part_dimensions().unwrap()[0].value_mm;
    assert_eq!(value(&window), wanted);
    window.ctrl_z();
    assert_eq!(value(&window), first.value_mm);
    window.ctrl_shift_z();
    assert_eq!(value(&window), wanted);
    window.button("UNDO");
    assert_eq!(value(&window), first.value_mm);
    window.button("REDO");
    assert_eq!(value(&window), wanted);

    // A refused edit stays in the palette with its reason.
    window.button("EDIT DIM");
    window.type_text("x");
    window.key(VK_ENTER);
    window.status("Command failed: ");
    assert!(window.app.command_palette.is_open());
    window.key(VK_ESCAPE);
    assert_eq!(value(&window), wanted);

    let step = dir.file("part.step");
    window.button("SAVE PART AS STEP");
    window.enter_path_ok(AuthoringPathKind::ExportCadPartStep, &step);
    assert!(fs::read(&step).unwrap().starts_with(b"ISO-10303-21"));
    let dxf = dir.file("part.dxf");
    window.button("SAVE PART AS DXF");
    window.enter_path_ok(AuthoringPathKind::ExportCadPartDxf, &dxf);
    assert!(fs::read_to_string(&dxf).unwrap().contains("ENTITIES"));

    // Dropping unsaved edits takes a second click.
    window.button("CLOSE");
    window.status("Unsaved part");
    assert!(window.app.active_cad_part().is_some());
    window.button("CLOSE");
    assert!(window.app.active_cad_part().is_none());
}

#[test]
fn a_board_is_authored_saved_exported_and_opened() {
    let dir = Dir::new();
    let mut window = Window::on(StudioId::Eda);
    for label in ["SAVE AS", "ADD PART", "PLACE", "ADD NET", "MOVE", "KEEPOUT"] {
        window.app.mode_status.clear();
        window.button(label);
        window.status("No board is open");
    }

    window.button("NEW BOARD");
    window.accept("eda_doc_new", Some("demo 60 40"));
    window.button("ADD NET");
    window.status("Board error: A net needs free pins");
    for _ in 0..2 {
        window.button("ADD PART");
        window.accept("eda_doc_add_comp", None);
        window.button("PLACE");
        window.accept("eda_doc_place", None);
    }
    window.button("PLACE");
    window.status("Every part is placed");
    window.button("ADD NET");
    window.accept("eda_doc_add_net", None);

    let placed = |window: &Window| {
        let board = window.app.eda_board_doc().unwrap();
        let part = board.placement("R2").unwrap();
        (part.x_mm, part.rotation_deg)
    };
    let (x, turn) = placed(&window);
    window.button("MOVE");
    window.accept("eda_doc_translate", None);
    window.button("ROTATE");
    window.accept("eda_doc_rotate_by", None);
    assert_eq!(placed(&window), (x + 5.0, turn + 90.0));
    window.ctrl_z();
    assert_eq!(placed(&window), (x + 5.0, turn));
    window.ctrl_z();
    assert_eq!(placed(&window), (x, turn));
    window.ctrl_y();
    window.ctrl_shift_z();
    assert_eq!(placed(&window), (x + 5.0, turn + 90.0));

    window.button("KEEPOUT");
    window.accept("eda_doc_keepout", None);
    window.button("HOLE");
    window.accept("eda_doc_mounting_hole", None);
    window.button("ROUTE");
    window.status("Routed 1/1");
    window.button("BOARD DRC");
    window.status("DRC PASS");
    let board = window.app.eda_board_doc().unwrap();
    assert_eq!(board.board.keepouts.len(), 1);
    assert_eq!(board.board.mounting_holes.len(), 1);
    // Checking the board is not an edit, so one undo removes the route.
    window.button("UNDO");
    assert!(window.app.eda_board_doc().unwrap().board.traces.is_empty());
    window.button("REDO");
    let revision = window.app.eda_board_doc().unwrap().revision_sha256();

    let file = dir.file("demo.bspcb2");
    window.button("SAVE AS");
    window.enter_path_ok(AuthoringPathKind::SaveEdaBoard, &file);
    let gerber = dir.file("fab");
    window.button("GERBER");
    window.enter_path_ok(AuthoringPathKind::ExportEdaGerber, &gerber);
    assert!(fs::read_dir(&gerber).unwrap().count() > 3);

    let mut other = Window::on(StudioId::Eda);
    other.button("OPEN BOARD");
    other.enter_path(AuthoringPathKind::OpenEdaBoard, &dir.file("none.bspcb2"));
    assert!(other.app.path_requests.error().is_some());
    other.enter_path_ok(AuthoringPathKind::OpenEdaBoard, &file);
    let opened = other.app.eda_board_doc().unwrap();
    assert_eq!(opened.revision_sha256(), revision);
}

#[test]
fn a_song_is_imported_mixed_bounced_saved_and_opened() {
    let dir = Dir::new();
    let wav = dir.file("Vocal take.wav");
    write_wav(&wav);
    let mut window = Window::on(StudioId::Audio);

    // Saving needs a song, and says so.
    window.file_list(AuthoringPathKind::SaveDawSong);
    window.status("File request failed: No song is open");
    window.key(VK_F9);

    // The button opens the DAW workspace the take goes into.
    window.button("IMPORT WAV");
    window.enter_path(AuthoringPathKind::ImportDawWav, &dir.file("none.wav"));
    assert!(window.app.path_requests.error().is_some());
    window.enter_path_ok(AuthoringPathKind::ImportDawWav, &wav);
    let song = |window: &Window| window.app.daw_workspace().unwrap().track_names();
    assert_eq!(song(&window), ["Vocal take"]);

    window.click(DAW_TRACK_MUTE);
    window.click(DAW_GAIN_UP);
    let ws = window.app.daw_workspace().unwrap();
    assert!(ws.strip_mute("Vocal take").unwrap());
    let gain = ws.strip_gain("Vocal take").unwrap().unwrap();
    assert!((20.0 * gain.log10() - 3.0).abs() < 1e-6, "{gain}");
    window.click(DAW_TRACK_MUTE);
    window.click(DAW_ADD_TAKE);

    // Undo here goes to the DAW song (W17-H), not to the pattern or the terrain behind.
    window.ctrl_z();
    window.status("DAW undo");
    // The undo removes the take just added, and redo brings it back for the rest of the journey.
    assert_eq!(song(&window).len(), 1);
    window.ctrl_shift_z();
    assert_eq!(song(&window).len(), 2);

    // The bounce runs in the background while frames keep coming.
    window.click(DAW_BOUNCE);
    window.status("background");
    let deadline = Instant::now() + Duration::from_secs(60);
    let state = |window: &Window| window.app.daw_workspace().unwrap().bounce_state();
    while state(&window) == BounceState::Running {
        assert!(Instant::now() < deadline, "the bounce never finished");
        window.render();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(state(&window), BounceState::Finished);

    let saved = dir.file("demo.daw");
    window.file_list(AuthoringPathKind::SaveDawSong);
    window.enter_path_ok(AuthoringPathKind::SaveDawSong, &saved);
    assert!(!window.app.daw_workspace().unwrap().dirty());
    let master = dir.file("master.wav");
    window.shift_click(DAW_BOUNCE);
    window.enter_path_ok(AuthoringPathKind::ExportDawWav, &master);
    assert!(fs::read(&master).unwrap().starts_with(b"RIFF"));
    let stems = dir.file("stems");
    window.shift_click(DAW_EXPORT);
    window.enter_path_ok(AuthoringPathKind::ExportDawStems, &stems);
    assert!(stems.join("stem-Vocal_take.wav").is_file());

    window.click(DAW_CLOSE);
    assert!(window.app.daw_workspace().is_none());
    window.button("OPEN");
    window.enter_path_ok(AuthoringPathKind::OpenDawSong, &saved);
    assert_eq!(song(&window).len(), 2);

    // The workspace itself says how to reach its files.
    window.click(DAW_CLOSE);
    window.click(AUDIO_DAW_V2_BTN);
    window.status("F9");
}

#[test]
fn footage_is_bound_and_the_reel_exported() {
    let dir = Dir::new();
    let wav = dir.file("music.wav");
    write_wav(&wav);
    let mut window = Window::on(StudioId::Media);
    let selected = |window: &Window| {
        let media = &window.app.workspace.interactive.media;
        media.clips[media.selected_clip_idx].clone()
    };
    while selected(&window).track != 1 {
        window.click(MEDIA_CLIP_BTN);
    }
    window.button("IMPORT");
    window.enter_path(AuthoringPathKind::ImportFootage, &dir.file("none.wav"));
    assert!(window.app.path_requests.error().is_some());
    assert!(window.app.media_footage().is_empty());
    window.enter_path_ok(AuthoringPathKind::ImportFootage, &wav);
    let footage = window.app.media_footage();
    assert_eq!(footage.len(), 1);
    assert_eq!(footage[0].clip_id, selected(&window).id);
    assert!(footage[0].problem.is_none());

    let edl = dir.file("cut.edl");
    window.button("EDL AS");
    window.enter_path_ok(AuthoringPathKind::ExportMediaEdl, &edl);
    assert!(fs::read_to_string(&edl).unwrap().contains("TITLE"));
    // Shift+click on the panel's own button asks for a path too.
    window.shift_click(MEDIA_EDL_BTN);
    window.enter_path(AuthoringPathKind::ExportMediaEdl, &edl);
    assert!(window.app.path_requests.is_confirming_overwrite());
    window.key(VK_ESCAPE);
    let mp4 = dir.file("reel.mp4");
    window.button("MP4 AS");
    window.enter_path_ok(AuthoringPathKind::ExportMediaMp4, &mp4);
    assert_eq!(&fs::read(&mp4).unwrap()[4..8], b"ftyp");
}

#[test]
fn a_picture_is_imported_and_a_bad_file_is_refused() {
    let dir = Dir::new();
    let bad = dir.file("bad.png");
    fs::write(&bad, b"not a picture").unwrap();
    let good = dir.file("good.png");
    let pixels: Vec<u8> = [10, 200, 90, 255].repeat(32 * 16);
    fs::write(
        &good,
        mediaio::export_rgba_png_bytes(32, 16, &pixels).unwrap(),
    )
    .unwrap();

    let mut window = Window::on(StudioId::ImageTexture);
    window.button("IMPORT");
    window.enter_path(AuthoringPathKind::ImportPicture, &bad);
    let error = window.app.path_requests.error().unwrap().to_owned();
    assert_eq!(window.app.mode_status, error);
    assert!(window.app.workspace.interactive.image_doc.is_none());
    window.render();

    window.enter_path_ok(AuthoringPathKind::ImportPicture, &good);
    window.status("Imported");
    let doc = window.app.workspace.interactive.image_doc.as_ref().unwrap();
    assert!(
        (0..doc.layer_count()).any(|i| doc.layer(i).unwrap().name.contains("good")),
        "the picture is a layer"
    );
}
