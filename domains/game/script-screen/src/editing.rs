//! What keys do to a script: typing with brackets and blocks that close themselves, lines that
//! move, comments, and carets in several places.

use std::ops::Range;

use crate::colors::{Colors, Part};
use crate::document::{Caret, Document, Kind};
use crate::text::{Edit, Text};

/// Where a caret goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    /// So many lines.
    Pages(isize),
    /// The first letter of the line, and from there its start.
    LineStart,
    LineEnd,
    TextStart,
    TextEnd,
}

/// One level of indentation in this script.
pub fn indent_unit(text: &Text) -> &'static str {
    const SPACES: &str = "        ";
    let lines = (0..text.lines().min(1000)).map(|line| text.indent(line));
    let first = lines
        .filter(|indent| !indent.is_empty())
        .min_by_key(|indent| indent.len());
    match first {
        Some(indent) if indent.starts_with('\t') => "\t",
        // One space is the rest of a comment, and no step.
        Some(indent) if (2..=8).contains(&indent.len()) => &SPACES[..indent.len()],
        _ => &SPACES[..4],
    }
}

/// The characters before a place in its line.
fn column(text: &Text, at: usize) -> usize {
    let start = text.line_range(text.line_of(at)).start;
    text.as_str()[start..at].chars().count()
}

fn at_column(text: &Text, line: usize, column: usize) -> usize {
    let range = text.line_range(line);
    let mut letters = text.line(line).char_indices();
    letters
        .nth(column)
        .map_or(range.end, |(at, _)| range.start + at)
}

fn moved(text: &Text, caret: Caret, to: Move, select: bool) -> Caret {
    let at = caret.head;
    let line = text.line_of(at);
    let lines = |by: isize| {
        let wanted = caret.column.unwrap_or_else(|| column(text, at));
        let to = line.saturating_add_signed(by).min(text.lines() - 1);
        let head = match to == line {
            // Beyond the first and last line there is only their start and end.
            true if by < 0 => 0,
            true => text.len(),
            false => at_column(text, to, wanted),
        };
        (head, Some(wanted))
    };
    let (head, column) = match to {
        // A selection ends before the caret moves.
        Move::Left if !select && !caret.is_empty() => (caret.range().start, None),
        Move::Right if !select && !caret.is_empty() => (caret.range().end, None),
        Move::Left => (text.before(at), None),
        Move::Right => (text.after(at), None),
        Move::WordLeft => (text.next_word(at, false), None),
        Move::WordRight => (text.next_word(at, true), None),
        Move::Up => lines(-1),
        Move::Down => lines(1),
        Move::Pages(by) => lines(by),
        Move::LineStart => {
            let start = text.line_range(line).start;
            let first = start + text.indent(line).len();
            (if at == first { start } else { first }, None)
        }
        Move::LineEnd => (text.line_range(line).end, None),
        Move::TextStart => (0, None),
        Move::TextEnd => (text.len(), None),
    };
    Caret {
        anchor: if select { caret.anchor } else { head },
        head,
        column,
    }
}

pub fn go(document: &mut Document, to: Move, select: bool) {
    let text = document.text();
    let carets = document.carets().iter();
    let carets: Vec<Caret> = carets
        .map(|caret| moved(text, *caret, to, select))
        .collect();
    let main = main(document);
    document.set_carets(carets, main);
}

fn main(document: &Document) -> usize {
    let main = document.caret();
    let mut carets = document.carets().iter();
    carets.position(|caret| *caret == main).unwrap_or(0)
}

// --- Typing ----------------------------------------------------------------

const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

fn closer(typed: char) -> Option<char> {
    let pair = PAIRS.iter().find(|(open, _)| *open == typed);
    match pair {
        Some((_, close)) => Some(*close),
        None => matches!(typed, '"' | '\'' | '`').then_some(typed),
    }
}

