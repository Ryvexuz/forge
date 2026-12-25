//! Files that name others somewhere in their JSON, and changing only those names.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;

use foundation::json::{
    JsonOptions, JsonValue, MAX_JSON_DEPTH, escape_json_string, parse_json_with_options,
};

use super::gltf::{relative_uri, resolve_uri};
use super::{Details, Format, NewFile, folder_of};

const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Files such as animation graphs and particle effects: JSON where every text under one of `keys`,
/// at any depth, is the path of another file from the folder of this one.
pub struct JsonReferences {
    /// Lowercase, without the dot.
    pub extensions: &'static [&'static str],
    pub keys: &'static [&'static str],
    /// The project folder, for formats that also take paths from there and names that are no paths
    /// at all, such as sound banks. A path from the project folder counts if there is a file.
    pub project: Option<PathBuf>,
}

/// What a text under one of the keys means.
enum Named {
    /// From the project folder.
    Project(String),
    /// From the folder of the file.
    Beside(String),
    /// Not a file.
    Other,
}

impl JsonReferences {
    fn meaning(&self, folder: &str, text: &str) -> Result<Named, String> {
        // A place for a file where none is chosen.
        if text.is_empty() {
            return Ok(Named::Other);
        }
        let beside = || {
            resolve_uri(folder, text)
                .map(Named::Beside)
                .ok_or_else(|| format!("it points outside the project: `{text}`"))
        };
        let Some(project) = &self.project else {
            return beside();
        };
        let whole = super::check_path(text).is_ok();
        if whole && project.join(text).is_file() {
            return Ok(Named::Project(text.to_owned()));
        }
        match resolve_uri(folder, text) {
            Some(path) if project.join(&path).is_file() => Ok(Named::Beside(path)),
            _ if whole && text.contains('/') => Ok(Named::Project(text.to_owned())),
            _ if text.contains(['/', '.']) => beside(),
            _ => Ok(Named::Other),
        }
    }
}

impl Format for JsonReferences {
    fn extensions(&self) -> &[&str] {
        self.extensions
    }

    fn read(&self, path: &str, file: &mut File) -> Result<Details, String> {
        let mut data = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        let mut details = Details::default();
        for name in names(&parse(&data)?, self.keys) {
            match self.meaning(folder_of(path), name)? {
                Named::Project(used) | Named::Beside(used) => details.uses.push(used),
                Named::Other => {}
            }
        }
        Ok(details)
    }

    fn relink(
        &self,
        from: &str,
        to: &str,
        data: &[u8],
        files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        let text = std::str::from_utf8(data).map_err(|_| "the JSON is not UTF-8")?;
        let needed = names(&parse(data)?, self.keys).len();
        let places = texts_under(text, self.keys).ok_or("the JSON is broken")?;
        if places.len() != needed {
            return Err("the JSON is written in an unusual way".to_owned());
        }
        let mut change = Rewriter::new(text);
        for at in places {
            let JsonValue::String(name) = parse(text[at.clone()].as_bytes())? else {
                continue;
            };
            let new_path = |old: &String| files(old).map_or_else(|| old.clone(), |new| new.path);
            match self.meaning(folder_of(from), &name)? {
                Named::Project(old) => {
                    let new = new_path(&old);
                    if new != old {
                        change.put(at, &new);
                    }
                }
                Named::Beside(old) => {
                    let new = new_path(&old);
                    if new != old || folder_of(from) != folder_of(to) {
                        change.put(at, &relative_uri(folder_of(to), &new));
                    }
                }
                Named::Other => {}
            }
        }
        let Some(out) = change.finish() else {
            return Ok(None);
        };
        parse(out.as_bytes())?;
        Ok(Some(out.into_bytes()))
    }
}

/// Puts new texts into JSON and leaves everything else exactly as it was.
pub(super) struct Rewriter<'a> {
    text: &'a str,
    out: String,
    done: usize,
}

