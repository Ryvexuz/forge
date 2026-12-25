//! From what a window reports to what a control does, without a window.
//!
//! The events here are the ones `window-input` logs on Linux and Windows, so
//! these tests hold for both.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use studio_ui::accesskit::Role;
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::text::TextField;
use studio_ui::egui::{ColorImage, CursorIcon, Event, OutputCommand};
use studio_ui::harness::Harness;
use studio_ui::input::{
    Clipboard, InputTranslator, PenPoint, caret_area, cursor_for, decode_png, key_from_vk,
    pen_points,
};
use studio_ui::{Color32, Key, Pos2, Sense, pos2, vec2};
use window_input::events::{EventKind, KeyModifiers, MouseButton};
use window_input::ui_window::Cursor;

#[derive(Default)]
struct FakeClipboard {
    text: Option<String>,
    image: Option<ColorImage>,
    selected: Option<String>,
    hovered: Vec<String>,
}

impl Clipboard for FakeClipboard {
    fn text(&mut self) -> Option<String> {
        self.text.clone()
    }
    fn image(&mut self) -> Option<ColorImage> {
        self.image.clone()
    }
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.text = Some(text.to_owned());
        Ok(())
    }
    fn set_image(&mut self, image: &ColorImage) -> Result<(), String> {
        self.image = Some(image.clone());
        Ok(())
    }
    fn selected_text(&mut self) -> Option<String> {
        self.selected.clone()
    }
    fn hovered_files(&mut self) -> Vec<String> {
        self.hovered.clone()
    }
}

/// A pretend window that sends events through the translator.
struct Session<S> {
    h: Harness<S>,
    input: InputTranslator,
    clipboard: FakeClipboard,
    held: KeyModifiers,
    time: f64,
}

const SHIFT: u32 = 0x10;
const CTRL: u32 = 0x11;
const ALT: u32 = 0x12;

impl<S> Session<S> {
    fn new(h: Harness<S>, pixels: (u32, u32), scale: f32) -> Self {
        let mut session = Self {
            h,
            input: InputTranslator::new(pixels, scale),
            clipboard: FakeClipboard::default(),
            held: KeyModifiers::default(),
            time: 10.0,
        };
        session.frame();
        session.frame();
        session
    }

    fn send(&mut self, kind: EventKind) {
        self.input.event(&kind, &mut self.clipboard);
    }

    fn frame(&mut self) {
        self.time += 1.0 / 60.0;
        let raw = self.input.take(&self.h.ctx, self.time);
        self.h.frame_with(raw);
        for request in std::mem::take(&mut self.h.requests) {
            match request {
                OutputCommand::CopyText(text) => self.clipboard.set_text(&text).unwrap(),
                OutputCommand::CopyImage(image) => self.clipboard.set_image(&image).unwrap(),
                _ => {}
            }
        }
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.frame();
        }
    }

    fn pixel(&self, pos: Pos2) -> (i32, i32) {
        let p = pos * self.input.pixels_per_point();
        (p.x.round() as i32, p.y.round() as i32)
    }

    fn mouse(&mut self, pos: Pos2) {
        let (x, y) = self.pixel(pos);
        self.send(EventKind::MouseMove { x, y });
        self.frame();
    }

    fn button(&mut self, pos: Pos2, down: bool) {
        let (x, y) = self.pixel(pos);
        self.send(EventKind::MouseButton {
            button: MouseButton::Left,
            down,
            x,
            y,
        });
        self.frame();
    }

    fn click(&mut self, role: Role, name: &str) {
        let pos = self.h.find(role, name).rect.center();
        self.mouse(pos);
        self.button(pos, true);
        self.button(pos, false);
        self.frame();
    }

    /// Presses or releases a key the way a window reports it.
    fn key(&mut self, code: u32, down: bool) {
        self.send(EventKind::Key { code, down });
        let held = match code {
            SHIFT => &mut self.held.shift,
            CTRL => &mut self.held.ctrl,
            ALT => &mut self.held.alt,
            _ => return,
        };
        *held = down;
        self.send(EventKind::Modifiers(self.held));
    }

    /// Presses keys in order, such as Ctrl and C, and lets go again.
    fn chord(&mut self, codes: &[u32]) {
        for &code in codes {
            self.key(code, true);
        }
        self.frame();
        for &code in codes.iter().rev() {
            self.key(code, false);
        }
        self.frame();
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let code = c.to_ascii_uppercase() as u32;
            self.send(EventKind::Key { code, down: true });
            self.send(EventKind::Text(c.to_string()));
            self.send(EventKind::Key { code, down: false });
            self.frame();
        }
    }
}

