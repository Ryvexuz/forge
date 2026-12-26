//! What is written about a name: comments in scripts and in the script API, and a few words about
//! Luau's own functions.

use std::sync::OnceLock;

use crate::{Completion, CompletionKind};

/// One line for each part of Luau: its name, and what it does.
const LUAU: &str = include_str!("luau.txt");

/// The words about a part of Luau, such as `math.floor`.
pub fn of_luau(name: &str) -> Option<&'static str> {
    let mut lines = LUAU.lines().filter_map(|line| line.split_once(": "));
    lines
        .find(|(known, _)| *known == name)
        .map(|(_, text)| text)
}

/// The comment that stands right above a line, without its dashes.
pub fn comment_above(text: &str, line: usize) -> String {
    let above: Vec<&str> = text.lines().take(line).collect();
    let mut lines: Vec<&str> = Vec::new();
    let mut above = above.iter().rev().map(|line| line.trim());
    // A block such as `--[[ … ]]`.
    if above
        .clone()
        .next()
        .is_some_and(|last| last.ends_with("]]") && !last.starts_with("-- "))
    {
        for line in above {
            let first = line.starts_with("--[[");
            lines.push(
                line.trim_start_matches("--[[")
                    .trim_end_matches("]]")
                    .trim(),
            );
            if first {
                break;
            }
        }
    } else {
        for line in above.by_ref().map_while(|line| line.strip_prefix("--")) {
            // `--!strict` and the like are for the checker.
            if line.starts_with('!') {
                break;
            }
            lines.push(line.trim_start_matches('-').trim());
        }
    }
    lines.reverse();
    paragraphs(&lines)
}

/// The comment that a module begins with.
pub fn comment_at_start(text: &str) -> String {
    let lines = text.lines().map(str::trim);
    let lines = lines.skip_while(|line| line.starts_with("--!") || line.is_empty());
    let lines: Vec<&str> = lines
        .map_while(|line| line.strip_prefix("--"))
        .map(|line| line.trim_start_matches('-').trim())
        .collect();
    paragraphs(&lines)
}

/// Joins lines that go on, so that the text can be broken elsewhere.
fn paragraphs(lines: &[&str]) -> String {
    let mut text = String::new();
    for line in lines {
        if line.is_empty() {
            text += "\n";
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push(' ');
        }
        text += line;
    }
    text.trim().to_owned()
}

/// The letters of a name that a text ends with.
pub fn word_at_end(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, letter)| letter.is_ascii_alphanumeric() || *letter == '_')
        .last();
    start.map_or("", |(start, _)| &text[start..])
}

/// What is typed so far of a path in `require("`, if a line ends in one.
pub fn open_require(before: &str) -> Option<&str> {
    let start = before.rfind("require")? + "require".len();
    let rest = before[start..].trim_start();
    let rest = rest.strip_prefix('(').unwrap_or(rest).trim_start();
    let typed = rest.strip_prefix(['"', '\''])?;
    (!typed.contains(['"', '\''])).then_some(typed)
}

/// Whether a script hands something to those that `require` it.
pub fn returns(text: &str) -> bool {
    text.lines().any(|line| {
        line.strip_prefix("return")
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// How a script writes the path of a module: from its own folder on if that is where it is.
pub fn path_from(from: &str, to: &str) -> String {
    let folders = |path: &str| -> Vec<String> {
        let mut parts: Vec<String> = path.split('/').map(str::to_owned).collect();
        parts.pop();
        parts
    };
    let (here, there) = (folders(from), folders(to));
    let same = here.iter().zip(&there).take_while(|(a, b)| a == b).count();
    let name = to.rsplit('/').next().unwrap_or(to);
    let up = here.len() - same;
    if up > 1 || (same == 0 && !here.is_empty()) {
        return to.to_owned();
    }
    let mut path = if up == 0 { "./" } else { "../" }.to_owned();
    for folder in &there[same..] {
        path += folder;
        path.push('/');
    }
    path + name
}

/// The heads of the hooks as they stand in the script API, such as
/// (`fixed_update`, `dt: number`, what it is for).
fn heads() -> &'static [(String, String, String)] {
    static HEADS: OnceLock<Vec<(String, String, String)>> = OnceLock::new();
    HEADS.get_or_init(|| {
        let api = game_script::TYPE_DEFINITIONS;
        let lines = api.lines().enumerate();
        let declared = lines.filter_map(|(at, line)| {
            let (name, rest) = line.strip_prefix("declare ")?.split_once(": (")?;
            let (parameters, _) = rest.rsplit_once(") -> ")?;
            let known = game_script::HOOKS.contains(&name);
            known.then(|| {
                (
                    name.to_owned(),
                    parameters.to_owned(),
                    comment_above(api, at),
                )
            })
        });
        declared.collect()
    })
}

/// The hooks that a script does not have yet, each with its whole frame.
pub fn hooks(text: &str) -> Vec<Completion> {
    let has = |name: &str| {
        let mut heads = text
            .lines()
            .filter_map(|line| line.strip_prefix("function "));
        heads.any(|head| {
            let head = head.trim_start().strip_prefix(name);
            head.is_some_and(|rest| rest.trim_start().starts_with('('))
        })
    };
    let missing = heads().iter().filter(|(name, ..)| !has(name));
    missing
        .map(|(name, parameters, about)| Completion {
            label: name.clone(),
            kind: CompletionKind::Hook,
            insert: format!("{name}({parameters})\n\t\nend"),
            back: "\nend".len(),
            detail: format!("function {name}({parameters})"),
            documentation: about.clone(),
            fits: true,
            deprecated: false,
            needs_colon: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_are_read_as_paragraphs() {
        let text = "--!strict\n-- One\n-- two.\n--\n-- Three.\nlocal x = 1\n--[[ A\nB ]]\nlocal y";
        assert_eq!(comment_above(text, 5), "One two.\nThree.");
        assert_eq!(comment_above(text, 8), "A B");
        assert_eq!(comment_above(text, 6), "");
        assert_eq!(comment_at_start(text), "One two.\nThree.");
    }

    #[test]
    fn paths_of_modules_lead_from_the_script() {
        assert_eq!(path_from("scripts/a.luau", "scripts/lib/x"), "./lib/x");
        assert_eq!(path_from("scripts/lib/a.luau", "scripts/x"), "../x");
        assert_eq!(path_from("a.luau", "x"), "./x");
        assert_eq!(path_from("scripts/a.luau", "lib/x"), "lib/x");
        assert_eq!(
            path_from("scripts/lib/deep/a.luau", "scripts/x"),
            "scripts/x"
        );
        for (from, to) in [
            ("scripts/a.luau", "scripts/lib/x"),
            ("scripts/lib/a.luau", "scripts/x"),
            ("scripts/a.luau", "lib/x"),
        ] {
            let found = game_script::required_path(from, &path_from(from, to));
            assert_eq!(found, Some(format!("{to}.luau")));
        }
    }

    #[test]
    fn every_hook_has_a_head() {
        assert_eq!(heads().len(), game_script::HOOKS.len());
        let left = hooks("function start()\nend\nfunction  control (dt)\nend");
        assert_eq!(left.len(), game_script::HOOKS.len() - 2);
        assert!(
            left.iter()
                .any(|hook| hook.insert == "fixed_update(dt: number)\n\t\nend")
        );
    }

    #[test]
    fn open_requires_are_seen() {
        assert_eq!(open_require("local a = require(\"./l"), Some("./l"));
        assert_eq!(open_require("local a = require('"), Some(""));
        assert_eq!(open_require("local a = require(\"./l\")"), None);
        assert_eq!(open_require("local a = \""), None);
    }
}
