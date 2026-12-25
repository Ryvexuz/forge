//! Window events in, interface events out.
//!
//! [`InputTranslator`] turns what a [`UiWindow`](window_input::ui_window::UiWindow)
//! reports into the input egui reads. Because it starts from the logged event
//! type, a recorded session can be played back into the same controls.
//! [`apply_output`] goes the other way: pointer shape, input method position
//! and clipboard.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    ColorImage, Context, CursorIcon, DroppedFile, Event, HoveredFile, Id, ImeEvent, Key, Modifiers,
    MouseWheelSource, MouseWheelUnit, OutputCommand, PlatformOutput, PointerButton, Pos2, RawInput,
    Rect, TouchPhase, Vec2, ViewportId, pos2, vec2,
};
use window_input::events::{EventKind, KeyModifiers, MouseButton};
use window_input::ui_window::{CaretArea, ClipboardImage, Cursor, UiWindow};

/// The system clipboard, or a stand-in for tests.
pub trait Clipboard {
    fn text(&mut self) -> Option<String>;
    fn image(&mut self) -> Option<ColorImage>;
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    fn set_image(&mut self, image: &ColorImage) -> Result<(), String>;

    /// The text that is selected somewhere, which a middle click pastes on
    /// Linux. Other systems have no such thing.
    fn selected_text(&mut self) -> Option<String> {
        None
    }

    /// The files being dragged over the window, if the system names them.
    fn hovered_files(&mut self) -> Vec<String> {
        Vec::new()
    }
}

impl Clipboard for UiWindow {
    fn text(&mut self) -> Option<String> {
        self.clipboard_text()
    }

    fn image(&mut self) -> Option<ColorImage> {
        match self.clipboard_image()? {
            ClipboardImage::Png(bytes) => decode_png(&bytes),
            ClipboardImage::Rgba {
                width,
                height,
                pixels,
            } => (pixels.len() == width * height * 4)
                .then(|| ColorImage::from_rgba_unmultiplied([width, height], &pixels)),
        }
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.set_clipboard_text(text)
    }

    fn set_image(&mut self, image: &ColorImage) -> Result<(), String> {
        let [width, height] = image.resolution();
        let rgba = straight_alpha(image);
        let png = encode_png(width, height, &rgba)?;
        self.set_clipboard_image(png, width, height, &rgba)
    }

    fn selected_text(&mut self) -> Option<String> {
        UiWindow::selected_text(self)
    }

    fn hovered_files(&mut self) -> Vec<String> {
        UiWindow::hovered_files(self)
    }
}

/// Pictures from other programs can claim any size, so there is a limit.
const LARGEST_IMAGE: usize = 512 << 20;

/// Reads a PNG file of any colour type into 8-bit pixels.
pub fn decode_png(bytes: &[u8]) -> Option<ColorImage> {
    let limits = png::Limits {
        bytes: LARGEST_IMAGE,
    };
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let needed = reader.output_buffer_size();
    if needed > LARGEST_IMAGE {
        return None;
    }
    let mut pixels = vec![0; needed];
    let info = reader.next_frame(&mut pixels).ok()?;
    let size = [info.width as usize, info.height as usize];
    let pixels = &pixels[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        png::ColorType::Grayscale => pixels.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::GrayscaleAlpha => pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&[v, a]| [v, v, v, a])
            .collect(),
        png::ColorType::Indexed => return None, // normalised to colour above
    };
    (rgba.len() == size[0] * size[1] * 4).then(|| ColorImage::from_rgba_unmultiplied(size, &rgba))
}

fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn straight_alpha(image: &ColorImage) -> Vec<u8> {
    image
        .pixels()
        .iter()
        .flat_map(|color| color.to_srgba_unmultiplied())
        .collect()
}

/// One point of a pen stroke, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PenPoint {
    pub pos: Pos2,
    /// 0 when the pen was lifted, up to 1.
    pub pressure: f32,
    /// Lean to the right and towards the person, in degrees.
    pub tilt: Vec2,
    /// Turn around its own axis, in degrees.
    pub rotation: f32,
}

/// All pen points since the last frame, oldest first. A pen also moves the
/// pointer, so only tools that care about pressure need this. There can be many
/// points in one frame; use them all for a smooth stroke.
pub fn pen_points(ctx: &Context) -> Arc<Vec<PenPoint>> {
    let id = pen_id(ctx.viewport_id());
    ctx.data(|data| data.get_temp(id)).unwrap_or_default()
}

fn pen_id(window: ViewportId) -> Id {
    Id::unique(("studio pen points", window))
}

