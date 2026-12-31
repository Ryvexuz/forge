//! Studio's shared controls.
//!
//! All of them work with the keyboard alone, tell screen readers their name,
//! role and value, and report changes as an [`Edit`].

mod band;
pub mod board;
pub mod button;
pub mod card;
pub mod choice;
pub mod color;
pub mod curve;
pub mod dialog;
pub mod dock;
pub mod drag;
pub mod gradient;
pub mod grid;
pub mod menu;
pub mod number;
pub mod palette;
pub mod parts;
pub mod points;
pub mod progress;
pub mod property;
pub mod ruler;
pub mod scroll;
pub mod search;
pub mod sides;
pub mod slider;
mod sorting;
pub mod status;
pub mod table;
pub mod text;
pub mod toast;
pub mod toolbar;
pub mod tree;

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::accesskit::Node;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Color32, Context, Event, FontId, Galley, Id, Key, Modifiers, Painter, Pos2, Rect, Response,
    Stroke, StrokeKind, Ui,
};

use crate::Edit;
use crate::theme::{Palette, RADIUS, size};

/// What a control gives back: egui's response and what happened to the value.
pub struct Outcome {
    pub response: Response,
    pub edit: Edit,
}

/// Lays out one line of text that ends in `…` when it does not fit.
pub(crate) fn elided(
    painter: &Painter,
    text: impl Into<String>,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    painter.layout_job(job)
}

/// Draws a line of text centred on `middle_y`, on whole pixels.
pub(crate) fn text_at(painter: &Painter, x: f32, middle_y: f32, galley: Arc<Galley>) {
    let scale = painter.pixels_per_point();
    let snap = |v: f32| (v * scale).round() / scale;
    let pos = Pos2::new(snap(x), snap(middle_y - galley.size().y / 2.0));
    painter.galley(pos, galley, Color32::PLACEHOLDER);
}

/// Changes a control's entry in the accessibility tree and tells where the
/// control is. egui knows the place only of controls with a `widget_info`.
pub(crate) fn describe(ctx: &Context, id: Id, rect: Rect, write: impl FnOnce(&mut Node)) {
    ctx.accesskit_node_builder(id, |node| {
        node.set_bounds(egui::accesskit::Rect {
            x0: rect.left().into(),
            y0: rect.top().into(),
            x1: rect.right().into(),
            y1: rect.bottom().into(),
        });
        write(node);
    });
}

/// How far the first line's baseline is below the top.
fn baseline(galley: &Galley) -> f32 {
    galley.rows.first().map_or(0.0, |row| {
        row.pos.y + row.glyphs.first().map_or(0.0, |glyph| glyph.pos.y)
    })
}

/// Draws text on the same baseline as a line that [`text_at`] put at
/// `middle_y`. Sizes differ, so centring both would not line them up.
pub(crate) fn text_beside(
    painter: &Painter,
    x: f32,
    middle_y: f32,
    line: &Galley,
    galley: Arc<Galley>,
) {
    let scale = painter.pixels_per_point();
    let snap = |v: f32| (v * scale).round() / scale;
    let top = snap(middle_y - line.size().y / 2.0) + baseline(line) - baseline(&galley);
    painter.galley(Pos2::new(snap(x), snap(top)), galley, Color32::PLACEHOLDER);
}

/// The ring around the control the keyboard is on. Drawn inside `rect`, so no
/// neighbour can cut it off.
pub(crate) fn focus_ring(ui: &Ui, rect: Rect) {
    ui.painter().rect_stroke(
        rect,
        RADIUS,
        Stroke::new(size::FOCUS_RING, Palette::of(ui).focus),
        StrokeKind::Inside,
    );
}

/// Takes one press of a key out of this frame's input, with exactly these
/// modifiers. Returns how often it was pressed, counting repeats.
pub(crate) fn take_key(ctx: &Context, modifiers: Modifiers, key: Key) -> usize {
    ctx.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| {
            !matches!(event, Event::Key { key: k, pressed: true, modifiers: m, .. }
                if *k == key && m.matches_exact(modifiers))
        });
        before - input.events.len()
    })
}

