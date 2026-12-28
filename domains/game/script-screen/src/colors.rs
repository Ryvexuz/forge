//! What the parts of a line are, for its colours, and to tell code from text and comments.
//!
//! Only what goes on over the end of a line is kept, so a change means reading that line again and
//! seldom more.

use std::ops::Range;

use studio_ui::{Color32, Palette};

use crate::document::Touched;
use crate::text::{Text, in_word};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Plain,
    Keyword,
    Comment,
    String,
    /// A number, `true`, `false` or `nil`.
    Value,
    /// The name of a function where it is called or made.
    Call,
    /// What the engine gives to scripts.
    Engine,
    /// Points, brackets and signs.
    Sign,
}

impl Part {
    pub fn color(self, p: &Palette) -> Color32 {
        match self {
            Self::Plain => p.text,
            Self::Keyword => p.accent,
            Self::Comment => p.text_disabled,
            Self::String => p.success,
            Self::Value => p.axis[3],
            Self::Call => p.warning,
            Self::Engine => p.axis[0],
            Self::Sign => p.text_weak,
        }
    }

    /// Whether brackets and words in it mean nothing.
    pub fn is_text(self) -> bool {
        matches!(self, Self::Comment | Self::String)
    }
}

/// What a line begins in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Code,
    /// `[==[` with so many signs.
    Long(u8),
    LongComment(u8),
    /// A text whose last line ended with a backslash.
    Quoted(u8),
}

pub const KEYWORDS: [&str; 18] = [
    "and", "break", "do", "else", "elseif", "end", "for", "function", "if", "in", "local", "not",
    "or", "repeat", "return", "then", "until", "while",
];
const ENGINE: [&str; 15] = [
    "entity", "world", "audio", "effects", "decals", "plants", "water", "input", "ui", "save",
    "text", "game", "net", "nav", "task",
];

/// Splits a line. Returns what the next one begins in.
pub fn split(line: &str, state: State, each: impl FnMut(Range<usize>, Part)) -> State {
    split_open(line, state, each).0
}

/// Also tells whether the line ends in a text or a comment, even one that the next line does not go
/// on with.
fn split_open(line: &str, state: State, mut each: impl FnMut(Range<usize>, Part)) -> (State, bool) {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut at = 0;
    // Braces that are open in the holes of a text in backticks.
    let mut holes: Vec<u32> = Vec::new();
    let mut state = state;
    loop {
        match state {
            State::Long(level) | State::LongComment(level) => {
                let comment = matches!(state, State::LongComment(_));
                let part = if comment { Part::Comment } else { Part::String };
                let stop = long_end(bytes, at, level);
                let to = stop.unwrap_or(end);
                if to > at {
                    each(at..to, part);
                }
                if stop.is_none() {
                    return (state, true);
                }
                (at, state) = (to, State::Code);
            }
            State::Quoted(quote) => {
                let (to, next) = quoted(bytes, at, quote);
                if to > at {
                    each(at..to, Part::String);
                }
                match next {
                    Quoted::Over => state = State::Code,
                    Quoted::Hole => {
                        holes.push(0);
                        state = State::Code;
                    }
                    Quoted::Unfinished => return (State::Code, true),
                    Quoted::NextLine => return (state, true),
                }
                at = to;
            }
            State::Code => {}
        }
        let Some(&byte) = bytes.get(at) else {
            return (State::Code, false);
        };
        let start = at;
        let part = match byte {
            b' ' | b'\t' => {
                at += 1;
                continue;
            }
            b'-' if bytes[at..].starts_with(b"--") => {
                if let Some((level, _)) = long_start(bytes, at + 2) {
                    each(at..at + 2, Part::Comment);
                    (at, state) = (at + 2, State::LongComment(level));
                    continue;
                }
                each(at..end, Part::Comment);
                return (State::Code, true);
            }
            b'"' | b'\'' | b'`' => {
                each(at..at + 1, Part::String);
                (at, state) = (at + 1, State::Quoted(byte));
                continue;
            }
            b'[' if long_start(bytes, at).is_some() => {
                let (level, inside) = long_start(bytes, at).unwrap_or_default();
                each(at..inside, Part::String);
                (at, state) = (inside, State::Long(level));
                continue;
            }
            b'0'..=b'9' => {
                at = number(bytes, at);
                Part::Value
            }
            b'.' if bytes.get(at + 1).is_some_and(u8::is_ascii_digit) => {
                at = number(bytes, at);
                Part::Value
            }
            _ if in_word(byte) => {
                while at < end && in_word(bytes[at]) {
                    at += 1;
                }
                name(line, start..at)
            }
            b'{' | b'}' if !holes.is_empty() => {
                at += 1;
                let open = holes.last_mut().map_or(0, |open| {
                    let now = *open;
                    *open = if byte == b'{' {
                        now + 1
                    } else {
                        now.saturating_sub(1)
                    };
                    now
                });
                if byte == b'}' && open == 0 {
                    holes.pop();
                    each(start..at, Part::String);
                    state = State::Quoted(b'`');
                    continue;
                }
                Part::Sign
            }
            _ => {
                at += 1;
                Part::Sign
            }
        };
        each(start..at, part);
    }
}

