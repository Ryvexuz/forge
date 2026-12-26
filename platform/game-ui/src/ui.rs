//! All screens of a game, and what the player does with them.

use words::Reader;

use crate::fonts::{Atlas, Fonts};
use crate::layout::{Images, Room, Texts};
use crate::node::{Kind, Node, When};
use crate::paint::{Paint, Source, caret_at, caret_places, caret_width, field_shift};
use crate::screen::{Affine, Busy, Held, Item};
use crate::style::Style;

/// Units from the top to the bottom of a screen.
const UNITS: f32 = 1080.0;
/// Seconds until a held direction repeats, and between repeats.
const FIRST_REPEAT: f32 = 0.4;
const REPEAT: f32 = 0.1;
/// Units per notch of the wheel.
const NOTCH: f32 = 120.0;

/// How a screen lies among the others.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Options {
    /// Higher ones are in front. The later one is when they are equal.
    pub layer: i32,
    /// It gets all input, and those behind it none.
    pub modal: bool,
    /// Takes only the room it needs, with the middle of its lower edge where [`Ui::place`] says.
    pub placed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    Left,
    Up,
    Right,
    Down,
    /// In reading order.
    Next,
    Previous,
}

/// Keys that work on typed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Enter,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// The pointer is here, in pixels.
    Pointer([f32; 2]),
    /// The pointer left the window, or the player went to another one. Lets go of everything.
    Gone,
    /// The main button of the mouse went down or up.
    Button(bool),
    /// Notches, away from the player is positive.
    Wheel(f32),
    /// A direction on keys or gamepad went down or up.
    Go(Go, bool),
    Accept(bool),
    Back,
    /// Typed text and keys, for a field that has the focus.
    Text(String),
    Key(Key),
}

/// The new value of a control.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    On(bool),
    Value(f32),
    Text(String),
}

/// A part as it is on the picture, for editors and tests.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub key: Option<String>,
    /// Left, top, width and height in pixels, before `place`.
    pub rect: [f32; 4],
    /// From `rect` to the picture: how it is moved, sized and turned.
    pub place: Affine,
}

impl Seen {
    /// Whether a point of the picture is on it.
    pub fn holds(&self, point: [f32; 2]) -> bool {
        let Some(back) = self.place.inverse() else {
            return false;
        };
        let [x, y] = back.at(point);
        let [left, top, width, height] = self.rect;
        (left..left + width).contains(&x) && (top..top + height).contains(&y)
    }

    /// From the top left one clockwise.
    pub fn corners(&self) -> [[f32; 2]; 4] {
        let [left, top, width, height] = self.rect;
        let (right, bottom) = (left + width, top + height);
        [[left, top], [right, top], [right, bottom], [left, bottom]].map(|at| self.place.at(at))
    }
}

/// A text or a control that the player can see, for tests and tools.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub screen: String,
    pub key: Option<String>,
    /// All that is written on it.
    pub text: String,
    /// The middle in pixels.
    pub at: [f32; 2],
    /// Whether a click there reaches it.
    pub usable: bool,
}

/// Something a game wants to know.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub screen: String,
    /// From [`Node::handlers`].
    pub handler: u64,
    pub when: When,
    pub change: Option<Change>,
}

struct Screen {
    name: String,
    options: Options,
    root: Item,
    busy: Busy,
    /// The game took it away, and it is still on its way out.
    closed: bool,
    place: Option<[f32; 2]>,
    /// Something needs a new place.
    stale: bool,
}

/// The screens of a game. The last one in the list is in front.
pub struct Ui {
    pub fonts: Fonts,
    pub(crate) atlas: Atlas,
    texts: Texts,
    images: Images,
    /// The words of the player's language.
    pub(crate) words: Reader,
    screens: Vec<Screen>,
    ids: u64,
    pointer: Option<[f32; 2]>,
    /// The control that moves with the pointer until the button goes up.
    dragged: Option<u64>,
    held: Option<(Go, f32)>,
    size: [f32; 2],
    /// Larger or smaller than usual, as the player wants it.
    zoom: f32,
    pub(crate) blink: f32,
    events: Vec<Event>,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            fonts: Fonts::default(),
            atlas: Atlas::default(),
            texts: Texts::default(),
            images: Images::new(),
            words: Reader::default(),
            screens: Vec::new(),
            ids: 0,
            pointer: None,
            dragged: None,
            held: None,
            size: [1920.0, 1080.0],
            zoom: 1.0,
            blink: 0.0,
            events: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Ui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.screens.iter().map(|s| &s.name);
        f.debug_list().entries(names).finish()
    }
}