fn text_session(text: &str, scale: f32) -> Session<String> {
    let h = Harness::new([400.0, 200.0], text.to_owned(), |ui, text: &mut String| {
        let _ = TextField::new("Title").width(200.0).show(ui, text);
        let _ = TextField::new("Other")
            .width(200.0)
            .show(ui, &mut String::new());
    });
    let pixels = ((400.0 * scale) as u32, (200.0 * scale) as u32);
    let mut session = Session::new(h, pixels, scale);
    session.click(Role::TextInput, "Title");
    assert!(session.h.find(Role::TextInput, "Title").focused);
    session
}

const KEY_A: u32 = 0x41;
const KEY_C: u32 = 0x43;
const KEY_V: u32 = 0x56;
const KEY_X: u32 = 0x58;
const KEY_Z: u32 = 0x5A;
const BACKSPACE: u32 = 0x08;
const TAB: u32 = 0x09;
const ENTER: u32 = 0x0D;
const ESCAPE: u32 = 0x1B;
const HOME: u32 = 0x24;
const INSERT: u32 = 0x2D;
const DELETE: u32 = 0x2E;

#[test]
fn typing_and_shortcuts_reach_a_text_field() {
    let mut s = text_session("", 1.0);
    s.type_text("Lamp 12");
    assert_eq!(s.h.state, "Lamp 12");
    s.chord(&[BACKSPACE]);
    assert_eq!(s.h.state, "Lamp 1");
    s.chord(&[CTRL, KEY_A]);
    s.chord(&[CTRL, KEY_C]);
    assert_eq!(s.clipboard.text.as_deref(), Some("Lamp 1"));
    s.chord(&[CTRL, KEY_X]);
    assert_eq!(s.h.state, "");
    s.chord(&[CTRL, KEY_V]);
    s.chord(&[CTRL, KEY_V]);
    assert_eq!(s.h.state, "Lamp 1Lamp 1");
    s.chord(&[CTRL, KEY_Z]);
    assert_ne!(s.h.state, "Lamp 1Lamp 1", "Ctrl+Z undoes in the field");
}

#[test]
fn the_older_clipboard_keys_work_too() {
    let mut s = text_session("abc", 1.0);
    s.chord(&[CTRL, KEY_A]);
    s.chord(&[CTRL, INSERT]);
    assert_eq!(s.clipboard.text.as_deref(), Some("abc"));
    assert_eq!(s.h.state, "abc");
    s.chord(&[SHIFT, DELETE]);
    assert_eq!(s.h.state, "");
    s.type_text("xy");
    s.chord(&[HOME]);
    s.chord(&[SHIFT, INSERT]);
    assert_eq!(s.h.state, "abcxy");
}

#[test]
fn a_held_key_repeats() {
    let mut s = text_session("abcdef", 1.0);
    s.chord(&[0x23]); // End
    for _ in 0..3 {
        s.send(EventKind::Key {
            code: BACKSPACE,
            down: true,
        });
        s.frame();
    }
    assert_eq!(s.h.state, "abc");
}

#[test]
fn composed_text_shows_while_composing_and_stays_after() {
    let mut s = text_session("", 1.5);
    let ime = s.h.platform.ime.expect("a focused field wants text entry");
    let field = s.h.find(Role::TextInput, "Title").rect;
    assert!(field.expand(1.0).contains_rect(ime.cursor_rect));
    let area = caret_area(ime.cursor_rect, 1.5);
    assert!((area.x as f32 - ime.cursor_rect.left() * 1.5).abs() <= 0.5);
    let empty_caret = area.x;

    let compose = |text: &str| EventKind::Composition {
        text: text.to_owned(),
        selection: None,
    };
    // Enter and Backspace belong to the input method until it is done.
    for text in ["n", "に", "にほん", "日本"] {
        s.send(compose(text));
        s.frame();
        assert_eq!(s.h.state, text);
    }
    let ime = s.h.platform.ime.expect("still composing");
    assert!(
        caret_area(ime.cursor_rect, 1.5).x > empty_caret,
        "the candidate window follows the caret"
    );
    s.send(EventKind::Key {
        code: ENTER,
        down: true,
    });
    s.frame();
    assert!(
        s.h.find(Role::TextInput, "Title").focused,
        "Enter chose a candidate and did not leave the field"
    );
    s.send(EventKind::Text("日本".to_owned()));
    s.send(compose(""));
    s.frame();
    assert_eq!(s.h.state, "日本");
    s.type_text("x");
    assert_eq!(s.h.state, "日本x");

    // Given up: nothing stays.
    s.send(compose("한"));
    s.frame();
    s.send(compose(""));
    s.frame();
    assert_eq!(s.h.state, "日本x");
}