/// Writes text at every caret, in place of what is selected.
pub fn insert(document: &mut Document, colors: &Colors, typed: &str, now: f64) {
    let mut letters = typed.chars();
    let one = letters.next().filter(|_| letters.next().is_none());
    if let Some(typed) = one
        && (wrap(document, typed, now) || step_over(document, typed))
    {
        return;
    }
    let text = document.text();
    let mut edits = Vec::new();
    let mut backs = Vec::new();
    for caret in document.carets() {
        let range = caret.range();
        let mut new = typed.to_owned();
        let mut back = 0;
        if let Some(close) = one.and_then(closer)
            && closes(text, colors, &range, one.unwrap_or_default())
        {
            new.push(close);
            back = close.len_utf8();
        }
        edits.push(Edit::new(range, new));
        backs.push(back);
    }
    // A new word is a new step.
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let begins = one.is_some_and(|c| !c.is_whitespace())
        && space(text.char_before(document.caret().range().start));
    if begins {
        document.close_step();
    }
    let kind = if one.is_some() {
        Kind::Typing
    } else {
        Kind::Whole
    };
    let label = if one.is_some() { "Typing" } else { "Paste" };
    replace(document, label, (kind, now), edits, &backs);
    if one.is_some() {
        level_out(document, now);
    }
}

/// Changes the text at each caret, and puts the carets so many bytes before the end of what is new.
fn replace(
    document: &mut Document,
    label: &'static str,
    step: (Kind, f64),
    edits: Vec<Edit>,
    backs: &[usize],
) {
    let mut moved = 0_isize;
    let carets = edits.iter().zip(backs).map(|(edit, back)| {
        let start = edit.range.start.wrapping_add_signed(moved);
        moved += edit.text.len() as isize - edit.range.len() as isize;
        Caret::at(start + edit.text.len() - back)
    });
    let carets = carets.collect();
    document.change(label, step, edits, Some(carets));
}

/// Whether what was opened here is best closed at once.
fn closes(text: &Text, colors: &Colors, range: &Range<usize>, typed: char) -> bool {
    let next = text.char_at(range.end);
    let free = next.is_none_or(|next| next.is_whitespace() || ")]},;".contains(next));
    if !free || colors.in_text(text, range.start) {
        return false;
    }
    let quote = !PAIRS.iter().any(|(open, _)| *open == typed);
    // In front of a name, a quote is the end of a text.
    let name = |c: char| c.is_alphanumeric() || c == '_' || c == typed;
    !(quote && text.char_before(range.start).is_some_and(name))
}

/// Puts what is selected between brackets or quotes.
fn wrap(document: &mut Document, typed: char, now: f64) -> bool {
    let Some(close) = closer(typed) else {
        return false;
    };
    let carets = document.carets().to_vec();
    if carets.iter().any(Caret::is_empty) {
        return false;
    }
    let mut edits = Vec::new();
    let mut new = Vec::new();
    for (index, caret) in carets.iter().enumerate() {
        let range = caret.range();
        edits.push(Edit::new(range.start..range.start, typed));
        edits.push(Edit::new(range.end..range.end, close));
        // Both are one byte.
        let by = 2 * index + 1;
        new.push(Caret::new(caret.anchor + by, caret.head + by));
    }
    document.change("Put in Brackets", (Kind::Whole, now), edits, Some(new));
    true
}

/// Goes over a bracket or quote that is there already, instead of writing it twice.
fn step_over(document: &mut Document, typed: char) -> bool {
    let text = document.text();
    let quote = matches!(typed, '"' | '\'' | '`');
    if !quote && !PAIRS.iter().any(|(_, close)| *close == typed) {
        return false;
    }
    let over = document.carets().iter().all(|caret| {
        if !caret.is_empty() || text.char_at(caret.head) != Some(typed) {
            return false;
        }
        let line = text.line(text.line_of(caret.head));
        if quote {
            // Only the end of a text. An odd number means that one is still open.
            return line.matches(typed).count().is_multiple_of(2)
                && text.char_before(caret.head) != Some('\\');
        }
        // Unless this one is still missing.
        let open = PAIRS.iter().find(|(_, close)| *close == typed);
        let open = open.map_or(typed, |(open, _)| *open);
        line.matches(open).count() <= line.matches(typed).count()
    });
    if over {
        let carets = document.carets().iter();
        let carets = carets.map(|caret| Caret::at(caret.head + 1)).collect();
        let main = main(document);
        document.set_carets(carets, main);
    }
    over
}