impl Ui {
    /// Adds a font file under the name that texts use.
    pub fn add_font(&mut self, name: &str, bytes: Vec<u8>) -> Result<(), String> {
        self.fonts.add(name, bytes)?;
        // It may be one that the language wants.
        let language = self.words.language();
        self.fonts
            .prefer(self.words.book().fonts(language), language);
        self.texts.clear();
        self.atlas.clear();
        self.arrange_again();
        Ok(())
    }

    /// Shows [live texts](words::live) in the language of `words`, and everything else in the
    /// manner of that language: its fonts go before others, and one that is read from the right
    /// turns screens around. Open screens follow at once.
    pub fn set_words(&mut self, words: Reader) {
        let fonts = words.book().fonts(words.language());
        self.fonts.prefer(fonts, words.language());
        self.words = words;
        self.texts.clear();
        self.arrange_again();
    }

    pub fn words(&self) -> &Reader {
        &self.words
    }

    /// Tells how many pixels a picture has. Unknown pictures take no room.
    pub fn add_image(&mut self, name: &str, size: [u32; 2]) {
        if self.images.insert(name.to_owned(), size) != Some(size) {
            self.arrange_again();
        }
    }

    pub fn image_size(&self, name: &str) -> Option<[u32; 2]> {
        self.images.get(name).copied()
    }

