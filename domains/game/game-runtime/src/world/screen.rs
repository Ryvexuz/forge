//! What scripts put on the screen: texts, menus and screens of their own, all shown by one
//! [`game_ui::Ui`].

use std::collections::BTreeMap;
use std::sync::Arc;

use game_script::{Menu, ScreenOptions, ScreenPlace, ScreenText, ScriptValue};
use game_ui::{
    Align, Atlas, Change, Event, Fill, Go, Input as Act, Justify, Key, Kind, Node, Options, Paint,
    Prop, Shadow, Size, TextAlign, Ui, When,
};
use live_link::level_document::AssetKind;
use window_input::desktop::DesktopEvent;
use window_input::events::MouseButton;
use words::Reader;

use super::input::{ActionState, Input};
use super::languages::Languages;
use super::project::{Files, LoadedLevel};
use super::sequences::Cover;

/// Units from the top to the bottom of a screen.
const UNITS: f32 = 1080.0;
/// Names that scripts cannot use.
const OWN: char = '\u{1}';
const TEXTS: &str = "\u{1}texts";
const NOTICE: &str = "\u{1}notice";
const STATS: &str = "\u{1}stats";
const SCENE: &str = "\u{1}scene";
const LINES: &str = "\u{1}lines";
/// Layers of what is no screen of a script.
const BELOW: i32 = -1_000_000;
const ABOVE: i32 = 1_000_000;
/// Keeps letters readable on any background.
const SHADOW: Prop = Prop::TextShadow(Shadow {
    color: [0.0, 0.0, 0.0, 0.6],
    offset: [0.0, 2.0],
    blur: 4.0,
});
/// What the picture is taken to be until somebody says how large it is.
const USUAL: [f32; 2] = [1280.0, 720.0];

/// What a menu says when the player picks something. Counted from 1, as scripts do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub menu: String,
    pub number: usize,
}

/// Something the player did to a screen.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Used {
    Menu(Choice),
    /// The number of a handler, and the new value of a control.
    Script(u64, Option<ScriptValue>),
}

struct OpenMenu {
    id: String,
    menu: Menu,
    chosen: usize,
}

impl OpenMenu {
    fn name(&self) -> String {
        format!("{OWN}menu {}", self.id)
    }
}

pub struct Screen {
    ui: Ui,
    texts: BTreeMap<String, ScreenText>,
    /// Whether the texts differ from those that `ui` has.
    new_texts: bool,
    /// The last one is in front. The others wait behind it.
    menus: Vec<OpenMenu>,
    /// Screens that go along with something in the level.
    places: BTreeMap<String, ScreenPlace>,
    fonts: BTreeMap<String, Arc<[u8]>>,
    /// Hashes of the pictures whose size is known.
    pictures: BTreeMap<String, String>,
    notice: Option<String>,
    /// What a cutscene covers the picture with.
    cover: Cover,
    /// Whether the game wants the mouse for itself.
    mouse: bool,
    /// Where the pointer was last, in pixels.
    pointer: Option<[f32; 2]>,
    size: [f32; 2],
    paint: Paint,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen")
            .field("ui", &self.ui)
            .field("texts", &self.texts)
            .finish_non_exhaustive()
    }
}

impl Default for Screen {
    fn default() -> Self {
        let mut ui = Ui::default();
        // The engine has some texts of its own.
        ui.set_words(Reader::new(Languages::default().book, None));
        Self {
            ui,
            texts: BTreeMap::new(),
            new_texts: false,
            menus: Vec::new(),
            places: BTreeMap::new(),
            fonts: BTreeMap::new(),
            pictures: BTreeMap::new(),
            notice: None,
            cover: Cover::default(),
            mouse: false,
            pointer: None,
            size: USUAL,
            paint: Paint::default(),
        }
    }
}

