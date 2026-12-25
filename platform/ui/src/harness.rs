//! Runs interface code without a window, for tests and pictures.
//!
//! A [`Harness`] feeds input events to the same code the application runs, and
//! gives back what a person would get: the picture, and the accessibility tree
//! a screen reader reads. It never reaches into a control. A test finds a
//! control by role and name, clicks or types, and looks at the result.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use egui::accesskit::{self, Role, Toggled};
use egui::epaint::ClippedPrimitive;
use egui::{
    Context, Event, HoveredFile, Key, Modifiers, MouseWheelUnit, OutputCommand, PlatformOutput,
    PointerButton, Pos2, RawInput, Rect, TextureId, Ui, Vec2, ViewportId, pos2, vec2,
};

use window_input::events::EventKind;

use crate::input::{FileOnDisk, put_window_events};
use crate::output::{FrameData, Output as _, Tessellated, discard};
use crate::software::{Image, SoftwareRenderer};
use crate::theme::Theme;

/// A control as a screen reader sees it.
#[derive(Clone, Debug)]
pub struct Node {
    pub id: accesskit::NodeId,
    pub role: Role,
    pub name: String,
    pub value: Option<String>,
    pub number: Option<f64>,
    pub rect: Rect,
    pub focused: bool,
    pub enabled: bool,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub toggled: Option<Toggled>,
    pub level: Option<usize>,
    /// Place among its siblings and how many there are.
    pub position: Option<(usize, usize)>,
    /// How deep the node sits in the accessibility tree.
    pub depth: usize,
    pub description: Option<String>,
    pub raw: accesskit::Node,
}

type App<S> = Box<dyn FnMut(&mut Ui, &mut S)>;

/// Interface code, its state and a pretend window.
pub struct Harness<S = ()> {
    pub ctx: Context,
    pub state: S,
    app: App<S>,
    size: Vec2,
    scale: f32,
    theme: Theme,
    time: f64,
    modifiers: Modifiers,
    pointer: Pos2,
    events: Vec<Event>,
    window_events: Vec<EventKind>,
    raw: RawInput,
    nodes: Vec<Node>,
    renderer: SoftwareRenderer,
    /// The last frame, drawn when someone looks at it.
    primitives: Vec<ClippedPrimitive>,
    unused_textures: Vec<TextureId>,
    image: OnceCell<Image>,
    /// What the last frame asked the window system for.
    pub platform: PlatformOutput,
    /// Requests from all frames so far: copied text, opened links.
    pub requests: Vec<OutputCommand>,
}

impl<S> Harness<S> {
    /// A window of `size` points in the dark theme at 100%.
    pub fn new(size: [f32; 2], state: S, app: impl FnMut(&mut Ui, &mut S) + 'static) -> Self {
        Self::with(size, 1.0, Theme::Dark, state, app)
    }

    pub fn with(
        size: [f32; 2],
        scale: f32,
        theme: Theme,
        state: S,
        app: impl FnMut(&mut Ui, &mut S) + 'static,
    ) -> Self {
        let ctx = Context::default();
        ctx.set_os(egui::os::OperatingSystem::Nix);
        crate::install(&ctx, theme);
        ctx.enable_accesskit();
        let mut harness = Self {
            ctx,
            state,
            app: Box::new(app),
            size: size.into(),
            scale,
            theme,
            time: 0.0,
            modifiers: Modifiers::NONE,
            pointer: pos2(-1.0, -1.0),
            events: vec![Event::WindowFocused(true)],
            window_events: Vec::new(),
            raw: RawInput::default(),
            nodes: Vec::new(),
            renderer: SoftwareRenderer::new(theme.palette().window),
            primitives: Vec::new(),
            unused_textures: Vec::new(),
            image: OnceCell::new(),
            platform: PlatformOutput::default(),
            requests: Vec::new(),
        };
        harness.settle();
        harness
    }

    /// Runs one frame, a sixtieth of a second after the last one.
    pub fn frame(&mut self) {
        self.frame_after(1.0 / 60.0);
    }