    /// Makes everything larger (above 1) or smaller, for players who want that.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(0.5, 3.0);
        self.arrange_again();
    }

    fn arrange_again(&mut self) {
        for screen in &mut self.screens {
            screen.stale = true;
        }
    }

    /// Pixels per unit.
    pub fn scale(&self) -> f32 {
        // A tall window gets what fits its width.
        let [width, height] = self.size;
        let units = (height / UNITS).min(width / UNITS);
        (units * self.zoom).max(0.01)
    }

    /// Opens a screen, or changes one that is open.
    pub fn show(&mut self, name: &str, node: Node, options: Options) {
        let open = self
            .screens
            .iter()
            .position(|s| s.name == name && !s.closed);
        match open {
            Some(place) => {
                let screen = &mut self.screens[place];
                screen.root.describe(node, &mut self.ids);
                screen.stale = true;
                if screen.options.layer != options.layer {
                    let screen = self.screens.remove(place);
                    self.insert(Screen { options, ..screen });
                } else {
                    screen.options = options;
                }
            }
            None => {
                let mut root = Item::root(Node::default(), &mut self.ids);
                root.describe(node, &mut self.ids);
                let focus = first_focus(&root, options.modal);
                self.insert(Screen {
                    name: name.to_owned(),
                    options,
                    busy: Busy {
                        focus,
                        visible: options.modal,
                        ..Busy::default()
                    },
                    root,
                    closed: false,
                    place: None,
                    stale: true,
                });
                if options.modal {
                    // What was held belongs to the screen before.
                    self.held = None;
                    self.dragged = None;
                }
            }
        }
    }

    fn insert(&mut self, screen: Screen) {
        let front = (self.screens.iter()).rposition(|s| s.options.layer <= screen.options.layer);
        self.screens.insert(front.map_or(0, |at| at + 1), screen);
    }

    pub fn close(&mut self, name: &str) {
        for screen in &mut self.screens {
            if screen.name == name && !screen.closed {
                screen.closed = true;
            }
        }
        // Without a way out it is gone at once.
        self.screens.retain_mut(|s| !s.closed || s.root.leave());
    }

    pub fn close_all(&mut self) {
        self.screens.clear();
        self.events.clear();
        self.held = None;
        self.dragged = None;
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.screens.iter().any(|s| s.name == name && !s.closed)
    }

    /// Whether there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.screens.is_empty()
    }

    /// Whether a modal screen has the input, so that the game should not react to it.
    pub fn is_modal(&self) -> bool {
        self.screens.iter().any(|s| s.options.modal && !s.closed)
    }

    /// Whether what the player types goes into a text field.
    pub fn is_typing(&self) -> bool {
        self.focused_field().is_some()
    }

    /// Whether keys and gamepad go to a screen, and not to the game.
    pub fn is_driven(&self) -> bool {
        self.driven().is_some()
    }

    /// Puts a `placed` screen at a point in pixels, or hides it.
    pub fn place(&mut self, name: &str, at: Option<[f32; 2]>) {
        for screen in self.screens.iter_mut().filter(|s| s.name == name) {
            screen.place = at;
        }
    }

    /// The value of a control in a screen by the keys that lead to it, for tests and tools.
    pub fn value(&self, name: &str, key: &str) -> Option<Change> {
        let item = self.item(name, key)?;
        match &item.held {
            Held::Nothing => None,
            Held::On(on) => Some(Change::On(*on)),
            Held::Value(value) => Some(Change::Value(*value)),
            Held::Text(text) => Some(Change::Text(text.clone())),
        }
    }

    /// Where a node is, in pixels: left, top, width and height.
    pub fn rect(&self, name: &str, key: &str) -> Option<[f32; 4]> {
        let item = self.item(name, key)?;
        let [left, top, width, height] = item.rect;
        let forth = item.back.inverse()?;
        let [x, y] = forth.at([left + width / 2.0, top + height / 2.0]);
        let (width, height) = (width * forth.scale(), height * forth.scale());
        Some([x - width / 2.0, y - height / 2.0, width, height])
    }

    /// Every part of a screen, from the back to the front.
    pub fn seen(&self, name: &str) -> Vec<Seen> {
        fn go(item: &Item, out: &mut Vec<Seen>) {
            if item.leaving.is_some() {
                return;
            }
            out.push(Seen {
                key: item.node.key.clone(),
                rect: item.rect,
                place: item.forth,
            });
            item.children.iter().for_each(|child| go(child, out));
        }
        let mut out = Vec::new();
        if let Some(screen) = self.screens.iter().find(|s| s.name == name && !s.closed) {
            go(&screen.root, &mut out);
        }
        out
    }

    /// Texts and controls, the front screen first. A control has the texts in it, so they are not
    /// listed by themselves.
    pub fn shown(&self) -> Vec<Shown> {
        fn text(item: &Item, reader: &Reader, out: &mut String) {
            let part = match (&item.node.kind, &item.held) {
                (Kind::Text(spans), _) => spans.iter().map(|s| reader.show(&s.text)).collect(),
                (_, Held::Text(text)) => text.clone(),
                _ => String::new(),
            };
            if !part.is_empty() && !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&part);
            item.children
                .iter()
                .for_each(|child| text(child, reader, out));
        }
        fn go<'a>(item: &'a Item, out: &mut Vec<&'a Item>) {
            if item.leaving.is_some() {
                return;
            }
            if item.node.reacts() || matches!(item.node.kind, Kind::Text(_)) {
                out.push(item);
            } else {
                item.children.iter().for_each(|child| go(child, out));
            }
        }
        let mut out = Vec::new();
        for screen in self.screens.iter().rev() {
            if screen.closed || (screen.options.placed && screen.place.is_none()) {
                continue;
            }
            let mut items = Vec::new();
            go(&screen.root, &mut items);
            for item in items {
                let [left, top, width, height] = item.rect;
                let at = item.forth.at([left + width / 2.0, top + height / 2.0]);
                let hit = self.under(at, &|item| item.node.reacts());
                let mut words = String::new();
                text(item, &self.words, &mut words);
                out.push(Shown {
                    screen: screen.name.clone(),
                    key: item.node.key.clone(),
                    text: words,
                    at,
                    usable: hit.is_some_and(|(_, id)| id == item.id),
                });
            }
        }
        out
    }

    fn item(&self, name: &str, key: &str) -> Option<&Item> {
        fn find<'a>(item: &'a Item, key: &str) -> Option<&'a Item> {
            if item.node.key.as_deref() == Some(key) {
                return Some(item);
            }
            item.children.iter().find_map(|child| find(child, key))
        }
        let screen = self.screens.iter().find(|s| s.name == name && !s.closed)?;
        find(&screen.root, key)
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Lets `seconds` pass on a screen of `size` pixels.
    pub fn frame(&mut self, seconds: f32, size: [f32; 2]) {
        let seconds = seconds.clamp(0.0, 0.25);
        self.blink = (self.blink + seconds) % 1.0;
        self.texts.next_picture();
        if self.size != size {
            self.size = size;
            self.arrange_again();
        }
        self.repeat(seconds);
        self.hover();
        let scale = self.scale();
        for screen in &mut self.screens {
            let around = Style {
                from_right: self.words.language().is_right_to_left(),
                ..Style::default()
            };
            let moving = screen.root.restyle(&around, &screen.busy, seconds, false);
            // While something moves, a style that takes room may change, too.
            if moving || screen.stale {
                let mut room = Room {
                    fonts: &self.fonts,
                    texts: &mut self.texts,
                    images: &self.images,
                    words: &self.words,
                    scale,
                };
                room.arrange(&mut screen.root, size, screen.options.placed);
                screen.stale = moving;
            }
            let forth = match (screen.options.placed, screen.place) {
                (true, Some([x, y])) => {
                    let [.., width, height] = screen.root.rect;
                    let left = (x - width / 2.0).round();
                    Affine([1.0, 0.0, 0.0, 1.0, left, (y - height).round()])
                }
                _ => Affine::NONE,
            };
            turn(&mut screen.root, forth, scale);
        }
        (self.screens).retain(|s| !s.closed || s.root.leaving.is_some_and(|t| t > 0.0));
    }

    /// What to draw, from back to front.
    pub fn paint(&mut self) -> Paint {
        let mut paint = self.paint_once();
        if self.atlas.full() {
            // Old letters make room for those in use.
            self.atlas.clear();
            paint = self.paint_once();
        }
        let side = self.atlas.side() as f32;
        for quad in paint
            .quads
            .iter_mut()
            .filter(|q| q.source == Source::Letters)
        {
            quad.part = quad.part.map(|pixels| pixels / side);
        }
        paint
    }

    fn paint_once(&mut self) -> Paint {
        let scale = self.scale();
        let mut paint = Paint::default();
        for screen in &self.screens {
            if screen.options.placed && screen.place.is_none() {
                continue;
            }
            let mut brush = crate::paint::Brush {
                paint: &mut paint,
                fonts: &self.fonts,
                atlas: &mut self.atlas,
                texts: &mut self.texts,
                images: &self.images,
                words: &self.words,
                busy: &screen.busy,
                scale,
                blink: self.blink < 0.5,
            };
            brush.item(&screen.root, 1.0, None);
        }
        paint
    }

    pub fn atlas(&self) -> &Atlas {
        &self.atlas
    }

    // Input.

    /// The screens the player can reach, the front one first.
    fn reachable(&self) -> impl Iterator<Item = usize> {
        let modal = (self.screens.iter()).rposition(|s| s.options.modal && !s.closed);
        let open = |&at: &usize| {
            let screen = &self.screens[at];
            !screen.closed && (!screen.options.placed || screen.place.is_some())
        };
        (modal.unwrap_or(0)..self.screens.len()).rev().filter(open)
    }

    /// The front node that `take` wants at a point. The first solid one hides the rest.
    fn under(&self, point: [f32; 2], take: &dyn Fn(&Item) -> bool) -> Option<(usize, u64)> {
        for at in self.reachable() {
            let mut found = Vec::new();
            let root = &self.screens[at].root;
            root.under(point, &|item| take(item) || item.is_solid(), &mut found);
            // A label on a button is part of it: what counts is the first that is wanted among
            // the front node and those that hold it.
            if let Some(front) = found.first() {
                let path = root.path(front.id);
                if let Some(item) = path.iter().rev().find(|item| take(item)) {
                    return Some((at, item.id));
                }
                return None;
            }
        }
        None
    }

    /// The same under the pointer.
    fn pointed(&self, take: &dyn Fn(&Item) -> bool) -> Option<(usize, u64)> {
        self.under(self.pointer?, take)
    }

    fn hover(&mut self) {
        let over = match self.dragged {
            Some(_) => return,
            None => self.pointed(&|item| item.node.reacts() || item.handler(When::Enter).is_some()),
        };
        for at in 0..self.screens.len() {
            let new = over.filter(|(screen, _)| *screen == at).map(|(_, id)| id);
            let screen = &mut self.screens[at];
            if screen.busy.hover != new {
                screen.busy.hover = new;
                if let Some(id) = new {
                    self.tell(at, id, When::Enter, None);
                }
            }
        }
    }

    fn tell(&mut self, screen: usize, id: u64, when: When, change: Option<Change>) {
        let screen = &self.screens[screen];
        if let Some(handler) = screen.root.find(id).and_then(|item| item.handler(when)) {
            self.events.push(Event {
                screen: screen.name.clone(),
                handler,
                when,
                change,
            });
        }
    }

    /// The screen that keys and gamepad go to: the modal one, or one with a field in use.
    fn driven(&self) -> Option<usize> {
        let modal = (self.reachable()).find(|&at| self.screens[at].options.modal);
        modal.or(self.focused_field().map(|(at, _)| at))
    }

    fn focused_field(&self) -> Option<(usize, u64)> {
        self.reachable().find_map(|at| {
            let screen = &self.screens[at];
            let id = screen.busy.focus?;
            let item = screen.root.find(id)?;
            matches!(item.node.kind, Kind::Field { .. }).then_some((at, id))
        })
    }

    /// Takes something the player did. Returns whether a screen used it, so that the game should
    /// not.
    pub fn input(&mut self, input: &Input) -> bool {
        let modal = self.is_modal();
        match input {
            Input::Pointer(at) => {
                self.pointer = Some(*at);
                self.drag();
                self.hover();
                modal || self.dragged.is_some()
            }
            Input::Gone => {
                self.pointer = None;
                self.dragged = None;
                self.held = None;
                for screen in &mut self.screens {
                    screen.busy.pressed = None;
                }
                self.hover();
                false
            }
            Input::Button(true) => self.button_down() || modal,
            Input::Button(false) => self.button_up() || modal,
            Input::Wheel(notches) => self.wheel(*notches) || modal,
            Input::Go(go, true) => {
                self.held = Some((*go, FIRST_REPEAT));
                self.go(*go) || modal
            }
            Input::Go(go, false) => {
                if self.held.is_some_and(|(held, _)| held == *go) {
                    self.held = None;
                }
                modal
            }
            Input::Accept(down) => self.accept(*down) || modal,
            Input::Back => self.back(),
            Input::Text(text) => self.typed(text) || modal,
            Input::Key(key) => self.key(*key) || modal,
        }
    }

    fn repeat(&mut self, seconds: f32) {
        let Some((go, left)) = &mut self.held else {
            return;
        };
        *left -= seconds;
        if *left <= 0.0 {
            *left += REPEAT;
            let go = *go;
            self.go(go);
        }
    }

    fn button_down(&mut self) -> bool {
        let Some((at, id)) = self.pointed(&|item| item.node.reacts()) else {
            // A click beside a field ends typing.
            if let Some((at, _)) = self.focused_field() {
                self.screens[at].busy.focus = None;
            }
            return self.pointed(&Item::is_solid).is_some();
        };
        for (number, screen) in self.screens.iter_mut().enumerate() {
            if number == at {
                screen.busy.focus = Some(id);
                screen.busy.visible = false;
                screen.busy.pressed = Some(id);
            }
        }
        self.blink = 0.0;
        self.dragged = Some(id);
        self.drag();
        self.caret_to_pointer(at, id);
        true
    }

    fn button_up(&mut self) -> bool {
        let Some(id) = self.dragged.take() else {
            return false;
        };
        self.hover();
        let Some(at) = self.screens.iter().position(|s| s.busy.pressed == Some(id)) else {
            return false;
        };
        self.screens[at].busy.pressed = None;
        if self.screens[at].busy.hover == Some(id) {
            self.press(at, id);
        }
        true
    }

    /// A click or the accept button on a node.
    fn press(&mut self, at: usize, id: u64) {
        let screen = &mut self.screens[at];
        let Some(item) = screen.root.find_mut(id) else {
            return;
        };
        if let Held::On(on) = &mut item.held {
            *on = !*on;
            let on = *on;
            self.tell(at, id, When::Change, Some(Change::On(on)));
        }
        self.tell(at, id, When::Press, None);
    }

    /// A slider goes where the pointer is.
    fn drag(&mut self) {
        let (Some(point), Some(id)) = (self.pointer, self.dragged) else {
            return;
        };
        let Some(at) = self.screens.iter().position(|s| s.busy.pressed == Some(id)) else {
            return;
        };
        let Some(item) = self.screens[at].root.find(id) else {
            return;
        };
        if let Kind::Slider { min, max, .. } = item.node.kind {
            let [left, _, width, height] = item.rect;
            let [x, _] = item.back.at(point);
            // The knob is as wide as the slider is high, and stays inside.
            let part = (x - left - height / 2.0) / (width - height).max(1.0);
            let part = if item.style.turned() {
                1.0 - part
            } else {
                part
            };
            self.slide(at, id, min + (max - min) * part.clamp(0.0, 1.0));
        }
    }

    fn slide(&mut self, at: usize, id: u64, to: f32) {
        let Some(item) = self.screens[at].root.find_mut(id) else {
            return;
        };
        let Kind::Slider { min, max, step, .. } = item.node.kind else {
            return;
        };
        let to = match step {
            step if step > 0.0 => min + ((to - min) / step).round() * step,
            _ => to,
        };
        let to = to.max(min).min(max);
        if item.held != Held::Value(to) {
            item.held = Held::Value(to);
            self.tell(at, id, When::Change, Some(Change::Value(to)));
        }
    }

    fn wheel(&mut self, notches: f32) -> bool {
        let scrolls = |item: &Item| matches!(item.node.kind, Kind::Scroll { .. });
        let far = notches * NOTCH * self.scale();
        let Some((at, id)) = self.pointed(&scrolls) else {
            return self.pointed(&Item::is_solid).is_some();
        };
        if let Some(item) = self.screens[at].root.find_mut(id) {
            item.scroll_to = (item.scroll_to - far).clamp(0.0, item.scroll_most);
        }
        true
    }

    fn accept(&mut self, down: bool) -> bool {
        let Some(at) = self.driven() else {
            return false;
        };
        let busy = &mut self.screens[at].busy;
        if down {
            busy.visible = true;
            busy.pressed = busy.focus;
        } else if let Some(id) = busy.pressed.take()
            && busy.focus == Some(id)
        {
            self.press(at, id);
        }
        true
    }

    /// Without a node that listens, the way back is up to the game, even from a modal screen.
    fn back(&mut self) -> bool {
        let Some(at) = self.driven() else {
            return false;
        };
        let focus = self.screens[at].busy.focus;
        let root = &self.screens[at].root;
        let path = focus.map_or_else(|| vec![root], |id| root.path(id));
        let listens = |item: &&&Item| item.handler(When::Back).is_some();
        let id = path.iter().rev().find(listens).map(|item| item.id);
        if let Some(id) = id {
            self.tell(at, id, When::Back, None);
            return true;
        }
        // It ends typing.
        let typing = self.focused_field().is_some() && !self.screens[at].options.modal;
        if typing {
            self.screens[at].busy.focus = None;
        }
        typing
    }

    /// Moves the focus, or the slider that has it.
    fn go(&mut self, go: Go) -> bool {
        let Some(at) = self.driven() else {
            return false;
        };
        let screen = &self.screens[at];
        let mut usable = Vec::new();
        screen.root.usable(&mut usable);
        let now = screen.busy.focus;
        let now = usable.iter().position(|item| Some(item.id) == now);
        if let (Some(now), Go::Left | Go::Right) = (now, go)
            && let Kind::Slider { min, max, step, .. } = usable[now].node.kind
            && let Held::Value(value) = usable[now].held
        {
            let step = if step > 0.0 { step } else { (max - min) / 20.0 };
            let back = (go == Go::Left) != usable[now].style.turned();
            let to = if back { value - step } else { value + step };
            let id = usable[now].id;
            self.screens[at].busy.visible = true;
            self.slide(at, id, to);
            return true;
        }
        let count = usable.len();
        let next = match (now, go) {
            _ if count == 0 => None,
            (None, _) => Some(0),
            (Some(now), Go::Next) => Some((now + 1) % count),
            (Some(now), Go::Previous) => Some((now + count - 1) % count),
            (Some(now), go) => beside(&usable, now, go),
        };
        let next = next.map(|next| usable[next].id);
        let busy = &mut self.screens[at].busy;
        busy.visible = true;
        if let Some(id) = next.filter(|&id| busy.focus != Some(id)) {
            busy.focus = Some(id);
            busy.pressed = None;
            self.blink = 0.0;
            bring_into_view(&mut self.screens[at].root, id);
            self.tell(at, id, When::Enter, None);
        }
        true
    }

    /// Changes the text of the field in use. `None` if there is none.
    fn edit(&mut self, change: impl FnOnce(&mut String, &mut usize, usize)) -> Option<()> {
        let (at, id) = self.focused_field()?;
        let item = self.screens[at].root.find_mut(id)?;
        let Kind::Field { limit, .. } = item.node.kind else {
            return None;
        };
        let Held::Text(text) = &mut item.held else {
            return None;
        };
        let before = text.clone();
        change(text, &mut item.caret, limit);
        self.blink = 0.0;
        if *text != before {
            let text = text.clone();
            self.tell(at, id, When::Change, Some(Change::Text(text)));
        }
        // The text may be longer or shorter now.
        self.screens[at].stale = true;
        Some(())
    }

    fn typed(&mut self, typed: &str) -> bool {
        self.edit(|text, caret, limit| {
            let room = limit.saturating_sub(text.chars().count());
            let new = typed.chars().filter(|c| !c.is_control()).take(room);
            let new: String = new.collect();
            text.insert_str(*caret, &new);
            *caret += new.len();
        })
        .is_some()
    }

    fn key(&mut self, key: Key) -> bool {
        if key == Key::Enter {
            let Some((at, id)) = self.focused_field() else {
                return false;
            };
            let change = match self.screens[at].root.find(id).map(|item| &item.held) {
                Some(Held::Text(text)) => Some(Change::Text(text.clone())),
                _ => None,
            };
            self.tell(at, id, When::Submit, change);
            return true;
        }
        self.edit(|text, caret, _| {
            // The letters of a text that runs to the left follow each other to the left.
            let key = match (::text::bidi::paragraph_level(text), key) {
                (1, Key::Left) => Key::Right,
                (1, Key::Right) => Key::Left,
                _ => key,
            };
            let before = |at: usize| text[..at].char_indices().next_back().map(|(i, _)| i);
            let after = |at: usize| text[at..].chars().next().map(|c| at + c.len_utf8());
            match key {
                Key::Left => *caret = before(*caret).unwrap_or(0),
                Key::Right => *caret = after(*caret).unwrap_or(text.len()),
                Key::Home => *caret = 0,
                Key::End => *caret = text.len(),
                Key::Backspace => {
                    if let Some(at) = before(*caret) {
                        text.remove(at);
                        *caret = at;
                    }
                }
                Key::Delete if *caret < text.len() => {
                    text.remove(*caret);
                }
                Key::Delete | Key::Enter => {}
            }
        })
        .is_some()
    }

    fn caret_to_pointer(&mut self, at: usize, id: u64) {
        let (Some(point), scale) = (self.pointer, self.scale()) else {
            return;
        };
        let Some(item) = self.screens[at].root.find(id) else {
            return;
        };
        let Held::Text(typed) = &item.held else {
            return;
        };
        let [x, _] = item.back.at(point);
        let [left, _, right, _] = item.style.padding_seen();
        let edge = |side: f32| (side + item.style.border) * scale;
        let width = item.rect[2] - edge(left) - edge(right);
        let from = (&self.fonts, &self.words);
        let places = caret_places(from, &mut self.texts, item, scale);
        let long = places.iter().map(|p| p.1).fold(0.0, f32::max);
        let caret = caret_at(&places, item.caret);
        let thick = caret_width(scale);
        let shift = field_shift(item, Some(caret), (width, long), thick);
        let x = x - item.rect[0] - edge(left) - shift;
        // The first place whose middle to the next one is behind the pointer.
        let near =
            |a: &&(usize, f32), b: &&(usize, f32)| (a.1 - x).abs().total_cmp(&(b.1 - x).abs());
        let best = places.iter().min_by(near).map_or(typed.len(), |p| p.0);
        if let Some(item) = self.screens[at].root.find_mut(id) {
            item.caret = best;
        }
    }
}