/// What a line opens for the ones below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opens {
    Nothing,
    /// A block, and the word that closes it.
    Block(&'static str),
    /// `then` or `else` in the middle of an `if`, and brackets.
    Inside,
}

/// The words and signs of code in a part of a line.
fn code<'a>(text: &'a Text, colors: &Colors, line: usize, upto: usize) -> Vec<&'a str> {
    let start = text.line_range(line).start;
    let content = text.line(line);
    let mut found = Vec::new();
    colors.line(text, line, |range, part| {
        if !part.is_text() && start + range.end <= upto {
            found.push(&content[range]);
        }
    });
    found
}

fn opens(words: &[&str]) -> Opens {
    // Blocks that are open at the end of the line. `if` in the middle of a value has no `end`,
    // but then the line does not end with `then`.
    let mut blocks: Vec<&'static str> = Vec::new();
    for (at, word) in words.iter().enumerate() {
        match *word {
            "function" | "do" | "then" => blocks.push("end"),
            "repeat" => blocks.push("until"),
            "end" | "until" => {
                blocks.pop();
            }
            // The value `if a then b else c`.
            "else" if at + 1 < words.len() => {
                blocks.pop();
            }
            _ => {}
        }
    }
    match words.last() {
        Some(&"else") => return Opens::Block("end"),
        Some(&("(" | "[" | "{")) => return Opens::Inside,
        _ => {}
    }
    blocks
        .last()
        .map_or(Opens::Nothing, |close| Opens::Block(close))
}

/// Whether the block that a line opens is closed further down.
fn is_closed(text: &Text, line: usize, indent: &str) -> bool {
    for below in line + 1..text.lines() {
        let content = text.line(below).trim();
        if content.is_empty() {
            continue;
        }
        let own = text.indent(below);
        if own.len() > indent.len() {
            return true;
        }
        let word = content
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .next();
        let closes = matches!(word, Some("end" | "else" | "elseif" | "until"));
        return own.len() == indent.len() && closes;
    }
    false
}

/// A new line that begins where its block does. A block that is still open gets its end.
pub fn new_line(document: &mut Document, colors: &Colors, now: f64) {
    let text = document.text();
    let unit = indent_unit(text);
    let mut edits = Vec::new();
    let mut backs = Vec::new();
    for caret in document.carets() {
        let range = caret.range();
        let line = text.line_of(range.start);
        let whole = text.line_range(line);
        let indent = &text.indent(line)[..text.indent(line).len().min(range.start - whole.start)];
        let mut new = format!("\n{indent}");
        let mut back = 0;
        let mut end = range.end;
        if !colors.in_text(text, range.start) {
            let rest_range = range.end..text.line_range(text.line_of(range.end)).end;
            let rest = &text.as_str()[rest_range.clone()];
            let tail = rest.trim();
            match opens(&code(text, colors, line, range.start)) {
                Opens::Block(close) => {
                    new += unit;
                    let only_closes = tail.chars().all(|c| ")]},;".contains(c));
                    if only_closes && !is_closed(text, line, indent) {
                        let after = format!("\n{indent}{close}{tail}");
                        back = after.len();
                        new += &after;
                        end = rest_range.end;
                    }
                }
                Opens::Inside => {
                    new += unit;
                    if tail.starts_with([')', ']', '}']) {
                        let after = format!("\n{indent}");
                        back = after.len();
                        new += &after;
                        end += rest.len() - rest.trim_start().len();
                    }
                }
                Opens::Nothing => {}
            }
        } else if let Some(rest) = text.line(line).trim_start().strip_prefix("---") {
            // Documentation goes on.
            if !rest.is_empty() && range.start >= whole.start + indent.len() + 3 {
                new += "--- ";
            }
        }
        // Spaces around the new line are nobody's.
        let mut start = range.start;
        let before = &text.as_str()[whole.start..start];
        if !before.trim().is_empty() || indent.len() == before.len() {
            start = whole.start + before.trim_end_matches([' ', '\t']).len();
        }
        if back == 0 {
            let rest = &text.as_str()[end..];
            end += rest.len() - rest.trim_start_matches([' ', '\t']).len();
        }
        edits.push(Edit::new(start..end, new));
        backs.push(back);
    }
    replace(document, "New Line", (Kind::Whole, now), edits, &backs);
}

