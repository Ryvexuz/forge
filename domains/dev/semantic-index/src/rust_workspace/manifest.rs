//! Minimal `Cargo.toml` reader and Cargo-layout source discovery.
//!
//! Only the keys needed to enumerate packages and their targets are read:
//! `[workspace] members/exclude`, `[package] name/autobins`, `[lib] name/path`,
//! `[[bin]] name/path`, `[[test]] name/path`, `[[example]] path` and `[[bench]] path`,
//! plus the `path`/`workspace` keys of `[dependencies]`, `[build-dependencies]`,
//! `[target.<cfg>.dependencies]`, `[target.<cfg>.build-dependencies]` and
//! `[workspace.dependencies]` entries (inline tables, dotted keys and
//! `[dependencies.<name>]` sub-tables).
//! Strings, arrays of strings (including multi-line arrays) and booleans are
//! understood; everything else is ignored.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;

/// Upper bound on indexed source files per workspace.
pub(crate) const MAX_FILES: usize = 4096;
/// Upper bound on a single source file.
pub(crate) const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Bool(bool),
    Array(Vec<String>),
    Other,
}

#[derive(Debug, Default)]
pub(crate) struct Manifest {
    pub has_workspace: bool,
    pub members: Vec<String>,
    pub exclude: Vec<String>,
    pub package_name: Option<String>,
    pub autobins: bool,
    pub lib_name: Option<String>,
    pub lib_path: Option<String>,
    pub bins: Vec<Target>,
    pub tests: Vec<Target>,
    pub example_and_bench_paths: Vec<String>,
    /// Normal and build dependencies (all targets), merged by dependency key.
    /// `[dev-dependencies]` are not recorded.
    pub deps: BTreeMap<String, DepSpec>,
    /// `[workspace.dependencies]` entries, by key.
    pub workspace_deps: BTreeMap<String, DepSpec>,
}

/// The parts of one dependency declaration that locate a local package.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct DepSpec {
    /// `path = "..."`, relative to the declaring manifest's directory.
    pub path: Option<String>,
    /// `workspace = true`: inherited from `[workspace.dependencies]`.
    pub workspace: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DepTable {
    /// `[dependencies]`, `[build-dependencies]` and their `target.<cfg>` forms.
    Package,
    /// `[workspace.dependencies]`.
    Workspace,
}

/// Classifies a table header as a dependency table, returning the table and
/// the dependency name of a `[dependencies.<name>]` sub-table.
fn dep_section(section: &str) -> Option<(DepTable, Option<String>)> {
    let (table, rest) = if let Some(rest) = section.strip_prefix("workspace.") {
        (DepTable::Workspace, rest.strip_prefix("dependencies")?)
    } else {
        let rest = match section.strip_prefix("target.") {
            Some(target) => skip_target_cfg(target)?,
            None => section,
        };
        let rest = rest
            .strip_prefix("dependencies")
            .or_else(|| rest.strip_prefix("build-dependencies"))?;
        (DepTable::Package, rest)
    };
    if rest.is_empty() {
        return Some((table, None));
    }
    let name = unquote_key(rest.strip_prefix('.')?);
    (!name.is_empty()).then_some((table, Some(name)))
}

/// Skips the `<cfg>.` of `target.<cfg>.…` (a quoted string or a bare key).
fn skip_target_cfg(target: &str) -> Option<&str> {
    let target = target.trim_start();
    match target.chars().next()? {
        q @ ('"' | '\'') => {
            let close = target[1..].find(q)? + 1;
            target[close + 1..].trim_start().strip_prefix('.')
        }
        _ => target.split_once('.').map(|(_, rest)| rest),
    }
}

fn unquote_key(key: &str) -> String {
    key.trim().trim_matches(['"', '\'']).to_string()
}

/// Splits `{ a = 1, b = [2, 3] }` into its top-level `key = value` pairs.
fn parse_inline_table(raw: &str) -> Option<Vec<(String, Value)>> {
    let inner = raw.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0;
    for (i, c) in inner.char_indices() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&inner[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    parts.push(&inner[start..]);
    Some(
        parts
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (unquote_key(k), parse_value(v)))
            .collect(),
    )
}