impl<'a> Rewriter<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self {
            text,
            out: String::with_capacity(text.len()),
            done: 0,
        }
    }

    /// Replaces the text at `at`, quotes included. The places have to come in order.
    pub(super) fn put(&mut self, at: Range<usize>, new: &str) {
        self.out.push_str(&self.text[self.done..at.start]);
        self.out.push('"');
        self.out.push_str(&escape_json_string(new));
        self.out.push('"');
        self.done = at.end;
    }

    /// `None` if nothing is different.
    pub(super) fn finish(mut self) -> Option<String> {
        if self.done == 0 {
            return None;
        }
        self.out.push_str(&self.text[self.done..]);
        (self.out != self.text).then_some(self.out)
    }
}

fn parse(json: &[u8]) -> Result<JsonValue, String> {
    let text = std::str::from_utf8(json).map_err(|_| "the JSON is not UTF-8")?;
    let options = JsonOptions::strict(MAX_BYTES, MAX_JSON_DEPTH);
    parse_json_with_options(text, options).map_err(|e| format!("the JSON is broken: {e}"))
}

/// Every text under one of `keys`.
fn names<'a>(json: &'a JsonValue, keys: &[&str]) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut open = vec![json];
    while let Some(value) = open.pop() {
        if let Some(list) = value.as_array() {
            open.extend(list);
        } else if let Some(object) = value.as_object() {
            for (key, value) in object {
                match value.as_str() {
                    Some(text) if keys.contains(&key.as_str()) => found.push(text),
                    _ => open.push(value),
                }
            }
        }
    }
    found
}

/// Where the texts under `keys` are in JSON that was already parsed, quotes included.
fn texts_under(text: &str, keys: &[&str]) -> Option<Vec<Range<usize>>> {
    fn value(text: &str, at: &mut usize, keys: &[&str], out: &mut Vec<Range<usize>>) -> Option<()> {
        match next(text, at)? {
            b'{' => members(text, at, |text, at, key| {
                if next(text, at)? == b'"' && keys.contains(&key) {
                    let start = *at;
                    skip(text, at)?;
                    out.push(start..*at);
                    return Some(());
                }
                value(text, at, keys, out)
            }),
            b'[' => items(text, at, |text, at| value(text, at, keys, out)),
            _ => skip(text, at),
        }
    }
    let mut found = Vec::new();
    value(text, &mut 0, keys, &mut found)?;
    Some(found)
}

/// Moves to the next sign that is not white space and returns it.
pub(super) fn next(text: &str, at: &mut usize) -> Option<u8> {
    while text.as_bytes().get(*at)?.is_ascii_whitespace() {
        *at += 1;
    }
    Some(text.as_bytes()[*at])
}

pub(super) fn members(
    text: &str,
    at: &mut usize,
    mut each: impl FnMut(&str, &mut usize, &str) -> Option<()>,
) -> Option<()> {
    items(text, at, |text, at| {
        next(text, at)?;
        let start = *at;
        skip(text, at)?;
        let key = &text[start + 1..*at - 1];
        (next(text, at)? == b':').then_some(())?;
        *at += 1;
        each(text, at, key)
    })
}

/// Calls `each` at the start of every item of the array or object at `at`.
pub(super) fn items(
    text: &str,
    at: &mut usize,
    mut each: impl FnMut(&str, &mut usize) -> Option<()>,
) -> Option<()> {
    next(text, at)?;
    *at += 1;
    loop {
        match next(text, at)? {
            b']' | b'}' => {
                *at += 1;
                return Some(());
            }
            b',' => *at += 1,
            _ => each(text, at)?,
        }
    }
}

/// Moves behind the value at `at`.
pub(super) fn skip(text: &str, at: &mut usize) -> Option<()> {
    let bytes = text.as_bytes();
    let mut depth = 0_u32;
    next(text, at)?;
    loop {
        match *bytes.get(*at)? {
            b'"' => {
                *at += 1;
                while *bytes.get(*at)? != b'"' {
                    *at += if bytes[*at] == b'\\' { 2 } else { 1 };
                }
                *at += 1;
            }
            b'[' | b'{' => {
                depth += 1;
                *at += 1;
            }
            b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                *at += 1;
            }
            _ if depth > 0 => {
                *at += 1;
                continue;
            }
            _ => {
                let len = bytes[*at..]
                    .iter()
                    .position(|b| b.is_ascii_whitespace() || matches!(b, b',' | b']' | b'}'))?;
                *at += len;
            }
        }
        if depth == 0 {
            return Some(());
        }
    }
}