#[test]
fn the_keyboard_moves_between_fields() {
    let mut s = text_session("", 1.0);
    s.chord(&[TAB]);
    s.frame();
    assert!(s.h.find(Role::TextInput, "Other").focused);
    s.chord(&[SHIFT, TAB]);
    s.frame();
    assert!(s.h.find(Role::TextInput, "Title").focused);
    s.type_text("abc");
    s.chord(&[ESCAPE]);
    assert_eq!(s.h.state, "", "Escape brings the old text back");
}

#[test]
fn losing_the_window_focus_releases_held_keys() {
    let h = Harness::new([200.0, 100.0], Vec::new(), |ui, seen: &mut Vec<bool>| {
        seen.push(ui.input(|input| input.modifiers.ctrl));
    });
    let mut s = Session::new(h, (200, 100), 1.0);
    s.key(CTRL, true);
    s.frame();
    assert_eq!(s.h.state.last(), Some(&true));
    s.send(EventKind::Focus { gained: false });
    s.frame();
    assert_eq!(s.h.state.last(), Some(&false));
}

#[test]
fn positions_stay_right_when_the_window_moves_to_another_screen() {
    let mut s = text_session("abc", 1.0);
    let small = [s.h.image().width, s.h.image().height];
    s.send(EventKind::Scale { factor: 2.0 });
    s.send(EventKind::Resize {
        width: 800,
        height: 400,
    });
    s.frames(2);
    let large = [s.h.image().width, s.h.image().height];
    assert_eq!(large, [small[0] * 2, small[1] * 2]);
    assert_eq!(s.input.pixels_per_point(), 2.0);
    // The same place in points is now twice as far in pixels.
    s.click(Role::TextInput, "Other");
    assert!(s.h.find(Role::TextInput, "Other").focused);
}

#[test]
fn a_drag_goes_on_outside_the_window() {
    let h = Harness::new([300.0, 100.0], vec![0.0], |ui, value: &mut Vec<f64>| {
        let _ = NumberField::new("Width", NumberSpec::default().speed(0.1))
            .width(100.0)
            .show(ui, value);
    });
    let mut s = Session::new(h, (300, 100), 1.0);
    let from = s.h.find(Role::SpinButton, "Width").rect.center();
    s.mouse(from);
    s.button(from, true);
    s.mouse(from + vec2(20.0, 0.0));
    s.send(EventKind::PointerLeft);
    s.frame();
    s.mouse(from + vec2(500.0, 0.0));
    assert!((s.h.state[0] - 50.0).abs() < 1e-6, "{:?}", s.h.state);
    s.button(from + vec2(500.0, 0.0), false);
    s.mouse(from + vec2(600.0, 0.0));
    assert!((s.h.state[0] - 50.0).abs() < 1e-6, "{:?}", s.h.state);
}

#[test]
fn the_wheel_and_the_trackpad_scroll_the_same_way() {
    let h = Harness::new([200.0, 200.0], vec2(0.0, 0.0), |ui, offset| {
        let output = studio_ui::ScrollArea::both().show(ui, |ui| {
            ui.allocate_space(vec2(5000.0, 5000.0));
        });
        *offset = output.state.clamped_offset();
    });
    let mut s = Session::new(h, (200, 200), 1.0);
    s.mouse(pos2(50.0, 50.0));
    // One notch towards the person.
    s.send(EventKind::Wheel { x: 0.0, y: -1.0 });
    s.frames(30);
    let notch = s.h.state;
    assert!(notch.y > 10.0 && notch.x == 0.0, "{notch:?}");
    // The same way in many small steps, as a trackpad sends it.
    for _ in 0..20 {
        s.send(EventKind::Wheel { x: 0.0, y: -0.05 });
        s.frame();
    }
    s.frames(30);
    assert!((s.h.state.y - 2.0 * notch.y).abs() < 1.0, "{:?}", s.h.state);
    // To the right.
    s.send(EventKind::Wheel { x: 1.0, y: 0.0 });
    s.frames(30);
    assert!(s.h.state.x > 10.0, "{:?}", s.h.state);
}