    /// Runs one frame after the given number of seconds.
    pub fn frame_after(&mut self, seconds: f64) {
        self.time += seconds;
        let mut raw = std::mem::take(&mut self.raw);
        raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.size));
        raw.time = Some(self.time);
        raw.predicted_dt = 1.0 / 60.0;
        raw.focused = true;
        raw.events = std::mem::take(&mut self.events);
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.scale);
        let window_events = std::mem::take(&mut self.window_events);
        put_window_events(&self.ctx, ViewportId::ROOT, window_events);
        self.run(raw);
    }

    /// Runs one frame with input that was put together elsewhere, such as by an
    /// [`InputTranslator`](crate::input::InputTranslator) from window events.
    /// The size and scale come from there too.
    pub fn frame_with(&mut self, raw: RawInput) {
        self.time = raw.time.unwrap_or(self.time + 1.0 / 60.0);
        if let Some(rect) = raw.screen_rect {
            self.size = rect.size();
        }
        let scale = raw
            .viewports
            .get(&raw.viewport_id)
            .and_then(|viewport| viewport.native_pixels_per_point);
        self.scale = scale.unwrap_or(self.scale);
        self.run(raw);
    }

    fn run(&mut self, raw: RawInput) {
        let (app, state) = (&mut self.app, &mut self.state);
        let mut output = self.ctx.run_ui(raw, |ui| app(ui, state));

        let frame = Tessellated::from_output(&self.ctx, &mut output);
        let textures;
        (self.primitives, textures) = frame.into_parts();
        for id in self.unused_textures.drain(..) {
            self.renderer.free_texture(id);
        }
        for (id, deltas) in &textures.set {
            for delta in deltas {
                let Ok(()) = self.renderer.set_texture(*id, delta);
            }
        }
        self.unused_textures.extend(&textures.free);
        discard(textures);
        self.image = OnceCell::new();
        self.platform = output.platform_output;
        self.requests.append(&mut self.platform.commands);
        if let Some(update) = self.platform.accesskit_update.take() {
            self.nodes = read_tree(&update);
        }
    }

    /// Runs frames until animations and layout have come to rest.
    pub fn settle(&mut self) {
        for _ in 0..12 {
            self.frame();
        }
    }

    /// Lets time pass, for tooltips and messages that go away.
    pub fn wait(&mut self, seconds: f64) {
        self.frame_after(seconds);
        self.settle();
    }

    pub fn resize(&mut self, size: [f32; 2]) {
        self.size = size.into();
        self.settle();
    }

    pub fn event(&mut self, event: Event) {
        self.events.push(event);
    }

    /// Adds an event for what reads [`window_events`](crate::input::window_events),
    /// such as a game. The interface itself does not see it.
    pub fn window_event(&mut self, event: EventKind) {
        self.window_events.push(event);
    }

    /// Adds anything else to the next frame's input, such as dropped files.
    pub fn raw_input(&mut self) -> &mut RawInput {
        &mut self.raw
    }

    // --- pointer ---------------------------------------------------------

    pub fn move_to(&mut self, pos: Pos2) {
        self.pointer = pos;
        self.events.push(Event::PointerMoved(pos));
        self.frame();
    }

    pub fn button(&mut self, button: PointerButton, pressed: bool) {
        self.events.push(Event::PointerButton {
            pos: self.pointer,
            button,
            pressed,
            modifiers: self.modifiers,
        });
        self.frame();
    }

    pub fn press(&mut self) {
        self.button(PointerButton::Primary, true);
    }

    pub fn release(&mut self) {
        self.button(PointerButton::Primary, false);
    }

    pub fn click_at(&mut self, pos: Pos2) {
        self.move_to(pos);
        self.press();
        self.release();
        self.settle();
    }

    /// Clicks far enough in time from the last click not to be a double click.
    pub fn slow_click_at(&mut self, pos: Pos2) {
        self.frame_after(1.0);
        self.click_at(pos);
    }

    pub fn double_click_at(&mut self, pos: Pos2) {
        self.frame_after(1.0);
        self.move_to(pos);
        for _ in 0..2 {
            self.press();
            self.release();
        }
        self.settle();
    }

    pub fn secondary_click_at(&mut self, pos: Pos2) {
        self.move_to(pos);
        self.button(PointerButton::Secondary, true);
        self.button(PointerButton::Secondary, false);
        self.settle();
    }

    /// Presses at `from` and moves to `to` in small steps, without letting go.
    pub fn drag_hold(&mut self, from: Pos2, to: Pos2) {
        self.frame_after(1.0);
        self.move_to(from);
        self.press();
        for step in 1..=10 {
            self.move_to(from + (to - from) * (step as f32 / 10.0));
        }
    }

    pub fn drag(&mut self, from: Pos2, to: Pos2) {
        self.drag_hold(from, to);
        self.release();
        self.settle();
    }

    /// Holds files from a file manager over a place and drops them there. Each arrives in a
    /// frame of its own, as some systems do it.
    pub fn drop_files(&mut self, paths: &[PathBuf], pos: Pos2) {
        self.move_to(pos);
        self.raw.hovered_files = vec![HoveredFile::default()];
        self.frame();
        for path in paths {
            self.raw.dropped_files = vec![Arc::new(FileOnDisk(path.clone()))];
            self.frame();
        }
        self.settle();
    }

    /// Turns the wheel. Positive `lines.y` moves the content down.
    pub fn wheel(&mut self, lines: Vec2) {
        self.events.push(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: lines,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: self.modifiers,
        });
        self.settle();
    }

    // --- keyboard --------------------------------------------------------

    /// Holds these modifiers until the next call.
    pub fn hold(&mut self, modifiers: Modifiers) {
        self.modifiers = as_reported(modifiers);
        self.events.push(Event::ModifiersChanged(self.modifiers));
    }

    pub fn key(&mut self, key: Key) {
        self.key_with(self.modifiers, key);
    }

    /// Presses and releases a key together with modifiers.
    pub fn key_with(&mut self, modifiers: Modifiers, key: Key) {
        self.key_frame(modifiers, key);
        self.settle();
    }

    /// Like [`Self::key_with`], but runs only the two frames the key itself
    /// takes.
    pub fn key_frame(&mut self, modifiers: Modifiers, key: Key) {
        let held = self.modifiers;
        self.hold(modifiers);
        let modifiers = self.modifiers;
        for pressed in [true, false] {
            self.events.push(Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            });
            self.frame();
        }
        self.hold(held);
    }

    /// Types text one character at a time.
    pub fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            self.events.push(Event::Text(character.to_string()));
            self.frame();
        }
        self.settle();
    }

    // --- looking ---------------------------------------------------------

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn find_all(&self, role: Role, name: &str) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| node.role == role && node.name == name)
            .cloned()
            .collect()
    }

    pub fn try_find(&self, role: Role, name: &str) -> Option<Node> {
        self.nodes
            .iter()
            .find(|node| node.role == role && node.name == name)
            .cloned()
    }

    /// The one control with this role and name.
    ///
    /// # Panics
    /// If there is none or more than one, with the whole tree in the message.
    pub fn find(&self, role: Role, name: &str) -> Node {
        let found = self.find_all(role, name);
        assert!(
            found.len() == 1,
            "expected one {role:?} named {name:?}, found {}\n{}",
            found.len(),
            self.tree_text()
        );
        found[0].clone()
    }

    /// The control that has the keyboard. Without one, screen readers are told
    /// about the window itself, which does not count.
    pub fn focused(&self) -> Option<Node> {
        let mut nodes = self.nodes.iter();
        nodes
            .find(|node| node.focused && node.role != Role::Window)
            .cloned()
    }

    pub fn click(&mut self, role: Role, name: &str) {
        let center = self.find(role, name).rect.center();
        self.click_at(center);
    }

    /// Asks a control to do something the way a screen reader does.
    pub fn accessibility_action(
        &mut self,
        node: &Node,
        action: accesskit::Action,
        data: Option<accesskit::ActionData>,
    ) {
        self.events
            .push(Event::AccessKitActionRequest(accesskit::ActionRequest {
                action,
                target_tree: accesskit::TreeId::ROOT,
                target_node: node.id,
                data,
            }));
        self.settle();
    }

    /// The accessibility tree as indented lines, for messages.
    pub fn tree_text(&self) -> String {
        let mut text = String::new();
        for node in &self.nodes {
            let _ = write!(
                text,
                "{:indent$}{:?}",
                "",
                node.role,
                indent = node.depth * 2
            );
            if !node.name.is_empty() {
                let _ = write!(text, " {:?}", node.name);
            }
            if let Some(value) = &node.value {
                let _ = write!(text, " = {value:?}");
            }
            if let Some(number) = node.number {
                let _ = write!(text, " #{number}");
            }
            if node.focused {
                text.push_str(" (focused)");
            }
            if !node.enabled {
                text.push_str(" (disabled)");
            }
            if node.selected == Some(true) {
                text.push_str(" (selected)");
            }
            text.push('\n');
        }
        text
    }

    /// Controls a screen reader would announce without a name.
    pub fn unnamed_controls(&self) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| egui::accessibility::is_input(node.role) && node.name.is_empty())
            .cloned()
            .collect()
    }

    /// The last frame's picture.
    pub fn image(&self) -> &Image {
        self.image.get_or_init(|| {
            let pixels = |points: f32| (points * self.scale).round() as u32;
            self.renderer.render(&FrameData {
                size: [pixels(self.size.x), pixels(self.size.y)],
                pixels_per_point: self.ctx.pixels_per_point(),
                primitives: &self.primitives,
            })
        })
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }
}

