//! Finding things by typing a few of their letters.

use egui::accesskit::{Live, Role};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, Id, Key, Modifiers, Response, Sense, Ui, WidgetInfo, vec2};

use super::scroll::{RowScroll, show_rows};
use super::text::TextField;
use super::{describe, elided, load, store, take_key, text_at, text_beside};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, size, small};

/// How well a text fits what was typed, and which characters matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Matched characters, counted in characters from the start.
    pub positions: Vec<usize>,
}

/// Looks for the typed letters in order, not necessarily next to each other:
/// `crlt` finds “Create Light”. Several words may come in any order. Returns
/// `None` when a letter is missing. An empty query fits everything.
///
/// Whole words, starts of words and unbroken runs score higher, long gaps and
/// long texts lower.
pub fn fuzzy_match(query: &str, text: &str) -> Option<Match> {
    let text: Vec<char> = text.chars().collect();
    let folded: Vec<char> = text.iter().map(|&c| fold(c)).collect();
    let mut positions = Vec::new();
    let mut score = 0;
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().map(fold).collect();
        let found = best_run(&word, &text, &folded)?;
        score += found.score;
        positions.extend(found.positions);
    }
    positions.sort_unstable();
    positions.dedup();
    if !positions.is_empty() {
        score -= text.len() as i32 / 8;
        if positions.len() == text.iter().filter(|c| !c.is_whitespace()).count() {
            score += 10; // nothing was left out
        }
    }
    Some(Match { score, positions })
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn starts_word(text: &[char], at: usize) -> bool {
    at == 0 || {
        let (before, here) = (text[at - 1], text[at]);
        !before.is_alphanumeric() || (before.is_lowercase() && here.is_uppercase())
    }
}

/// The best placement of all letters of one word, by dynamic programming.
fn best_run(word: &[char], text: &[char], folded: &[char]) -> Option<Match> {
    const NONE: i32 = i32::MIN / 2;
    let (rows, columns) = (word.len(), text.len());
    if rows > columns {
        return None;
    }
    // Best score with letter `row` placed exactly at `column`.
    let mut scores = vec![NONE; rows * columns];
    let mut from = vec![usize::MAX; rows * columns];
    for row in 0..rows {
        // Best earlier placement of the previous letter, with its gap paid for.
        let mut carried = (NONE, usize::MAX);
        for column in 0..columns {
            if row > 0 && column >= 2 {
                let skipped = scores[(row - 1) * columns + column - 2] - 3;
                carried.0 -= 1;
                if skipped > carried.0 {
                    carried = (skipped, column - 2);
                }
            }
            if folded[column] != word[row] {
                continue;
            }
            let place = if starts_word(text, column) { 18 } else { 10 };
            let (base, previous) = if row == 0 {
                (-(column as i32).min(6) / 2, usize::MAX)
            } else {
                let next_to = if column > 0 {
                    scores[(row - 1) * columns + column - 1] + 8
                } else {
                    NONE
                };
                if next_to >= carried.0 {
                    (next_to, column.wrapping_sub(1))
                } else {
                    carried
                }
            };
            if base > NONE / 2 {
                scores[row * columns + column] = base + place;
                from[row * columns + column] = previous;
            }
        }
    }
    let last = &scores[(rows - 1) * columns..];
    let (mut column, &score) = last
        .iter()
        .enumerate()
        .max_by_key(|&(column, &score)| (score, std::cmp::Reverse(column)))?;
    if score <= NONE / 2 {
        return None;
    }
    let mut positions = vec![0; rows];
    for row in (0..rows).rev() {
        positions[row] = column;
        column = from[row * columns + column];
    }
    // The whole word, on its own, is the best there is.
    let first = positions[0];
    let last = positions[rows - 1];
    let whole = last - first + 1 == rows
        && starts_word(text, first)
        && (last + 1 == columns || !text[last + 1].is_alphanumeric());
    Some(Match {
        score: score + if whole { 25 } else { 0 },
        positions,
    })
}

/// Text with the matched letters picked out.
pub fn highlighted(text: &str, matched: &[usize], ink: Color32, accent: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut run = String::new();
    let mut lit = false;
    let mut flush = |run: &mut String, lit: bool| {
        if !run.is_empty() {
            let mut format = TextFormat::simple(body(), if lit { accent } else { ink });
            if lit {
                format.font_id = crate::theme::body_medium();
            }
            job.append(run, 0.0, format);
            run.clear();
        }
    };
    for (index, character) in text.chars().enumerate() {
        let now = matched.binary_search(&index).is_ok();
        if now != lit {
            flush(&mut run, lit);
            lit = now;
        }
        run.push(character);
    }
    flush(&mut run, lit);
    job
}

