//! One screen as it is now: its nodes with what the player did to them and how far changes are.

use std::cell::OnceCell;
use std::rc::Rc;

use taffy::NodeId;
use words::Reader;

use crate::layout::{Written, text_of};
use crate::node::{Kind, Node, State, When};
use crate::style::{Look, Style};
use crate::value::Color;

/// What the player changed on a control. A game sees it in events, and a new description of the
/// screen only wins when it says something else than the one before.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Held {
    #[default]
    Nothing,
    On(bool),
    Value(f32),
    Text(String),
}

/// A node on the screen.
#[derive(Debug)]
pub(crate) struct Item {
    /// Different from all others, and the same as long as it is there.
    pub id: u64,
    /// As the game described it, without its children.
    pub node: Node,
    pub children: Vec<Item>,
    pub held: Held,
    /// Byte in the text of a field.
    pub caret: usize,
    /// With the properties of its current states.
    pub style: Style,
    /// The look now, the one it started from, and seconds since.
    pub shown: Look,
    from: Look,
    since: f32,
    /// Seconds it still has when the game took it away.
    pub leaving: Option<f32>,
    /// Pixels: left, top, width and height, without what `offset`, `scale` and `rotate` do.
    pub rect: [f32; 4],
    /// How far a scrolling box is, where it is going, and how far it can go.
    pub scroll: f32,
    pub scroll_to: f32,
    pub scroll_most: f32,
    /// From `rect` to the screen, and back for the pointer.
    pub forth: Affine,
    pub back: Affine,
    /// The place in the tree of its screen that finds room for it, and the number of that tree.
    pub stands: Option<(u32, NodeId)>,
    /// Whether it may need other room than at that time.
    pub changed: bool,
    /// The text it shows, once somebody has asked.
    written: OnceCell<Option<Rc<Written>>>,
}

/// `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine(pub [f32; 6]);

impl Affine {
    pub const NONE: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// What `self` does after `first`.
    pub fn after(self, first: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [p, q, r, s, t, u] = first.0;
        Self([
            a * p + c * q,
            b * p + d * q,
            a * r + c * s,
            b * r + d * s,
            a * t + c * u + e,
            b * t + d * u + f,
        ])
    }

    /// Sizes and turns around `middle`, then moves.
    pub fn around(middle: [f32; 2], scale: f32, degrees: f32, offset: [f32; 2]) -> Self {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (sin, cos) = (sin * scale, cos * scale);
        let [x, y] = middle;
        Self([
            cos,
            sin,
            -sin,
            cos,
            x - cos * x + sin * y + offset[0],
            y - sin * x - cos * y + offset[1],
        ])
    }

    pub fn at(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, e, f] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }

    /// `None` when everything is squeezed into nothing.
    pub fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let size = a * d - b * c;
        if size.abs() < 1e-12 {
            return None;
        }
        let [a, b, c, d] = [d / size, -b / size, -c / size, a / size];
        Some(Self([a, b, c, d, -(a * e + c * f), -(b * e + d * f)]))
    }

    /// How much larger things get.
    pub fn scale(self) -> f32 {
        let [a, b, c, d, ..] = self.0;
        (a * d - b * c).abs().sqrt()
    }
}

/// Which nodes the player is busy with.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Busy {
    pub hover: Option<u64>,
    pub focus: Option<u64>,
    /// The focus shows only when it is moved with keys or a gamepad.
    pub visible: bool,
    pub pressed: Option<u64>,
}

impl Item {
    fn new(node: Node, ids: &mut u64) -> Self {
        *ids += 1;
        let style = Style::default();
        let look = style.look();
        let mut item = Self {
            id: *ids,
            node: Node::default(),
            children: Vec::new(),
            held: Held::Nothing,
            caret: 0,
            style,
            shown: look,
            from: look,
            // Marks one that was not shown yet.
            since: -1.0,
            leaving: None,
            rect: [0.0; 4],
            scroll: 0.0,
            scroll_to: 0.0,
            scroll_most: 0.0,
            forth: Affine::NONE,
            back: Affine::NONE,
            stands: None,
            changed: true,
            written: OnceCell::new(),
        };
        item.describe(node, ids);
        item
    }

