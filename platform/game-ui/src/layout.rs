//! Finds a place for every node, with the rules of CSS flex boxes and grids.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use taffy::prelude::*;
use taffy::{Direction, Overflow, Point, TaffyError, compute_leaf_layout};
use text::layout::TextLayout;
use words::Reader;

use crate::fonts::Fonts;
use crate::node::{Fit, Kind};
use crate::screen::{Held, Item};
use crate::style::{Align, Justify, Style, TextStyle, turn_sides};

/// Texts that are laid out already. Most stay the same from one picture to the next.
#[derive(Default)]
pub(crate) struct Texts {
    known: HashMap<Key, (Rc<TextLayout>, u32)>,
    now: u32,
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    /// Length, font, size, weight and slant of each piece.
    spans: Vec<(usize, String, u32, u16, bool)>,
    scale: u32,
    width: u32,
}

/// Layouts that were not used for this many pictures are forgotten.
const OLD: u32 = 120;

impl Texts {
    pub fn next_picture(&mut self) {
        self.now += 1;
        if self.now.is_multiple_of(OLD) {
            let now = self.now;
            self.known.retain(|_, (_, used)| now - *used < OLD);
        }
    }

    pub fn clear(&mut self) {
        self.known.clear();
    }

    pub fn lay_out(
        &mut self,
        fonts: &Fonts,
        text: &str,
        spans: &[(usize, TextStyle)],
        scale: f32,
        width: f32,
    ) -> Rc<TextLayout> {
        let look = |(length, s): &(usize, TextStyle)| {
            let size = s.size.to_bits();
            (*length, s.font.clone(), size, s.weight, s.italic)
        };
        let key = Key {
            text: text.to_owned(),
            spans: spans.iter().map(look).collect(),
            scale: scale.to_bits(),
            width: width.to_bits(),
        };
        let now = self.now;
        let (layout, used) = self.known.entry(key).or_insert_with(|| {
            let spans: Vec<_> = spans
                .iter()
                .map(|(length, style)| (*length, style))
                .collect();
            (Rc::new(fonts.lay_out(text, &spans, scale, width)), now)
        });
        *used = now;
        layout.clone()
    }
}

/// The text of a node in pieces: their length and look.
#[derive(Debug, Default)]
pub(crate) struct Written {
    pub text: String,
    pub spans: Vec<(usize, TextStyle)>,
    /// How it was laid out, by pixels per unit and width.
    laid: RefCell<Vec<Laid>>,
}

type Laid = ([u32; 2], Rc<TextLayout>);

/// More widths than anybody asks for while a screen finds room for everything.
const WIDTHS: usize = 8;

impl Written {
    fn new(text: String, spans: Vec<(usize, TextStyle)>) -> Self {
        Self {
            text,
            spans,
            laid: RefCell::default(),
        }
    }

    pub fn lay_out(
        &self,
        fonts: &Fonts,
        texts: &mut Texts,
        scale: f32,
        width: f32,
    ) -> Rc<TextLayout> {
        let key = [scale, width].map(f32::to_bits);
        let mut laid = self.laid.borrow_mut();
        if let Some((_, layout)) = laid.iter().find(|(known, _)| *known == key) {
            return layout.clone();
        }
        let layout = texts.lay_out(fonts, &self.text, &self.spans, scale, width);
        if laid.len() == WIDTHS {
            laid.remove(0);
        }
        laid.push((key, layout.clone()));
        layout
    }

    /// Whether it takes the same room as another one.
    fn is_as_wide_as(&self, other: &Self) -> bool {
        let size = |(length, s): &(usize, TextStyle)| (*length, s.size, s.weight, s.italic);
        let same = |a, b| size(a) == size(b) && a.1.font == b.1.font;
        self.text == other.text
            && self.spans.len() == other.spans.len()
            && self.spans.iter().zip(&other.spans).all(|(a, b)| same(a, b))
    }
}

