//! What opens beside the caret: the list of what can be written, how a function is called, and
//! what something is.

use std::ops::Range;

use script_check::{Completion, CompletionKind, Hover, SignatureHelp};
use studio_ui::controls::scroll::{RowScroll, show_rows};
use studio_ui::controls::search::{fuzzy_match, highlighted};
use studio_ui::egui::emath::GuiRounding as _;
use studio_ui::egui::text::{LayoutJob, TextFormat, TextWrapping};
use studio_ui::egui::{Area, Label, Order, WidgetInfo};
use studio_ui::{
    Color32, Context, Frame, Id, Margin, Palette, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2,
    accesskit, pos2, theme, vec2,
};

use crate::text::in_word;
use crate::view::Mark;

const ROWS: usize = 10;
const WIDTH: f32 = 440.0;
const SIDE: f32 = 320.0;

/// A box above everything else, with its corner at a place. Tells where it is.
fn floating(ctx: &Context, id: Id, (at, size): (Pos2, Vec2), add: impl FnOnce(&mut Ui)) -> Rect {
    let shown = Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(at)
        .default_size(size)
        .show(ctx, |ui| {
            let p = Palette::of(ui);
            Frame::new()
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(theme::RADIUS_LARGE)
                .inner_margin(Margin::same(4))
                .show(ui, add);
        });
    shown.response.rect
}

/// Below a place, or above it if there is no room.
fn beside(ctx: &Context, place: Rect, height: f32, above: bool) -> Pos2 {
    let screen = ctx.content_rect();
    let over = place.top() - height - 2.0;
    let below = place.bottom() + 2.0;
    let fits_above = over >= screen.top();
    let y = if (above && fits_above) || (below + height > screen.bottom() && fits_above) {
        over
    } else {
        below
    };
    pos2(place.left(), y)
}

/// The list of what can be written at the caret.
pub struct List {
    /// Where the word begins that it replaces.
    pub start: usize,
    items: Vec<Completion>,
    /// Those that fit what is typed, the best first, with the letters that match.
    fitting: Vec<(usize, Vec<usize>)>,
    chosen: usize,
    scroll: RowScroll,
    typed: Option<String>,
}

impl List {
    pub fn new(start: usize, items: Vec<Completion>, typed: &str) -> Self {
        let mut list = Self {
            start,
            items,
            fitting: Vec::new(),
            chosen: 0,
            scroll: RowScroll::default(),
            typed: None,
        };
        list.filter(typed);
        list
    }

    /// Keeps what fits the word so far. `false` if there is nothing, or if it is no word any more.
    pub fn filter(&mut self, typed: &str) -> bool {
        if self.typed.as_deref() == Some(typed) {
            return !self.fitting.is_empty();
        }
        self.typed = Some(typed.to_owned());
        let texts = |kind| matches!(kind, CompletionKind::Text | CompletionKind::Module);
        let one_word = typed.bytes().all(in_word);
        let small = typed.to_lowercase();
        let mut fitting: Vec<_> = (self.items.iter().enumerate())
            .filter(|(_, item)| one_word || (texts(item.kind) && !typed.contains(['"', '\n'])))
            .filter_map(|(at, item)| {
                let hit = fuzzy_match(typed, &item.label)?;
                let label = &item.label;
                let begins = label.starts_with(typed);
                let nearly = label.to_lowercase().starts_with(&small);
                let rank = (*label == typed, begins, nearly, item.fits, hit.score);
                Some((rank, at, hit.positions))
            })
            .collect();
        // The checker's own order counts between equals.
        fitting.sort_by(|(a, ..), (b, ..)| b.cmp(a));
        self.fitting = fitting
            .into_iter()
            .map(|(_, at, letters)| (at, letters))
            .collect();
        self.chosen = 0;
        self.scroll = RowScroll::default();
        !self.fitting.is_empty()
    }

    pub fn step(&mut self, by: isize) {
        let count = self.fitting.len() as isize;
        // Single steps go round, pages stop at the ends.
        let next = self.chosen as isize + by;
        let next = match by.abs() {
            1 => next.rem_euclid(count.max(1)),
            _ => next.clamp(0, (count - 1).max(0)),
        };
        self.chosen = next as usize;
        self.scroll.reveal(self.chosen);
    }

    pub fn chosen(&self) -> Option<&Completion> {
        let (at, _) = self.fitting.get(self.chosen)?;
        self.items.get(*at)
    }

    /// Enter makes a new line if the word is there already.
    pub fn is_written(&self) -> bool {
        let chosen = self.chosen().map(|chosen| chosen.insert.as_str());
        chosen.is_some() && chosen == self.typed.as_deref()
    }