    pub fn root(node: Node, ids: &mut u64) -> Self {
        Self::new(node, ids)
    }

    /// Takes a new description. Nodes that are still in it go on as they are. Returns whether
    /// anything about how they look or lie can be different now.
    pub fn describe(&mut self, mut node: Node, ids: &mut u64) -> bool {
        let children = std::mem::take(&mut node.children);
        let mut new = !self.node.looks_like(&node);
        if new {
            self.change();
        }
        match (&node.kind, &self.node.kind) {
            (Kind::Toggle { on }, old) if node.kind != *old => self.held = Held::On(*on),
            (
                Kind::Slider {
                    value, min, max, ..
                },
                old,
            ) => {
                let same = matches!(old, Kind::Slider { value: v, .. } if v == value);
                let value = match self.held {
                    Held::Value(held) if same => held,
                    _ => *value,
                };
                self.held = Held::Value(value.max(*min).min(*max));
            }
            (Kind::Field { text, .. }, old) if !matches!(old, Kind::Field { text: t, .. } if t == text) =>
            {
                self.caret = text.len();
                self.held = Held::Text(text.clone());
            }
            _ => {}
        }
        self.node = node;

        let same = |item: &Item, child: &Node| {
            item.leaving.is_none()
                && item.node.key == child.key
                && std::mem::discriminant(&item.node.kind) == std::mem::discriminant(&child.kind)
        };
        // Most of the time nobody comes or goes.
        let pairs = || self.children.iter().zip(&children);
        if self.children.len() == children.len() && pairs().all(|(item, child)| same(item, child)) {
            for (item, child) in self.children.iter_mut().zip(children) {
                new |= item.describe(child, ids);
            }
            return new;
        }

        self.changed = true;
        let old = std::mem::take(&mut self.children);
        let order: Vec<u64> = old.iter().map(|item| item.id).collect();
        let mut old: Vec<Option<Item>> = old.into_iter().map(Some).collect();
        // All without a key before this place are taken.
        let mut next = 0;
        for child in children {
            let found = match child.key {
                Some(_) => (old.iter()).position(|i| i.as_ref().is_some_and(|i| same(i, &child))),
                None => {
                    let plain = |item: &Option<Item>| {
                        let item = item.as_ref();
                        item.is_some_and(|i| i.leaving.is_none() && i.node.key.is_none())
                    };
                    while old.get(next).is_some_and(|item| !plain(item)) {
                        next += 1;
                    }
                    let first = old.get(next).and_then(Option::as_ref);
                    first.filter(|item| same(item, &child)).map(|_| next)
                }
            };
            let known = found.and_then(|found| old[found].take());
            let mut item = known.unwrap_or_else(|| Self::new(Node::default(), ids));
            item.describe(child, ids);
            self.children.push(item);
        }
        // Those that take their time to leave stay behind the one they followed.
        for mut item in old.into_iter().flatten() {
            if item.leave() {
                let before = order.iter().take_while(|id| **id != item.id).last();
                let place = before.and_then(|id| self.children.iter().position(|c| c.id == *id));
                self.children.insert(place.map_or(0, |at| at + 1), item);
            }
        }
        true
    }

    /// Works out again what it shows and how much room it needs.
    pub fn change(&mut self) {
        self.changed = true;
        self.written.take();
    }

    /// The same for all that is in it.
    pub fn change_all(&mut self) {
        self.change();
        self.children.iter_mut().for_each(Self::change_all);
    }

    /// The text it shows in the language of the player. `None` for nodes without text.
    pub fn written(&self, words: &Reader) -> Option<&Rc<Written>> {
        let text = || text_of(self, words).map(Rc::new);
        self.written.get_or_init(text).as_ref()
    }

    /// Starts to go away. `false` if there is nothing to see of that.
    pub fn leave(&mut self) -> bool {
        if self.leaving.is_none() && !self.node.leave.is_empty() && self.style.transition > 0.0 {
            self.leaving = Some(self.style.transition);
        }
        self.leaving.is_some()
    }

    pub fn is_checked(&self) -> bool {
        self.held == Held::On(true)
    }