#[test]
fn files_are_shown_while_hovering_and_arrive_on_the_drop() {
    #[derive(Default)]
    struct Seen {
        hovering: bool,
        dropped: Vec<(std::path::PathBuf, Vec<u8>)>,
        at: Option<Pos2>,
    }
    let h = Harness::new([200.0, 200.0], Seen::default(), |ui, seen: &mut Seen| {
        ui.input(|input| {
            seen.hovering = !input.raw.hovered_files.is_empty();
            for file in &input.raw.dropped_files {
                let bytes = file.bytes().unwrap();
                seen.dropped.push((file.path().to_owned(), bytes));
                seen.at = input.pointer.latest_pos();
            }
        });
    });
    let mut s = Session::new(h, (400, 400), 2.0);
    let path = std::env::temp_dir().join(format!("studio-ui drop {}.txt", std::process::id()));
    std::fs::write(&path, b"dropped").unwrap();
    s.send(EventKind::FileHover { x: 40, y: 60 });
    s.frame();
    assert!(s.h.state.hovering);
    s.send(EventKind::FileDrop {
        path: path.to_str().unwrap().to_owned(),
        x: 40,
        y: 60,
    });
    s.send(EventKind::FileLeave);
    s.frame();
    std::fs::remove_file(&path).unwrap();
    assert!(!s.h.state.hovering);
    assert_eq!(s.h.state.dropped, [(path, b"dropped".to_vec())]);
    assert_eq!(s.h.state.at, Some(pos2(20.0, 30.0)));
    s.frame();
    assert_eq!(s.h.state.dropped.len(), 1, "a file arrives once");
}

#[test]
fn every_pen_point_arrives_with_its_pressure() {
    let h = Harness::new(
        [200.0, 200.0],
        Vec::new(),
        |ui, stroke: &mut Vec<PenPoint>| {
            stroke.extend(pen_points(ui.ctx()).iter());
        },
    );
    let mut s = Session::new(h, (400, 400), 2.0);
    for step in 1..=5 {
        s.send(EventKind::Pen {
            x: step * 10,
            y: 20,
            pressure: step as f32 / 5.0,
            tilt_x: 30,
            tilt_y: -10,
            rotation: 90,
        });
    }
    s.frames(3);
    let stroke = &s.h.state;
    assert_eq!(stroke.len(), 5, "five points in one frame, none lost");
    assert_eq!(stroke[0].pos, pos2(5.0, 10.0));
    assert_eq!(stroke[4].pressure, 1.0);
    assert_eq!(stroke[4].tilt, vec2(30.0, -10.0));
    assert_eq!(stroke[4].rotation, 90.0);
}

#[test]
fn a_picture_can_be_pasted() {
    let image = ColorImage::filled([3, 2], Color32::from_rgb(200, 10, 30));
    type Pasted = Rc<RefCell<Vec<Arc<ColorImage>>>>;
    let h = Harness::new([200.0, 200.0], Pasted::default(), |ui, pasted| {
        let area = ui.allocate_response(vec2(50.0, 50.0), Sense::click());
        area.widget_info(|| studio_ui::egui::WidgetInfo::labeled(Role::Canvas, true, "Picture"));
        ui.input(|input| {
            for event in &input.events {
                if let Event::PasteImage(image) = event {
                    pasted.borrow_mut().push(image.clone());
                }
            }
        });
    });
    let mut s = Session::new(h, (200, 200), 1.0);
    s.clipboard.image = Some(image.clone());
    s.chord(&[CTRL, KEY_V]);
    assert_eq!(s.h.state.borrow().as_slice(), [Arc::new(image)]);
}

