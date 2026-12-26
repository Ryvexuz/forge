//! A script in memory, with the places of its lines.
//!
//! A script has at most a megabyte, so it is one piece of text. Moving what comes after a change
//! takes some millionths of a second.

use std::ops::Range;

use script_check::Place;

/// Something to write in place of something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        let text = text.into();
        Self { range, text }
    }
}

/// Lines end with `\n` only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    string: String,
    /// Where each line begins. There is always one.
    starts: Vec<usize>,
}

impl Text {
    pub fn new(string: String) -> Self {
        let starts = starts(&string);
        Self { string, starts }
    }

    pub fn as_str(&self) -> &str {
        &self.string
    }

    pub fn len(&self) -> usize {
        self.string.len()
    }

    pub fn lines(&self) -> usize {
        self.starts.len()
    }

    /// The bytes of a line without its end.
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let end = self
            .starts
            .get(line + 1)
            .map_or(self.len(), |next| next - 1);
        self.starts[line]..end
    }

    pub fn line(&self, line: usize) -> &str {
        &self.string[self.line_range(line)]
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&start| start <= at) - 1
    }

    /// The bytes of the longest line.
    pub fn longest(&self) -> usize {
        let last = self.len() + 1 - self.starts.last().copied().unwrap_or(0);
        let lines = self.starts.windows(2).map(|two| two[1] - two[0]);
        lines.max().unwrap_or(0).max(last) - 1
    }

    pub fn place(&self, at: usize) -> Place {
        let line = self.line_of(at);
        Place::new(line as u32, (at - self.starts[line]) as u32)
    }

    /// The closest there is to a place, which may be from another version of the text.
    pub fn offset(&self, place: Place) -> usize {
        let line = place.line as usize;
        if line >= self.lines() {
            return self.len();
        }
        let range = self.line_range(line);
        self.floor((range.start + place.column as usize).min(range.end))
    }

    pub fn range(&self, range: script_check::Range) -> Range<usize> {
        let start = self.offset(range.start);
        start..self.offset(range.end).max(start)
    }

    /// The start of the character at `at`.
    pub fn floor(&self, at: usize) -> usize {
        self.string.floor_char_boundary(at)
    }

    /// Where the character before `at` begins.
    pub fn before(&self, at: usize) -> usize {
        match at {
            0 => 0,
            _ => self.floor(at - 1),
        }
    }

    /// Where the character at `at` ends.
    pub fn after(&self, at: usize) -> usize {
        self.string.ceil_char_boundary((at + 1).min(self.len()))
    }

    pub fn char_before(&self, at: usize) -> Option<char> {
        self.string[..at].chars().next_back()
    }

    pub fn char_at(&self, at: usize) -> Option<char> {
        self.string[at..].chars().next()
    }

    /// The bytes of the name that touches `at`, or nothing there.
    pub fn word(&self, at: usize) -> Range<usize> {
        let bytes = self.string.as_bytes();
        let mut range = at..at;
        while range.start > 0 && in_word(bytes[range.start - 1]) {
            range.start -= 1;
        }
        while range.end < bytes.len() && in_word(bytes[range.end]) {
            range.end += 1;
        }
        range
    }

    /// Where Ctrl and an arrow key lead.
    pub fn next_word(&self, at: usize, forward: bool) -> usize {
        let class = |c: char| match c {
            _ if c.is_whitespace() => 0,
            _ if c.is_alphanumeric() || c == '_' => 1,
            _ => 2,
        };
        let mut to = at;
        let mut seen = None;
        loop {
            let next = match forward {
                true => self.char_at(to),
                false => self.char_before(to),
            };
            let Some(next) = next else {
                return to;
            };
            // The end of a line is a stop of its own.
            if next == '\n' && to != at {
                return to;
            }
            match seen {
                Some(seen) if class(next) != seen => return to,
                None if class(next) != 0 => seen = Some(class(next)),
                _ => {}
            }
            to = if forward {
                self.after(to)
            } else {
                self.before(to)
            };
            if next == '\n' {
                return to;
            }
        }
    }

    /// The spaces and tabs that a line begins with.
    pub fn indent(&self, line: usize) -> &str {
        let line = self.line(line);
        let text = line.trim_start_matches([' ', '\t']);
        &line[..line.len() - text.len()]
    }

    /// Applies changes to the text as it is, in order and without touching each other. Returns
    /// where the new texts are.
    pub fn apply(&mut self, edits: &[Edit]) -> Vec<Range<usize>> {
        if let [edit] = edits {
            self.replace(edit);
        } else if !edits.is_empty() {
            let more: usize = edits.iter().map(|edit| edit.text.len()).sum();
            let mut string = String::with_capacity(self.len() + more);
            let mut from = 0;
            for edit in edits {
                string.push_str(&self.string[from..edit.range.start]);
                string.push_str(&edit.text);
                from = edit.range.end;
            }
            string.push_str(&self.string[from..]);
            *self = Self::new(string);
        }
        let mut moved = 0_isize;
        let new = edits.iter().map(|edit| {
            let start = edit.range.start.wrapping_add_signed(moved);
            moved += edit.text.len() as isize - edit.range.len() as isize;
            start..start + edit.text.len()
        });
        new.collect()
    }

    fn replace(&mut self, Edit { range, text }: &Edit) {
        self.string.replace_range(range.clone(), text);
        let first = self.starts.partition_point(|&start| start <= range.start);
        let last = self.starts.partition_point(|&start| start <= range.end);
        for start in &mut self.starts[last..] {
            *start = *start - range.len() + text.len();
        }
        let new = text.match_indices('\n').map(|(at, _)| range.start + at + 1);
        self.starts.splice(first..last, new);
    }
}