/// The node that asks for the focus. A modal screen starts at its first one otherwise.
fn first_focus(root: &Item, modal: bool) -> Option<u64> {
    let mut usable = Vec::new();
    root.usable(&mut usable);
    let wanted = usable.iter().find(|item| item.node.focus);
    let first = usable.first().filter(|_| modal);
    wanted.or(first).map(|item| item.id)
}

/// Works out where each node is after all moves and turns of those that hold it.
fn turn(item: &mut Item, outer: Affine, scale: f32) {
    let [left, top, width, height] = item.rect;
    let middle = [left + width / 2.0, top + height / 2.0];
    let look = &item.shown;
    let mut offset = look.offset.map(|v| v * scale);
    if item.style.in_turned {
        offset[0] = -offset[0];
    }
    let forth = match (look.scale, look.rotate, offset) {
        (1.0, 0.0, [0.0, 0.0]) => outer,
        (size, degrees, offset) => outer.after(Affine::around(middle, size, degrees, offset)),
    };
    // Nothing can be hit in a node of no size.
    item.back = (forth.inverse()).unwrap_or(Affine([0.0, 0.0, 0.0, 0.0, f32::MIN, f32::MIN]));
    item.forth = forth;
    for child in &mut item.children {
        turn(child, forth, scale);
    }
}

