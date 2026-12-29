//! What a renderer has to draw: boxes in order, from back to front.

use crate::fonts::{Atlas, Fonts};
use crate::layout::{Images, Texts};
use crate::node::{Fit, Kind};
use crate::screen::{Affine, Busy, Held, Item};
use crate::style::{Fill, Shadow, TextAlign as Align, TextStyle};
use crate::value::Color;
use text::layout::{LayoutLine, TextLayout};
use text::shape::TextDirection;
use words::Reader;

/// What fills a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Its colours.
    Plain,
    /// Its colours, with the coverage of a place in [`crate::Ui::atlas`].
    Letters,
    /// A picture of [`Paint::images`], times the colours.
    Image(usize),
}

/// A box with round corners. Colours are not premultiplied and as in colour codes, and that is
/// also how they are blended, like in browsers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    /// Brings the box to its place on the screen, in pixels.
    pub place: Affine,
    /// Left, top, width and height.
    pub rect: [f32; 4],
    pub source: Source,
    /// Left, top, width and height as shares of the picture or of the atlas.
    pub part: [f32; 4],
    /// Of the corners, from the top left one clockwise.
    pub radius: [f32; 4],
    /// Two colours that run into each other along `along`, a direction of length one.
    pub colors: [Color; 2],
    pub along: [f32; 2],
    /// Width and colour of a line inside the edge.
    pub border: f32,
    pub border_color: Color,
    /// How far the edge is spread out to both sides, for shadows. The box in `rect` is the one
    /// without that.
    pub blur: f32,
    /// Place in [`Paint::clips`]. Nothing is drawn outside of it.
    pub clip: Option<u32>,
}

/// A box with round corners that cuts off what is outside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    /// From the screen to the space of `rect`.
    pub back: Affine,
    pub rect: [f32; 4],
    pub radius: [f32; 4],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paint {
    pub quads: Vec<Quad>,
    pub clips: Vec<Clip>,
    /// Names of the pictures.
    pub images: Vec<String>,
}

impl Paint {
    /// Puts another one in front, whose letters are in pixels of an atlas `side` pixels wide.
    pub(crate) fn add(&mut self, front: &Self, side: f32) {
        let clips = self.clips.len() as u32;
        let images: Vec<usize> = (front.images.iter())
            .map(|name| {
                let known = self.images.iter().position(|known| known == name);
                known.unwrap_or_else(|| {
                    self.images.push(name.clone());
                    self.images.len() - 1
                })
            })
            .collect();
        self.clips.extend_from_slice(&front.clips);
        self.quads.extend(front.quads.iter().map(|quad| {
            let mut quad = *quad;
            quad.clip = quad.clip.map(|clip| clip + clips);
            match &mut quad.source {
                Source::Plain => {}
                Source::Letters => quad.part = quad.part.map(|pixels| pixels / side),
                Source::Image(image) => *image = images[*image],
            }
            quad
        }));
    }
}

pub(crate) struct Brush<'a> {
    pub paint: &'a mut Paint,
    pub fonts: &'a Fonts,
    pub atlas: &'a mut Atlas,
    pub texts: &'a mut Texts,
    pub images: &'a Images,
    pub words: &'a Reader,
    pub busy: &'a Busy,
    /// Pixels per unit.
    pub scale: f32,
    /// Whether the mark in a text field shows now.
    pub blink: bool,
}

/// What the parts of one node have in common.
#[derive(Clone, Copy)]
struct Tray {
    place: Affine,
    opacity: f32,
    clip: Option<u32>,
}

