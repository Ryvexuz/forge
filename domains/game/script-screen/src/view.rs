//! How a script looks: its lines with their colours, carets and marks.

use std::ops::Range;
use std::sync::Arc;

use script_check::Severity;
use studio_ui::controls::scroll::{RowScroll, Rows, scrollbar, show_rows};
use studio_ui::egui::emath::GuiRounding as _;
use studio_ui::egui::text::{CCursor, LayoutJob, TextFormat};
use studio_ui::egui::{Galley, Painter, StrokeKind};
use studio_ui::{
    Align2, Color32, Id, Palette, Pos2, Rect, Shape, Stroke, Ui, accesskit, pos2, theme, vec2,
};

use crate::colors::{Colors, Part};
use crate::document::Document;
use crate::editing;
use crate::stops::Breakpoint;
use crate::text::{Text, in_word};

/// Longer lines show only so many characters. Nobody writes them by hand.
const MOST_LETTERS: usize = 4000;
/// Around the line numbers.
const GAP: f32 = 10.0;
/// For breakpoints, left of the numbers.
const STRIP: f32 = 16.0;
/// More marks beside the scroll bar cannot be told apart.
const MOST_MARKS: usize = 2000;

/// Something wrong with a part of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub range: Range<usize>,
    pub severity: Severity,
    pub text: String,
}

/// A line at which the game stops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    /// The first letter in the line. It moves with the text.
    pub at: usize,
    /// What it does. Its line is the one in the file, and not used here.
    pub what: Breakpoint,
    /// The line is in the file, too, and so in the game.
    pub known: bool,
}

/// Where everything was in the last frame.
#[derive(Clone)]
struct Seen {
    rows: Rows,
    /// Where breakpoints end and the numbers begin.
    strip: f32,
    /// Where the text begins, without scrolling.
    left: f32,
}

#[derive(Default)]
pub struct View {
    scroll: RowScroll,
    across: f64,
    seen: Option<Seen>,
    /// Bring this place into view, in the middle if it is far away.
    reveal: Option<usize>,
    /// Since when the caret stands still. It does not blink while it moves.
    pub still: f64,
}

/// What there is to see besides the text.
pub struct Look<'a> {
    pub document: &'a Document,
    pub colors: &'a Colors,
    pub marks: &'a [Mark],
    pub stops: &'a [Stop],
    /// A place in the line at which the game stands still.
    pub standing: Option<usize>,
    pub hits: &'a [Range<usize>],
    /// What an input method is still putting together at the caret.
    pub preedit: &'a str,
    pub focused: bool,
    /// Where the control key and a click would lead somewhere.
    pub link: Option<Range<usize>>,
}

fn row_height(ui: &Ui) -> f32 {
    let row = ui.fonts_mut(|fonts| fonts.row_height(&theme::mono()));
    (row + 3.0).round()
}

/// A line up to its last character that shows.
fn cut(line: &str) -> &str {
    match line.char_indices().nth(MOST_LETTERS) {
        Some((end, _)) => &line[..end],
        None => line,
    }
}

fn lay_out(ui: &Ui, look: &Look<'_>, line: usize) -> Arc<Galley> {
    let p = Palette::of(ui);
    let text = look.document.text();
    let start = text.line_range(line).start;
    let content = cut(text.line(line));
    let format = |color: Color32| TextFormat::simple(theme::mono(), color);
    let unused = |at: usize| {
        let mut marks = look.marks.iter();
        marks.any(|mark| mark.severity == Severity::Unused && mark.range.contains(&(start + at)))
    };
    let mut job = LayoutJob::default();
    let mut done = 0;
    look.colors.line(text, line, |range, part| {
        let range = range.start.min(content.len())..range.end.min(content.len());
        if range.is_empty() {
            return;
        }
        if done < range.start {
            job.append(&content[done..range.start], 0.0, format(p.text));
        }
        let mut color = part.color(p);
        if unused(range.start) {
            color = color.gamma_multiply(0.55);
        }
        job.append(&content[range.clone()], 0.0, format(color));
        done = range.end;
    });
    if done < content.len() || content.is_empty() {
        job.append(&content[done..], 0.0, format(p.text));
    }
    job.wrap.max_width = f32::INFINITY;
    ui.painter().layout_job(job)
}

