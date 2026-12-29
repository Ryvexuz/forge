//! Puts a script in order: how far lines stand in, the spaces between words and signs, and empty
//! lines. Lines are never joined or broken, and only white space changes. That is checked at the end,
//! so whatever is wrong in here cannot change what a script does.

use std::ops::Range;

use crate::colors::{Part, State, split};
use crate::text::Edit;

/// Signs of more than one letter, the longest first.
const SIGNS: [&str; 18] = [
    "...", "..=", "//=", "..", "==", "~=", "<=", ">=", "//", "+=", "-=", "*=", "/=", "%=", "^=",
    "->", "::", "||",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Token<'a> {
    text: &'a str,
    part: Part,
    /// White space before it.
    before: &'a str,
}

struct Line<'a> {
    tokens: Vec<Token<'a>>,
    /// It begins in a text or comment that goes on from the line above.
    inside: bool,
    /// The line below does.
    open: bool,
    whole: &'a str,
}

/// The words and signs of a line. A text with holes in it is one of them.
fn read(whole: &str, state: State) -> (Line<'_>, State) {
    let mut pieces: Vec<(Range<usize>, Part)> = Vec::new();
    // Where a text in backticks begins whose holes are being read.
    let mut holes: Vec<usize> = Vec::new();
    let next = split(whole, state, |range, part| {
        let text = &whole[range.clone()];
        let touches = |last: &(Range<usize>, Part)| last.0.end == range.start && last.1 == part;
        match pieces.last_mut() {
            Some(last) if part.is_text() && touches(last) && holes.is_empty() => {
                last.0.end = range.end;
            }
            Some(last) if part == Part::Sign && touches(last) => {
                let both = &whole[last.0.start..range.end];
                if SIGNS.contains(&both) {
                    last.0.end = range.end;
                } else {
                    pieces.push((range.clone(), part));
                }
            }
            _ => pieces.push((range.clone(), part)),
        }
        if part == Part::String {
            if text.starts_with('}') && !holes.is_empty() {
                let begins = holes.pop().unwrap_or_default();
                pieces.truncate(begins + 1);
                pieces[begins].0.end = range.end;
            }
            let hole = pieces.len() - 1;
            let shown = &whole[pieces[hole].0.clone()];
            if text.ends_with('{') && shown.starts_with(['`', '}']) {
                holes.push(hole);
            }
        }
    });
    let mut tokens = Vec::with_capacity(pieces.len());
    let mut end = 0;
    for (range, part) in pieces {
        tokens.push(Token {
            before: &whole[end..range.start],
            text: &whole[range.clone()],
            part,
        });
        end = range.end;
    }
    let line = Line {
        tokens,
        inside: state != State::Code,
        open: next != State::Code,
        whole,
    };
    (line, next)
}

fn lines(text: &str) -> Vec<Line<'_>> {
    let mut state = State::Code;
    text.split('\n')
        .map(|whole| {
            let (line, next) = read(whole, state);
            state = next;
            line
        })
        .collect()
}

/// Whether a sign after this one stands before a value, and not between two. No minus follows the `>`
/// of a type, so that one is a comparison.
fn begins_value(token: &Token<'_>) -> bool {
    match token.part {
        Part::Sign => !matches!(token.text, ")" | "]" | "}" | "..." | "?"),
        Part::Keyword => token.text != "end",
        _ => false,
    }
}