impl Brush<'_> {
    pub fn item(&mut self, item: &Item, opacity: f32, clip: Option<u32>) {
        let look = &item.shown;
        let opacity = opacity * look.opacity;
        if opacity <= 0.0 || item.forth.scale() < 1e-3 {
            return;
        }
        let tray = Tray {
            place: item.forth,
            opacity,
            clip,
        };
        let scale = self.scale;
        let rect = item.rect;
        let most = rect[2].min(rect[3]) / 2.0;
        let mut radius = item.style.radius_seen().map(|v| (v * scale).min(most));
        if let Kind::Slider { .. } = item.node.kind {
            radius = [most; 4];
        }
        let control = matches!(item.node.kind, Kind::Slider { .. });
        if !control {
            let Shadow {
                color,
                offset: [x, y],
                blur,
            } = look.shadow;
            let [left, top, width, height] = rect;
            let under = [left + x * scale, top + y * scale, width, height];
            self.quad(tray, under, radius, Fill::plain(color), |q| {
                q.blur = blur * scale;
            });
            let border = (item.style.border * scale, look.border_color);
            self.quad(tray, rect, radius, look.background, |q| {
                (q.border, q.border_color) = border;
            });
        }
        let mut inside = clip;
        if item.style.clip || matches!(item.node.kind, Kind::Scroll { .. } | Kind::Field { .. }) {
            inside = Some(self.clip(item, radius, clip));
        }
        let within = Tray {
            clip: inside,
            ..tray
        };
        match &item.node.kind {
            Kind::Text(_) => self.text(item, within),
            Kind::Image { asset, fit, part } => self.image(item, asset, *fit, *part, tray, radius),
            Kind::Toggle { .. } => self.toggle(item, tray),
            Kind::Slider { min, max, .. } => self.slider(item, *min, *max, tray),
            Kind::Field { .. } => self.field(item, within),
            _ => {}
        }
        for child in &item.children {
            self.item(child, opacity, inside);
        }
        if let Kind::Scroll { across } = item.node.kind {
            self.bar(item, usize::from(!across), tray);
        }
        if self.busy.visible && self.busy.focus == Some(item.id) {
            self.focus(item, radius, tray);
        }
    }

    fn quad(
        &mut self,
        tray: Tray,
        rect: [f32; 4],
        radius: [f32; 4],
        fill: Fill,
        more: impl FnOnce(&mut Quad),
    ) {
        let (sin, cos) = fill.angle.to_radians().sin_cos();
        let mut quad = Quad {
            place: tray.place,
            rect,
            source: Source::Plain,
            part: [0.0, 0.0, 1.0, 1.0],
            radius,
            colors: [fill.from, fill.to],
            along: [cos, sin],
            border: 0.0,
            border_color: [0.0; 4],
            blur: 0.0,
            clip: tray.clip,
        };
        more(&mut quad);
        for color in quad.colors.iter_mut().chain([&mut quad.border_color]) {
            color[3] *= tray.opacity;
        }
        let border = quad.border > 0.0 && quad.border_color[3] > 0.0;
        let seen = quad.colors.iter().any(|color| color[3] > 0.0) || border;
        if seen && rect[2] > 0.0 && rect[3] > 0.0 {
            self.paint.quads.push(quad);
        }
    }

    /// Cuts to the box of a node, and to what it is cut to itself.
    fn clip(&mut self, item: &Item, radius: [f32; 4], outer: Option<u32>) -> u32 {
        let mut clip = Clip {
            back: item.back,
            rect: item.rect,
            radius,
        };
        // Boxes that are not turned against each other have a common part that is a box.
        if let Some(outer) = outer.map(|at| self.paint.clips[at as usize])
            && outer.back == clip.back
        {
            let [a, b] = [outer.rect, clip.rect];
            let (left, top) = (a[0].max(b[0]), a[1].max(b[1]));
            let right = (a[0] + a[2]).min(b[0] + b[2]);
            let bottom = (a[1] + a[3]).min(b[1] + b[3]);
            clip.rect = [left, top, (right - left).max(0.0), (bottom - top).max(0.0)];
            if clip.rect != b {
                clip.radius = if clip.rect == a {
                    outer.radius
                } else {
                    [0.0; 4]
                };
            }
        }
        self.paint.clips.push(clip);
        self.paint.clips.len() as u32 - 1
    }

    fn text(&mut self, item: &Item, tray: Tray) {
        let Some(text) = item.written(self.words) else {
            return;
        };
        let [left, top, width, _] = inner(item, self.scale);
        let most = match item.style.text_wrap {
            true => width + 0.5,
            false => f32::INFINITY,
        };
        let layout = text.lay_out(self.fonts, self.texts, self.scale, most);
        // The colour of the node may be on its way to another one.
        let color = (item.style.text.color, item.shown.color);
        let align = match (item.style.turned(), item.style.text_align) {
            (_, Align::Center) => Lines::Center,
            (false, Align::Start) => Lines::Start,
            (true, Align::End) => Lines::Left,
            (true, Align::Start) | (false, Align::End) => Lines::Right,
        };
        self.letters(
            &layout,
            (&text.spans, color),
            [left, top],
            (width, align),
            tray,
        );
    }

    fn letters(
        &mut self,
        layout: &TextLayout,
        (looks, (usual, shown)): (&[(usize, TextStyle)], (Color, Color)),
        [left, top]: [f32; 2],
        (width, align): (f32, Lines),
        tray: Tray,
    ) {
        // Shadows and outlines of all letters lie behind the letters.
        for layer in 0..3 {
            for line in &layout.lines {
                let x = left + shift(line, width, align);
                let y = top + line.baseline_y;
                for run in &line.runs {
                    let Some((_, look)) = looks.get(u32::from_le_bytes(run.color) as usize) else {
                        continue;
                    };
                    let outline = look.outline * self.scale;
                    let (color, spread, [dx, dy]) = match layer {
                        0 => {
                            // Soft shadows of letters are a wider, fainter copy.
                            let mut color = look.shadow.color;
                            let blur = look.shadow.blur * self.scale;
                            color[3] /= 1.0 + blur / 6.0;
                            let offset = look.shadow.offset.map(|v| v * self.scale);
                            (color, outline + blur / 2.0, offset)
                        }
                        1 if outline > 0.0 => (look.outline_color, outline, [0.0; 2]),
                        1 => continue,
                        _ if look.color == usual => (shown, 0.0, [0.0; 2]),
                        _ => (look.color, 0.0, [0.0; 2]),
                    };
                    if color[3] <= 0.0 {
                        continue;
                    }
                    for glyph in &run.glyphs {
                        let pen = [x + glyph.x + dx, y + glyph.y + dy];
                        let id = (run.font_id, glyph.glyph_id);
                        self.letter(id, run.font_size_px, pen, spread, color, tray);
                    }
                }
            }
        }
    }

    fn letter(
        &mut self,
        id: (usize, u16),
        size: f32,
        [x, y]: [f32; 2],
        spread: f32,
        color: Color,
        tray: Tray,
    ) {
        // Letters in something larger are drawn larger. Small steps keep the atlas from filling
        // up while something grows.
        let zoom = tray.place.scale();
        let zoom = match (zoom - 1.0).abs() < 0.01 {
            true => 1.0,
            false => (zoom * 8.0).ceil() / 8.0,
        };
        let [a, b, c, d, e, f] = tray.place.0;
        let level = b == 0.0 && c == 0.0 && zoom == 1.0;
        // Lines of text lie on whole pixels, letters on quarters.
        let (x, y) = match level {
            true => {
                let on_screen = [a * x + e, d * y + f];
                (x, y + on_screen[1].round() - on_screen[1])
            }
            false => (x, y),
        };
        let pen = if level { a * x + e } else { 0.0 };
        let glyph = (self.atlas).glyph(self.fonts, id, size * zoom, pen, spread * zoom);
        let Some(glyph) = glyph else {
            return;
        };
        let [left, top, width, height] = glyph.place.map(|v| v as f32);
        let stretch = glyph.stretch / zoom;
        let mut at = [x + glyph.offset[0] / zoom, y + glyph.offset[1] / zoom];
        if level {
            // Whole pixels of the atlas on whole pixels of the screen.
            at = [(at[0] + e).round() - e, (at[1] + f).round() - f];
        }
        let rect = [at[0], at[1], width * stretch, height * stretch];
        self.quad(tray, rect, [0.0; 4], Fill::plain(color), |q| {
            q.source = Source::Letters;
            // Pixels until all letters are there, as the atlas may still grow.
            q.part = [left, top, width, height];
        });
    }

    fn image(
        &mut self,
        item: &Item,
        asset: &str,
        fit: Fit,
        part: [f32; 4],
        tray: Tray,
        radius: [f32; 4],
    ) {
        let Some(&size) = self.images.get(asset) else {
            return;
        };
        let known = self.paint.images.iter().position(|name| name == asset);
        let source = Source::Image(known.unwrap_or_else(|| {
            self.paint.images.push(asset.to_owned());
            self.paint.images.len() - 1
        }));
        let [left, top, width, height] = inner(item, self.scale);
        let size = [size[0] as f32 * part[2], size[1] as f32 * part[3]];
        if size.contains(&0.0) {
            return;
        }
        let color = Fill::plain(item.shown.accent);
        let scale = self.scale;
        let mut draw = |rect, part, radius| {
            self.quad(tray, rect, radius, color, |q| {
                (q.source, q.part) = (source, part)
            });
        };
        let ratios = [width / size[0], height / size[1]];
        match fit {
            Fit::Fill => draw([left, top, width, height], part, radius),
            Fit::Contain => {
                let ratio = ratios[0].min(ratios[1]);
                let (w, h) = (size[0] * ratio, size[1] * ratio);
                let (x, y) = (left + (width - w) / 2.0, top + (height - h) / 2.0);
                draw([x, y, w, h], part, radius);
            }
            Fit::Cover => {
                let ratio = ratios[0].max(ratios[1]);
                let (w, h) = (width / (size[0] * ratio), height / (size[1] * ratio));
                let part = [
                    part[0] + part[2] * (1.0 - w) / 2.0,
                    part[1] + part[3] * (1.0 - h) / 2.0,
                    part[2] * w,
                    part[3] * h,
                ];
                draw([left, top, width, height], part, radius);
            }
            Fit::Slices(edges) => {
                // Edges are as wide as a pixel of the picture is in units.
                let across = cuts(edges[0], edges[2], size[0], width, scale);
                let down = cuts(edges[1], edges[3], size[1], height, scale);
                for (from_y, to_y) in down.windows(2).map(|w| (w[0], w[1])) {
                    for (from_x, to_x) in across.windows(2).map(|w| (w[0], w[1])) {
                        let rect = [
                            left + from_x.0,
                            top + from_y.0,
                            to_x.0 - from_x.0,
                            to_y.0 - from_y.0,
                        ];
                        let piece = [
                            part[0] + part[2] * from_x.1,
                            part[1] + part[3] * from_y.1,
                            part[2] * (to_x.1 - from_x.1),
                            part[3] * (to_y.1 - from_y.1),
                        ];
                        draw(rect, piece, [0.0; 4]);
                    }
                }
            }
        }
    }

    fn toggle(&mut self, item: &Item, tray: Tray) {
        let [left, top, width, height] = item.rect;
        let edge = (height * 0.14).round();
        let side = height - 2.0 * edge;
        let on = item.is_checked();
        if on {
            self.quad(
                tray,
                item.rect,
                [height / 2.0; 4],
                Fill::plain(item.shown.accent),
                |_| {},
            );
        }
        let x = if on != item.style.turned() {
            left + width - edge - side
        } else {
            left + edge
        };
        let knob = Fill::plain([1.0; 4]);
        self.quad(
            tray,
            [x, top + edge, side, side],
            [side / 2.0; 4],
            knob,
            |_| {},
        );
    }

    fn slider(&mut self, item: &Item, min: f32, max: f32, tray: Tray) {
        let [left, top, width, height] = item.rect;
        let Held::Value(value) = item.held else {
            return;
        };
        let part = ((value - min) / (max - min)).clamp(0.0, 1.0);
        let part = if part.is_finite() { part } else { 0.0 };
        let thick = (height * 0.28).round().max(2.0);
        let y = top + ((height - thick) / 2.0).round();
        let turned = item.style.turned();
        let at = if turned { 1.0 - part } else { part };
        let knob = left + (width - height).max(0.0) * at;
        let round = [thick / 2.0; 4];
        self.quad(
            tray,
            [left, y, width, thick],
            round,
            item.shown.background,
            |_| {},
        );
        let middle = knob + height / 2.0;
        let full = match turned {
            true => [middle, y, left + width - middle, thick],
            false => [left, y, middle - left, thick],
        };
        self.quad(tray, full, round, Fill::plain(item.shown.accent), |_| {});
        let edge = (height * 0.1).round();
        let side = height - 2.0 * edge;
        let rect = [knob + edge, top + edge, side, side];
        self.quad(tray, rect, [side / 2.0; 4], Fill::plain([1.0; 4]), |_| {});
    }

    fn field(&mut self, item: &Item, tray: Tray) {
        let Held::Text(typed) = &item.held else {
            return;
        };
        let Some(text) = item.written(self.words) else {
            return;
        };
        let [left, top, width, height] = inner(item, self.scale);
        let layout = text.lay_out(self.fonts, self.texts, self.scale, f32::INFINITY);
        let used = self.busy.focus == Some(item.id);
        let places = caret_places((self.fonts, self.words), self.texts, item, self.scale);
        let caret = caret_at(&places, item.caret);
        let thick = caret_width(self.scale);
        let shift = field_shift(item, used.then_some(caret), (width, layout.width), thick);
        let mut look = item.style.text.clone();
        look.color = item.shown.color;
        if typed.is_empty() {
            look.color[3] *= 0.5;
        }
        let y = top + ((height - layout.height) / 2.0).max(0.0);
        let align = (width, Lines::Left);
        let colors = (look.color, look.color);
        let look = [(text.text.len(), look)];
        self.letters(&layout, (&look, colors), [left + shift, y], align, tray);
        if used && self.blink {
            let rect = [(left + shift + caret).round(), y, thick, layout.height];
            self.quad(tray, rect, [0.0; 4], Fill::plain(item.shown.accent), |_| {});
        }
    }

    /// How far a box is scrolled.
    fn bar(&mut self, item: &Item, side: usize, tray: Tray) {
        if item.scroll_most <= 0.0 {
            return;
        }
        let length = item.rect[side + 2];
        let thick = (6.0 * self.scale).round().max(2.0);
        let part = length / (length + item.scroll_most);
        let long = (length * part).max(4.0 * thick).min(length);
        let part = (item.scroll / item.scroll_most).clamp(0.0, 1.0);
        let part = match side == 0 && item.style.turned() {
            true => 1.0 - part,
            false => part,
        };
        let at = (length - long) * part;
        let mut rect = item.rect;
        rect[side] += at;
        rect[side + 2] = long;
        rect[1 - side] += match side == 1 && item.style.turned() {
            true => 0.5 * thick,
            false => rect[3 - side] - 1.5 * thick,
        };
        rect[3 - side] = thick;
        let color = Fill::plain([1.0, 1.0, 1.0, 0.35]);
        self.quad(tray, rect, [thick / 2.0; 4], color, |_| {});
    }

    /// A ring around what keys and gamepad go to.
    fn focus(&mut self, item: &Item, radius: [f32; 4], tray: Tray) {
        let own = item.node.states.iter();
        if own
            .clone()
            .any(|(state, _)| *state == crate::State::Focused)
            && item.style.accent == [1.0; 4]
        {
            // It has a look of its own for this, and no accent to draw a ring with.
            return;
        }
        let wide = (3.0 * self.scale).round().max(1.0);
        let gap = wide + (2.0 * self.scale).round();
        let [left, top, width, height] = item.rect;
        let rect = [left - gap, top - gap, width + 2.0 * gap, height + 2.0 * gap];
        let nothing = Fill::plain([0.0; 4]);
        let color = item.shown.accent;
        self.quad(tray, rect, radius.map(|v| v + gap), nothing, |q| {
            (q.border, q.border_color) = (wide, color);
        });
    }
}

