//! What the files of a game say about other files, so that moving one updates the rest.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::{Details, Format, JsonReferences, NewFile, relative_uri, resolve_uri};
use live_link::level_document::LevelFormat;
use materials::MaterialFile;
use words::Table;

/// Everything a game project is made of, for [`asset_db::catalog::Catalog::open`].
pub fn formats(root: &Path) -> Vec<Arc<dyn Format>> {
    let json = |extensions, keys, project| {
        Arc::new(JsonReferences {
            extensions,
            keys,
            project,
        })
    };
    vec![
        Arc::new(LevelFormat),
        json(&["bsanim"], &["file"], None),
        json(&["bsfx"], &["picture"], None),
        json(&["bsdecal"], &["color", "normal", "surface", "glow"], None),
        json(&["bsmind"], &["file"], None),
        json(&["bsui"], &["picture", "font"], None),
        json(
            &["bsbank"],
            &["sound", "path", "stinger"],
            Some(root.to_path_buf()),
        ),
        Arc::new(Materials),
        Arc::new(Languages),
        Arc::new(Scripts),
    ]
}

/// Materials of nodes, where any name can stand before the path of a picture.
struct Materials;

impl Materials {
    fn file(data: &[u8]) -> Result<MaterialFile, String> {
        let text = std::str::from_utf8(data).map_err(|_| "the material is not UTF-8")?;
        MaterialFile::from_json(text)
    }
}

impl Format for Materials {
    fn extensions(&self) -> &[&str] {
        &["bsmat"]
    }

    fn read(&self, path: &str, file: &mut File) -> Result<Details, String> {
        let mut data = Vec::new();
        file.take(materials::MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        let material = Self::file(&data)?;
        let mut details = Details::default();
        if let MaterialFile::Nodes(def) = &material {
            details.number("nodes", def.nodes.len() as f64);
        }
        let used = material.files().into_iter();
        let used = used.filter_map(|(_, file)| resolve_uri(folder_of(path), &file));
        details.uses.extend(used);
        Ok(details)
    }

    fn relink(
        &self,
        from: &str,
        to: &str,
        data: &[u8],
        files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        let mut material = Self::file(data)?;
        let mut changed = false;
        material.files_mut(&mut |_, file| {
            let Some(old) = resolve_uri(folder_of(from), file) else {
                return Ok(());
            };
            let new = files(&old).map_or_else(|| old.clone(), |new| new.path);
            if new != old || folder_of(from) != folder_of(to) {
                *file = relative_uri(folder_of(to), &new);
                changed = true;
            }
            Ok(())
        })?;
        match changed {
            true => material.to_json().map(|text| Some(text.into_bytes())),
            false => Ok(None),
        }
    }
}

/// The texts of a language, which name its fonts by their paths in the project.
struct Languages;

impl Format for Languages {
    fn extensions(&self) -> &[&str] {
        &[words::ENDING]
    }

    fn read(&self, _path: &str, file: &mut File) -> Result<Details, String> {
        let mut text = String::new();
        file.take(words::MAX_FILE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        let table = Table::from_json(&text)?;
        let mut details = Details::default();
        details.number("texts", table.texts.len() as f64);
        details.uses = table.fonts;
        Ok(details)
    }

    fn relink(
        &self,
        _from: &str,
        _to: &str,
        data: &[u8],
        files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        let text = std::str::from_utf8(data).map_err(|_| "the file is not UTF-8")?;
        let old = Table::from_json(text)?;
        let mut new = old.clone();
        for font in &mut new.fonts {
            if let Some(moved) = files(font) {
                *font = moved.path;
            }
        }
        if new == old {
            return Ok(None);
        }
        Ok(Some(new.to_json()?.into_bytes()))
    }
}

const MAX_SCRIPT: u64 = 16 * 1024 * 1024;

/// Luau scripts, which name others in `require("path")`.
struct Scripts;

impl Format for Scripts {
    fn extensions(&self) -> &[&str] {
        &["luau"]
    }