/// Moves a line back once a word in it closes a block.
fn level_out(document: &mut Document, now: f64) {
    let text = document.text();
    let mut edits = Vec::new();
    for caret in document.carets() {
        let line = text.line_of(caret.head);
        if text.line_range(line).end != caret.head {
            continue;
        }
        let word = text.line(line).trim_start();
        if !matches!(word, "end" | "else" | "elseif" | "until" | "}") || line == 0 {
            continue;
        }
        let own = text.indent(line);
        if let Some(wanted) = block_indent(text, line, own)
            && wanted.len() < own.len()
        {
            let start = text.line_range(line).start;
            edits.push(Edit::new(start + wanted.len()..start + own.len(), ""));
        }
    }
    if !edits.is_empty() {
        document.change("Typing", (Kind::Typing, now), edits, None);
    }
}

/// The indentation of the line that opened the block which a line closes.
fn block_indent<'a>(text: &'a Text, line: usize, own: &str) -> Option<&'a str> {
    let above = (0..line)
        .rev()
        .find(|&above| !text.line(above).trim().is_empty())?;
    let indent = text.indent(above);
    let mut colors = Colors::default();
    let alone = Text::new(text.line(above).to_owned());
    colors.follow(&alone, None);
    let opened = opens(&code(&alone, &colors, 0, alone.len())) != Opens::Nothing;
    if opened {
        return Some(indent);
    }
    if indent.len() < own.len() {
        return None;
    }
    // One level less than what it stands below.
    let unit = indent_unit(text);
    indent.strip_suffix(unit)
}

// --- Taking away -----------------------------------------------------------

/// Backspace and Delete.
pub fn erase(document: &mut Document, forward: bool, word: bool, now: f64) {
    let text = document.text();
    let unit = indent_unit(text).len();
    let mut edits: Vec<Edit> = Vec::new();
    for caret in document.carets() {
        let at = caret.head;
        let mut range = caret.range();
        if range.is_empty() {
            range = match (forward, word) {
                (true, false) => at..text.after(at),
                (true, true) => at..text.next_word(at, true),
                (false, true) => text.next_word(at, false)..at,
                (false, false) => {
                    let start = text.line_range(text.line_of(at)).start;
                    let before = &text.as_str()[start..at];
                    let spaces = !before.is_empty() && before.bytes().all(|byte| byte == b' ');
                    let pair = text.char_before(at).and_then(closer);
                    if spaces {
                        let less = (before.len() - 1) % unit + 1;
                        at - less..at
                    } else if pair.is_some() && pair == text.char_at(at) {
                        at - 1..at + 1
                    } else {
                        text.before(at)..at
                    }
                }
            };
        }
        // The one before may have taken some of it.
        let from = edits.last().map_or(0, |last| last.range.end);
        range.start = range.start.max(from);
        range.end = range.end.max(range.start);
        edits.push(Edit::new(range, ""));
    }
    if edits.iter().all(|edit| edit.range.is_empty()) {
        return;
    }
    let one = document.carets().iter().all(Caret::is_empty) && !word;
    let kind = if one { Kind::Erasing } else { Kind::Whole };
    let backs = vec![0; edits.len()];
    replace(document, "Delete", (kind, now), edits, &backs);
}

/// What is selected, or the lines of the carets if nothing is. With the end of the lines then.
pub fn copied(document: &Document) -> (String, bool) {
    let text = document.text();
    let carets = document.carets();
    if carets.iter().all(Caret::is_empty) {
        let lines = selected_lines(document);
        let whole = lines
            .into_iter()
            .flatten()
            .map(|line| format!("{}\n", text.line(line)));
        return (whole.collect(), true);
    }
    let parts = carets.iter().filter(|caret| !caret.is_empty());
    let parts: Vec<&str> = parts.map(|caret| &text.as_str()[caret.range()]).collect();
    (parts.join("\n"), false)
}

pub fn cut(document: &mut Document, now: f64) {
    if document.carets().iter().all(Caret::is_empty) {
        delete_lines(document, now);
    } else {
        erase(document, true, false, now);
    }
}