    /// `true` once an entry was clicked.
    pub fn show(&mut self, ctx: &Context, id: Id, place: Rect) -> bool {
        let row = theme::size::CONTROL;
        let height = self.fitting.len().min(ROWS) as f32 * row;
        let size = vec2(WIDTH, height + 10.0);
        let at = beside(ctx, place, size.y, false);
        let mut clicked = false;
        let area = floating(ctx, id, (at, size), |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(WIDTH, height), Sense::hover());
            let Self {
                scroll,
                fitting,
                items,
                chosen,
                ..
            } = self;
            show_rows(ui, id, rect, scroll, fitting.len(), row, |ui, rows| {
                for at in rows.visible.clone() {
                    let (item, letters) = &fitting[at];
                    let item = &items[*item];
                    let rect = rows.rect(at);
                    let response = ui.interact(rect, id.with(("entry", at)), Sense::click());
                    let on = at == *chosen;
                    response.widget_info(|| {
                        let role = accesskit::Role::ListBoxOption;
                        WidgetInfo::selected(role, true, on, &item.label)
                    });
                    if response.clicked() {
                        (*chosen, clicked) = (at, true);
                    }
                    entry(ui, item, letters, rect, (on, response.hovered()));
                }
            });
        });
        let about = self.chosen().filter(|item| {
            !item.documentation.is_empty() || item.detail.len() > 40 || item.deprecated
        });
        if let Some(item) = about {
            // To the left if there is no room on the right.
            let right = area.right() + 2.0;
            let fits = right + SIDE <= ctx.content_rect().right();
            let x = if fits {
                right
            } else {
                area.left() - SIDE - 10.0
            };
            floating(
                ctx,
                id.with("about"),
                (pos2(x, area.top()), vec2(SIDE, 0.0)),
                |ui| {
                    ui.set_width(SIDE - 10.0);
                    explain(ui, &item.detail, &item.documentation);
                    if item.deprecated {
                        let text = RichText::new("There is something better now");
                        ui.label(text.color(Palette::of(ui).warning));
                    }
                },
            );
        }
        clicked
    }
}

fn sign(kind: CompletionKind, p: &Palette) -> (&'static str, Color32) {
    match kind {
        CompletionKind::Field => ("field", p.text_weak),
        CompletionKind::Function => ("function", p.warning),
        CompletionKind::Name => ("name", p.text),
        CompletionKind::Keyword => ("word", p.accent),
        CompletionKind::Text => ("text", p.success),
        CompletionKind::Type => ("type", p.axis[3]),
        CompletionKind::Module => ("module", p.success),
        CompletionKind::Hook => ("called by game", p.axis[0]),
        CompletionKind::NewFunction => ("new", p.warning),
    }
}

fn entry(ui: &Ui, item: &Completion, letters: &[usize], rect: Rect, (on, over): (bool, bool)) {
    let p = Palette::of(ui);
    if on {
        ui.painter().rect_filled(rect, theme::RADIUS, p.selection);
    } else if over {
        ui.painter().rect_filled(rect, theme::RADIUS, p.row_hover);
    }
    let (kind, color) = sign(item.kind, p);
    let (ink, weak, color) = match on {
        true => (p.on_selection, p.on_selection, p.on_selection),
        false => (p.text, p.text_weak, color),
    };
    let ink = if item.deprecated { weak } else { ink };
    let lit = if on { p.on_selection } else { p.accent };
    let line = |job: LayoutJob, x: f32| {
        let galley = ui.painter().layout_job(job);
        let at = pos2(x, rect.center().y - galley.size().y / 2.0);
        let right = x + galley.size().x;
        ui.painter()
            .galley(at.round_to_pixels(ui.pixels_per_point()), galley, ink);
        right
    };
    let mut job = highlighted(&item.label, letters, ink, lit);
    job.wrap = TextWrapping::truncate_at_width(rect.width() * 0.6);
    let end = line(job, rect.left() + 6.0);
    let mut job =
        LayoutJob::single_section(kind.to_owned(), TextFormat::simple(theme::small(), color));
    job.wrap = TextWrapping::truncate_at_width(90.0);
    let width = ui.painter().layout_job(job.clone()).size().x;
    line(job, rect.right() - width - 6.0);
    let room = rect.right() - width - 20.0 - end;
    if room > 40.0 {
        let detail = item.detail.lines().next().unwrap_or_default().to_owned();
        let mut job = LayoutJob::single_section(detail, TextFormat::simple(theme::small(), weak));
        job.wrap = TextWrapping::truncate_at_width(room);
        line(job, end + 10.0);
    }
}