/// The text a node shows in the language of the player. `None` for nodes without text.
pub(crate) fn text_of(item: &Item, words: &Reader) -> Option<Written> {
    let style = &item.style.text;
    match &item.node.kind {
        Kind::Text(spans) => {
            let mut text = String::new();
            let mut pieces = Vec::new();
            for span in spans {
                let mut own = Style::below(&item.style);
                own.apply(&span.props);
                let shown = words.show(&span.text);
                text.push_str(&shown);
                pieces.push((shown.len(), own.text));
            }
            Some(Written::new(text, pieces))
        }
        Kind::Field { hint, secret, .. } => {
            let typed = match &item.held {
                Held::Text(typed) => typed.as_str(),
                _ => "",
            };
            let text = match (typed.is_empty(), secret) {
                (true, _) => words.show(hint).into_owned(),
                (false, true) => "•".repeat(typed.chars().count()),
                (false, false) => typed.to_owned(),
            };
            let pieces = vec![(text.len(), style.clone())];
            Some(Written::new(text, pieces))
        }
        _ => None,
    }
}

/// What a leaf needs to say how large it wants to be.
enum Leaf {
    Text {
        text: Rc<Written>,
        wrap: bool,
        /// A field keeps the height of a line and does not grow with its text.
        field: bool,
    },
    Image([f32; 2]),
}

impl Leaf {
    fn is_as_large_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(a), Self::Image(b)) => a == b,
            (
                Self::Text { text, wrap, field },
                Self::Text {
                    text: other,
                    wrap: other_wrap,
                    field: other_field,
                },
            ) => (wrap, field) == (other_wrap, other_field) && text.is_as_wide_as(other),
            _ => false,
        }
    }
}

/// What finds room for the nodes of a screen. It stays from one picture to the next, and works out
/// again only what something in it changes.
pub(crate) struct Tree {
    nodes: TaffyTree<Leaf>,
    /// Goes up when all nodes go.
    number: u32,
    /// The box as large as the screen that the root lies in.
    outer: Option<NodeId>,
    /// How many nodes had an item last time.
    used: usize,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            nodes: TaffyTree::new(),
            number: 0,
            outer: None,
            used: 0,
        }
    }
}

impl Tree {
    /// Starts over.
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.number += 1;
        self.outer = None;
    }

    /// Makes a node, or changes one where it is different.
    fn put(
        &mut self,
        known: Option<NodeId>,
        style: taffy::Style,
        leaf: Option<Leaf>,
        children: &[NodeId],
    ) -> Result<NodeId, TaffyError> {
        let nodes = &mut self.nodes;
        let Some(id) = known else {
            return match leaf {
                Some(leaf) => nodes.new_leaf_with_context(style, leaf),
                None => nodes.new_with_children(style, children),
            };
        };
        if *nodes.style(id)? != style {
            nodes.set_style(id, style)?;
        }
        let same = match (nodes.get_node_context(id), &leaf) {
            (None, None) => true,
            (Some(old), Some(new)) => old.is_as_large_as(new),
            _ => false,
        };
        if !same {
            nodes.set_node_context(id, leaf)?;
        }
        if nodes.children(id)? != children {
            nodes.set_children(id, children)?;
        }
        Ok(id)
    }
}

/// Pixels of each picture.
pub(crate) type Images = HashMap<String, [u32; 2]>;

pub(crate) struct Room<'a> {
    pub fonts: &'a Fonts,
    pub texts: &'a mut Texts,
    pub images: &'a Images,
    pub words: &'a Reader,
    /// Pixels per unit.
    pub scale: f32,
}

