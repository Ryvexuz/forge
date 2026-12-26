//! Finds the keys that scripts and other files of a game use.

use crate::table::check_key;

/// A place where a key may be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub key: String,
    /// Counted from 1.
    pub line: usize,
    pub how: How,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// It is asked for as a text, so there has to be one.
    Asked,
    /// It is in quotes and could be a key or something else.
    Written,
    /// It is the start of a key whose end the game puts together.
    Start,
}

/// Keys in a Luau script: what `text.get` asks for, and other words in quotes that could be keys.
pub fn uses_in_code(code: &str) -> Vec<Use> {
    let mut out = Vec::new();
    let bytes = code.as_bytes();
    let (mut at, mut line) = (0, 1);
    // The code before the current place without spaces, as far as it matters.
    let mut before = String::new();
    while at < bytes.len() {
        let rest = &code[at..];
        if let Some(comment) = rest.strip_prefix("--") {
            let length = match long(comment) {
                Some((_, length)) => length + 2,
                None => rest.find('\n').unwrap_or(rest.len()),
            };
            line += code[at..at + length].matches('\n').count();
            at += length;
            continue;
        }
        let quote = bytes[at];
        let found = match quote {
            b'"' | b'\'' | b'`' => {
                let end = end_of(&rest[1..], quote);
                Some((&rest[1..1 + end], (end + 2).min(rest.len())))
            }
            b'[' => long(rest),
            _ => None,
        };
        let Some((text, length)) = found else {
            let c = rest.chars().next().unwrap_or('\0');
            line += usize::from(c == '\n');
            if !c.is_whitespace() {
                before.push(c);
            } else if before.ends_with(|c: char| c.is_alphanumeric()) {
                // So that `local text` does not become one word.
                before.push(' ');
            }
            at += c.len_utf8();
            continue;
        };
        let asked = before.trim_end().trim_end_matches('(').trim_end();
        let asked = asked.strip_suffix("text.get").is_some_and(|before| {
            // Two points join texts, and one is for a part of something else.
            let part = before.ends_with('.') && !before.ends_with("..");
            !part && !before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
        });
        if check_key(text).is_ok() {
            let after = rest[length..].trim_start();
            let how = match after.strip_prefix("..") {
                Some(more) if !more.starts_with('.') => How::Start,
                _ if asked => How::Asked,
                _ => How::Written,
            };
            out.push(Use {
                key: text.to_owned(),
                line,
                how,
            });
        }
        line += rest[..length].matches('\n').count();
        at += length;
        before.clear();
    }
    out
}

/// Where a text in quotes ends.
fn end_of(text: &str, quote: u8) -> usize {
    let mut escaped = false;
    let end = text.bytes().position(|b| {
        let ends = b == quote && !escaped;
        escaped = b == b'\\' && !escaped;
        ends
    });
    end.unwrap_or(text.len())
}

/// A text in `[[ ]]` or `[=[ ]=]`, and how long it is with these.
fn long(text: &str) -> Option<(&str, usize)> {
    let inside = text.strip_prefix('[')?;
    let level = inside.bytes().take_while(|b| *b == b'=').count();
    let inside = inside[level..].strip_prefix('[')?;
    let end = format!("]{}]", "=".repeat(level));
    let length = inside.find(&end).unwrap_or(inside.len());
    let whole = 2 * (level + 2) + length;
    Some((&inside[..length], whole.min(text.len())))
}

/// Keys in a file with texts in double quotes, such as a level or a screen. `"key": "..."` asks for
/// a text.
pub fn uses_in_data(data: &str) -> Vec<Use> {
    let mut out = Vec::new();
    let (mut at, mut line) = (0, 1);
    let mut named = false;
    while let Some(start) = data[at..].find('"').map(|start| at + start) {
        line += data[at..start].matches('\n').count();
        let inside = &data[start + 1..];
        let end = end_of(inside, b'"');
        let text = &inside[..end];
        at = (start + end + 2).min(data.len());
        let is_name = data[at..].trim_start().starts_with(':');
        if !is_name && check_key(text).is_ok() {
            out.push(Use {
                key: text.to_owned(),
                line,
                how: if named { How::Asked } else { How::Written },
            });
        }
        named = is_name && text == "key";
        line += text.matches('\n').count();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(uses: &[Use]) -> Vec<(&str, usize, How)> {
        uses.iter()
            .map(|u| (u.key.as_str(), u.line, u.how))
            .collect()
    }

    #[test]
    fn scripts() {
        let code = r#"
-- text.get("no.comment")
--[[ text.get("no.long
comment") ]]
local a = text.get("door.locked", { who = "Ann" })
local b = text.get 'door.open' .. text.get
	("door.shut")
local c = text.get("item." .. id) .. 'x y'
local d = my_text.get("other")
local e = [[door.long]]
local f = "a \" b" .. "z"
log("door...") -- three points are no joining
"#;
        assert_eq!(
            found(&uses_in_code(code)),
            [
                ("door.locked", 5, How::Asked),
                ("Ann", 5, How::Written),
                ("door.open", 6, How::Start),
                ("door.shut", 7, How::Asked),
                ("item.", 8, How::Start),
                ("other", 9, How::Written),
                ("door.long", 10, How::Written),
                ("z", 11, How::Written),
                ("door...", 12, How::Written),
            ]
        );
        for broken in ["text.get(\"a", "--[[", "[[", "text.get(\"\\", "`"] {
            uses_in_code(broken);
        }
    }

    #[test]
    fn data() {
        let json =
            "{\"text\": {\"key\": \"menu.start\"},\n\"name\": \"play\", \"key\":\n\"menu.quit\"}";
        assert_eq!(
            found(&uses_in_data(json)),
            [
                ("menu.start", 1, How::Asked),
                ("play", 2, How::Written),
                ("menu.quit", 3, How::Asked),
            ]
        );
        let level = "entity 1 \"Sign\"\n  prop text \"sign.hello\"\n";
        assert_eq!(
            found(&uses_in_data(level))[1],
            ("sign.hello", 2, How::Written)
        );
        uses_in_data("\"");
        uses_in_data("\"\\");
    }
}