/// The text a middle click pastes in this frame. On Linux that is what was
/// selected last, in any program. [`TextField`] takes it by itself.
///
/// [`TextField`]: crate::controls::text::TextField
pub fn middle_click_paste(ctx: &Context) -> Option<Arc<str>> {
    let id = paste_id(ctx.viewport_id());
    ctx.data(|data| data.get_temp::<Option<Arc<str>>>(id))
        .flatten()
}

fn paste_id(window: ViewportId) -> Id {
    Id::unique(("studio middle click paste", window))
}

/// Offers selected text to a middle click, here and in other programs.
pub fn offer_selection(ctx: &Context, text: String) {
    ctx.data_mut(|data| data.insert_temp(offer_id(), Some(text)));
}

pub(crate) fn take_offer(ctx: &Context) -> Option<String> {
    ctx.data_mut(|data| data.remove_temp::<Option<String>>(offer_id()))
        .flatten()
}

fn offer_id() -> Id {
    Id::unique("studio selected text")
}

/// What the window reported since the last frame, as it came, oldest first. A
/// game in a panel reads this: it has every key by its code, and gamepads,
/// which the interface itself has no use for. Places are in pixels.
pub fn window_events(ctx: &Context) -> Arc<Vec<EventKind>> {
    let id = window_events_id(ctx.viewport_id());
    ctx.data(|data| data.get_temp(id)).unwrap_or_default()
}

pub(crate) fn put_window_events(ctx: &Context, window: ViewportId, events: Vec<EventKind>) {
    ctx.data_mut(|data| data.insert_temp(window_events_id(window), Arc::new(events)));
}

fn window_events_id(window: ViewportId) -> Id {
    Id::unique(("studio window events", window))
}

/// A file that was dragged in from a file manager.
#[derive(Debug)]
pub(crate) struct FileOnDisk(pub PathBuf);

impl DroppedFile for FileOnDisk {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| format!("{}: {e}", self.0.display()))
    }
}

/// Collects one window's events until the next frame.
pub struct InputTranslator {
    /// The window's size in pixels.
    size: (u32, u32),
    /// The scale the screen asks for.
    scale: f32,
    /// The person's own zoom on top of it, from the last frame.
    zoom: f32,
    modifiers: Modifiers,
    keys_down: Vec<u32>,
    buttons_down: u32,
    pointer_outside: bool,
    /// The pointer is over this window now, at `pointer`.
    has_pointer: bool,
    pointer: (i32, i32),
    composing: bool,
    focused: bool,
    dragging_files: bool,
    /// Their names, if the system tells.
    hovered: Vec<PathBuf>,
    dropped: Vec<PathBuf>,
    /// What a middle click pastes.
    middle: Option<Arc<str>>,
    pen: Vec<PenPoint>,
    events: Vec<Event>,
    /// The same events before they were translated.
    window_events: Vec<EventKind>,
    close_requested: bool,
    /// Something came in since the last frame, even if egui needs no event.
    news: bool,
    viewport: ViewportId,
    /// Whether the last frame had a tree for the screen reader.
    pub(crate) reader_was_active: bool,
}

impl InputTranslator {
    pub fn new(size: (u32, u32), scale: f32) -> Self {
        Self {
            size,
            scale,
            zoom: 1.0,
            modifiers: Modifiers::NONE,
            keys_down: Vec::new(),
            buttons_down: 0,
            pointer_outside: false,
            has_pointer: false,
            pointer: (0, 0),
            composing: false,
            focused: true,
            dragging_files: false,
            hovered: Vec::new(),
            dropped: Vec::new(),
            middle: None,
            pen: Vec::new(),
            events: Vec::new(),
            window_events: Vec::new(),
            close_requested: false,
            news: false,
            viewport: ViewportId::ROOT,
            reader_was_active: false,
        }
    }