/// One thing that can be found.
#[derive(Clone, Debug, Default)]
pub struct Entry<'a> {
    pub text: &'a str,
    /// Shown after the text, in a weaker colour. Also searched.
    pub detail: &'a str,
    /// Shown at the right edge, such as a shortcut.
    pub right: String,
    pub icon: Option<Icon>,
    pub enabled: bool,
}

#[derive(Clone, Default)]
struct ListState {
    cursor: usize,
    query: String,
    scroll: RowScroll,
}

/// Remembers nothing outside egui; `query` belongs to the caller.
pub struct SearchList<'a> {
    pub name: &'a str,
    pub hint: &'a str,
    /// How many results show before the list scrolls.
    pub rows: usize,
}

/// What a search list gives back.
pub struct Found {
    /// The text field.
    pub field: Response,
    /// The entry that was picked in this frame.
    pub picked: Option<usize>,
}

impl SearchList<'_> {
    /// Shows a text field and the fitting entries below it, best first.
    ///
    /// The keyboard stays in the field: Up and Down move through the results,
    /// Enter picks. `rank` can lift entries, for instance ones used before.
    pub fn show(
        &self,
        ui: &mut Ui,
        id: Id,
        query: &mut String,
        entries: &[Entry<'_>],
        rank: impl Fn(usize) -> i32,
    ) -> Found {
        let p = Palette::of(ui);
        let mut state: ListState = load(ui, id);
        let focused = ui.memory(|memory| memory.has_focus(id));
        let mut steps = 0i64;
        let mut entered = false;
        if focused {
            let ctx = ui.ctx();
            for (key, amount) in [
                (Key::ArrowDown, 1),
                (Key::ArrowUp, -1),
                (Key::PageDown, self.rows as i64),
                (Key::PageUp, -(self.rows as i64)),
            ] {
                steps += take_key(ctx, Modifiers::NONE, key) as i64 * amount;
            }
            entered = take_key(ctx, Modifiers::NONE, Key::Enter) > 0;
        }
        let field = TextField::new(self.name)
            .hint(self.hint)
            .icon(Icon::Search)
            .id(id)
            .show(ui, query)
            .response;

        let mut found: Vec<(usize, Match)> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let joined;
                let text = if entry.detail.is_empty() {
                    entry.text
                } else {
                    joined = format!("{} {}", entry.text, entry.detail);
                    &joined
                };
                fuzzy_match(query, text).map(|found| (index, found))
            })
            .collect();
        found.sort_by_key(|(index, found)| (std::cmp::Reverse(found.score + rank(*index)), *index));

        if state.query != *query {
            state.query.clone_from(query);
            state.cursor = 0;
            state.scroll = RowScroll::default();
        }
        let last = found.len().saturating_sub(1);
        if steps != 0 {
            state.cursor = (state.cursor as i64 + steps).clamp(0, last as i64) as usize;
            state.scroll.reveal(state.cursor);
        }
        state.cursor = state.cursor.min(last);

        let mut picked = None;
        let height = size::CONTROL + 2.0;
        let shown = found.len().clamp(1, self.rows);
        let (_, area) = ui.allocate_space(vec2(ui.available_width(), shown as f32 * height));
        let list_id = id.with("results");
        let mut current = None;
        let mut list = ui.new_child(
            egui::UiBuilder::new()
                .scope_id(list_id)
                .max_rect(area)
                .accessibility_role(Role::ListBox)
                .accessibility_label(format!("{} results", self.name)),
        );
        describe(list.ctx(), list_id, area, |_| {});
        if found.is_empty() {
            let text = if entries.is_empty() {
                "Nothing here yet"
            } else {
                "No match"
            };
            let rect = area;
            let galley = elided(ui.painter(), text, body(), p.text_weak, rect.width());
            text_at(ui.painter(), rect.left() + 8.0, rect.center().y, galley);
        }
        let mut scroll = state.scroll;
        show_rows(
            &mut list,
            list_id.with("scroll"),
            area,
            &mut scroll,
            found.len(),
            height,
            |ui, rows| {
                for row in rows.visible.clone() {
                    let (index, matched) = &found[row];
                    let entry = &entries[*index];
                    let rect = rows.rect(row);
                    let row_id = list_id.with(*index);
                    // The keyboard stays in the text field.
                    let response = ui.interact(rect, row_id, Sense::CLICK);
                    let on = row == state.cursor;
                    response.widget_info(|| {
                        WidgetInfo::labeled(Role::ListBoxOption, entry.enabled, entry.text)
                    });
                    ui.ctx().accesskit_node_builder(row_id, |node| {
                        node.set_selected(on);
                        node.set_position_in_set(row);
                        node.set_size_of_set(found.len());
                        if !entry.detail.is_empty() {
                            node.set_description(entry.detail);
                        }
                    });
                    if on {
                        current = Some(row_id);
                    }
                    paint_entry(ui, rect, entry, matched, on, response.hovered());
                    if response.clicked() && entry.enabled {
                        picked = Some(*index);
                    }
                }
            },
        );
        state.scroll = scroll;
        if entered
            && let Some((index, _)) = found.get(state.cursor)
            && entries[*index].enabled
        {
            picked = Some(*index);
        }
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_role(Role::SearchInput);
            node.set_live(Live::Polite);
            if let Some(current) = current {
                node.set_active_descendant(current.accesskit_id());
            }
        });
        // Enter ends typing in a text field, but here the list may stay open.
        if entered {
            field.request_focus();
        }
        store(ui, id, state);
        Found { field, picked }
    }
}