/// Points from the start of a line to a byte in it.
fn x_of(galley: &Galley, line: &str, at: usize) -> f32 {
    let letters = line[..at.min(line.len())].chars().count();
    galley.pos_from_cursor(CCursor::new(letters)).min.x
}

impl View {
    /// Shows a place in the next frame.
    pub fn reveal(&mut self, at: usize) {
        self.reveal = Some(at);
    }

    /// Lines on one page.
    pub fn page(&self) -> isize {
        let page = self.seen.as_ref().map_or(20, |seen| seen.rows.page());
        page.saturating_sub(1).max(1) as isize
    }

    /// The numbers of the lines are here.
    pub fn is_beside(&self, pos: Pos2) -> bool {
        self.seen
            .as_ref()
            .is_some_and(|seen| pos.x < seen.left - GAP / 2.0)
    }

    /// The line beside which breakpoints are set and taken away.
    pub fn stop_line(&self, pos: Pos2) -> Option<usize> {
        let seen = self.seen.as_ref()?;
        let inside = seen.rows.view.contains(pos) && pos.x < seen.strip;
        inside.then(|| seen.rows.at(pos.y))?
    }

    /// The place in the text that is the closest to one on the screen.
    pub fn at(&self, ui: &Ui, look: &Look<'_>, pos: Pos2) -> usize {
        let Some(seen) = &self.seen else {
            return 0;
        };
        let text = look.document.text();
        let above = pos.y < seen.rows.view.top();
        let last = text.lines() - 1;
        let line = match seen.rows.at(pos.y) {
            Some(line) => line.min(last),
            None if above => 0,
            None => last,
        };
        let galley = lay_out(ui, look, line);
        let x = pos.x - seen.left + self.across as f32;
        let letters = galley
            .cursor_from_pos(vec2(x, galley.size().y / 2.0))
            .index
            .0;
        let content = text.line(line);
        let at = content
            .char_indices()
            .nth(letters)
            .map_or(content.len(), |(at, _)| at);
        text.line_range(line).start + at
    }

    /// The name under a place on the screen. Beside the text there is none.
    pub fn word_at(&self, ui: &Ui, look: &Look<'_>, pos: Pos2) -> Option<Range<usize>> {
        let seen = self.seen.as_ref()?;
        seen.rows.at(pos.y)?;
        if self.is_beside(pos) || !seen.rows.view.contains(pos) {
            return None;
        }
        let at = self.at(ui, look, pos);
        let word = look.document.text().word(at);
        let place = self.rect_of(ui, look, word.clone())?;
        (!word.is_empty() && place.expand(1.0).contains(pos)).then_some(word)
    }

    /// Where a part of one line shows, even if that is out of view.
    pub fn rect_of(&self, ui: &Ui, look: &Look<'_>, range: Range<usize>) -> Option<Rect> {
        let seen = self.seen.as_ref()?;
        let text = look.document.text();
        let start = range.start.min(text.len());
        let line = text.line_of(start);
        let row = seen.rows.rect(line);
        let galley = lay_out(ui, look, line);
        let (first, content) = (text.line_range(line).start, text.line(line));
        let left = seen.left - self.across as f32;
        let x = |at: usize| left + x_of(&galley, content, text.floor(at) - first);
        let end = range.end.clamp(start, text.line_range(line).end.max(start));
        Some(Rect::from_x_y_ranges(x(start)..=x(end), row.y_range()))
    }

    /// Whether a place is among the lines that show.
    pub fn shows(&self, text: &Text, at: usize) -> bool {
        let seen = self.seen.as_ref();
        seen.is_some_and(|seen| {
            seen.rows
                .visible
                .contains(&text.line_of(at.min(text.len())))
        })
    }