impl Room<'_> {
    /// Lays out a screen in `size` pixels. A `loose` one takes only the room it needs.
    pub fn arrange(&mut self, tree: &mut Tree, root: &mut Item, size: [f32; 2], loose: bool) {
        // Nodes of what is gone stay until there are many.
        if tree.nodes.total_node_count() > 2 * tree.used + 16 {
            tree.clear();
        }
        if self.try_arrange(tree, root, size, loose).is_err() {
            tree.clear();
        }
    }

    fn try_arrange(
        &mut self,
        tree: &mut Tree,
        root: &mut Item,
        size: [f32; 2],
        loose: bool,
    ) -> Result<(), TaffyError> {
        tree.used = 1;
        let top = self.add(tree, root, (&Kind::Column, false), !loose)?;
        // The root lies in a box as large as the screen, so that shares have something to be of.
        let fill = |side| {
            if loose {
                Dimension::auto()
            } else {
                length(side)
            }
        };
        let around = taffy::Style {
            size: Size {
                width: fill(size[0]),
                height: fill(size[1]),
            },
            align_items: if loose {
                AlignItems::START
            } else {
                AlignItems::STRETCH
            },
            ..Default::default()
        };
        let outer = tree.put(tree.outer, around, None, &[top])?;
        tree.outer = Some(outer);
        let space = Size {
            width: AvailableSpace::Definite(size[0]),
            height: AvailableSpace::Definite(size[1]),
        };
        let (fonts, scale) = (self.fonts, self.scale);
        let texts = &mut *self.texts;
        let nodes = &mut tree.nodes;
        nodes.compute_layout_with_measure(outer, space, |input, _, leaf, style| {
            let size = |known, room| match &leaf {
                Some(leaf) => measure(leaf, known, room, (fonts, &mut *texts, scale)),
                None => Size::ZERO,
            };
            compute_leaf_layout(input, style, |_, _| 0.0, size)
        })?;
        place(nodes, root, [0.0; 2]);
        Ok(())
    }

    /// Brings the node of an item up to date, and those of all that is in it. `parent` says whether
    /// the item it is in has changed. The `whole` screen is the root's if it has no size of its own.
    fn add(
        &self,
        tree: &mut Tree,
        item: &mut Item,
        (parent, other): (&Kind, bool),
        whole: bool,
    ) -> Result<NodeId, TaffyError> {
        tree.used += 1;
        let known = item.stands.filter(|(number, _)| *number == tree.number);
        let known = known.map(|(_, id)| id);
        let changed = item.changed || known.is_none();
        // How something lies in its parent is a matter of both.
        let leaf = is_leaf(&item.node.kind);
        if !leaf {
            for child in &mut item.children {
                self.add(tree, child, (&item.node.kind, changed), false)?;
            }
        }
        if let Some(id) = known.filter(|_| !(changed || other)) {
            return Ok(id);
        }
        let mut style = self.style(item);
        match parent {
            Kind::Stack if item.style.at.is_none() => {
                style.grid_row = line(1);
                style.grid_column = line(1);
            }
            // They go out of view instead of getting smaller.
            Kind::Scroll { .. } => style.flex_shrink = 0.0,
            _ => {}
        }
        if whole {
            for side in [&mut style.size.width, &mut style.size.height] {
                if side.is_auto() {
                    *side = percent(1.0);
                }
            }
        }
        let children = item.children.iter().filter(|_| !leaf);
        let children: Vec<NodeId> = children.filter_map(|c| Some(c.stands?.1)).collect();
        let content = match &item.node.kind {
            Kind::Image { asset, part, .. } => {
                let [width, height] = self.images.get(asset).copied().unwrap_or([0; 2]);
                let share = [width as f32 * part[2], height as f32 * part[3]];
                Some(Leaf::Image(share.map(|side| side * self.scale)))
            }
            Kind::Field { .. } | Kind::Text(_) => item.written(self.words).map(|text| Leaf::Text {
                text: text.clone(),
                wrap: item.style.text_wrap,
                field: matches!(item.node.kind, Kind::Field { .. }),
            }),
            _ => None,
        };
        let id = tree.put(known, style, content, &children)?;
        item.stands = Some((tree.number, id));
        item.changed = false;
        Ok(id)
    }

    fn style(&self, item: &Item) -> taffy::Style {
        use crate::style::Size as Length;
        let style = &item.style;
        let scale = self.scale;
        let size = |size: Length| match size {
            Length::Auto => Dimension::auto(),
            Length::Units(v) => length(v * scale),
            Length::Share(v) => percent(v),
        };
        let edge = |size: Option<Length>| match size {
            None | Some(Length::Auto) => LengthPercentageAuto::auto(),
            Some(Length::Units(v)) => length(v * scale),
            Some(Length::Share(v)) => percent(v),
        };
        let sides = |[left, top, right, bottom]: [f32; 4]| Rect {
            left: length(left * scale),
            top: length(top * scale),
            right: length(right * scale),
            bottom: length(bottom * scale),
        };
        let (display, direction, columns) = match item.node.kind {
            Kind::Row | Kind::Scroll { across: true } => (Display::Flex, FlexDirection::Row, 0),
            Kind::Stack => (Display::Grid, FlexDirection::Row, 1),
            Kind::Grid(columns) => (Display::Grid, FlexDirection::Row, columns.max(1)),
            _ => (Display::Flex, FlexDirection::Column, 0),
        };
        let align = |align: Align| match align {
            Align::Stretch => AlignItems::STRETCH,
            Align::Start => AlignItems::START,
            Align::Center => AlignItems::CENTER,
            Align::End => AlignItems::END,
            Align::Baseline => AlignItems::BASELINE,
        };
        let justify = match style.justify {
            Justify::Start => JustifyContent::START,
            Justify::Center => JustifyContent::CENTER,
            Justify::End => JustifyContent::END,
            Justify::Between => JustifyContent::SPACE_BETWEEN,
            Justify::Around => JustifyContent::SPACE_AROUND,
            Justify::Evenly => JustifyContent::SPACE_EVENLY,
        };
        let stack = item.node.kind == Kind::Stack;
        let mut out = taffy::Style {
            // Parts that lie freely are placed in the part they are in, never in
            // one further up.
            position: Position::Relative,
            display,
            direction: match style.turned() {
                true => Direction::Rtl,
                false => Direction::Ltr,
            },
            flex_direction: direction,
            flex_wrap: match style.wrap {
                true => FlexWrap::Wrap,
                false => FlexWrap::NoWrap,
            },
            size: Size {
                width: size(style.width),
                height: size(style.height),
            },
            min_size: Size {
                width: edge(Some(style.min_width)),
                height: edge(Some(style.min_height)),
            },
            max_size: Size {
                width: edge(Some(style.max_width)),
                height: edge(Some(style.max_height)),
            },
            aspect_ratio: style.aspect,
            flex_grow: style.grow,
            flex_shrink: style.shrink,
            margin: {
                let [left, top, right, bottom] = turn_sides(style.margin, style.in_turned);
                let side = |v: f32| LengthPercentageAuto::length(v * scale);
                Rect {
                    left: side(left),
                    top: side(top),
                    right: side(right),
                    bottom: side(bottom),
                }
            },
            padding: sides(style.padding_seen()),
            border: sides([style.border; 4]),
            gap: Size {
                width: length(style.gap[0] * scale),
                height: length(style.gap[1] * scale),
            },
            align_items: align(style.align),
            align_self: style.align_self.map(align),
            justify_content: justify,
            ..Default::default()
        };
        if stack {
            // All children share one cell, and `justify` moves them sideways in it.
            out.justify_items = match style.justify {
                Justify::Start => AlignItems::STRETCH,
                Justify::End => AlignItems::END,
                _ => AlignItems::CENTER,
            };
            out.justify_content = JustifyContent::NORMAL;
            out.grid_template_rows = vec![fr(1.0)];
        }
        if columns > 0 {
            out.grid_template_columns = vec![repeat(columns, vec![minmax(length(0.0), fr(1.0))])];
        }
        if let Kind::Scroll { across } = item.node.kind {
            let (x, y) = match across {
                true => (Overflow::Scroll, Overflow::Hidden),
                false => (Overflow::Hidden, Overflow::Scroll),
            };
            out.overflow = Point { x, y };
        } else if style.clip {
            out.overflow = Point {
                x: Overflow::Hidden,
                y: Overflow::Hidden,
            };
        }
        if let Some(at) = style.at {
            let [left, top, right, bottom] = turn_sides(at, style.in_turned);
            out.position = Position::Absolute;
            out.inset = Rect {
                left: edge(left),
                top: edge(top),
                right: edge(right),
                bottom: edge(bottom),
            };
        }
        if let Kind::Image { fit, .. } = &item.node.kind
            && *fit == Fit::Contain
            && out.aspect_ratio.is_none()
            && let Some(ratio) = self.ratio(item)
        {
            // One side given, the other follows. Both given, the picture fits into them.
            let given = [style.width, style.height].map(|side| side != Length::Auto);
            if given[0] != given[1] {
                out.aspect_ratio = Some(ratio);
            }
        }
        out
    }

    fn ratio(&self, item: &Item) -> Option<f32> {
        let Kind::Image { asset, part, .. } = &item.node.kind else {
            return None;
        };
        let [width, height] = *self.images.get(asset)?;
        let ratio = width as f32 * part[2] / (height as f32 * part[3]);
        (ratio.is_finite() && ratio > 0.0).then_some(ratio)
    }
}