fn apply_dep_field(spec: &mut DepSpec, field: &str, value: Value) {
    match (field, value) {
        ("path", Value::Str(p)) => spec.path = Some(p),
        ("workspace", Value::Bool(b)) => spec.workspace = b,
        _ => {}
    }
}

/// Records one `key = value` statement of a dependency table.
fn record_dependency(
    m: &mut Manifest,
    table: DepTable,
    sub_table: Option<String>,
    key: &str,
    raw_value: &str,
) {
    let deps = match table {
        DepTable::Package => &mut m.deps,
        DepTable::Workspace => &mut m.workspace_deps,
    };
    if let Some(name) = sub_table {
        apply_dep_field(
            deps.entry(name).or_default(),
            &unquote_key(key),
            parse_value(raw_value),
        );
        return;
    }
    // `name.path = "..."` / `name.workspace = true`.
    if let Some((name, field)) = key.split_once('.') {
        apply_dep_field(
            deps.entry(unquote_key(name)).or_default(),
            &unquote_key(field),
            parse_value(raw_value),
        );
        return;
    }
    let spec = deps.entry(unquote_key(key)).or_default();
    if let Some(fields) = parse_inline_table(raw_value) {
        for (field, value) in fields {
            apply_dep_field(spec, &field, value);
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Target {
    pub name: Option<String>,
    pub path: Option<String>,
}

/// Splits on `#` comments outside strings and reports bracket balance.
fn strip_comment(line: &str) -> (&str, i32) {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '#' => return (&line[..i], depth),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                _ => {}
            },
        }
    }
    (line, depth)
}