/// Outside macOS, Ctrl is also the command key, and the window layer reports
/// both.
fn as_reported(modifiers: Modifiers) -> Modifiers {
    let ctrl = modifiers.ctrl || modifiers.command;
    Modifiers {
        ctrl,
        command: ctrl,
        ..modifiers
    }
}

/// Lists the nodes in reading order.
fn read_tree(update: &accesskit::TreeUpdate) -> Vec<Node> {
    let by_id: std::collections::HashMap<_, _> =
        update.nodes.iter().map(|(id, node)| (*id, node)).collect();
    let Some(root) = update.tree.as_ref().map(|tree| tree.root).or_else(|| {
        update
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Window)
            .map(|(id, _)| *id)
    }) else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    let mut stack = vec![(root, 0)];
    while let Some((id, depth)) = stack.pop() {
        let Some(&node) = by_id.get(&id) else {
            continue;
        };
        if node.is_hidden() {
            continue;
        }
        nodes.push(describe(id, node, depth, update.focus, &by_id));
        stack.extend(node.children().iter().rev().map(|&id| (id, depth + 1)));
    }
    nodes
}

fn describe(
    id: accesskit::NodeId,
    node: &accesskit::Node,
    depth: usize,
    focus: accesskit::NodeId,
    by_id: &std::collections::HashMap<accesskit::NodeId, &accesskit::Node>,
) -> Node {
    let text_of = |node: &accesskit::Node| {
        node.label()
            .or_else(|| (node.role() == Role::Label).then(|| node.value()).flatten())
            .unwrap_or_default()
            .to_owned()
    };
    let mut name = text_of(node);
    if name.is_empty() {
        name = node
            .labelled_by()
            .iter()
            .filter_map(|id| by_id.get(id))
            .map(|node| text_of(node))
            .collect::<Vec<_>>()
            .join(" ");
    }
    let rect = node.bounds().map_or(Rect::NOTHING, |r| {
        Rect::from_min_max(
            pos2(r.x0 as f32, r.y0 as f32),
            pos2(r.x1 as f32, r.y1 as f32),
        )
    });
    Node {
        id,
        role: node.role(),
        name,
        value: node.value().map(str::to_owned),
        number: node.numeric_value(),
        rect,
        focused: id == focus,
        enabled: !node.is_disabled(),
        selected: node.is_selected(),
        expanded: node.is_expanded(),
        toggled: node.toggled(),
        level: node.level(),
        position: node.position_in_set().zip(node.size_of_set()),
        depth,
        description: node.description().map(str::to_owned),
        raw: node.clone(),
    }
}

/// Points to the right and below, for offsets inside a control.
pub fn offset(rect: Rect, x: f32, y: f32) -> Pos2 {
    rect.min + vec2(x, y)
}