    fn read(&self, path: &str, file: &mut File) -> Result<Details, String> {
        let mut text = String::new();
        file.take(MAX_SCRIPT)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        let mut details = Details::default();
        details.number("lines", text.lines().count() as f64);
        for at in required(&text) {
            details.uses.extend(module(folder_of(path), &text[at]));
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
        let text = std::str::from_utf8(data).map_err(|_| "the script is not UTF-8")?;
        let (mut out, mut done) = (String::with_capacity(text.len()), 0);
        for at in required(text) {
            let name = &text[at.clone()];
            let Some(old) = module(folder_of(from), name) else {
                continue;
            };
            let new = files(&old).map_or_else(|| old.clone(), |new| new.path);
            let beside = name.starts_with("./") || name.starts_with("../");
            if new == old && !(beside && folder_of(from) != folder_of(to)) {
                continue;
            }
            let mut written = if beside {
                relative(folder_of(to), &new)
            } else {
                new
            };
            if !name.ends_with(ENDING) {
                let Some(stem) = written.strip_suffix(ENDING) else {
                    return Err(format!("`{written}` does not end in {ENDING}"));
                };
                written = stem.to_owned();
            }
            if written.contains(['"', '\'', '\\']) || written.contains(char::is_control) {
                return Err(format!("`{written}` cannot be written in a script"));
            }
            out.push_str(&text[done..at.start]);
            out.push_str(&written);
            done = at.end;
        }
        if done == 0 {
            return Ok(None);
        }
        out.push_str(&text[done..]);
        Ok(Some(out.into_bytes()))
    }
}

const ENDING: &str = ".luau";

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The file that `require` finds, as the game does it: `./` and `../` start at the folder of the
/// script, everything else at the project.
fn module(folder: &str, name: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    if name.starts_with("./") || name.starts_with("../") {
        parts.extend(folder.split('/').filter(|part| !part.is_empty()));
    }
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let mut path = parts.join("/");
    if path.is_empty() {
        return None;
    }
    if !path.ends_with(ENDING) {
        path.push_str(ENDING);
    }
    Some(path)
}

fn relative(folder: &str, path: &str) -> String {
    let folder: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    let parts: Vec<&str> = path.split('/').collect();
    let shared = (folder.iter().zip(&parts[..parts.len() - 1]))
        .take_while(|(a, b)| a == b)
        .count();
    let up = "../".repeat(folder.len() - shared);
    let start = if up.is_empty() { "./" } else { &up };
    format!("{start}{}", parts[shared..].join("/"))
}

/// Where the names in `require("name")`, `require "name"` and `require 'name'` are, without the
/// quotes. Leaves out comments and other texts. A name that is put together while the script runs
/// cannot be found.
fn required(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    // Set right after `require` or `require(`.
    let mut wanted = false;
    while at < bytes.len() {
        let rest = &bytes[at..];
        match bytes[at] {
            b'-' if rest.starts_with(b"--") => {
                at += 2;
                at = match long_bracket(bytes, at) {
                    Some(end) => end,
                    None => (bytes[at..].iter().position(|&b| b == b'\n'))
                        .map_or(bytes.len(), |line| at + line),
                };
            }
            b'[' if long_bracket(bytes, at).is_some() => {
                at = long_bracket(bytes, at).unwrap_or(bytes.len());
                wanted = false;
            }
            quote @ (b'"' | b'\'' | b'`') => {
                let start = at + 1;
                at = start;
                let mut plain = quote != b'`';
                while at < bytes.len() && bytes[at] != quote {
                    if bytes[at] == b'\\' {
                        plain = false;
                        at += 1;
                    }
                    at += 1;
                }
                if wanted && plain && at < bytes.len() {
                    found.push(start..at);
                }
                wanted = false;
                at += 1;
            }
            b'(' | b' ' | b'\t' | b'\r' | b'\n' => at += 1,
            b if b == b'_' || b.is_ascii_alphanumeric() => {
                let word = rest
                    .iter()
                    .take_while(|b| **b == b'_' || b.is_ascii_alphanumeric());
                let len = word.count();
                let member = bytes[..at].last().is_some_and(|&b| b == b'.' || b == b':');
                wanted = &rest[..len] == b"require" && !member;
                at += len;
            }
            _ => {
                wanted = false;
                at += 1;
            }
        }
    }
    found
}

/// The end of a `[[text]]` or `[==[text]==]` that begins here.
fn long_bracket(bytes: &[u8], at: usize) -> Option<usize> {
    let rest = bytes.get(at..)?.strip_prefix(b"[")?;
    let level = rest.iter().take_while(|&&b| b == b'=').count();
    if rest.get(level) != Some(&b'[') {
        return None;
    }
    let close = [&b"]"[..], &vec![b'='; level], b"]"].concat();
    let start = at + level + 2;
    let end = bytes[start..].windows(close.len()).position(|w| w == close);
    Some(end.map_or(bytes.len(), |end| start + end + close.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<&str> {
        required(text).into_iter().map(|at| &text[at]).collect()
    }

    #[test]
    fn only_real_requires_count() {
        let text = r#"
            local a = require("lib/a")
            local b = require './b.luau'
            local c = require( "../c" )
            -- require("comment")
            --[[ require("long
            comment") ]] local d = require"d"
            local e = [==[ require("text") ]==]
            local f = "require('text')" .. other.require("member")
            local g = required("no"), require(name), require("esc\"aped")
        "#;
        assert_eq!(names(text), ["lib/a", "./b.luau", "../c", "d"]);
        assert_eq!(names("require(\"unfinished"), [""; 0]);
    }

    #[test]
    fn a_material_follows_its_pictures_and_what_it_is_made_from() {
        let instance = br#"{ "format": "material", "version": 1, "of": "wall.bsmat",
            "values": { "amount": 1, "dirt": "../art/dirt.png" } }"#;
        let moved = |old: &str| {
            (old == "art/dirt.png").then(|| NewFile {
                path: "walls/mud.png".to_owned(),
                content: None,
            })
        };
        let relink = |to: &str, files: &dyn Fn(&str) -> Option<NewFile>| {
            let new = Materials.relink("walls/red.bsmat", to, instance, files);
            let new = Materials::file(&new.unwrap()?).unwrap();
            Some(
                new.files()
                    .into_iter()
                    .map(|(_, file)| file)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(relink("walls/blue.bsmat", &|_| None), None);
        let new = relink("walls/red.bsmat", &moved).unwrap();
        assert_eq!(new, ["mud.png", "wall.bsmat"]);
        let new = relink("other/red.bsmat", &|_| None).unwrap();
        assert_eq!(new, ["../art/dirt.png", "../walls/wall.bsmat"]);
    }

    #[test]
    fn languages_follow_their_fonts() {
        let mut table = Table::new(words::Language::new("ja").unwrap());
        table.set("start", "始める", Some("Start")).unwrap();
        table.fonts = vec!["fonts/kana.ttf".into(), "fonts/kanji.otf".into()];
        let text = table.to_json().unwrap();
        let moved = |old: &str| {
            (old == "fonts/kanji.otf").then(|| NewFile {
                path: "art/fonts/kanji.otf".to_owned(),
                content: None,
            })
        };
        let path = "words/ja.bswords";
        let new = Languages.relink(path, path, text.as_bytes(), &moved);
        let new = String::from_utf8(new.unwrap().unwrap()).unwrap();
        table.fonts[1] = "art/fonts/kanji.otf".into();
        assert_eq!(Table::from_json(&new).unwrap(), table);
        let none = Languages.relink(path, path, new.as_bytes(), &moved);
        assert_eq!(none.unwrap(), None);
    }

    #[test]
    fn names_follow_their_files() {
        let text = "local a = require('./a') -- a\nlocal b = require(\"lib/b.luau\")\n";
        let moved = |old: &str| {
            let path = match old {
                "game/a.luau" => "game/parts/a.luau",
                "lib/b.luau" => "shared/b.luau",
                _ => return None,
            };
            Some(NewFile {
                path: path.to_owned(),
                content: None,
            })
        };
        let new = Scripts.relink("game/main.luau", "game/main.luau", text.as_bytes(), &moved);
        let new = String::from_utf8(new.unwrap().unwrap()).unwrap();
        assert_eq!(
            new,
            "local a = require('./parts/a') -- a\nlocal b = require(\"shared/b.luau\")\n"
        );
        // The script itself moves, and what it names stays.
        let new = Scripts.relink("game/main.luau", "main.luau", text.as_bytes(), &|_| None);
        let new = String::from_utf8(new.unwrap().unwrap()).unwrap();
        assert!(new.starts_with("local a = require('./game/a')"), "{new}");
        assert!(new.contains("\"lib/b.luau\""), "{new}");
        let same = Scripts.relink("game/main.luau", "game/new.luau", text.as_bytes(), &|_| {
            None
        });
        assert_eq!(same, Ok(None));
    }
}