    /// For another window than the main one.
    pub fn for_viewport(mut self, id: ViewportId) -> Self {
        self.viewport = id;
        self
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The scale the screen asks for.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// That scale together with the person's own zoom.
    pub fn pixels_per_point(&self) -> f32 {
        self.scale * self.zoom
    }

    /// Whether there is anything the next frame should see.
    pub fn has_news(&self) -> bool {
        self.news
    }

    /// Whether the pointer left the window.
    pub fn pointer_outside(&self) -> bool {
        self.pointer_outside
    }

    /// Whether the pointer is over this window, as far as is known, and where
    /// it was last, in pixels.
    pub(crate) fn pointer(&self) -> (bool, (i32, i32)) {
        (self.has_pointer, self.pointer)
    }

    /// Whether a mouse button that went down here is still held.
    pub(crate) fn is_dragging(&self) -> bool {
        self.buttons_down != 0
    }

    /// Whether a place in pixels is outside the window.
    pub(crate) fn is_outside(&self, x: i32, y: i32) -> bool {
        x < 0 || y < 0 || x >= self.size.0 as i32 || y >= self.size.1 as i32
    }

    /// True once after the person asked to close the window.
    pub fn take_close_request(&mut self) -> bool {
        std::mem::take(&mut self.close_requested)
    }

    /// Asks for the window to be closed, as the title bar does.
    pub fn request_close(&mut self) {
        self.close_requested = true;
        self.news = true;
    }

    fn point(&self, x: i32, y: i32) -> Pos2 {
        pos2(x as f32, y as f32) / self.pixels_per_point()
    }

    /// Adds one event. The clipboard is read only when something is pasted.
    pub fn event(&mut self, kind: &EventKind, clipboard: &mut dyn Clipboard) {
        self.news = true;
        self.window_events.push(kind.clone());
        match kind {
            &EventKind::Modifiers(held) => self.set_modifiers(held),
            &EventKind::Key { code, down } => self.key(code, down, clipboard),
            EventKind::Text(text) => self.text(text),
            EventKind::Composition { text, selection } => {
                self.composing = !text.is_empty();
                self.events.push(Event::Ime(ImeEvent::Preedit {
                    text: text.clone(),
                    active_range_chars: selection
                        .map(|(start, length)| start as usize..(start + length) as usize),
                }));
            }
            &EventKind::MouseMove { x, y } => self.pointer_moved(x, y),
            &EventKind::MouseButton { button, down, x, y } => {
                let button = match button {
                    MouseButton::Left => PointerButton::Primary,
                    MouseButton::Right => PointerButton::Secondary,
                    MouseButton::Middle => PointerButton::Middle,
                };
                if down && button == PointerButton::Middle {
                    self.middle = clipboard.selected_text().map(Arc::from);
                }
                self.button(button, down, x, y);
            }
            &EventKind::ExtraButton { button, down, x, y } => match button {
                4 => self.button(PointerButton::Extra1, down, x, y),
                5 => self.button(PointerButton::Extra2, down, x, y),
                _ => {}
            },
            EventKind::PointerLeft => {
                // During a drag the window still gets the pointer from outside.
                self.pointer_outside = true;
                self.has_pointer = false;
                if self.buttons_down == 0 {
                    self.events.push(Event::PointerGone);
                }
            }
            &EventKind::MouseMotion { dx, dy } => {
                self.events.push(Event::MouseMoved(egui::vec2(dx, dy)));
            }
            &EventKind::Wheel { x, y } => self.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                // Turning right shows what is to the right: the content moves left.
                delta: vec2(-x, y),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Unknown,
                modifiers: self.modifiers,
            }),
            &EventKind::Pinch { scale } => self.events.push(Event::Zoom(scale)),
            &EventKind::Pen {
                x,
                y,
                pressure,
                tilt_x,
                tilt_y,
                rotation,
            } => self.pen.push(PenPoint {
                pos: self.point(x, y),
                pressure,
                tilt: vec2(f32::from(tilt_x), f32::from(tilt_y)),
                rotation: f32::from(rotation),
            }),
            &EventKind::Focus { gained } => {
                self.focused = gained;
                if !gained {
                    // Their release goes to another window.
                    self.keys_down.clear();
                    self.set_modifiers(KeyModifiers::default());
                }
                self.events.push(Event::WindowFocused(gained));
            }
            &EventKind::Resize { width, height } => self.size = (width, height),
            &EventKind::Scale { factor } => self.scale = factor,
            EventKind::Close => self.close_requested = true,
            &EventKind::FileHover { x, y } => {
                if !std::mem::replace(&mut self.dragging_files, true) {
                    let names = clipboard.hovered_files();
                    self.hovered = names.into_iter().map(PathBuf::from).collect();
                }
                self.pointer_moved(x, y);
            }
            EventKind::FileDrop { path, x, y } => {
                self.pointer_moved(*x, *y);
                self.dropped.push(PathBuf::from(path));
            }
            EventKind::FileLeave => self.dragging_files = false,
            // Gamepads steer games, not the interface. See `window_events`.
            EventKind::GamepadAxis { .. } | EventKind::GamepadButton { .. } => {}
        }
    }

    fn set_modifiers(&mut self, held: KeyModifiers) {
        self.modifiers = Modifiers {
            alt: held.alt,
            ctrl: held.ctrl,
            shift: held.shift,
            mac_cmd: false,
            command: held.ctrl,
        };
        self.events.push(Event::ModifiersChanged(self.modifiers));
    }

    fn pointer_moved(&mut self, x: i32, y: i32) {
        self.pointer_outside = false;
        self.has_pointer = true;
        self.pointer = (x, y);
        self.events.push(Event::PointerMoved(self.point(x, y)));
    }

    fn button(&mut self, button: PointerButton, pressed: bool, x: i32, y: i32) {
        let bit = 1 << button as u32;
        if pressed {
            self.buttons_down |= bit;
        } else {
            self.buttons_down &= !bit;
        }
        self.events.push(Event::PointerButton {
            pos: self.point(x, y),
            button,
            pressed,
            modifiers: self.modifiers,
        });
        if self.buttons_down == 0 && self.pointer_outside {
            self.events.push(Event::PointerGone);
        }
    }

    fn text(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if std::mem::take(&mut self.composing) {
            self.events.push(Event::Ime(ImeEvent::Commit(text)));
        } else if !text.is_empty() {
            self.events.push(Event::Text(text));
        }
    }

    fn key(&mut self, code: u32, down: bool, clipboard: &mut dyn Clipboard) {
        let repeat = down && self.keys_down.contains(&code);
        if !down {
            self.keys_down.retain(|&key| key != code);
        } else if !repeat {
            self.keys_down.push(code);
        }
        let Some(key) = key_from_vk(code) else {
            return;
        };
        // The input method has these keys until it is done.
        if self.composing && down {
            return;
        }
        let held = self.modifiers;
        if down && !held.alt {
            match key {
                Key::C if held.command && !held.shift => self.events.push(Event::Copy),
                Key::Insert if held.command => self.events.push(Event::Copy),
                Key::X if held.command && !held.shift => self.events.push(Event::Cut),
                Key::Delete if held.shift && !held.command => {
                    // Without the key itself, which would delete one more.
                    self.events.push(Event::Cut);
                    return;
                }
                Key::V if held.command && !held.shift => self.paste(clipboard),
                Key::Insert if held.shift => self.paste(clipboard),
                _ => {}
            }
        }
        self.events.push(Event::Key {
            key,
            physical_key: None,
            pressed: down,
            repeat,
            modifiers: held,
        });
    }

    fn paste(&mut self, clipboard: &mut dyn Clipboard) {
        if let Some(text) = clipboard.text() {
            self.events.push(Event::Paste(text.replace("\r\n", "\n")));
        } else if let Some(image) = clipboard.image() {
            self.events.push(Event::PasteImage(Arc::new(image)));
        }
    }

    /// Everything since the last frame, for `ctx`'s next one. `time` is in
    /// seconds and must never go back.
    pub fn take(&mut self, ctx: &Context, time: f64) -> RawInput {
        self.zoom = ctx.zoom_factor();
        self.news = false;
        let points = std::mem::take(&mut self.pen);
        ctx.data_mut(|data| {
            data.insert_temp(pen_id(self.viewport), Arc::new(points));
            data.insert_temp(paste_id(self.viewport), self.middle.take());
        });
        let window_events = std::mem::take(&mut self.window_events);
        put_window_events(ctx, self.viewport, window_events);
        let size = vec2(self.size.0 as f32, self.size.1 as f32) / self.pixels_per_point();
        let mut raw = RawInput {
            viewport_id: self.viewport,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(time),
            focused: self.focused,
            events: std::mem::take(&mut self.events),
            hovered_files: match (self.dragging_files, &self.hovered[..]) {
                (false, _) => Vec::new(),
                // Something is there, but the system does not say what.
                (true, []) => vec![HoveredFile::default()],
                (true, names) => names
                    .iter()
                    .map(|name| HoveredFile {
                        path: Some(name.clone()),
                        ..HoveredFile::default()
                    })
                    .collect(),
            },
            dropped_files: std::mem::take(&mut self.dropped)
                .into_iter()
                .map(|path| Arc::new(FileOnDisk(path)) as Arc<_>)
                .collect(),
            ..Default::default()
        };
        let viewport = raw.viewports.entry(raw.viewport_id).or_default();
        viewport.native_pixels_per_point = Some(self.scale);
        viewport.focused = Some(self.focused);
        raw
    }
}