/// Keeps the arrow keys and, if asked, Escape and Tab for the focused control,
/// which would otherwise move the focus.
pub(crate) fn keep_keys(ui: &Ui, id: Id, horizontal: bool, vertical: bool, escape: bool) {
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            id,
            egui::EventFilter {
                tab: false,
                horizontal_arrows: horizontal,
                vertical_arrows: vertical,
                escape,
            },
        );
    });
}

/// One state per control, kept by egui between frames and dropped when the
/// program ends.
pub(crate) fn load<T: Clone + Default + Send + Sync + 'static>(ui: &Ui, id: Id) -> T {
    ui.data(|data| data.get_temp::<T>(id)).unwrap_or_default()
}

pub(crate) fn store<T: Clone + Send + Sync + 'static>(ui: &Ui, id: Id, value: T) {
    ui.data_mut(|data| data.insert_temp(id, value));
}

/// Letters typed in a list to go to a row that starts with them.
#[derive(Clone, Debug, Default)]
pub(crate) struct TypeAhead {
    typed: String,
    /// When the last letter came.
    at: f64,
    looking: Option<Looking>,
}

/// A search for a row that is not finished.
#[derive(Clone, Debug)]
struct Looking {
    word: String,
    /// The first row to look at.
    from: usize,
    /// Rows looked at so far, out of `rows`.
    seen: usize,
    rows: usize,
}

/// A pause this long starts a new word.
const TYPING_PAUSE: f64 = 1.0;
/// Time one frame may spend on looking. Long lists take several.
const LOOKING: Duration = Duration::from_millis(3);

impl TypeAhead {
    pub(crate) fn is_active(&self, ctx: &Context) -> bool {
        !self.typed.is_empty() && ctx.input(|input| input.time) - self.at < TYPING_PAUSE
    }

    /// Takes the text typed in this frame and looks for a fitting row, onwards
    /// from `cursor` and around the end. In a very long list the answer comes
    /// a few frames later.
    pub(crate) fn find(
        &mut self,
        ctx: &Context,
        cursor: usize,
        rows: usize,
        fits: impl Fn(usize, &str) -> bool,
    ) -> Option<usize> {
        let mut new = String::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                Event::Text(text) => {
                    new += text;
                    false
                }
                _ => true,
            });
        });
        if !self.is_active(ctx) {
            self.typed.clear();
            // A space on its own is a key, not a name.
            new = new.trim_start().to_owned();
        }
        if rows == 0 {
            self.looking = None;
            return None;
        }
        if !new.is_empty() {
            self.typed += &new;
            self.at = ctx.input(|input| input.time);
            // The same letter again goes to the next row with it.
            let mut letters = self.typed.chars();
            let first = letters.next()?;
            let (word, from) = if letters.all(|c| c == first) {
                (first.to_string(), cursor + 1)
            } else {
                (self.typed.clone(), cursor)
            };
            self.looking = Some(Looking {
                word,
                from,
                seen: 0,
                rows,
            });
        }
        // Rows that come or go would be looked at twice or not at all.
        let mut looking = self.looking.take().filter(|looking| looking.rows == rows)?;
        let until = Instant::now() + LOOKING;
        while looking.seen < rows {
            let row = (looking.from + looking.seen) % rows;
            if fits(row, &looking.word) {
                return Some(row);
            }
            looking.seen += 1;
            if looking.seen.is_multiple_of(256) && Instant::now() >= until {
                self.looking = Some(looking);
                ctx.request_repaint();
                return None;
            }
        }
        None
    }
}

/// Whether `text` starts with `typed`, in upper or lower case.
pub(crate) fn starts_with(text: &str, typed: &str) -> bool {
    let mut text = text.chars().flat_map(char::to_lowercase);
    typed
        .chars()
        .flat_map(char::to_lowercase)
        .all(|c| text.next() == Some(c))
}