    fn follow(&mut self, ui: &Ui, look: &Look<'_>, area: Rect, height: f32, width: f32) {
        let Some(at) = self.reveal.take() else {
            return;
        };
        let text = look.document.text();
        let at = text.floor(at.min(text.len()));
        let line = text.line_of(at);
        let (top, height) = (line as f64 * f64::from(height), f64::from(height));
        let page = f64::from(area.height());
        let far = top + 4.0 * height < self.scroll.offset
            || top > self.scroll.offset + page + 4.0 * height;
        if far {
            self.scroll.offset = (top - page / 2.0).max(0.0);
        }
        self.scroll.reveal(line);
        let content = text.line(line);
        let galley = lay_out(ui, look, line);
        let x = f64::from(x_of(&galley, content, at - text.line_range(line).start));
        let width = f64::from(width);
        let margin = 40.0_f64.min(width / 4.0);
        if x < self.across + 1.0 {
            self.across = (x - margin).max(0.0);
        } else if x > self.across + width - margin {
            self.across = x - width + margin;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, id: Id, rect: Rect, look: &Look<'_>) {
        let p = Palette::of(ui);
        let text = look.document.text();
        let height = row_height(ui);
        let letter = ui.fonts_mut(|fonts| fonts.glyph_width(&theme::mono(), '0'));
        let digits = text.lines().ilog10().max(2) as f32 + 1.0;
        let gutter = (STRIP + digits * letter + 2.0 * GAP).round();

        ui.painter().rect_filled(rect, 0.0, p.field);
        // The bar for long lines stays, so that nothing jumps while someone types.
        let shown = rect.width() - gutter - theme::size::SCROLLBAR;
        let longest = (text.longest().min(MOST_LETTERS) + 4) as f32 * letter;
        let long = longest > shown;
        let lines = match long {
            true => rect.with_max_y(rect.bottom() - theme::size::SCROLLBAR),
            false => rect,
        };
        self.follow(ui, look, lines, height, shown);
        if long {
            let bar = Rect::from_min_max(
                pos2(rect.left() + gutter, lines.bottom()),
                pos2(rect.left() + gutter + shown, rect.bottom()),
            );
            if ui.rect_contains_pointer(rect) {
                ui.input_mut(|input| {
                    self.across -= f64::from(input.smooth_scroll_delta.x);
                    input.smooth_scroll_delta.x = 0.0;
                });
            }
            let id = id.with("horizontal bar");
            let way = accesskit::Orientation::Horizontal;
            scrollbar(ui, id, bar, way, &mut self.across, f64::from(longest));
        } else {
            self.across = 0.0;
        }

        let (across, still) = (self.across as f32, self.still);
        let rows = show_rows(
            ui,
            id,
            lines,
            &mut self.scroll,
            text.lines(),
            height,
            |ui, rows| {
                let left = rows.view.left() + gutter;
                paint(ui, look, rows, (left, across), still);
                rows.clone()
            },
        );
        overview(ui, look, &rows, lines);
        let left = rows.view.left() + gutter;
        let strip = rows.view.left() + STRIP + GAP / 2.0;
        self.seen = Some(Seen { rows, strip, left });
    }
}

fn paint(ui: &Ui, look: &Look<'_>, rows: &Rows, (left, across): (f32, f32), still: f64) {
    let p = Palette::of(ui);
    let text = look.document.text();
    let whole = ui.painter();
    let inside = rows.view.with_min_x(left - 2.0);
    let painter = whole.with_clip_rect(inside.intersect(ui.clip_rect()));
    let main = look.document.caret();
    let current = text.line_of(main.head);
    let word = same_word(look);
    let brackets = editing::brackets(look.document, look.colors);
    for line in rows.visible.clone() {
        let row = rows.rect(line);
        let range = text.line_range(line);
        let content = text.line(line);
        let galley = lay_out(ui, look, line);
        let x = |at: usize| left - across + x_of(&galley, content, at - range.start);
        // A part of the text that touches this line, and whether it goes on below.
        let part = |of: &Range<usize>| {
            if of.start > range.end || of.end < range.start {
                return None;
            }
            let part = of.start.max(range.start)..of.end.min(range.end);
            let area = Rect::from_x_y_ranges(x(part.start)..=x(part.end), row.y_range());
            Some((area, of.end > range.end))
        };
        let here = |at: usize| (range.start..=range.end).contains(&at);
        let stands = look.standing.is_some_and(here);
        if stands {
            painter.rect_filled(row, 0.0, p.warning.gamma_multiply(0.25));
        } else if line == current && look.focused && main.is_empty() {
            painter.rect_filled(row, 0.0, p.row_hover);
        }
        let first = look.hits.partition_point(|hit| hit.end < range.start);
        for hit in look.hits[first..]
            .iter()
            .take_while(|hit| hit.start <= range.end)
        {
            if let Some((area, _)) = part(hit) {
                painter.rect_filled(area, 2.0, p.warning.gamma_multiply(0.3));
            }
        }
        for caret in look.document.carets() {
            let chosen = caret.range();
            if chosen.is_empty() {
                continue;
            }
            if let Some((mut area, below)) = part(&chosen) {
                if below {
                    // The end of the line belongs to it.
                    area.max.x += 6.0;
                }
                let idle = p.selection_idle;
                let color = if look.focused { p.selection } else { idle };
                painter.rect_filled(area, 0.0, color);
            }
        }
        if let Some(word) = &word {
            for at in words(content, word) {
                let at = range.start + at;
                if let Some((area, _)) = part(&(at..at + word.len())) {
                    let stroke = Stroke::new(1.0, p.control_border);
                    painter.rect_stroke(area, 2.0, stroke, StrokeKind::Inside);
                }
            }
        }
        for at in brackets.into_iter().flat_map(|(a, b)| [a, b]) {
            if range.contains(&at)
                && let Some((area, _)) = part(&(at..at + 1))
            {
                let stroke = Stroke::new(1.0, p.accent);
                painter.rect_stroke(area, 2.0, stroke, StrokeKind::Inside);
            }
        }
        let top = row.center().y - galley.size().y / 2.0;
        let place = pos2(left - across, top).round_to_pixels(ui.pixels_per_point());
        let height = galley.size().y;
        painter.galley(place, galley.clone(), p.text);
        if cut(content).len() < content.len() {
            let at = pos2(place.x + galley.size().x + 4.0, row.center().y);
            let more = "… this line is too long to show";
            painter.text(at, Align2::LEFT_CENTER, more, theme::small(), p.text_weak);
        }
        let base = top + height;
        for mark in look.marks {
            if mark.severity == Severity::Unused {
                continue;
            }
            if let Some((area, _)) = part(&mark.range) {
                let color = match mark.severity {
                    Severity::Syntax | Severity::Type => p.error,
                    _ => p.warning,
                };
                let end = area.right().max(area.left() + 6.0);
                wave(&painter, area.left(), end, base, color);
            }
        }
        if let Some((area, _)) = look.link.as_ref().and_then(&part)
            && area.width() > 0.0
        {
            painter.hline(area.x_range(), base, Stroke::new(1.0, p.accent));
        }
        let still = ui.input(|input| input.time) - still;
        let on = !ui.visuals().text_cursor.blink || still % 1.0 < 0.5;
        for caret in look.document.carets() {
            let at = caret.head;
            if at < range.start || at > range.end || !look.focused {
                continue;
            }
            let mut place = x(at);
            if *caret == main && !look.preedit.is_empty() {
                let ink = p.text;
                let from = pos2(place, row.center().y);
                let shown = painter.layout_no_wrap(look.preedit.to_owned(), theme::mono(), ink);
                let area = Align2::LEFT_CENTER.anchor_size(from, shown.size());
                painter.rect_filled(area, 0.0, p.field);
                painter.galley(area.min, shown, ink);
                painter.hline(area.x_range(), area.bottom(), Stroke::new(1.0, ink));
                place = area.right();
            }
            if on {
                painter.vline(place, row.y_range(), Stroke::new(1.5, p.text));
            }
        }
        let worst = look
            .marks
            .iter()
            .filter(|mark| range.start <= mark.range.start && mark.range.start <= range.end);
        let worst = worst.map(|mark| mark.severity).min();
        let color = match worst {
            Some(Severity::Syntax | Severity::Type) => p.error,
            Some(Severity::Warning) => p.warning,
            _ if line == current => p.text,
            _ => p.text_disabled,
        };
        let middle = pos2(rows.view.left() + STRIP / 2.0 + 3.0, row.center().y);
        if let Some(stop) = look.stops.iter().find(|stop| here(stop.at)) {
            sign(whole, middle, stop, p);
        }
        if stands {
            let points = [vec2(-3.0, -4.0), vec2(4.0, 0.0), vec2(-3.0, 4.0)];
            let points = points.map(|to| middle + to).to_vec();
            let edge = Stroke::new(1.0, p.field);
            whole.add(Shape::convex_polygon(points, p.warning, edge));
        }
        let at = pos2(left - GAP, row.center().y);
        let number = (line + 1).to_string();
        whole.text(at, Align2::RIGHT_CENTER, number, theme::mono(), color);
    }
}

/// A breakpoint: a disc, or a diamond if it only writes, with a line in it if it is not for every
/// pass. It is empty while the game does not know it.
fn sign(painter: &Painter, middle: Pos2, stop: &Stop, p: &Palette) {
    let full = stop.known && !stop.what.off;
    let color = if stop.what.off { p.text_weak } else { p.error };
    let edge = Stroke::new(1.0, color);
    if stop.what.log.is_some() {
        let points = [
            vec2(0.0, -5.5),
            vec2(5.5, 0.0),
            vec2(0.0, 5.5),
            vec2(-5.5, 0.0),
        ];
        let points = points.map(|to| middle + to).to_vec();
        painter.add(match full {
            true => Shape::convex_polygon(points, color, Stroke::NONE),
            false => Shape::closed_line(points, edge),
        });
    } else if full {
        painter.circle_filled(middle, 5.0, color);
    } else {
        painter.circle_stroke(middle, 4.5, edge);
    }
    if stop.what.condition.is_some() || stop.what.skip > 0 {
        let color = if full { p.field } else { color };
        let across = middle.x - 3.0..=middle.x + 3.0;
        painter.hline(across, middle.y, Stroke::new(2.0, color));
    }
}

/// The name that the caret is in, to show where else it stands.
fn same_word<'a>(look: &Look<'a>) -> Option<&'a str> {
    let text = look.document.text();
    let caret = look.document.caret();
    let word = text.word(caret.head);
    let whole = caret.is_empty() || caret.range() == word;
    let name = &text.as_str()[word.clone()];
    let named = !name.is_empty()
        && !matches!(
            look.colors.part_at(text, word.start),
            Part::Keyword | Part::Comment | Part::String | Part::Value
        );
    (whole && named && look.document.carets().len() == 1).then_some(name)
}