/// Writes what was copied. `lines` tells that it was whole lines, which then go above the caret.
pub fn paste(document: &mut Document, colors: &Colors, pasted: &str, lines: bool, now: f64) {
    let pasted = pasted.replace("\r\n", "\n").replace('\r', "\n");
    let carets = document.carets().to_vec();
    let text = document.text();
    let parts: Vec<&str> = pasted.trim_end_matches('\n').split('\n').collect();
    if carets.len() > 1 && parts.len() == carets.len() {
        // One for each.
        let edits = carets.iter().zip(&parts);
        let edits = edits
            .map(|(caret, part)| Edit::new(caret.range(), *part))
            .collect();
        let backs = vec![0; carets.len()];
        return replace(document, "Paste", (Kind::Whole, now), edits, &backs);
    }
    if lines && carets.iter().all(Caret::is_empty) {
        let mut starts: Vec<usize> = (carets.iter())
            .map(|caret| text.line_range(text.line_of(caret.head)).start)
            .collect();
        starts.dedup();
        let edits = starts
            .into_iter()
            .map(|at| Edit::new(at..at, pasted.as_str()));
        return document.change("Paste", (Kind::Whole, now), edits.collect(), None);
    }
    if pasted.chars().count() == 1 {
        // Not as if it was typed.
        let edits: Vec<Edit> = (carets.iter())
            .map(|caret| Edit::new(caret.range(), pasted.as_str()))
            .collect();
        let backs = vec![0; edits.len()];
        return replace(document, "Paste", (Kind::Whole, now), edits, &backs);
    }
    insert(document, colors, &pasted, now);
}

// --- Lines -----------------------------------------------------------------

/// The lines of every selection. Those that touch are together. A selection that ends at the start
/// of a line does not mean that line.
fn selected_lines(document: &Document) -> Vec<Range<usize>> {
    let text = document.text();
    let mut all: Vec<Range<usize>> = Vec::new();
    for caret in document.carets() {
        let range = caret.range();
        let first = text.line_of(range.start);
        let mut last = text.line_of(range.end);
        if last > first && text.line_range(last).start == range.end {
            last -= 1;
        }
        match all.last_mut() {
            Some(before) if before.end >= first => before.end = before.end.max(last + 1),
            _ => all.push(first..last + 1),
        }
    }
    all
}

/// Tab: more indentation for lines that are selected, or else spaces up to the next step.
pub fn indent(document: &mut Document, now: f64) {
    let text = document.text();
    let unit = indent_unit(text);
    let several = |caret: &Caret| text.as_str()[caret.range()].contains('\n');
    if document.carets().iter().any(several) {
        let lines = selected_lines(document).into_iter().flatten();
        let lines = lines.filter(|&line| !text.line(line).is_empty());
        let starts = lines.map(|line| text.line_range(line).start);
        let edits = starts.map(|at| Edit::new(at..at, unit)).collect();
        // A selection keeps its first line whole.
        return keep_selected(document, "Indent", now, edits);
    }
    let edits = document.carets().iter().map(|caret| {
        let start = caret.range().start;
        let more = match unit {
            "\t" => 1,
            _ => unit.len() - column(text, start) % unit.len(),
        };
        Edit::new(caret.range(), &unit[..more.min(unit.len())])
    });
    let edits: Vec<Edit> = edits.collect();
    let backs = vec![0; edits.len()];
    replace(document, "Indent", (Kind::Whole, now), edits, &backs);
}

/// Changes lines that are selected. Carets at the start of a line stay there if something is
/// selected from it.
fn keep_selected(document: &mut Document, label: &'static str, now: f64, edits: Vec<Edit>) {
    let carets = document.carets().iter().map(|caret| {
        let follow = |at: usize, other: usize| {
            let new = crate::text::follow(&edits, at);
            let inserted = edits.iter().find(|edit| edit.range == (at..at));
            match inserted {
                Some(edit) if at < other => new - edit.text.len(),
                _ => new,
            }
        };
        let anchor = follow(caret.anchor, caret.head);
        Caret::new(anchor, follow(caret.head, caret.anchor))
    });
    let carets = carets.collect();
    document.change(label, (Kind::Whole, now), edits, Some(carets));
}