/// The space between two tokens of a line. `unary` tells whether the first one is a sign in front of
/// a value.
fn space(a: &Token<'_>, b: &Token<'_>, unary: bool) -> &'static str {
    let kept = if b.before.is_empty() { "" } else { " " };
    if a.part.is_text() && a.part == b.part {
        return kept;
    }
    let named = !matches!(a.part, Part::Sign | Part::Keyword | Part::Comment);
    let closes = matches!(a.text, ")" | "]" | "}") && a.part == Part::Sign;
    let (first, second) = (
        if a.part == Part::Sign { a.text } else { "" },
        if b.part == Part::Sign { b.text } else { "" },
    );
    match (first, second) {
        // Two of them would begin a comment, and brackets a long text.
        ("-", _) if unary && b.text.starts_with('-') => " ",
        ("[", _) if b.text.starts_with('[') => " ",
        ("{", "}") => "",
        ("(" | "[" | "." | "@" | "#", _) | (_, ")" | "]" | "," | ";" | "." | "?") => "",
        ("-", _) if unary => "",
        // Whether this is a type or a call, or a comparison, only a parser can tell.
        (":", _) => kept,
        ("<" | ">" | "...", _) | (_, "<" | ">") => kept,
        (_, ":") => "",
        (_, "(") if named || closes || a.text == "function" => "",
        (_, "[") if named || closes => "",
        (_, "{") if named || closes => kept,
        ("", "") if named && b.part == Part::String => kept,
        _ => " ",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opened {
    /// A bracket, which this one closes.
    Bracket(&'static str),
    /// Up to `end`.
    Block,
    Repeat,
    /// An `if` that is a value has no `end`, and is over with its last `else`.
    Value,
}

/// How far lines stand in.
#[derive(Default)]
struct Depth {
    /// What is open, with how far the line stands in that it began in.
    open: Vec<(Opened, usize)>,
    /// The same for `if`, `while` and `for` before their `then` or `do`.
    heads: Vec<usize>,
    /// The statement or the entry that the line belongs to.
    base: usize,
    /// The last token before the line, without comments.
    last: Option<(String, Part)>,
    /// The last `then` or `else` belongs to a value.
    in_value: bool,
}

impl Depth {
    fn inner(&self) -> usize {
        let mut open = self.open.iter().rev();
        let holds = open.find(|(what, _)| *what != Opened::Value);
        holds.map_or(0, |(_, level)| level + 1)
    }

    /// How far a line stands in, by its first token.
    fn of(&mut self, line: &Line<'_>) -> usize {
        let Some(first) = line.tokens.iter().find(|one| one.part != Part::Comment) else {
            return self.inner();
        };
        let word = matches!(first.part, Part::Sign | Part::Keyword);
        let first_word = if word { first.text } else { "" };
        let value = matches!(self.open.last(), Some((Opened::Value, _)));
        let holds = || {
            let mut open = self.open.iter().rev();
            open.find(|(what, _)| *what != Opened::Value)
        };
        let level = match first_word {
            ")" | "]" | "}" | "end" | "until" => holds().map(|(_, level)| *level),
            "else" | "elseif" if !value => holds().map(|(_, level)| *level),
            "then" | "do" if !value && !self.heads.is_empty() => self.heads.last().copied(),
            _ => None,
        };
        if let Some(level) = level {
            self.base = level;
            return level;
        }
        let ends = self.last.as_ref().is_some_and(|(text, part)| match part {
            Part::Sign => {
                let over = matches!(
                    text.as_str(),
                    ")" | "]" | "}" | "{" | "(" | "[" | ";" | "..."
                );
                // A comma ends an entry between brackets, and goes on with a list otherwise.
                let bracket = matches!(holds(), Some((Opened::Bracket(_), _)));
                !over && !(text == "," && bracket) && !matches!(text.as_str(), "?" | ">")
            }
            Part::Keyword => {
                matches!(
                    text.as_str(),
                    "and" | "or" | "not" | "in" | "return" | "local"
                ) && !(text == "return"
                    && first.part == Part::Keyword
                    && first_word != "function"
                    && first_word != "if"
                    && first_word != "not")
            }
            _ => false,
        });
        let begins = match first.part {
            Part::Sign => !matches!(first_word, "(" | "{" | "[" | "@" | "#" | ";" | "..."),
            Part::Keyword => {
                matches!(first_word, "and" | "or")
                    || (value && matches!(first_word, "then" | "else" | "elseif"))
            }
            _ => false,
        };
        if ends || begins {
            return self.base + 1;
        }
        self.base = self.inner();
        self.base
    }

    fn close(&mut self, what: impl Fn(Opened) -> bool) -> Result<(), String> {
        while self
            .open
            .last()
            .is_some_and(|(open, _)| *open == Opened::Value)
        {
            self.open.pop();
        }
        match self.open.pop() {
            Some((open, _)) if what(open) => Ok(()),
            _ => Err("something is closed that is not open".to_owned()),
        }
    }

    /// Takes in what a line opens and closes.
    fn pass(&mut self, line: &Line<'_>, level: usize) -> Result<(), String> {
        for token in &line.tokens {
            if token.part == Part::Comment {
                continue;
            }
            let last = self.last.replace((token.text.to_owned(), token.part));
            match (token.part, token.text) {
                (Part::Sign, "(") => self.open.push((Opened::Bracket(")"), level)),
                (Part::Sign, "[") => self.open.push((Opened::Bracket("]"), level)),
                (Part::Sign, "{") => self.open.push((Opened::Bracket("}"), level)),
                (Part::Sign, text @ (")" | "]" | "}")) => {
                    self.close(|open| matches!(open, Opened::Bracket(close) if close == text))?;
                }
                (Part::Keyword, "function") => self.open.push((Opened::Block, level)),
                (Part::Keyword, "repeat") => self.open.push((Opened::Repeat, level)),
                (Part::Keyword, "while" | "for") => self.heads.push(level),
                (Part::Keyword, "if") => {
                    let value = last.is_some_and(|(text, part)| match part {
                        Part::Sign => {
                            !matches!(text.as_str(), ")" | "]" | "}" | ";" | "..." | "?" | ">")
                        }
                        Part::Keyword => match text.as_str() {
                            "then" | "else" => self.in_value,
                            "return" | "and" | "or" | "not" | "in" | "elseif" | "until" | "if"
                            | "while" => true,
                            _ => false,
                        },
                        _ => false,
                    });
                    if value {
                        self.open.push((Opened::Value, level));
                    } else {
                        self.heads.push(level);
                    }
                }
                (Part::Keyword, "then") => {
                    self.in_value = matches!(self.open.last(), Some((Opened::Value, _)));
                    if !self.in_value {
                        let level = self.heads.pop().ok_or("a `then` has no `if`")?;
                        self.open.push((Opened::Block, level));
                    }
                }
                (Part::Keyword, "do") => {
                    let level = self.heads.pop().unwrap_or(level);
                    self.open.push((Opened::Block, level));
                }
                (Part::Keyword, "else") => {
                    self.in_value = matches!(self.open.last(), Some((Opened::Value, _)));
                    if self.in_value {
                        self.open.pop();
                    }
                }
                (Part::Keyword, "elseif")
                    if !matches!(self.open.last(), Some((Opened::Value, _))) =>
                {
                    let level = self.open.last().map_or(level, |(_, level)| *level);
                    self.close(|open| open == Opened::Block)?;
                    self.heads.push(level);
                }
                (Part::Keyword, "end") => self.close(|open| open == Opened::Block)?,
                (Part::Keyword, "until") => self.close(|open| open == Opened::Repeat)?,
                _ => {}
            }
        }
        Ok(())
    }
}

fn set(line: &Line<'_>, indent: &str) -> String {
    let mut new = String::with_capacity(line.whole.len() + 8);
    if line.inside {
        // The space in front belongs to the text.
        new.push_str(line.tokens.first().map_or("", |first| first.before));
    } else if !line.tokens.is_empty() {
        new.push_str(indent);
    }
    let mut unary = false;
    for (at, token) in line.tokens.iter().enumerate() {
        let last = at.checked_sub(1).map(|last| &line.tokens[last]);
        if let Some(last) = last {
            match token.part {
                // Comments may stand below each other.
                Part::Comment if last.part != Part::Comment && !token.before.is_empty() => {
                    new.push_str(token.before);
                }
                _ => new.push_str(space(last, token, unary)),
            }
        }
        unary = token.text == "-" && token.part == Part::Sign && last.is_none_or(begins_value);
        new.push_str(token.text);
    }
    if line.open {
        let end: usize = (line.tokens.iter())
            .map(|one| one.before.len() + one.text.len())
            .sum();
        new.push_str(&line.whole[end..]);
    }
    let kept = line.open || line.inside;
    if kept { new } else { new.trim_end().to_owned() }
}

/// The changes that put a script in order, or why that cannot be done. `unit` is one step in.
pub fn format(text: &str, unit: &str) -> Result<Vec<Edit>, String> {
    let lines = lines(text);
    let mut depth = Depth::default();
    let mut edits = Vec::new();
    let mut start = 0;
    let mut empty = true;
    let mut last_full = 0;
    for (number, line) in lines.iter().enumerate() {
        let range = start..start + line.whole.len();
        start = range.end + 1;
        let blank = line.tokens.is_empty() && !line.inside && !line.open;
        if blank {
            if empty && number + 1 < lines.len() {
                // One of them is enough, and none at the start.
                edits.push(Edit::new(range.start..range.end + 1, ""));
            } else if !range.is_empty() {
                edits.push(Edit::new(range, ""));
            }
            empty = true;
            continue;
        }
        empty = false;
        let level = match line.inside {
            true => depth.base,
            false => depth.of(line),
        };
        let new = set(line, &unit.repeat(level));
        depth
            .pass(line, level)
            .map_err(|why| format!("Line {}: {why}", number + 1))?;
        if new != line.whole {
            edits.push(Edit::new(range.clone(), new));
        }
        last_full = range.end;
    }
    if !depth.open.iter().all(|(what, _)| *what == Opened::Value) || !depth.heads.is_empty() {
        return Err("Something in the script is not closed".to_owned());
    }
    // One end of a line at the end of the file.
    let tail = &text[last_full..];
    if last_full > 0 && tail != "\n" {
        edits.retain(|edit| edit.range.end <= last_full);
        edits.push(Edit::new(last_full..text.len(), "\n"));
    }
    if !same(text, &edits) {
        return Err("This script cannot be put in order".to_owned());
    }
    Ok(edits)
}

/// Whether nothing but white space between tokens changes.
fn same(text: &str, edits: &[Edit]) -> bool {
    let mut new = String::with_capacity(text.len() + 64);
    let mut done = 0;
    for edit in edits {
        new.push_str(&text[done..edit.range.start]);
        new.push_str(&edit.text);
        done = edit.range.end;
    }
    new.push_str(&text[done..]);
    let (old, new) = (lines(text), lines(&new));
    fn words<'a>(all: &'a [Line<'a>]) -> impl Iterator<Item = Vec<(&'a str, Part)>> {
        let full = all
            .iter()
            .filter(|line| line.inside || !line.tokens.is_empty());
        full.map(|line| {
            let words = line.tokens.iter().map(|one| match one.part {
                Part::Comment => (one.text.trim_end(), one.part),
                part => (one.text, part),
            });
            words.collect()
        })
    }
    words(&old).eq(words(&new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Text;

    fn ordered(text: &str) -> String {
        let mut new = Text::new(text.to_owned());
        new.apply(&format(text, "\t").unwrap());
        new.as_str().to_owned()
    }

    #[test]
    fn spaces_between_words_and_signs() {
        for (old, new) in [
            ("local a=1+ 2*-3", "local a = 1 + 2 * -3"),
            ("a = - -b", "a = - -b"),
            (
                "a = if b > - 3 then c>-3 else 2 < -3",
                "a = if b > -3 then c>-3 else 2 < -3",
            ),
            ("f ( a,b )", "f(a, b)"),
            ("t = {1,2,[ 3 ]=4,x=- 1}", "t = { 1, 2, [3] = 4, x = -1 }"),
            ("t = { }", "t = {}"),
            ("a.b [ 1 ]:c( )", "a.b[1]:c()"),
            ("t[ [[x]] ] = #t-1", "t[ [[x]]] = #t - 1"),
            (
                "local s = `a {b+1} c {  {1}  }`",
                "local s = `a {b+1} c {  {1}  }`",
            ),
            ("x..= 'a'..  'b'", "x ..= 'a' .. 'b'"),
            (
                "local f : (number)->string?",
                "local f: (number) -> string?",
            ),
            ("return(a)", "return (a)"),
            ("if(a)then b() end", "if (a) then b() end"),
            ("a = b   -- why", "a = b   -- why"),
            (
                "f(function (...)return ... end)",
                "f(function(...) return ... end)",
            ),
            ("local x = y::any", "local x = y :: any"),
            ("a -= 1 b = a-1", "a -= 1 b = a - 1"),
            ("x = a.b .. '..' ", "x = a.b .. '..'"),
        ] {
            assert_eq!(ordered(old), format!("{new}\n"), "{old}");
        }
    }

    #[test]
    fn lines_stand_in_by_what_is_open() {
        let new = "\
function start()
	-- What it does.
	if a then
		b()
	elseif c
		and d
	then
		task.spawn(function()
			e()
		end)
	else
		local x = if a then 1 else 2
		local y = if a
			then 1
			else 2
	end
	for _, one in all do
		repeat
			one:go({
				speed = 1,
				way = b
					+ c,
			}, function()
				f()
			end)
		until true
	end
	local long =
		a.b.c
	local text = [[
  as it is
	]]
	return {
		a,
	}
end

type Kind =
	| \"a\"
	| \"b\"
";
        let flat: Vec<&str> = new.lines().collect();
        let flat = flat.iter().map(|line| match *line {
            "  as it is" | "\t]]" => (*line).to_owned(),
            // Blanks after it would belong to the text.
            line if line.ends_with("[[") => format!("  {}", line.trim()),
            line => format!("  {}  ", line.trim()),
        });
        let mut old = flat.collect::<Vec<_>>().join("\n");
        old = format!("\n\n{old}\n\n\n");
        assert_eq!(ordered(&old), new);
        assert_eq!(format(new, "\t").unwrap(), []);
    }

    #[test]
    fn texts_keep_their_blanks() {
        for text in [
            "a = [[  \n\n\n  b  \n ]]\n",
            "a = 'b  c  '\n",
            "a = 'b \\\n   c'\n",
            "a = `  {b}  {c}  `\n",
        ] {
            assert_eq!(ordered(text), text);
        }
        let edit = |range, text: &str| [Edit::new(range, text)];
        assert!(same("a = b", &edit(1..2, "  ")));
        assert!(!same("a = [[b  \n\n]]", &edit(7..9, "")));
        assert!(!same("a = [[b\n\n]]", &edit(7..8, "")));
        assert!(!same("a = 1", &edit(4..5, "2")));
    }

    #[test]
    fn what_is_not_closed_stays_as_it_is() {
        for text in ["if a then", "end", "f(", "f)", "for a in b", "a = {)"] {
            assert!(format(text, "\t").is_err(), "{text}");
        }
        assert_eq!(ordered("a()\n\n\n\nb()"), "a()\n\nb()\n");
        assert_eq!(ordered(""), "");
    }
}