fn explain(ui: &mut Ui, code: &str, documentation: &str) {
    if !code.is_empty() {
        ui.add(Label::new(RichText::new(code).font(theme::mono())).wrap());
    }
    if !documentation.is_empty() {
        let color = Palette::of(ui).text_weak;
        ui.add(Label::new(RichText::new(documentation).color(color)).wrap());
    }
}

/// How the function around the caret is called.
pub fn signature(ctx: &Context, id: Id, place: Rect, help: &SignatureHelp) {
    /// Of functions with many ways to call them.
    const MOST: usize = 6;
    let lines = help.ways.len().min(MOST) as f32;
    let about = if help.documentation.is_empty() {
        0.0
    } else {
        34.0
    };
    let height = lines * 20.0 + about + 12.0;
    let at = beside(ctx, place, height, true);
    floating(ctx, id, (at, vec2(WIDTH, height)), |ui| {
        ui.set_max_width(WIDTH + 120.0);
        let p = Palette::of(ui);
        for way in help.ways.iter().take(MOST) {
            let mut job = LayoutJob::default();
            let mut add = |range: Range<usize>, color: Color32| {
                if let Some(text) = way.text.get(range) {
                    job.append(text, 0.0, TextFormat::simple(theme::mono(), color));
                }
            };
            let active = way.active.and_then(|active| way.parameters.get(active));
            match active {
                Some(&(start, end)) => {
                    add(0..start, p.text_weak);
                    add(start..end, p.accent);
                    add(end..way.text.len(), p.text_weak);
                }
                None => add(0..way.text.len(), p.text_weak),
            }
            job.wrap.max_width = WIDTH + 100.0;
            ui.label(job);
        }
        if !help.documentation.is_empty() {
            explain(ui, "", &help.documentation);
        }
    });
}

/// What something is, what it is worth now, and what is wrong with it. Returns where that shows.
pub fn hover(
    ctx: &Context,
    id: Id,
    place: Rect,
    (hover, worth): (Option<&Hover>, Option<&str>),
    marks: &[&Mark],
) -> Rect {
    let lines = |text: &str, wide: usize| {
        let lines = text.lines().map(|line| line.chars().count() / wide + 1);
        lines.sum::<usize>() as f32 * 18.0
    };
    let mut height = 12.0 + marks.iter().map(|mark| lines(&mark.text, 70)).sum::<f32>();
    if let Some(worth) = worth {
        height += lines(worth, 60);
    }
    if let Some(hover) = hover {
        height += lines(&hover.text, 60) + lines(&hover.documentation, 70);
    }
    let at = beside(ctx, place, height, true);
    floating(ctx, id, (at, vec2(WIDTH, height)), |ui| {
        ui.set_max_width(WIDTH);
        let p = Palette::of(ui);
        if let Some(worth) = worth {
            let text = RichText::new(worth).font(theme::mono()).color(p.success);
            ui.add(Label::new(text).wrap());
        }
        for mark in marks {
            let color = match mark.severity {
                script_check::Severity::Unused => p.text_weak,
                script_check::Severity::Warning => p.warning,
                _ => p.error,
            };
            ui.add(Label::new(RichText::new(&mark.text).color(color)).wrap());
        }
        if let Some(hover) = hover {
            explain(ui, &hover.text, &hover.documentation);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, kind: CompletionKind, fits: bool) -> Completion {
        Completion {
            label: label.to_owned(),
            kind,
            insert: label.to_owned(),
            back: 0,
            detail: String::new(),
            documentation: String::new(),
            fits,
            deprecated: false,
            needs_colon: false,
        }
    }

    #[test]
    fn the_best_entry_is_first() {
        let names = ["raycast_all", "Ray", "crash", "raycast", "game"];
        let items = names.map(|name| item(name, CompletionKind::Name, name == "game"));
        let mut list = List::new(0, items.to_vec(), "");
        assert_eq!(list.chosen().unwrap().label, "game", "it fits");
        assert!(list.filter("ra"));
        assert_eq!(list.fitting.len(), 4);
        assert!(list.chosen().unwrap().label.starts_with("raycast"));
        list.step(-1);
        assert_eq!(list.chosen().unwrap().label, "crash");
        assert!(list.filter("raycast"));
        assert!(list.is_written());
        assert!(!list.filter("rax"));
        assert!(!list.filter("ray "));
    }

    #[test]
    fn paths_are_words_too() {
        let items = vec![item("./lib/steer", CompletionKind::Module, false)];
        let mut list = List::new(0, items, "./li");
        assert_eq!(list.fitting.len(), 1);
        assert!(!list.filter("./li\""));
    }
}
