//! Finds a place for every node, with the rules of CSS flex boxes and grids.

use std::collections::HashMap;
use std::rc::Rc;

use taffy::prelude::*;
use taffy::{Direction, Overflow, Point, compute_leaf_layout};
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

/// The text a node shows in the language of the player, in pieces. `None` for nodes without text.
pub(crate) fn text_of(item: &Item, words: &Reader) -> Option<(String, Vec<(usize, TextStyle)>)> {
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
            Some((text, pieces))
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
            Some((text, pieces))
        }
        _ => None,
    }
}

/// What a leaf needs to say how large it wants to be.
enum Leaf {
    Text {
        text: String,
        spans: Vec<(usize, TextStyle)>,
        wrap: bool,
        /// A field keeps the height of a line and does not grow with its text.
        field: bool,
    },
    Image([f32; 2]),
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
    pub fn arrange(&mut self, root: &mut Item, size: [f32; 2], loose: bool) {
        let mut tree: TaffyTree<Leaf> = TaffyTree::new();
        let Ok(top) = self.add(&mut tree, root, &Kind::Column) else {
            return;
        };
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
        if !loose && let Ok(style) = tree.style(top) {
            // Without a size of its own the root is the whole screen.
            let mut style = style.clone();
            for side in [&mut style.size.width, &mut style.size.height] {
                if side.is_auto() {
                    *side = percent(1.0);
                }
            }
            let _ = tree.set_style(top, style);
        }
        let Ok(outer) = tree.new_with_children(around, &[top]) else {
            return;
        };
        let space = Size {
            width: AvailableSpace::Definite(size[0]),
            height: AvailableSpace::Definite(size[1]),
        };
        let (fonts, scale) = (self.fonts, self.scale);
        let texts = &mut *self.texts;
        let done = tree.compute_layout_with_measure(outer, space, |input, _, leaf, style| {
            let size = |known, room| match &leaf {
                Some(leaf) => measure(leaf, known, room, (fonts, &mut *texts, scale)),
                None => Size::ZERO,
            };
            compute_leaf_layout(input, style, |_, _| 0.0, size)
        });
        if done.is_ok() {
            place(&tree, top, root, [0.0; 2]);
        }
    }

    fn add(
        &self,
        tree: &mut TaffyTree<Leaf>,
        item: &Item,
        parent: &Kind,
    ) -> Result<NodeId, taffy::TaffyError> {
        let children = item.children.iter();
        let children: Result<Vec<_>, _> = children
            .map(|c| self.add(tree, c, &item.node.kind))
            .collect();
        let children = children?;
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
        let leaf = match &item.node.kind {
            Kind::Image { asset, part, .. } => {
                let [width, height] = self.images.get(asset).copied().unwrap_or([0; 2]);
                let share = [width as f32 * part[2], height as f32 * part[3]];
                Some(Leaf::Image(share.map(|side| side * self.scale)))
            }
            Kind::Field { .. } | Kind::Text(_) => {
                text_of(item, self.words).map(|(text, spans)| Leaf::Text {
                    text,
                    spans,
                    wrap: item.style.text_wrap,
                    field: matches!(item.node.kind, Kind::Field { .. }),
                })
            }
            _ => None,
        };
        match leaf {
            Some(leaf) => tree.new_leaf_with_context(style, leaf),
            None => tree.new_with_children(style, &children),
        }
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
        Leaf::Text {
            text,
            spans,
            wrap,
            field,
        } => {
            let most = match (known.width, room.width) {
                _ if !wrap || *field => f32::INFINITY,
                (Some(width), _) => width,
                (None, AvailableSpace::Definite(width)) => width,
                (None, AvailableSpace::MaxContent) => f32::INFINITY,
                (None, AvailableSpace::MinContent) => 0.0,
            };
            // A little more room keeps rounding from pushing the last word down.
            let layout = texts.lay_out(fonts, text, spans, scale, most + 0.5);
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

fn place(tree: &TaffyTree<Leaf>, id: NodeId, item: &mut Item, at: [f32; 2]) {
    let Ok(layout) = tree.layout(id) else {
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
    let Ok(children) = tree.children(id) else {
        return;
    };
    for (child, id) in item.children.iter_mut().zip(children) {
        place(tree, id, child, inside);
    }
}