/// Shift and Tab.
pub fn outdent(document: &mut Document, now: f64) {
    let text = document.text();
    let unit = indent_unit(text).len();
    let lines = selected_lines(document).into_iter().flatten();
    let edits = lines.filter_map(|line| {
        let indent = text.indent(line);
        let less = match indent.starts_with('\t') {
            true => 1,
            false => indent.len().min(unit),
        };
        let start = text.line_range(line).start;
        (less > 0).then(|| Edit::new(start..start + less, ""))
    });
    let edits = edits.collect();
    document.change("Outdent", (Kind::Whole, now), edits, None);
}

/// Turns lines into comments, or back if all of them are.
pub fn comment(document: &mut Document, now: f64) {
    let text = document.text();
    let lines = selected_lines(document).into_iter().flatten();
    let lines: Vec<usize> = lines.collect();
    let full = lines
        .iter()
        .copied()
        .filter(|&line| !text.line(line).trim().is_empty());
    let mut full: Vec<usize> = full.collect();
    if full.is_empty() {
        full = lines;
    }
    let first = |line: usize| text.line_range(line).start + text.indent(line).len();
    let is_comment = |line: usize| text.as_str()[first(line)..].starts_with("--");
    let edits: Vec<Edit> = if full.iter().all(|&line| is_comment(line)) {
        let edits = full.iter().map(|&line| {
            let start = first(line);
            let space = text.as_str()[start + 2..].starts_with(' ');
            Edit::new(start..start + 2 + usize::from(space), "")
        });
        edits.collect()
    } else {
        // All below each other.
        let least = full
            .iter()
            .map(|&line| text.indent(line).len())
            .min()
            .unwrap_or(0);
        let starts = full.iter().map(|&line| text.line_range(line).start + least);
        starts.map(|at| Edit::new(at..at, "-- ")).collect()
    };
    keep_selected(document, "Comment", now, edits);
}

pub fn delete_lines(document: &mut Document, now: f64) {
    let text = document.text();
    let edits = selected_lines(document).into_iter().map(|lines| {
        let start = text.line_range(lines.start).start;
        let end = text.line_range(lines.end - 1).end;
        if end < text.len() {
            Edit::new(start..end + 1, "")
        } else {
            // The last line takes the end of the one before it along.
            Edit::new(start.saturating_sub(1)..end, "")
        }
    });
    let edits = edits.collect();
    document.change("Delete Line", (Kind::Whole, now), edits, None);
}

/// Swaps lines with the one above or below them.
pub fn move_lines(document: &mut Document, down: bool, now: f64) {
    let text = document.text();
    let all = selected_lines(document);
    let blocked = match down {
        true => all.last().is_none_or(|lines| lines.end == text.lines()),
        false => all.first().is_none_or(|lines| lines.start == 0),
    };
    if blocked {
        return;
    }
    let mut edits: Vec<Edit> = Vec::new();
    let mut carets = document.carets().to_vec();
    for lines in all {
        let start = text.line_range(lines.start).start;
        let end = text.line_range(lines.end - 1).end;
        let other = if down { lines.end } else { lines.start - 1 };
        let other_text = text.line(other).to_owned();
        let block = &text.as_str()[start..end];
        let (range, new) = if down {
            (
                start..text.line_range(other).end,
                format!("{other_text}\n{block}"),
            )
        } else {
            (
                text.line_range(other).start..end,
                format!("{block}\n{other_text}"),
            )
        };
        let by = other_text.len() as isize + 1;
        for caret in &mut carets {
            if (start..=end).contains(&caret.range().start) {
                let by = if down { by } else { -by };
                *caret = Caret::new(
                    caret.anchor.wrapping_add_signed(by),
                    caret.head.wrapping_add_signed(by),
                );
            }
        }
        // Two blocks with one line between them.
        if let Some(last) = edits.last()
            && last.range.end > range.start
        {
            return;
        }
        edits.push(Edit::new(range, new));
    }
    document.change("Move Line", (Kind::Whole, now), edits, Some(carets));
}