fn middle(item: &Item) -> [f32; 2] {
    let [left, top, width, height] = item.rect;
    item.forth.at([left + width / 2.0, top + height / 2.0])
}

/// The nearest one in a direction, or the farthest on the other side if there is none.
fn beside(usable: &[&Item], now: usize, go: Go) -> Option<usize> {
    let (axis, sign) = match go {
        Go::Left => (0, -1.0),
        Go::Right => (0, 1.0),
        Go::Up => (1, -1.0),
        _ => (1, 1.0),
    };
    let here = middle(usable[now]);
    let half = |item: &Item, axis: usize| item.rect[axis + 2] * item.forth.scale() / 2.0;
    let mut best: Option<(f32, usize)> = None;
    let mut last: Option<(f32, usize)> = None;
    for (index, item) in usable.iter().enumerate().filter(|(i, _)| *i != now) {
        let there = middle(item);
        let along = (there[axis] - here[axis]) * sign;
        let aside = (there[1 - axis] - here[1 - axis]).abs();
        // Those that lie side by side with it, and not those that overlap in the way.
        let gap = (aside - half(item, 1 - axis) - half(usable[now], 1 - axis)).max(0.0);
        let cost = |along: f32| along + aside * 0.3 + gap * 4.0;
        if along > half(usable[now], axis) * 0.5 {
            if best.is_none_or(|(least, _)| cost(along) < least) {
                best = Some((cost(along), index));
            }
        } else if along < 0.0 && gap == 0.0 {
            // The far end, for going around.
            let cost = along + aside * 0.3;
            if last.is_none_or(|(least, _)| cost < least) {
                last = Some((cost, index));
            }
        }
    }
    best.or(last).map(|(_, index)| index)
}

/// Scrolls so that a node can be seen.
fn bring_into_view(item: &mut Item, id: u64) -> Option<[f32; 4]> {
    let found = match item.id == id {
        true => return Some(item.rect),
        false => (item.children.iter_mut()).find_map(|child| bring_into_view(child, id))?,
    };
    if let Kind::Scroll { across } = item.node.kind {
        let side = usize::from(!across);
        let (start, length) = (item.rect[side], item.rect[side + 2]);
        // Where it is when nothing is scrolled, from the side where the content starts.
        let near = match across && item.style.turned() {
            true => start + length - found[side] - found[side + 2],
            false => found[side] - start,
        };
        let from = near + item.scroll.round();
        let to = from + found[side + 2];
        // Some of the neighbour shows that there is more.
        let edge = (length * 0.15).min(found[side + 2]);
        let low = to + edge - length;
        let high = from - edge;
        item.scroll_to = (item.scroll_to.max(low))
            .min(high)
            .clamp(0.0, item.scroll_most);
    }
    Some(found)
}