impl Screen {
    /// Clears everything and takes the fonts of a level.
    pub(super) fn enter(&mut self, level: &LoadedLevel) -> Result<(), String> {
        self.ui.close_all();
        self.texts.clear();
        self.menus.clear();
        self.places.clear();
        self.new_texts = false;
        self.notice = None;
        self.cover = Cover::default();
        self.mouse = false;
        self.paint = Paint::default();
        for (name, bytes) in &level.fonts {
            if self.fonts.get(name).is_none_or(|has| has != bytes) {
                self.add_font(name, bytes)?;
            }
        }
        Ok(())
    }

    pub(super) fn has_font(&self, name: &str) -> bool {
        self.fonts.contains_key(name)
    }

    pub(super) fn add_font(&mut self, name: &str, bytes: &Arc<[u8]>) -> Result<(), String> {
        let added = self.ui.add_font(name, bytes.to_vec());
        added.map_err(|e| format!("font `{name}`: {e}"))?;
        self.fonts.insert(name.to_owned(), bytes.clone());
        Ok(())
    }

    /// Shows everything in another language. What is on the screen follows at once.
    pub(super) fn set_words(&mut self, words: Reader) {
        self.ui.set_words(words);
    }

    /// Pictures of another language can have another size.
    pub(super) fn change_files(&mut self, level: &LoadedLevel, files: &Files) {
        for picture in self.pictures.keys() {
            // One that cannot be read keeps the room that it has. Whoever draws it says why.
            if let Ok(size) = files.picture_size(&level.document, picture) {
                self.ui.add_image(picture, size);
            }
        }
    }

    pub(super) fn hold_mouse(&mut self, held: bool) {
        self.mouse = held;
    }

    /// Whether the mouse is to be hidden and kept in the window now.
    pub(super) fn holds_mouse(&self) -> bool {
        self.mouse && !self.has_input()
    }

    /// Where the pointer is, in shares of the picture, while there is one.
    pub(super) fn pointer(&self) -> Option<[f32; 2]> {
        let [x, y] = self.pointer.filter(|_| !self.holds_mouse())?;
        let at = [x / self.size[0], y / self.size[1]];
        at.iter().all(|v| (0.0..=1.0).contains(v)).then_some(at)
    }

    pub(super) fn show_text(&mut self, id: &str, text: ScreenText) {
        let old = self.texts.insert(id.to_owned(), text);
        self.new_texts |= old.as_ref() != self.texts.get(id);
    }

    pub(super) fn clear_text(&mut self, id: Option<&str>) {
        match id {
            Some(id) => self.new_texts |= self.texts.remove(id).is_some(),
            None => {
                self.new_texts |= !self.texts.is_empty();
                self.texts.clear();
            }
        }
    }

    pub fn text(&self, id: &str) -> Option<&ScreenText> {
        self.texts.get(id)
    }

    /// Opens a menu in front of the others. One that is open already keeps its place and choice.
    pub(super) fn show_menu(&mut self, id: &str, menu: Menu) {
        match self.menus.iter_mut().find(|open| open.id == id) {
            Some(open) => {
                open.chosen = open.chosen.min(menu.items.len().saturating_sub(1));
                open.menu = menu;
            }
            None => self.menus.push(OpenMenu {
                id: id.to_owned(),
                menu,
                chosen: 0,
            }),
        }
        self.front_menu();
    }

    pub(super) fn close_menu(&mut self, id: &str) {
        for open in self.menus.extract_if(.., |open| open.id == id) {
            self.ui.close(&open.name());
        }
        self.front_menu();
    }

    /// Shows the menu in front. Those behind it would only be in the way.
    fn front_menu(&mut self) {
        let Some((front, behind)) = self.menus.split_last() else {
            return;
        };
        for menu in behind {
            self.ui.close(&menu.name());
        }
        let options = Options {
            layer: ABOVE,
            modal: true,
            placed: false,
        };
        self.ui.show(&front.name(), menu_node(front), options);
    }

    /// The menu in front.
    pub fn menu(&self) -> Option<(&str, &Menu)> {
        self.menus.last().map(|open| (open.id.as_str(), &open.menu))
    }