/// The level of a long bracket at a place, and where its text begins.
fn long_start(bytes: &[u8], at: usize) -> Option<(u8, usize)> {
    let rest = bytes.get(at..)?.strip_prefix(b"[")?;
    let level = rest.iter().take_while(|byte| **byte == b'=').count();
    (rest.get(level) == Some(&b'[')).then_some((u8::try_from(level).ok()?, at + level + 2))
}

/// Where a long text is over.
fn long_end(bytes: &[u8], from: usize, level: u8) -> Option<usize> {
    let long = usize::from(level) + 2;
    let mut at = from;
    while at + long <= bytes.len() {
        let end = &bytes[at..at + long];
        let signs = end[1..long - 1].iter().all(|byte| *byte == b'=');
        if end[0] == b']' && end[long - 1] == b']' && signs {
            return Some(at + long);
        }
        at += 1;
    }
    None
}

enum Quoted {
    Over,
    Hole,
    NextLine,
    /// The line is over. The text ends there, although it should not.
    Unfinished,
}

/// The rest of a text in quotes.
fn quoted(bytes: &[u8], mut at: usize, quote: u8) -> (usize, Quoted) {
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'\\' if at == bytes.len() => return (at, Quoted::NextLine),
            b'\\' => at += 1,
            b'{' if quote == b'`' => return (at, Quoted::Hole),
            _ if byte == quote => return (at, Quoted::Over),
            _ => {}
        }
    }
    (at.min(bytes.len()), Quoted::Unfinished)
}

fn number(bytes: &[u8], mut at: usize) -> usize {
    let hexadecimal = bytes[at..].starts_with(b"0x") || bytes[at..].starts_with(b"0X");
    while let Some(&byte) = bytes.get(at) {
        let power = !hexadecimal && matches!(bytes[at.saturating_sub(1)], b'e' | b'E');
        let more = in_word(byte)
            || (byte == b'.' && bytes.get(at + 1) != Some(&b'.'))
            || (matches!(byte, b'+' | b'-') && power);
        if !more {
            break;
        }
        at += 1;
    }
    at
}