/// Where a name stands in a line.
fn words(line: &str, name: &str) -> Vec<usize> {
    let bytes = line.as_bytes();
    let free = |at: Option<&u8>| at.is_none_or(|byte| !in_word(*byte));
    let hits = line.match_indices(name).map(|(at, _)| at);
    hits.filter(|&at| {
        free(at.checked_sub(1).and_then(|at| bytes.get(at))) && free(bytes.get(at + name.len()))
    })
    .collect()
}

fn wave(painter: &Painter, left: f32, right: f32, y: f32, color: Color32) {
    let steps = ((right - left) / 2.0).ceil().min(2000.0) as usize;
    let points = (0..=steps).map(|step| {
        let x = (left + step as f32 * 2.0).min(right);
        pos2(x, if step % 2 == 0 { y } else { y - 2.0 })
    });
    painter.add(Shape::line(points.collect(), Stroke::new(1.0, color)));
}

/// Where in the whole script something is, beside the scroll bar.
fn overview(ui: &Ui, look: &Look<'_>, rows: &Rows, area: Rect) {
    if rows.view.right() >= area.right() {
        return;
    }
    let p = Palette::of(ui);
    let text = look.document.text();
    let mark = |at: usize, color: Color32| {
        let share = text.line_of(at.min(text.len())) as f32 / text.lines() as f32;
        let y = area.top() + share * (area.height() - 2.0);
        let line = Rect::from_x_y_ranges(area.right() - 3.0..=area.right(), y..=y + 2.0);
        ui.painter().rect_filled(line, 0.0, color);
    };
    for hit in look.hits.iter().take(MOST_MARKS) {
        mark(hit.start, p.warning.gamma_multiply(0.6));
    }
    for problem in look.marks.iter().take(MOST_MARKS) {
        match problem.severity {
            Severity::Syntax | Severity::Type => mark(problem.range.start, p.error),
            Severity::Warning => mark(problem.range.start, p.warning),
            Severity::Unused => {}
        }
    }
}