#[test]
fn pictures_from_other_programs_are_read_in_every_colour_type() {
    let encode = |color, depth, data: &[u8], palette: Option<&[u8]>| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if let Some(palette) = palette {
            encoder.set_palette(palette.to_vec());
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(data)
            .unwrap();
        decode_png(&bytes).unwrap()
    };
    use png::{BitDepth, ColorType};
    let red_blue = [Color32::from_rgb(255, 0, 0), Color32::from_rgb(0, 0, 255)];
    let rgb = encode(
        ColorType::Rgb,
        BitDepth::Eight,
        &[255, 0, 0, 0, 0, 255],
        None,
    );
    assert_eq!(rgb.pixels(), red_blue);
    let palette = [255, 0, 0, 0, 0, 255];
    let indexed = encode(
        ColorType::Indexed,
        BitDepth::One,
        &[0b0100_0000],
        Some(&palette),
    );
    assert_eq!(indexed.pixels(), red_blue);
    let gray = encode(
        ColorType::Grayscale,
        BitDepth::Sixteen,
        &[0, 0, 255, 255],
        None,
    );
    assert_eq!(gray.pixels(), [Color32::BLACK, Color32::WHITE]);
    let alpha = encode(
        ColorType::GrayscaleAlpha,
        BitDepth::Eight,
        &[9, 0, 80, 255],
        None,
    );
    assert_eq!(
        alpha.pixels(),
        [Color32::TRANSPARENT, Color32::from_gray(80)]
    );
    assert!(decode_png(b"not a picture").is_none());
}

#[test]
fn closing_is_a_question_to_the_application() {
    let h = Harness::new([200.0, 200.0], (), |_, ()| {});
    let mut s = Session::new(h, (200, 200), 1.0);
    assert!(!s.input.take_close_request());
    s.send(EventKind::Close);
    assert!(s.input.has_news());
    assert!(s.input.take_close_request());
    assert!(!s.input.take_close_request());
}

#[test]
fn every_key_of_a_keyboard_is_known() {
    // Letters, digits, keypad, function keys, movement, editing and the
    // punctuation of a 105-key board, by virtual-key code.
    let codes = (0x30..=0x39)
        .chain(0x41..=0x5A)
        .chain(0x60..=0x69)
        .chain(0x70..=0x87)
        .chain(0x21..=0x28)
        .chain([0x08, 0x09, 0x0D, 0x13, 0x1B, 0x20, 0x2C, 0x2D, 0x2E, 0x5D])
        .chain([0x6B, 0x6D, 0x6E, 0x6F, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF])
        .chain([0xC0, 0xDB, 0xDC, 0xDD, 0xDE, 0xE2]);
    for code in codes {
        assert!(key_from_vk(code).is_some(), "{code:#x}");
    }
    assert_eq!(key_from_vk(0x6A), None, "egui has no name for keypad *");
    assert_eq!(key_from_vk(0x41), Some(Key::A));
    assert_eq!(key_from_vk(0x10), None, "Shift is a modifier");
}

#[test]
fn pointer_shapes_follow_the_control() {
    let mut s = text_session("abc", 1.0);
    let field = s.h.find(Role::TextInput, "Title").rect.center();
    s.mouse(field);
    assert_eq!(cursor_for(s.h.platform.cursor_icon), Cursor::Text);
    s.mouse(pos2(390.0, 190.0));
    assert_eq!(cursor_for(s.h.platform.cursor_icon), Cursor::Arrow);
    for (icon, cursor) in [
        (CursorIcon::ResizeHorizontal, Cursor::ResizeHorizontal),
        (CursorIcon::ResizeNwSe, Cursor::ResizeNwSe),
        (CursorIcon::NotAllowed, Cursor::NotAllowed),
        (CursorIcon::None, Cursor::Hidden),
    ] {
        assert_eq!(cursor_for(icon), cursor);
    }
}