fn name(line: &str, range: Range<usize>) -> Part {
    let word = &line[range.clone()];
    let before = line[..range.start].trim_end();
    let after = line[range.end..].trim_start();
    let member = (before.ends_with('.') && !before.ends_with("..")) || before.ends_with(':');
    let is_member = member && !before.ends_with("::");
    if !is_member {
        if KEYWORDS.contains(&word) {
            return Part::Keyword;
        }
        if matches!(word, "true" | "false" | "nil") {
            return Part::Value;
        }
        let begins = before.is_empty() || before.ends_with(';') || before == "export";
        let another = after.starts_with(|c: char| c.is_alphabetic() || c == '_');
        let special = match word {
            "continue" => after.is_empty() || after.starts_with("--"),
            "type" | "export" => another,
            _ => false,
        };
        if begins && special {
            return Part::Keyword;
        }
    }
    let called = after.starts_with(['(', '"', '\'', '{'])
        || (after.starts_with("[[") || after.starts_with("[="));
    if called || before.ends_with("function") {
        return Part::Call;
    }
    if !is_member && ENGINE.contains(&word) {
        return Part::Engine;
    }
    Part::Plain
}

/// What every line begins in.
#[derive(Debug, Default)]
pub struct Colors {
    states: Vec<State>,
}

impl Colors {
    /// Follows a change, or reads all of the text.
    pub fn follow(&mut self, text: &Text, touched: Option<&Touched>) {
        let (from, sure) = match touched {
            Some(touched) if touched.first + touched.old <= self.states.len() => {
                let old = touched.first..touched.first + touched.old;
                let first = self.states[touched.first];
                let new = std::iter::repeat_n(first, touched.new);
                self.states.splice(old, new);
                (touched.first, touched.first + touched.new)
            }
            _ => {
                self.states = vec![State::Code; text.lines()];
                (0, text.lines())
            }
        };
        for line in from..text.lines() {
            let next = split(text.line(line), self.states[line], |_, _| {});
            let Some(state) = self.states.get_mut(line + 1) else {
                return;
            };
            if line + 1 >= sure && *state == next {
                return;
            }
            *state = next;
        }
    }

    pub fn line(&self, text: &Text, line: usize, each: impl FnMut(Range<usize>, Part)) {
        let state = self.states.get(line).copied().unwrap_or_default();
        split(text.line(line), state, each);
    }

    /// What is at a byte of the text.
    pub fn part_at(&self, text: &Text, at: usize) -> Part {
        let line = text.line_of(at);
        let start = text.line_range(line).start;
        let mut found = Part::Plain;
        self.line(text, line, |range, part| {
            if range.contains(&(at - start)) {
                found = part;
            }
        });
        found
    }

    /// Whether what is typed at a place belongs to a text or a comment.
    pub fn in_text(&self, text: &Text, at: usize) -> bool {
        let line = text.line_of(at);
        let start = text.line_range(line).start;
        let state = self.states.get(line).copied().unwrap_or_default();
        split_open(&text.as_str()[start..at], state, |_, _| {}).1
    }