/// Places in the text and in the picture, from one edge to the other, where a side is cut.
fn cuts(first: f32, last: f32, size: f32, length: f32, scale: f32) -> [(f32, f32); 4] {
    let (mut a, mut b) = (first * scale, last * scale);
    let fits = (length / (a + b)).min(1.0);
    if fits.is_finite() {
        (a, b) = (a * fits, b * fits);
    }
    let end = 1.0 - (last / size).min(1.0);
    [
        (0.0, 0.0),
        (a.round(), (first / size).min(1.0)),
        ((length - b).round(), end),
        (length, 1.0),
    ]
}

/// The box without its edge and padding.
fn inner(item: &Item, scale: f32) -> [f32; 4] {
    let [left, top, width, height] = item.rect;
    let [a, b, c, d] = item
        .style
        .padding_seen()
        .map(|v| (v + item.style.border) * scale);
    let size = [(width - a - c).max(0.0), (height - b - d).max(0.0)];
    [left + a, top + b, size[0], size[1]]
}

/// Where the lines of a text are in their room.
#[derive(Clone, Copy)]
enum Lines {
    /// On the left, but on the right for a line that runs to the left.
    Start,
    Left,
    Center,
    Right,
}

fn shift(line: &LayoutLine, width: f32, align: Lines) -> f32 {
    let room = (width - line.width).max(0.0);
    let back =
        !line.runs.is_empty() && (line.runs.iter()).all(|run| run.direction == TextDirection::Rtl);
    match align {
        Lines::Center => (room / 2.0).round(),
        Lines::Right => room,
        Lines::Start if back => room,
        Lines::Start | Lines::Left => 0.0,
    }
}