    /// Shows a screen of a script, or changes it.
    pub(super) fn show(
        &mut self,
        name: &str,
        node: Node,
        options: ScreenOptions,
        level: &LoadedLevel,
        files: &Files,
    ) -> Result<(), String> {
        if name.starts_with(OWN) {
            return Err("this name is taken".to_owned());
        }
        let mut problem = None;
        let mut sizes = Vec::new();
        node.assets(
            &mut |picture| {
                let asset = level.document.assets.get(picture);
                let texture = asset.filter(|asset| asset.kind == AssetKind::Texture);
                let hash = texture.map(|asset| &asset.sha256);
                if hash.is_some() && self.pictures.get(picture) == hash {
                    return;
                }
                match files.picture_size(&level.document, picture) {
                    Ok(size) => {
                        sizes.push((picture.to_owned(), size));
                        let hash = hash.cloned().unwrap_or_default();
                        self.pictures.insert(picture.to_owned(), hash);
                    }
                    Err(error) => problem = Some(error),
                }
            },
            &mut |_| {},
        );
        node.assets(&mut |_| {}, &mut |font| {
            if !level.fonts.contains_key(font) {
                problem = Some(format!("the level has no font `{font}`"));
            }
        });
        if let Some(problem) = problem {
            return Err(problem);
        }
        for (picture, size) in sizes {
            self.ui.add_image(&picture, size);
        }
        match options.place {
            Some(place) => self.places.insert(name.to_owned(), place),
            None => self.places.remove(name),
        };
        let options = Options {
            layer: options.layer.clamp(BELOW + 1, ABOVE - 1),
            modal: options.modal,
            placed: options.place.is_some(),
        };
        self.ui.show(name, node, options);
        Ok(())
    }

    pub(super) fn close(&mut self, name: &str) {
        if !name.starts_with(OWN) {
            self.ui.close(name);
        }
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.ui.is_open(name)
    }

    /// The interface itself, for tests and tools that look for something on it.
    pub fn ui(&self) -> &Ui {
        &self.ui
    }

    /// Whether the player is busy with a menu or types, so that the game gets no input.
    pub(super) fn has_input(&self) -> bool {
        self.ui.is_driven()
    }

    /// Takes an event of the window. Returns whether it was for the screen and not for the game.
    pub(super) fn event(&mut self, event: &DesktopEvent) -> bool {
        match *event {
            DesktopEvent::MouseMove { x, y, .. } | DesktopEvent::MouseButton { x, y, .. } => {
                self.pointer = Some([x as f32, y as f32]);
            }
            DesktopEvent::MouseMotion { .. } | DesktopEvent::KillFocus => self.pointer = None,
            _ => {}
        }
        let of_mouse = matches!(
            event,
            DesktopEvent::MouseMove { .. }
                | DesktopEvent::MouseButton { .. }
                | DesktopEvent::MouseWheel { .. }
        );
        if of_mouse && self.holds_mouse() {
            // There is no pointer that could be over something.
            return false;
        }
        match *event {
            DesktopEvent::MouseMotion { .. } => {
                self.ui.input(&Act::Gone);
                false
            }
            DesktopEvent::MouseMove { x, y, .. } => {
                self.ui.input(&Act::Pointer([x as f32, y as f32]));
                // How far it went is the game's affair.
                false
            }
            DesktopEvent::MouseButton {
                button: MouseButton::Left,
                down,
                x,
                y,
                ..
            } => {
                if self.ui.is_empty() {
                    return false;
                }
                // Something may be new since the last picture.
                self.ui.frame(0.0, self.size);
                self.ui.input(&Act::Pointer([x as f32, y as f32]));
                let used = self.ui.input(&Act::Button(down));
                // The game must hear when a button is let go that it knows as held.
                used && down
            }
            DesktopEvent::MouseWheel { delta } => {
                let notches = f32::from(delta) / super::input::WHEEL_NOTCH;
                self.ui.input(&Act::Wheel(notches))
            }
            DesktopEvent::Char(c) if self.ui.is_typing() => {
                self.ui.input(&Act::Text(c.to_string()))
            }
            DesktopEvent::KeyDown { vk, shift, .. } => self.key(vk, shift),
            DesktopEvent::KillFocus => {
                self.ui.input(&Act::Gone);
                false
            }
            _ => false,
        }
    }