/// egui's name for a Win32 virtual-key code. Both window systems report those.
/// Modifier keys have no key event of their own; they come as modifiers.
pub fn key_from_vk(code: u32) -> Option<Key> {
    const LETTERS: [Key; 26] = [
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
    ];
    const DIGITS: [Key; 10] = [
        Key::Num0,
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ];
    const FUNCTION: [Key; 24] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::F13,
        Key::F14,
        Key::F15,
        Key::F16,
        Key::F17,
        Key::F18,
        Key::F19,
        Key::F20,
        Key::F21,
        Key::F22,
        Key::F23,
        Key::F24,
    ];
    Some(match code {
        0x41..=0x5A => LETTERS[(code - 0x41) as usize],
        0x30..=0x39 => DIGITS[(code - 0x30) as usize],
        0x60..=0x69 => DIGITS[(code - 0x60) as usize],
        0x70..=0x87 => FUNCTION[(code - 0x70) as usize],
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x13 => Key::Pause,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2C => Key::PrintScreen,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x5D => Key::Menu,
        0x6B => Key::Plus,
        0x6D | 0xBD => Key::Minus,
        0x6E | 0xBE => Key::Period,
        0x6F | 0xBF => Key::Slash,
        0xA6 => Key::BrowserBack,
        0xA7 => Key::BrowserForward,
        0xBA => Key::Semicolon,
        0xBB => Key::Equals,
        0xBC => Key::Comma,
        0xC0 => Key::Backtick,
        0xDB => Key::OpenBracket,
        0xDC => Key::Backslash,
        0xDD => Key::CloseBracket,
        0xDE => Key::Quote,
        0xE2 => Key::IntlBackslash,
        _ => return None,
    })
}