fn parse_string(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let quote = s.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Some((out, &s[1 + i + 1..]));
        }
        if c == '\\' && quote == '"' {
            match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn parse_value(raw: &str) -> Value {
    let raw = raw.trim();
    if let Some((s, rest)) = parse_string(raw)
        && rest.trim().is_empty()
    {
        return Value::Str(s);
    }
    match raw {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        let mut items = Vec::new();
        let mut rest = inner.trim();
        while !rest.is_empty() {
            let Some((item, after)) = parse_string(rest) else {
                return Value::Other;
            };
            items.push(item);
            rest = after.trim_start();
            rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
        }
        return Value::Array(items);
    }
    Value::Other
}

pub(crate) fn parse_manifest(text: &str) -> Manifest {
    let mut m = Manifest {
        autobins: true,
        ..Manifest::default()
    };
    let mut section = String::new();
    let mut array_table = false;
    let mut pending = String::new();
    let mut depth = 0;
    for line in text.lines() {
        let (code, d) = strip_comment(line);
        if !pending.is_empty() {
            pending.push(' ');
            pending.push_str(code);
            depth += d;
            if depth > 0 {
                continue;
            }
        } else {
            let trimmed = code.trim();
            // `[target.'cfg(target_os = "linux")'.dependencies]` contains `=`.
            if trimmed.starts_with('[') && (!trimmed.contains('=') || trimmed.ends_with(']')) {
                let header = trimmed.trim_start_matches('[').trim_end_matches(']').trim();
                section = header.to_string();
                array_table = trimmed.starts_with("[[");
                if array_table {
                    match header {
                        "bin" => m.bins.push(Target::default()),
                        "test" => m.tests.push(Target::default()),
                        _ => {}
                    }
                }
                if header == "workspace" || header.starts_with("workspace.") {
                    m.has_workspace = true;
                }
                continue;
            }
            if trimmed.is_empty() {
                continue;
            }
            pending = code.to_string();
            depth = d;
            if depth > 0 {
                continue;
            }
        }
        let statement = std::mem::take(&mut pending);
        depth = 0;
        let Some((key, value)) = statement.split_once('=') else {
            continue;
        };
        if let Some((table, sub_table)) = dep_section(&section) {
            record_dependency(&mut m, table, sub_table, key.trim(), value);
            continue;
        }
        let key = key.trim().trim_matches('"');
        let value = parse_value(value);
        match (section.as_str(), key, value) {
            ("workspace", "members", Value::Array(v)) => m.members = v,
            ("workspace", "exclude", Value::Array(v)) => m.exclude = v,
            ("package", "name", Value::Str(v)) => m.package_name = Some(v),
            ("package", "autobins", Value::Bool(v)) => m.autobins = v,
            ("lib", "name", Value::Str(v)) => m.lib_name = Some(v),
            ("lib", "path", Value::Str(v)) => m.lib_path = Some(v),
            ("example" | "bench", "path", Value::Str(v)) if array_table => {
                m.example_and_bench_paths.push(v);
            }
            ("bin", "name", Value::Str(v)) => {
                if let Some(t) = m.bins.last_mut() {
                    t.name = Some(v);
                }
            }
            ("bin", "path", Value::Str(v)) => {
                if let Some(t) = m.bins.last_mut() {
                    t.path = Some(v);
                }
            }
            ("test", "name", Value::Str(v)) => {
                if let Some(t) = m.tests.last_mut() {
                    t.name = Some(v);
                }
            }
            ("test", "path", Value::Str(v)) => {
                if let Some(t) = m.tests.last_mut() {
                    t.path = Some(v);
                }
            }
            _ => {}
        }
    }
    m
}

/// A relative, `/`-separated path that stays inside its base directory.
pub(crate) fn safe_relative(path: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if path.starts_with(['/', '\\']) || path.contains(':') || parts.contains(&"..") {
        return Err(format!("path escapes the workspace root: {path}"));
    }
    Ok(parts)
}

fn wildcard_match(pattern: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], n) || (!n.is_empty() && go(p, &n[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

fn is_skipped_dir_name(name: &str) -> bool {
    name.starts_with('.') || name == "target"
}

/// Check each directory before descending. A leaf metadata check alone
/// follows symlinks in the parent path.
pub(crate) fn is_source_dir(root: &Path, rel: &str) -> bool {
    let mut path = root.to_path_buf();
    rel.split('/').all(|part| {
        path.push(part);
        !is_skipped_dir_name(part) && fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
    })
}

/// Expands a workspace member pattern (`crates/*`, `tools/app-?`, `cli`) into
/// relative package directories that contain a `Cargo.toml`.
pub(crate) fn expand_member(root: &Path, pattern: &str) -> Result<Vec<String>> {
    let parts = safe_relative(pattern)?;
    let mut current: Vec<Vec<String>> = vec![Vec::new()];
    for part in parts {
        let mut next = Vec::new();
        for prefix in &current {
            let dir = prefix.iter().fold(root.to_path_buf(), |p, s| p.join(s));
            if part.contains(['*', '?']) {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                let mut names = Vec::new();
                for entry in entries.flatten() {
                    let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                        continue;
                    };
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if meta.is_dir() && !is_skipped_dir_name(&name) && wildcard_match(part, &name) {
                        names.push(name);
                    }
                }
                names.sort();
                for name in names {
                    let mut p = prefix.clone();
                    p.push(name);
                    next.push(p);
                }
            } else {
                let mut p = prefix.clone();
                p.push(part.to_string());
                next.push(p);
            }
        }
        current = next;
    }
    Ok(current
        .into_iter()
        .filter(|p| {
            p.iter()
                .fold(root.to_path_buf(), |a, s| a.join(s))
                .join("Cargo.toml")
                .is_file()
        })
        .map(|p| p.join("/"))
        .collect())
}

/// Joins a `/`-separated relative directory and a relative file path.
pub(crate) fn join_rel(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

pub(crate) fn to_path(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|p| !p.is_empty())
        .fold(root.to_path_buf(), |p, s| p.join(s))
}

/// Recursively collects `.rs` files below `rel_dir` (skipping hidden
/// directories, `target/` and symlinks) into `out` as `/`-separated paths.
pub(crate) fn collect_rs(
    root: &Path,
    rel_dir: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    let dir = to_path(root, rel_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(());
    };
    let mut items = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| format!("non UTF-8 file name in {rel_dir}: {n:?}"))?;
        items.push((name, entry.path()));
    }
    items.sort();
    for (name, path) in items {
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let rel = join_rel(rel_dir, &name);
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !is_skipped_dir_name(&name) {
                collect_rs(root, &rel, out)?;
            }
        } else if meta.is_file() && name.ends_with(".rs") {
            add_file(&rel, path, meta.len(), out)?;
        }
    }
    Ok(())
}