    /// Keys that work without an action.
    fn key(&mut self, code: usize, shift: bool) -> bool {
        let typing = self.ui.is_typing();
        let go = match code {
            0x09 if shift => Some(Go::Previous),
            0x09 => Some(Go::Next),
            0x26 if typing => Some(Go::Up),
            0x28 if typing => Some(Go::Down),
            _ => None,
        };
        if let Some(go) = go.filter(|_| self.ui.is_driven()) {
            self.ui.frame(0.0, self.size);
            self.ui.input(&Act::Go(go, true));
            self.ui.input(&Act::Go(go, false));
            return true;
        }
        if !typing {
            return false;
        }
        let act = match code {
            0x08 => Act::Key(Key::Backspace),
            0x0D => Act::Key(Key::Enter),
            0x1B => Act::Back,
            0x23 => Act::Key(Key::End),
            0x24 => Act::Key(Key::Home),
            0x25 => Act::Key(Key::Left),
            0x27 => Act::Key(Key::Right),
            0x2E => Act::Key(Key::Delete),
            // Its letter comes by itself.
            _ => return true,
        };
        self.ui.input(&act);
        true
    }

    /// Moves around with the actions of a step. Returns whether a screen used the way back.
    pub(super) fn steer(&mut self, input: &Input) -> bool {
        if !self.ui.is_driven() {
            return false;
        }
        self.ui.frame(0.0, self.size);
        let state = |action: &str| input.menu_state(action).unwrap_or_default();
        for (action, go) in [
            ("menu_left", Go::Left),
            ("menu_up", Go::Up),
            ("menu_right", Go::Right),
            ("menu_down", Go::Down),
        ] {
            if let Some(down) = turned(state(action)) {
                self.ui.input(&Act::Go(go, down));
            }
        }
        if let Some(down) = turned(state("menu_accept")) {
            self.ui.input(&Act::Accept(down));
        }
        state("menu_back").went_down() && self.ui.input(&Act::Back)
    }

    /// What the player did since the last call.
    pub(super) fn take_used(&mut self) -> Vec<Used> {
        let mut out = Vec::new();
        for event in self.ui.take_events() {
            if !event.screen.starts_with(OWN) {
                out.push(Used::Script(event.handler, event.change.map(value)));
                continue;
            }
            let Event {
                screen,
                handler,
                when,
                ..
            } = event;
            let Some(open) = self.menus.iter_mut().find(|open| open.name() == screen) else {
                continue;
            };
            open.chosen = handler as usize;
            if when == When::Press {
                out.push(Used::Menu(Choice {
                    menu: open.id.clone(),
                    number: open.chosen + 1,
                }));
            }
        }
        out
    }

    /// Something the player should know about the game itself, below the middle of the picture.
    pub(super) fn set_notice(&mut self, notice: Option<String>) {
        if self.notice == notice {
            return;
        }
        match &notice {
            Some(text) => {
                let props = [
                    Prop::Edge(0, Size::Units(0.0)),
                    Prop::Edge(2, Size::Units(0.0)),
                    Prop::Edge(1, Size::Share(0.7)),
                    Prop::TextAlign(TextAlign::Center),
                    Prop::TextSize(0.05 * UNITS),
                    SHADOW,
                ];
                let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
                let node = node.holding([Node::text(text).with(props)]);
                self.ui.show(NOTICE, node, layer(ABOVE + 1));
            }
            None => self.ui.close(NOTICE),
        }
        self.notice = notice;
    }