#[test]
fn a_middle_click_pastes_what_is_selected_where_it_points() {
    let mut s = text_session("ab", 1.0);
    s.clipboard.selected = Some("1\n2".into());
    let field = s.h.find(Role::TextInput, "Title").rect;
    let (x, y) = s.pixel(field.left_center() + vec2(7.0, 0.0));
    s.send(EventKind::MouseMove { x, y });
    s.frame();
    for down in [true, false] {
        let button = MouseButton::Middle;
        s.send(EventKind::MouseButton { button, down, x, y });
        s.frame();
    }
    s.frame();
    assert_eq!(s.h.state, "1 2ab", "in front, on one line, and once");
    assert!(s.h.find(Role::TextInput, "Title").focused);
    s.send(EventKind::Text("3".into()));
    s.frame();
    assert_eq!(s.h.state, "1 23ab", "typing goes on behind it");
    // It is one change, which Escape takes back.
    s.key(ESCAPE, true);
    s.key(ESCAPE, false);
    s.frame();
    assert_eq!(s.h.state, "ab");
}

#[test]
fn a_middle_click_puts_a_selected_number_into_a_number_field() {
    let h = Harness::new([400.0, 200.0], (2.0, 0), |ui, (value, steps)| {
        let mut values = [*value];
        let spec = NumberSpec {
            max: 100.0,
            ..NumberSpec::default()
        };
        let out = NumberField::new("Mass", spec).show(ui, &mut values);
        assert_eq!(out.edit.began, out.edit.committed, "one step");
        *steps += usize::from(out.edit.committed);
        *value = values[0];
    });
    let mut s = Session::new(h, (400, 200), 1.0);
    let field = s.h.find(Role::SpinButton, "Mass").rect;
    let (x, y) = s.pixel(field.center());
    let click = |s: &mut Session<(f64, usize)>, text: &str| {
        s.clipboard.selected = Some(text.into());
        s.send(EventKind::MouseMove { x, y });
        s.frame();
        for down in [true, false] {
            let button = MouseButton::Middle;
            s.send(EventKind::MouseButton { button, down, x, y });
            s.frame();
        }
        s.frame();
    };
    click(&mut s, "12.5");
    assert_eq!(s.h.state, (12.5, 1));
    // Not above its limit, and nothing that is no number.
    click(&mut s, "4000");
    assert_eq!(s.h.state, (100.0, 2));
    click(&mut s, "a door");
    assert_eq!(s.h.state, (100.0, 2));
}

#[test]
fn files_show_where_they_would_go_and_only_what_fits_arrives() {
    use studio_ui::controls::drag::{FilesOver, files_over};
    #[derive(Default)]
    struct Seen {
        over: Option<FilesOver>,
        dropped: Vec<std::path::PathBuf>,
    }
    let h = Harness::new([300.0, 200.0], Seen::default(), |ui, seen| {
        let (_, view) = ui.allocate_exact_size(vec2(100.0, 100.0), Sense::hover());
        seen.over = files_over(ui, &view, |path| path.extension() == Some("png".as_ref()));
        if let Some(over) = &seen.over {
            seen.dropped.extend(over.dropped.iter().cloned());
        }
    });
    let mut s = Session::new(h, (300, 200), 1.0);
    // Linux: something is there, but nobody knows what.
    s.send(EventKind::FileHover { x: 40, y: 40 });
    s.frames(2);
    let over = s.h.state.over.clone().expect("over the view");
    assert_eq!((over.pos, over.names.len()), (pos2(40.0, 40.0), 0));
    s.send(EventKind::FileHover { x: 250, y: 150 });
    s.frames(2);
    assert_eq!(s.h.state.over, None, "beside it");
    s.send(EventKind::FileLeave);
    s.frame();

    // Windows names them.
    s.clipboard.hovered = vec!["/a/one.png".into(), "/a/two.txt".into()];
    s.send(EventKind::FileHover { x: 40, y: 40 });
    s.frames(2);
    let over = s.h.state.over.clone().expect("one of them fits");
    assert_eq!(over.names, ["/a/one.png".as_ref() as &std::path::Path]);
    for path in s.clipboard.hovered.clone() {
        s.send(EventKind::FileDrop { path, x: 40, y: 40 });
    }
    s.send(EventKind::FileLeave);
    s.frames(3);
    assert_eq!(
        s.h.state.dropped,
        ["/a/one.png".as_ref() as &std::path::Path]
    );
    assert_eq!(s.h.state.over, None);

    s.clipboard.hovered = vec!["/a/two.txt".into()];
    s.send(EventKind::FileHover { x: 40, y: 40 });
    s.frames(2);
    assert_eq!(s.h.state.over, None, "nothing here for the view");
}