/// Pixels of the mark in a field.
pub(crate) fn caret_width(scale: f32) -> f32 {
    (2.0 * scale).round().max(1.0)
}

pub(crate) fn caret_at(places: &[(usize, f32)], caret: usize) -> f32 {
    (places.iter().find(|p| p.0 >= caret)).map_or(0.0, |p| p.1)
}

/// How far the text of a field is moved to the right. `caret` is where the mark is while it is
/// used: long texts move so that it can be seen.
pub(crate) fn field_shift(
    item: &Item,
    caret: Option<f32>,
    (width, long): (f32, f32),
    thick: f32,
) -> f32 {
    let start = if item.style.turned() {
        width - thick - long
    } else {
        0.0
    };
    caret.map_or(start, |caret| start.max(-caret).min(width - thick - caret))
}

/// Every byte of a field's text where the mark can stand, with its pixels from the start.
pub(crate) fn caret_places(
    (fonts, words): (&Fonts, &Reader),
    texts: &mut Texts,
    item: &Item,
    scale: f32,
) -> Vec<(usize, f32)> {
    let (Held::Text(typed), Some(text)) = (&item.held, item.written(words)) else {
        return Vec::new();
    };
    if typed.is_empty() {
        return vec![(0, 0.0)];
    }
    let shown = &text.text;
    let layout = text.lay_out(fonts, texts, scale, f32::INFINITY);
    let mut out = Vec::new();
    // What is shown has as many characters as what was typed.
    let bytes = typed.char_indices().map(|(at, _)| at).chain([typed.len()]);
    let seen = shown.char_indices().map(|(at, _)| at).chain([shown.len()]);
    let runs = || layout.lines.iter().flat_map(|line| &line.runs);
    for (byte, seen) in bytes.zip(seen) {
        let mut x = None;
        for run in runs() {
            let forward = run.direction == TextDirection::Ltr;
            for glyph in &run.glyphs {
                let start = glyph.cluster as usize;
                let edge = if forward { 0.0 } else { glyph.advance_x };
                if start == seen {
                    let at = glyph.x + edge;
                    // The first glyph of a letter is where it begins.
                    x = Some(x.map_or(at, |x: f32| if forward { x.min(at) } else { x.max(at) }));
                }
            }
        }
        if seen == shown.len() {
            let last = runs().max_by_key(|run| run.glyphs.iter().map(|g| g.cluster).max());
            x = last.map(|run| match run.direction {
                TextDirection::Ltr => run.glyphs.last().map_or(0.0, |g| g.x + g.advance_x),
                TextDirection::Rtl => run.glyphs.first().map_or(0.0, |g| g.x),
            });
        }
        // The middle of a letter made of several characters is no place for the mark.
        if let Some(x) = x {
            out.push((byte, x));
        }
    }
    out
}