    /// Black bars, a colour over everything, and what somebody says in a cutscene. The first two are
    /// behind what scripts show, and the lines are in front of it.
    pub(super) fn set_cover(&mut self, cover: Option<Cover>) {
        let cover = cover.unwrap_or_default();
        let old = std::mem::replace(&mut self.cover, cover);
        let Cover { fade, bars, lines } = &self.cover;
        if (&old.fade, old.bars) != (fade, *bars) {
            let mut parts = Vec::new();
            let edges = |edges: [usize; 3]| edges.map(|edge| Prop::Edge(edge, Size::Units(0.0)));
            let filled = |color: [f32; 4]| Prop::Background(Fill::plain(color));
            if *bars > 0.0 {
                for edge in [1, 3] {
                    let bar = Node::new(Kind::Stack).with(edges([0, 2, edge]));
                    let high = Prop::Height(Size::Share(bars / 2.0));
                    parts.push(bar.with([high, filled([0.0, 0.0, 0.0, 1.0])]));
                }
            }
            if fade.1 > 0.0 {
                let all = Node::new(Kind::Stack).with(edges([0, 1, 2]));
                let [r, g, b] = fade.0;
                let color = filled([r, g, b, fade.1]);
                parts.push(all.with([Prop::Edge(3, Size::Units(0.0)), color]));
            }
            match parts.is_empty() {
                true => self.ui.close(SCENE),
                false => {
                    let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
                    self.ui.show(SCENE, node.holding(parts), layer(BELOW - 1));
                }
            }
        }
        if old.lines != *lines {
            if lines.is_empty() {
                self.ui.close(LINES);
                return;
            }
            let rows = lines.iter().map(|(who, text)| {
                let text = match who {
                    // Languages put different marks between the two.
                    Some(who) => {
                        let values = [("who", who), ("text", text)];
                        let values = values.map(|(name, v)| (name.to_owned(), v.as_str().into()));
                        words::live("engine.line", &values.into())
                    }
                    None => text.clone(),
                };
                Node::text(&text).with([
                    Prop::TextSize(0.04 * UNITS),
                    Prop::TextAlign(TextAlign::Center),
                    SHADOW,
                ])
            });
            let column = Node::new(Kind::Column).with([
                Prop::Edge(0, Size::Share(0.15)),
                Prop::Edge(2, Size::Share(0.15)),
                // In the middle of a usual black bar.
                Prop::Edge(3, Size::Share(0.035)),
                Prop::Align(Align::Center),
                Prop::Gap([8.0; 2]),
            ]);
            let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
            let node = node.holding([column.holding(rows)]);
            self.ui.show(LINES, node, layer(ABOVE - 1));
        }
    }

    /// How a cutscene covers the picture.
    pub fn cover(&self) -> &Cover {
        &self.cover
    }

    /// Numbers for whoever makes the game, in the corner and in front of everything.
    pub(super) fn show_stats(&mut self, text: &str) {
        let corner = [
            Prop::Edge(0, Size::Units(12.0)),
            Prop::Edge(1, Size::Units(12.0)),
            Prop::TextSize(20.0),
            Prop::Background(Fill::plain([0.0, 0.0, 0.0, 0.6])),
            Prop::Padding([10.0; 4]),
        ];
        let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
        let node = node.holding([Node::text(text).with(corner)]);
        self.ui.show(STATS, node, layer(ABOVE + 2));
    }

    pub(super) fn set_size(&mut self, size: [f32; 2]) {
        self.size = size;
    }

    pub(super) fn size(&self) -> [f32; 2] {
        self.size
    }

    /// Whether a screen has to be put somewhere in the level.
    pub(super) fn has_places(&self) -> bool {
        !self.places.is_empty()
    }