pub(crate) fn add_file(
    rel: &str,
    path: PathBuf,
    len: u64,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    if len > MAX_FILE_BYTES {
        return Err(format!("{rel} exceeds {MAX_FILE_BYTES} bytes"));
    }
    out.insert(rel.to_string(), path);
    if out.len() > MAX_FILES {
        return Err(format!(
            "workspace has more than {MAX_FILES} Rust source files"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workspace_package_and_targets() {
        let m = parse_manifest(
            "# top\n[workspace]\nmembers = [\n  \"crates/*\", # all\n  'tools/cli',\n]\nexclude = [\"crates/old\"]\n\
             [package]\nname = \"demo-app\" # trailing\nautobins = false\n[lib]\npath = \"src/core.rs\"\n\
             [[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n[[bin]]\nname = \"other\"\n\
             [dependencies]\nname = { path = \"x\" }\n",
        );
        assert!(m.has_workspace);
        assert_eq!(m.members, ["crates/*", "tools/cli"]);
        assert_eq!(m.exclude, ["crates/old"]);
        assert_eq!(m.package_name.as_deref(), Some("demo-app"));
        assert!(!m.autobins);
        assert_eq!(m.lib_path.as_deref(), Some("src/core.rs"));
        assert_eq!(m.bins.len(), 2);
        assert_eq!(m.bins[0].path.as_deref(), Some("src/tool.rs"));
        assert_eq!(m.bins[1].name.as_deref(), Some("other"));
        assert_eq!(m.deps["name"].path.as_deref(), Some("x"));
    }

    #[test]
    fn parses_path_and_workspace_dependencies() {
        let m = parse_manifest(
            "[package]\nname = \"app\"\n\
             [dependencies]\ncore = { path = \"../core\", features = [\"a\", \"b\"] }\n\
             serde = \"1\"\nshared.workspace = true\n\
             [dependencies.util]\nversion = \"0.1\"\npath = \"../util\"\n\
             [build-dependencies]\ngen = { path = 'tools/gen' }\n\
             [target.'cfg(unix)'.dependencies]\nsys = { path = \"../sys\" }\n\
             [target.'cfg(target_os = \"linux\")'.build-dependencies]\nlx = { path = \"../lx\" }\n\
             [dev-dependencies]\ntesty = { path = \"../testy\" }\n\
             [workspace.dependencies]\nshared = { path = \"crates/shared\" }\n",
        );
        assert_eq!(m.package_name.as_deref(), Some("app"));
        let path = |k: &str| m.deps.get(k).and_then(|d| d.path.as_deref());
        assert_eq!(path("core"), Some("../core"));
        assert_eq!(path("serde"), None);
        assert!(m.deps["shared"].workspace);
        assert_eq!(path("util"), Some("../util"));
        assert_eq!(path("gen"), Some("tools/gen"));
        assert_eq!(path("sys"), Some("../sys"));
        assert_eq!(path("lx"), Some("../lx"));
        assert!(!m.deps.contains_key("testy"));
        assert!(!m.deps.contains_key("version"));
        assert_eq!(
            m.workspace_deps["shared"].path.as_deref(),
            Some("crates/shared")
        );
        assert!(m.has_workspace);
    }

    #[test]
    fn wildcards_and_unsafe_paths() {
        assert!(wildcard_match("*", "core_lib"));
        assert!(wildcard_match("app-?", "app-1"));
        assert!(!wildcard_match("app-?", "app-12"));
        assert!(safe_relative("../x").is_err());
        assert!(safe_relative("/abs").is_err());
        assert!(safe_relative("C:/x").is_err());
        assert_eq!(safe_relative("./crates/*").unwrap(), ["crates", "*"]);
    }
}