fn paint_entry(
    ui: &Ui,
    rect: egui::Rect,
    entry: &Entry<'_>,
    matched: &Match,
    on: bool,
    hovered: bool,
) {
    let p = Palette::of(ui);
    let painter = ui.painter();
    if on {
        painter.rect_filled(rect, RADIUS, p.selection);
    } else if hovered {
        painter.rect_filled(rect, RADIUS, p.row_hover);
    }
    let (ink, weak, accent) = match (entry.enabled, on) {
        (false, true) => (p.on_selection, p.on_selection, p.on_selection),
        (false, false) => (p.text_disabled, p.text_disabled, p.text_disabled),
        (true, true) => (p.on_selection, p.on_selection, p.on_selection),
        (true, false) => (p.text, p.text_weak, p.accent),
    };
    let mut x = rect.left() + 8.0;
    if let Some(icon) = entry.icon {
        let at = egui::Rect::from_center_size(
            egui::pos2(x + 8.0, rect.center().y),
            egui::Vec2::splat(size::ICON),
        );
        icon.paint(painter, at, weak);
    }
    x += size::ICON + 8.0;
    let mut right = rect.right() - 8.0;
    let shortcut = (!entry.right.is_empty())
        .then(|| painter.layout_no_wrap(entry.right.clone(), small(), weak));
    if let Some(shortcut) = &shortcut {
        right -= shortcut.size().x + 12.0;
    }
    let count = entry.text.chars().count();
    let split = matched.positions.partition_point(|&at| at < count);
    let mut job = highlighted(entry.text, &matched.positions[..split], ink, accent);
    job.wrap = TextWrapping::truncate_at_width(right - x);
    let title = painter.layout_job(job);
    let middle = rect.center().y;
    let detail_x = x + title.size().x + 10.0;
    if !entry.detail.is_empty() && right - detail_x > 16.0 {
        let detail = elided(painter, entry.detail, small(), weak, right - detail_x);
        text_beside(painter, detail_x, middle, &title, detail);
    }
    if let Some(shortcut) = shortcut {
        text_beside(painter, right + 12.0, middle, &title, shortcut);
    }
    text_at(painter, x, middle, title);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order<'a>(query: &str, texts: &[&'a str]) -> Vec<&'a str> {
        let mut found: Vec<_> = texts
            .iter()
            .filter_map(|text| fuzzy_match(query, text).map(|m| (m.score, *text)))
            .collect();
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        found.into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn letters_are_found_in_order() {
        let found = fuzzy_match("crlt", "Create Light").expect("fits");
        assert_eq!(found.positions, [0, 1, 7, 11]);
        assert!(fuzzy_match("ltz", "Create Light").is_none());
        assert_eq!(fuzzy_match("", "anything").map(|m| m.score), Some(0));
    }

    #[test]
    fn starts_of_words_and_whole_words_win() {
        assert_eq!(
            order("save", &["Vase", "Autosave every hour", "Save As", "Save"]),
            ["Save", "Save As", "Autosave every hour"]
        );
        assert_eq!(
            order("pl", &["Sample", "Play", "Point Light"])[0..2],
            ["Play", "Point Light"]
        );
    }

    #[test]
    fn words_may_come_in_any_order() {
        assert!(fuzzy_match("light point", "Point Light").is_some());
        assert_eq!(
            fuzzy_match("ö", "Größe").map(|m| m.positions),
            Some(vec![2])
        );
    }
}