    /// Lets time pass and works out what to draw. `locate` says where in the picture, in shares of
    /// its size, a place in the level is.
    pub(super) fn frame(
        &mut self,
        seconds: f32,
        locate: impl Fn(&ScreenPlace) -> Option<[f32; 2]>,
    ) {
        if std::mem::take(&mut self.new_texts) {
            if self.texts.is_empty() {
                self.ui.close(TEXTS);
            } else {
                let node = texts_node(&self.texts);
                self.ui.show(TEXTS, node, layer(BELOW));
            }
        }
        if self.ui.is_empty() {
            self.paint = Paint::default();
            return;
        }
        let ui = &mut self.ui;
        self.places.retain(|name, _| ui.is_open(name));
        for (name, place) in &self.places {
            let at = locate(place).map(|[x, y]| [x * self.size[0], y * self.size[1]]);
            ui.place(name, at);
        }
        ui.frame(seconds, self.size);
        self.paint = ui.paint();
    }

    /// What to draw over the level, in pixels, and the letters for it.
    pub fn paint(&self) -> (&Paint, &Atlas) {
        (&self.paint, self.ui.atlas())
    }
}

const fn layer(layer: i32) -> Options {
    Options {
        layer,
        modal: false,
        placed: false,
    }
}

/// `true` when an action went down, `false` when it came up.
fn turned(state: ActionState) -> Option<bool> {
    let [now, before] = [state.now > 0.5, state.before > 0.5];
    (now != before).then_some(now)
}

fn value(change: Change) -> ScriptValue {
    match change {
        Change::On(on) => ScriptValue::Bool(on),
        // The number that the shortest text for it stands for: 0.1 and not 0.10000000149.
        Change::Value(v) => ScriptValue::Number(v.to_string().parse().unwrap_or(v.into())),
        Change::Text(text) => ScriptValue::Text(text),
    }
}

fn texts_node(texts: &BTreeMap<String, ScreenText>) -> Node {
    let node = Node::new(Kind::Stack).with([Prop::Through(true)]);
    node.holding(texts.iter().map(|(id, text)| {
        let node = Node::text(&text.text).key(id);
        node.with([
            Prop::Edge(0, Size::Share(text.x)),
            Prop::Edge(1, Size::Share(text.y)),
            Prop::TextSize((text.size * UNITS).clamp(1.0, 1000.0)),
            Prop::Color(text.color.map(|v| v.clamp(0.0, 1.0))),
            Prop::TextWrap(false),
            SHADOW,
        ])
    }))
}

fn menu_node(open: &OpenMenu) -> Node {
    let title = Node::text(&open.menu.title).with([
        Prop::TextSize(60.0),
        Prop::Weight(700),
        Prop::Margin([0.0, 0.0, 0.0, 28.0]),
        Prop::AlignSelf(Align::Center),
    ]);
    let items = open.menu.items.iter().enumerate().map(|(at, item)| {
        let text = Node::text(item).with([Prop::TextSize(34.0)]);
        let mut button = Node::button(vec![text])
            .on(When::Press, at as u64)
            .on(When::Enter, at as u64);
        button.focus = at == open.chosen;
        button
    });
    let panel = Node::new(Kind::Column).with([
        Prop::MinWidth(Size::Units(460.0)),
        Prop::MaxHeight(Size::Share(0.94)),
        Prop::Gap([12.0; 2]),
    ]);
    let root = Node::new(Kind::Column).with([
        Prop::Align(Align::Center),
        Prop::Justify(Justify::Center),
        Prop::Background(Fill::plain([0.02, 0.03, 0.05, 0.6])),
        Prop::Transition(0.15),
    ]);
    let mut root = root.holding([panel.holding([title]).holding(items)]);
    root.enter = vec![Prop::Opacity(0.0)];
    root
}

