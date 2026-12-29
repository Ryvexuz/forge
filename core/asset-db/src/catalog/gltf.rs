//! glTF models: what they hold, the files they need, and changing where those are.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;

use foundation::json::{JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options};

use super::json::{Rewriter, items, members, next, skip};
use super::{Details, Format, NewFile, folder_of};

const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;

/// `.gltf` and `.glb`.
pub struct Gltf;

impl Format for Gltf {
    fn extensions(&self) -> &[&str] {
        &["gltf", "glb"]
    }

    fn read(&self, path: &str, file: &mut File) -> Result<Details, String> {
        let io = |e: std::io::Error| e.to_string();
        let len = file.metadata().map_err(io)?.len();
        // Only the JSON is read. The rest of a `.glb` can be a gigabyte.
        let mut head = [0; 20];
        let text = if is_binary(path) {
            file.read_exact(&mut head)
                .map_err(|_| "not a glTF 2 binary file")?;
            glb_json_range(&head, len)?
        } else {
            0..usize::try_from(len).unwrap_or(usize::MAX)
        };
        if text.len() > MAX_JSON_BYTES {
            return Err("the glTF JSON is too large".to_owned());
        }
        let mut stack_buf = [0_u8; 4096];
        let mut heap_buf = Vec::new();
        let data: &[u8] = if text.len() <= stack_buf.len() {
            if text.start != 0 && text.start != 20 {
                file.seek(SeekFrom::Start(text.start as u64)).map_err(io)?;
            }
            let slice = &mut stack_buf[..text.len()];
            file.read_exact(slice).map_err(io)?;
            slice
        } else {
            heap_buf.reserve(text.len());
            if text.start != 0 && text.start != 20 {
                file.seek(SeekFrom::Start(text.start as u64)).map_err(io)?;
            }
            file.take(text.len() as u64)
                .read_to_end(&mut heap_buf)
                .map_err(io)?;
            &heap_buf
        };
        let json = parse(data)?;
        let mut details = describe(&json);
        let folder = folder_of(path);
        for uri in uris(&json) {
            details.uses.push(
                resolve_uri(folder, uri)
                    .ok_or_else(|| format!("the model points outside the project: `{uri}`"))?,
            );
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
        let range = if is_binary(from) {
            glb_json_range(data, data.len() as u64)?
        } else {
            0..data.len()
        };
        let text =
            std::str::from_utf8(&data[range.clone()]).map_err(|_| "the glTF JSON is not UTF-8")?;
        let needed = uris(&parse(text.as_bytes())?).count();
        let mut found = 0;
        let mut change = Rewriter::new(text);
        // Only the names are replaced, so numbers and layout stay exactly as they were.
        for at in uri_ranges(text).ok_or("the glTF JSON is broken")? {
            let JsonValue::String(uri) = parse(text[at.clone()].as_bytes())? else {
                continue;
            };
            if uri.starts_with("data:") {
                continue;
            }
            found += 1;
            let old = resolve_uri(folder_of(from), &uri)
                .ok_or_else(|| format!("the model points outside the project: `{uri}`"))?;
            let new = files(&old).map_or_else(|| old.clone(), |file| file.path);
            if new != old || folder_of(from) != folder_of(to) {
                change.put(at, &relative_uri(folder_of(to), &new));
            }
        }
        if found != needed {
            return Err("the glTF JSON is written in an unusual way".to_owned());
        }
        let Some(out) = change.finish() else {
            return Ok(None);
        };
        parse(out.as_bytes())?;
        if !is_binary(from) {
            return Ok(Some(out.into_bytes()));
        }
        let mut json = out.trim_end_matches([' ', '\0']).to_owned();
        while !json.len().is_multiple_of(4) {
            json.push(' ');
        }
        let rest = &data[range.end..];
        let total =
            u32::try_from(20 + json.len() + rest.len()).map_err(|_| "the model is too large")?;
        let mut new = Vec::with_capacity(total as usize);
        new.extend_from_slice(&data[..8]);
        new.extend_from_slice(&total.to_le_bytes());
        new.extend_from_slice(&(json.len() as u32).to_le_bytes());
        new.extend_from_slice(b"JSON");
        new.extend_from_slice(json.as_bytes());
        new.extend_from_slice(rest);
        Ok(Some(new))
    }
}

fn is_binary(path: &str) -> bool {
    path.len() >= 4 && path.as_bytes()[path.len() - 4..].eq_ignore_ascii_case(b".glb")
}

/// Where the JSON of a `.glb` is, from its first 20 bytes and the length of the file.
fn glb_json_range(head: &[u8], len: u64) -> Result<Range<usize>, String> {
    let word = |at: usize| {
        head.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let json = word(12).map_or(0, |n| n as usize);
    let good = head.starts_with(b"glTF")
        && word(4) == Some(2)
        && word(8).is_some_and(|total| u64::from(total) == len)
        && head.get(16..20) == Some(b"JSON")
        && 20 + json as u64 <= len;
    if good {
        Ok(20..20 + json)
    } else {
        Err("not a glTF 2 binary file".to_owned())
    }
}

fn parse(json: &[u8]) -> Result<JsonValue, String> {
    let text = std::str::from_utf8(json).map_err(|_| "the glTF JSON is not UTF-8")?;
    let options = JsonOptions::strict(MAX_JSON_BYTES, MAX_JSON_DEPTH);
    parse_json_with_options(text.trim_end_matches('\0'), options)
        .map_err(|e| format!("the glTF JSON is broken: {e}"))
}

/// The JSON part of a `.gltf` or `.glb` file.
pub fn json(path: &str, data: &[u8]) -> Result<JsonValue, String> {
    if is_binary(path) {
        parse(&data[glb_json_range(data, data.len() as u64)?])
    } else {
        parse(data)
    }
}

fn list<'a>(json: &'a JsonValue, name: &str) -> &'a [JsonValue] {
    json.get(name).and_then(JsonValue::as_array).unwrap_or(&[])
}