/// What [`apply_output`] leaves to the application.
#[derive(Debug, Default)]
pub struct Applied {
    /// Commands a window cannot carry out, such as links to open.
    pub commands: Vec<OutputCommand>,
    /// Copies that failed, usually because another program held the clipboard.
    pub problems: Vec<String>,
}

/// Carries out what a frame asked the window system for. Returns the commands
/// that are left for the application, such as links to open.
pub fn apply_output(
    window: &mut UiWindow,
    pixels_per_point: f32,
    output: &mut PlatformOutput,
    pointer_inside: bool,
) -> Applied {
    if pointer_inside {
        window.set_cursor(cursor_for(output.cursor_icon));
    }
    if output
        .ime
        .is_some_and(|ime| ime.should_interrupt_composition)
    {
        window.cancel_composition();
    }
    window.set_text_area(
        output
            .ime
            .map(|ime| caret_area(ime.cursor_rect, pixels_per_point)),
    );
    let mut applied = Applied::default();
    for command in std::mem::take(&mut output.commands) {
        let done = match command {
            OutputCommand::CopyText(text) => window.set_text(&text),
            OutputCommand::CopyImage(image) => window.set_image(&image),
            other => {
                applied.commands.push(other);
                Ok(())
            }
        };
        applied.problems.extend(done.err());
    }
    applied
}

/// Where the input method puts its candidates, in pixels.
pub fn caret_area(cursor: Rect, pixels_per_point: f32) -> CaretArea {
    let min = cursor.min * pixels_per_point;
    let size = cursor.size() * pixels_per_point;
    CaretArea {
        x: min.x.round() as i32,
        y: min.y.round() as i32,
        width: (size.x.round() as i32).max(1),
        height: (size.y.round() as i32).max(1),
    }
}

/// The nearest pointer shape both window systems have.
pub fn cursor_for(icon: CursorIcon) -> Cursor {
    match icon {
        CursorIcon::None => Cursor::Hidden,
        CursorIcon::Text | CursorIcon::VerticalText => Cursor::Text,
        CursorIcon::Wait => Cursor::Wait,
        CursorIcon::Progress => Cursor::Progress,
        CursorIcon::Crosshair | CursorIcon::Cell => Cursor::Crosshair,
        CursorIcon::PointingHand | CursorIcon::Grab => Cursor::Hand,
        CursorIcon::Move | CursorIcon::Grabbing | CursorIcon::AllScroll => Cursor::Move,
        CursorIcon::NoDrop | CursorIcon::NotAllowed => Cursor::NotAllowed,
        CursorIcon::ResizeHorizontal
        | CursorIcon::ResizeColumn
        | CursorIcon::ResizeEast
        | CursorIcon::ResizeWest => Cursor::ResizeHorizontal,
        CursorIcon::ResizeVertical
        | CursorIcon::ResizeRow
        | CursorIcon::ResizeNorth
        | CursorIcon::ResizeSouth => Cursor::ResizeVertical,
        CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast => {
            Cursor::ResizeNwSe
        }
        CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest => {
            Cursor::ResizeNeSw
        }
        CursorIcon::Default
        | CursorIcon::ContextMenu
        | CursorIcon::Help
        | CursorIcon::Alias
        | CursorIcon::Copy
        | CursorIcon::ZoomIn
        | CursorIcon::ZoomOut => Cursor::Arrow,
    }
}