fn starts(string: &str) -> Vec<usize> {
    let ends = string.match_indices('\n').map(|(at, _)| at + 1);
    std::iter::once(0).chain(ends).collect()
}

/// Whether a byte can be in a name. Luau has no others, and what is not ASCII is best kept whole.
pub fn in_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Where a place is after changes were applied. What is replaced moves to the end of the new text.
pub fn follow(edits: &[Edit], at: usize) -> usize {
    let mut moved = 0_isize;
    for edit in edits {
        if edit.range.start >= at && !(edit.range.is_empty() && edit.range.start == at) {
            break;
        }
        if edit.range.end > at {
            return (edit.range.start + edit.text.len()).wrapping_add_signed(moved);
        }
        moved += edit.text.len() as isize - edit.range.len() as isize;
    }
    at.wrapping_add_signed(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_stay_right_whatever_is_replaced() {
        let mut text = Text::new("one\ntwo\n\nfour".to_owned());
        let changes = [
            (3..3, " and\nmore"),
            (0..5, ""),
            (4..12, "ü\n\nx\n"),
            (0..0, "\n"),
            (1..1, "a"),
        ];
        for (range, new) in changes {
            text.apply(&[Edit::new(range, new)]);
            assert_eq!(text, Text::new(text.as_str().to_owned()));
        }
        assert_eq!(text.longest(), 4);
    }

    #[test]
    fn several_changes_at_once() {
        let mut text = Text::new("a.b.c\n".to_owned());
        let edits = [
            Edit::new(1..2, "::"),
            Edit::new(3..4, ""),
            Edit::new(5..5, "!"),
        ];
        let new = text.apply(&edits);
        assert_eq!(text.as_str(), "a::bc!\n");
        assert_eq!(new, [1..3, 4..4, 5..6]);
        assert_eq!(follow(&edits, 0), 0);
        assert_eq!(follow(&edits, 2), 3);
        assert_eq!(follow(&edits, 6), 7);
    }

    #[test]
    fn places_of_another_version_are_close() {
        let text = Text::new("lö\nx".to_owned());
        assert_eq!(text.offset(Place::new(0, 2)), 1, "inside the letter");
        assert_eq!(text.offset(Place::new(0, 90)), 3);
        assert_eq!(text.offset(Place::new(7, 0)), text.len());
        assert_eq!(text.place(4), Place::new(1, 0));
    }

    #[test]
    fn words() {
        let text = Text::new("  local  foo_1 = a.b\n\nx".to_owned());
        assert_eq!(text.word(10), 9..14);
        let mut stops = vec![0];
        while stops.last() != Some(&text.len()) {
            stops.push(text.next_word(*stops.last().unwrap(), true));
        }
        assert_eq!(stops, [0, 7, 14, 16, 18, 19, 20, 21, 22, 23]);
        assert_eq!(text.next_word(14, false), 9);
    }
}