/// The files outside the model that it needs, as they are written in it.
fn uris(json: &JsonValue) -> impl Iterator<Item = &str> {
    ["buffers", "images"]
        .into_iter()
        .flat_map(|name| list(json, name))
        .filter_map(|entry| entry.get("uri").and_then(JsonValue::as_str))
        .filter(|uri| !uri.starts_with("data:"))
}

fn describe(json: &JsonValue) -> Details {
    let accessors = list(json, "accessors");
    let count = |index: Option<&JsonValue>| {
        index
            .and_then(JsonValue::as_usize)
            .and_then(|i| accessors.get(i)?.get("count")?.as_u64())
            .unwrap_or(0)
    };
    let (mut triangles, mut vertices) = (0_u64, 0_u64);
    for primitive in list(json, "meshes")
        .iter()
        .flat_map(|m| list(m, "primitives"))
    {
        let points = count(primitive.get("attributes").and_then(|a| a.get("POSITION")));
        let corners = match primitive.get("indices") {
            Some(indices) => count(Some(indices)),
            None => points,
        };
        vertices = vertices.saturating_add(points);
        triangles = triangles.saturating_add(match primitive.get("mode").map(JsonValue::as_u64) {
            None | Some(Some(4)) => corners / 3,
            Some(Some(5 | 6)) => corners.saturating_sub(2),
            _ => 0,
        });
    }
    let bones = list(json, "skins").iter().map(|s| list(s, "joints").len());
    let mut details = Details::default();
    details.number("triangles", triangles as f64);
    details.number("vertices", vertices as f64);
    details.number("materials", list(json, "materials").len() as f64);
    details.number("animations", list(json, "animations").len() as f64);
    details.number("bones", bones.max().unwrap_or(0) as f64);
    details
}

/// The project path a glTF `uri` means, or `None` if it leaves the project.
pub fn resolve_uri(folder: &str, uri: &str) -> Option<String> {
    let owned_decoded;
    let decoded: &str = if uri.as_bytes().contains(&b'%') {
        let mut bytes = Vec::with_capacity(uri.len());
        let mut rest = uri.as_bytes();
        while let [first, tail @ ..] = rest {
            rest = tail;
            if *first == b'%' {
                let digits = std::str::from_utf8(tail.get(..2)?).ok()?;
                bytes.push(u8::from_str_radix(digits, 16).ok()?);
                rest = &tail[2..];
            } else {
                bytes.push(*first);
            }
        }
        owned_decoded = String::from_utf8(bytes).ok()?;
        &owned_decoded
    } else {
        uri
    };
    if decoded.starts_with('/') || decoded.contains([':', '\\']) {
        return None;
    }
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some(parts.join("/"))
}

/// The opposite of [`resolve_uri`].
pub fn relative_uri(folder: &str, path: &str) -> String {
    let folder: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    let parts: Vec<&str> = path.split('/').collect();
    let shared = folder
        .iter()
        .zip(&parts[..parts.len() - 1])
        .take_while(|(a, b)| a == b)
        .count();
    let mut uri = "../".repeat(folder.len() - shared);
    for (i, part) in parts[shared..].iter().enumerate() {
        if i > 0 {
            uri.push('/');
        }
        for c in part.chars() {
            // Letters outside ASCII are allowed, and readable, in a glTF reference.
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') || !c.is_ascii() {
                uri.push(c);
            } else {
                uri.push_str(&format!("%{:02X}", c as u32));
            }
        }
    }
    uri
}

/// Where the values of `buffers[*].uri` and `images[*].uri` are in valid JSON, quotes included.
fn uri_ranges(text: &str) -> Option<Vec<Range<usize>>> {
    let mut found = Vec::new();
    let mut at = 0;
    members(text, &mut at, |text, at, key| {
        if !matches!(key, "buffers" | "images") || next(text, at)? != b'[' {
            return skip(text, at);
        }
        items(text, at, |text, at| {
            if next(text, at)? != b'{' {
                return skip(text, at);
            }
            members(text, at, |text, at, key| {
                next(text, at)?;
                let start = *at;
                skip(text, at)?;
                if key == "uri" && text.as_bytes()[start] == b'"' {
                    found.push(start..*at);
                }
                Some(())
            })
        })
    })?;
    Some(found)
}