    /// The bracket that belongs to the one at `at`.
    pub fn partner(&self, text: &Text, at: usize) -> Option<usize> {
        /// Lines to look through. What is further away is not in view either.
        const FAR: usize = 2000;
        let byte = *text.as_str().as_bytes().get(at)?;
        let (open, close, forward) = match byte {
            b'(' => (b'(', b')', true),
            b'[' => (b'[', b']', true),
            b'{' => (b'{', b'}', true),
            b')' => (b'(', b')', false),
            b']' => (b'[', b']', false),
            b'}' => (b'{', b'}', false),
            _ => return None,
        };
        if self.part_at(text, at) != Part::Sign {
            return None;
        }
        let line = text.line_of(at);
        let mut depth = 0_i32;
        let mut look = |line: usize| {
            let start = text.line_range(line).start;
            let mut found = Vec::new();
            self.line(text, line, |range, part| {
                let place = start + range.start;
                let byte = text.as_str().as_bytes()[place];
                if part == Part::Sign && (byte == open || byte == close) {
                    found.push((place, byte == open));
                }
            });
            if !forward {
                found.reverse();
            }
            for (place, opens) in found {
                if (forward && place < at) || (!forward && place > at) {
                    continue;
                }
                depth += if opens == forward { 1 } else { -1 };
                if depth == 0 {
                    return Some(place);
                }
            }
            None
        };
        if forward {
            (line..text.lines().min(line + FAR)).find_map(&mut look)
        } else {
            (line.saturating_sub(FAR)..=line).rev().find_map(&mut look)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(line: &str) -> Vec<(&str, Part)> {
        let mut parts = Vec::new();
        split(line, State::Code, |range, part| {
            parts.push((&line[range], part))
        });
        parts
    }

    #[test]
    fn the_parts_of_a_line() {
        use Part::{Call, Comment, Engine, Keyword, Plain, Sign, String, Value};
        assert_eq!(
            parts("local x = world.time + 0x1F -- [[ no ]]"),
            [
                ("local", Keyword),
                ("x", Plain),
                ("=", Sign),
                ("world", Engine),
                (".", Sign),
                ("time", Plain),
                ("+", Sign),
                ("0x1F", Value),
                ("-- [[ no ]]", Comment)
            ]
        );
        assert_eq!(
            parts("f(`a{g{1}}b`)"),
            [
                ("f", Call),
                ("(", Sign),
                ("`", String),
                ("a{", String),
                ("g", Call),
                ("{", Sign),
                ("1", Value),
                ("}", Sign),
                ("}", String),
                ("b`", String),
                (")", Sign)
            ]
        );
        assert_eq!(parts("1..2")[0], ("1", Value));
        assert_eq!(parts("1e-3")[0], ("1e-3", Value));
        assert_eq!(parts("a.end")[2], ("end", Plain));
        assert_eq!(parts("type A = number")[0], ("type", Keyword));
        assert_eq!(parts("type(x)")[0], ("type", Call));
    }

    #[test]
    fn only_the_changed_lines_are_read_again() {
        let mut text = Text::new("a\n--[[\nb\n]]\nc".to_owned());
        let mut colors = Colors::default();
        colors.follow(&text, None);
        assert!(colors.part_at(&text, 7).is_text());
        text.apply(&[crate::text::Edit::new(2..2, "x\n-")]);
        colors.follow(
            &text,
            Some(&Touched {
                first: 1,
                old: 1,
                new: 2,
            }),
        );
        let mut fresh = Colors::default();
        fresh.follow(&text, None);
        assert_eq!(colors.states, fresh.states);
        text.apply(&[crate::text::Edit::new(0..9, "")]);
        colors.follow(
            &text,
            Some(&Touched {
                first: 0,
                old: 3,
                new: 1,
            }),
        );
        fresh.follow(&text, None);
        assert_eq!(colors.states, fresh.states, "{:?}", text.as_str());
    }

    #[test]
    fn brackets_in_texts_do_not_count() {
        let text = Text::new("f(\")\",\n{ [1] = 2 } -- )\n)".to_owned());
        let mut colors = Colors::default();
        colors.follow(&text, None);
        assert_eq!(colors.partner(&text, 1), Some(text.len() - 1));
        assert_eq!(colors.partner(&text, text.len() - 1), Some(1));
        assert_eq!(colors.partner(&text, 7), Some(17));
        assert_eq!(colors.partner(&text, 3), None);
    }

    #[test]
    fn everything_of_the_engine_has_its_colour() {
        for line in game_script::TYPE_DEFINITIONS.lines() {
            let Some((name, rest)) = line
                .strip_prefix("declare ")
                .and_then(|at| at.split_once(':'))
            else {
                continue;
            };
            let table = rest.trim() == "{" || name == "entity";
            assert_eq!(ENGINE.contains(&name), table, "{line}");
        }
    }

    #[test]
    fn inside_of_a_text_or_not() {
        let text = Text::new("a \"b\" -- c".to_owned());
        let mut colors = Colors::default();
        colors.follow(&text, None);
        let inside: Vec<usize> = (0..=text.len())
            .filter(|&at| colors.in_text(&text, at))
            .collect();
        assert_eq!(inside, [3, 4, 8, 9, 10]);
    }
}