/// Doubles lines. The caret goes on in the lower or upper ones.
pub fn double_lines(document: &mut Document, down: bool, now: f64) {
    let text = document.text();
    let edits = selected_lines(document).into_iter().map(|lines| {
        let start = text.line_range(lines.start).start;
        let end = text.line_range(lines.end - 1).end;
        let block = &text.as_str()[start..end];
        match down {
            true => Edit::new(start..start, format!("{block}\n")),
            false => Edit::new(end..end, format!("\n{block}")),
        }
    });
    let edits: Vec<Edit> = edits.collect();
    let carets = (!down).then(|| {
        // Not even one at the end of the line goes down with the copy.
        let moved = document.carets().iter().map(|caret| {
            let before = edits
                .iter()
                .filter(|edit| edit.range.start < caret.range().start);
            let by: usize = before.map(|edit| edit.text.len()).sum();
            Caret::new(caret.anchor + by, caret.head + by)
        });
        moved.collect()
    });
    document.change("Double Line", (Kind::Whole, now), edits, carets);
}

// --- Selecting -------------------------------------------------------------

pub fn select_all(document: &mut Document) {
    let end = document.text().len();
    document.set_caret(Caret::new(0, end));
}

/// The first press selects the word, and each one after it the next place with the same text.
pub fn select_next(document: &mut Document) {
    let text = document.text();
    let caret = document.caret();
    if caret.is_empty() {
        let word = text.word(caret.head);
        if !word.is_empty() {
            document.set_caret(Caret::new(word.start, word.end));
        }
        return;
    }
    let wanted = &text.as_str()[caret.range()];
    let mut carets = document.carets().to_vec();
    let last = carets.last().map_or(0, |caret| caret.range().end);
    let later = text.as_str()[last..].find(wanted).map(|at| last + at);
    let next = later.or_else(|| {
        let hits = text.as_str().match_indices(wanted).map(|(at, _)| at);
        let taken = |at: usize| {
            let hit = at..at + wanted.len();
            carets.iter().any(|caret| {
                let range = caret.range();
                range.start < hit.end && hit.start < range.end
            })
        };
        hits.into_iter().find(|&at| !taken(at))
    });
    if let Some(next) = next {
        carets.push(Caret::new(next, next + wanted.len()));
        let main = carets.len() - 1;
        document.set_carets(carets, main);
    }
}

/// One more caret in the line above or below.
pub fn add_caret(document: &mut Document, down: bool) {
    let text = document.text();
    let mut carets = document.carets().to_vec();
    let edge = if down { carets.last() } else { carets.first() };
    let Some(&edge) = edge else {
        return;
    };
    let line = text.line_of(edge.head);
    if (down && line + 1 == text.lines()) || (!down && line == 0) {
        return;
    }
    let to = if down { Move::Down } else { Move::Up };
    carets.push(moved(text, edge, to, false));
    let main = carets.len() - 1;
    document.set_carets(carets, main);
}

/// Goes to the bracket that belongs to the one beside the caret.
pub fn to_partner(document: &mut Document, colors: &Colors) {
    if let Some((_, partner)) = brackets(document, colors) {
        document.set_caret(Caret::at(partner));
    }
}

/// The bracket beside the caret and its partner.
pub fn brackets(document: &Document, colors: &Colors) -> Option<(usize, usize)> {
    let text = document.text();
    let at = document.caret().head;
    let places = [Some(at), at.checked_sub(1)];
    places.into_iter().flatten().find_map(|at| {
        let partner = colors.partner(text, at)?;
        Some((at, partner))
    })
}

/// Whether a list of what can be written here should open by itself after `typed`.
pub fn asks_for_list(document: &Document, colors: &Colors, typed: char) -> bool {
    let text = document.text();
    let at = document.caret().head;
    let start = text.word(at).start;
    if colors.in_text(text, start) {
        // Paths of modules and texts that a function takes.
        return matches!(typed, '"' | '\'' | '/');
    }
    match typed {
        '.' | ':' => true,
        c if c.is_alphabetic() || c == '_' => {
            // Not in a number, and not where something new is named.
            let line = text.line_of(at);
            let words = code(text, colors, line, start);
            // Functions at the start of a line may be those that the game calls.
            let hook = words == ["function"] && text.indent(line).is_empty();
            let last = words.last();
            let named = matches!(last, Some(&("local" | "function" | "for"))) && !hook;
            let number = text.char_at(start).is_some_and(|c| c.is_ascii_digit());
            !named && !number && colors.part_at(text, start) != Part::Value
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