/// Nodes that nothing can be put in.
fn is_leaf(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Image { .. } | Kind::Field { .. } | Kind::Text(_)
    )
}

fn measure(
    leaf: &Leaf,
    known: Size<Option<f32>>,
    room: Size<AvailableSpace>,
    (fonts, texts, scale): (&Fonts, &mut Texts, f32),
) -> Size<f32> {
    let natural = match leaf {
        Leaf::Image([width, height]) => Size {
            width: *width,
            height: *height,
        },
        Leaf::Text { text, wrap, field } => {
            let most = match (known.width, room.width) {
                _ if !wrap || *field => f32::INFINITY,
                (Some(width), _) => width,
                (None, AvailableSpace::Definite(width)) => width,
                (None, AvailableSpace::MaxContent) => f32::INFINITY,
                (None, AvailableSpace::MinContent) => 0.0,
            };
            // A little more room keeps rounding from pushing the last word down.
            let layout = text.lay_out(fonts, texts, scale, most + 0.5);
            Size {
                width: if *field { 0.0 } else { layout.width.ceil() },
                height: layout.height.ceil(),
            }
        }
    };
    Size {
        width: known.width.unwrap_or(natural.width),
        height: known.height.unwrap_or(natural.height),
    }
}

fn place(tree: &TaffyTree<Leaf>, item: &mut Item, at: [f32; 2]) {
    let layout = item.stands.and_then(|(_, id)| tree.layout(id).ok());
    let Some(layout) = layout else {
        return;
    };
    let left = at[0] + layout.location.x;
    let top = at[1] + layout.location.y;
    item.rect = [left, top, layout.size.width, layout.size.height];
    let mut inside = [left, top];
    if let Kind::Scroll { across } = item.node.kind {
        let side = usize::from(!across);
        item.scroll_most = match across {
            true => layout.scroll_width(),
            false => layout.scroll_height(),
        };
        item.scroll = item.scroll.min(item.scroll_most);
        // In a turned row it starts on the right, and what comes next is on the left.
        match across && item.style.turned() {
            true => inside[side] += item.scroll.round(),
            false => inside[side] -= item.scroll.round(),
        }
    }
    if !is_leaf(&item.node.kind) {
        for child in &mut item.children {
            place(tree, child, inside);
        }
    }
}