/// Width and height of a PNG or JPEG file, from its first bytes.
pub(super) fn picture_size(file: &[u8]) -> Option<[u32; 2]> {
    let wide = |at: usize| Some(u32::from_be_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let short = |at: usize| Some(u16::from_be_bytes(file.get(at..at + 2)?.try_into().ok()?));
    if file.starts_with(b"\x89PNG") {
        return Some([wide(16)?, wide(20)?]);
    }
    if !file.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    // Blocks with a mark and a length. One of them has the size of the frame.
    let mut at = 2;
    loop {
        let mark = short(at)?;
        match mark {
            0xffff => at += 1,
            0xffc0..=0xffcf if ![0xffc4, 0xffc8, 0xffcc].contains(&mark) => {
                return Some([short(at + 7)?.into(), short(at + 5)?.into()]);
            }
            0xff01 | 0xffd0..=0xffd8 => at += 2,
            0xff00.. => at += 2 + usize::from(short(at + 2)?),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(items: &[&str]) -> Menu {
        Menu {
            title: "Paused".into(),
            items: items.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    fn act(screen: &mut Screen, acts: &[Act]) -> Vec<Used> {
        for act in acts {
            screen.ui.frame(0.0, screen.size);
            screen.ui.input(act);
        }
        screen.take_used()
    }

    fn choice(menu: &str, number: usize) -> Vec<Used> {
        vec![Used::Menu(Choice {
            menu: menu.into(),
            number,
        })]
    }

    const ACCEPT: [Act; 2] = [Act::Accept(true), Act::Accept(false)];

    #[test]
    fn the_menu_in_front_gets_the_input() {
        let mut screen = Screen::default();
        assert!(!screen.has_input());
        assert_eq!(act(&mut screen, &ACCEPT), []);
        screen.show_menu("pause", menu(&["Go on", "Restart", "Quit"]));
        assert!(screen.has_input());
        act(&mut screen, &[Act::Go(Go::Up, true)]);
        assert_eq!(act(&mut screen, &ACCEPT), choice("pause", 3));
        screen.show_menu("sure", menu(&["Yes"]));
        assert_eq!(act(&mut screen, &ACCEPT), choice("sure", 1));
        // Refreshing the one behind neither raises it nor leaves its choice out of range.
        screen.show_menu("pause", menu(&["Go on", "Restart"]));
        assert_eq!(screen.menu().unwrap().0, "sure");
        assert_eq!(act(&mut screen, &ACCEPT), choice("sure", 1));
        screen.close_menu("sure");
        assert_eq!(act(&mut screen, &ACCEPT), choice("pause", 2));
        screen.close_menu("pause");
        assert!(!screen.has_input() && screen.ui.is_empty());
    }

    #[test]
    fn a_click_picks_what_is_under_it() {
        let mut screen = Screen::default();
        screen.show_menu("pause", menu(&["Go on", "Restart", "Quit"]));
        let click = |x, y, down| DesktopEvent::MouseButton {
            button: MouseButton::Left,
            down,
            x,
            y,
            shift: false,
            t0_us: 0,
        };
        // The items are in the middle, one below the other.
        let mut picked = Vec::new();
        for y in (0..720).step_by(20) {
            for down in [true, false] {
                // A modal screen keeps presses from the game, but not that something is let go.
                assert_eq!(screen.event(&click(640, y, down)), down);
            }
            for used in screen.take_used() {
                let Used::Menu(choice) = used else {
                    panic!("{used:?}");
                };
                picked.push(choice.number);
            }
        }
        assert!(picked.is_sorted() && picked.first() == Some(&1) && picked.last() == Some(&3));
        for down in [true, false] {
            screen.event(&click(40, 360, down));
        }
        assert_eq!(screen.take_used(), []);
    }

    #[test]
    fn sizes_come_from_the_start_of_a_file() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 1, 2, 0, 0, 0, 3]);
        assert_eq!(picture_size(&png), Some([258, 3]));
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 9, 9, 0xff, 0xff, 0xc2, 0, 11, 8, 0, 5, 1, 0,
        ];
        assert_eq!(picture_size(&jpeg), Some([256, 5]));
        for file in [&png[..20], &jpeg[..14], b"", b"GIF89a"] {
            assert_eq!(picture_size(file), None);
        }
    }
}