    /// Brings styles and looks up to date after `seconds`, and after `rested` more before them in
    /// which nothing happened. Returns whether something is moving.
    pub fn restyle(
        &mut self,
        outer: &Style,
        busy: &Busy,
        [seconds, rested]: [f32; 2],
        off: bool,
    ) -> bool {
        let off = off || self.node.disabled;
        let mut style = Style::below(outer);
        style.apply(&self.node.props);
        for (state, props) in &self.node.states {
            let here = |id: Option<u64>| id == Some(self.id) && !off;
            let on = match state {
                State::Hover => here(busy.hover),
                State::Focused => here(busy.focus) && busy.visible,
                State::Pressed => here(busy.pressed),
                State::Checked => self.is_checked(),
                State::Disabled => self.node.disabled,
            };
            if on {
                style.apply(props);
            }
        }
        if self.leaving.is_some() {
            style.apply(&self.node.leave);
        }
        let look = style.look();
        if self.since < 0.0 {
            // New here.
            let mut first = style.clone();
            first.apply(&self.node.enter);
            self.from = first.look();
            self.shown = self.from;
            self.since = 0.0;
        } else if look != self.style.look() {
            self.from = self.shown;
            self.since = 0.0;
        } else {
            self.since += seconds + rested;
        }
        let part = match style.transition {
            time if time > 0.0 && self.since < time => style.ease.at(self.since / time),
            _ => 1.0,
        };
        self.shown = match part {
            1.0 => look,
            part => Look::between(&self.from, &look, part),
        };
        let mut moving = self.since < style.transition;
        if let Some(left) = &mut self.leaving {
            *left -= seconds;
            moving = true;
        }
        let way = self.scroll_to.clamp(0.0, self.scroll_most) - self.scroll;
        if way.abs() > 0.5 {
            self.scroll += way * (1.0 - (-seconds * 18.0).exp());
            moving = true;
        } else {
            self.scroll += way;
        }
        if self.style != style {
            self.change();
            self.style = style;
        }
        for child in &mut self.children {
            moving |= child.restyle(&self.style, busy, [seconds, rested], off);
        }
        let count = self.children.len();
        self.children.retain(|c| c.leaving.is_none_or(|t| t > 0.0));
        self.changed |= self.children.len() != count;
        moving
    }

    pub fn find(&self, id: u64) -> Option<&Self> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(id))
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut Self> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter_mut().find_map(|c| c.find_mut(id))
    }

    /// From the top down to the node, which is the last one.
    pub fn path(&self, id: u64) -> Vec<&Self> {
        if self.id == id {
            return vec![self];
        }
        for child in &self.children {
            let mut path = child.path(id);
            if !path.is_empty() {
                path.insert(0, self);
                return path;
            }
        }
        Vec::new()
    }

    /// All that can be used now, in reading order.
    pub fn usable<'a>(&'a self, out: &mut Vec<&'a Self>) {
        if self.node.disabled || self.leaving.is_some() {
            return;
        }
        if self.node.reacts() {
            out.push(self);
        }
        for child in &self.children {
            child.usable(out);
        }
    }

    /// The nodes under a point that `take` wants, the front one first.
    pub fn under<'a>(
        &'a self,
        point: [f32; 2],
        take: &dyn Fn(&Self) -> bool,
        out: &mut Vec<&'a Self>,
    ) {
        if self.leaving.is_some() || self.node.disabled {
            return;
        }
        let [x, y] = self.back.at(point);
        let [left, top, width, height] = self.rect;
        let inside = (left..left + width).contains(&x) && (top..top + height).contains(&y);
        if !inside && (self.style.clip || matches!(self.node.kind, Kind::Scroll { .. })) {
            return;
        }
        for child in self.children.iter().rev() {
            child.under(point, take, out);
        }
        if inside && take(self) {
            out.push(self);
        }
    }

    /// Whether the pointer cannot get past it.
    pub fn is_solid(&self) -> bool {
        let seen = |c: Color| c[3] > 0.0;
        let fill = self.style.background;
        !self.style.through
            && (self.node.reacts()
                || seen(fill.from)
                || seen(fill.to)
                || matches!(self.node.kind, Kind::Image { .. } | Kind::Scroll { .. }))
    }

    pub fn handler(&self, when: When) -> Option<u64> {
        self.node.handler(when)
    }
}
