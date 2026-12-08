//! Structure & ADR 0004 boundary checks (`d19`).

use std::fs;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.exists() {
        return;
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

#[test]
fn cargo_toml_has_no_dependencies() {
    let cargo_toml = fs::read_to_string(manifest_dir().join("Cargo.toml")).expect("read Cargo.toml");
    let mut section = String::new();
    for (idx, raw_line) in cargo_toml.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line.to_string();
            assert_ne!(
                section, "[workspace]",
                "line {}: crate-local [workspace] is forbidden",
                idx + 1
            );
            continue;
        }
        if matches!(
            section.as_str(),
            "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
        ) {
            panic!(
                "line {}: forbidden dependency entry '{line}' in {section}",
                idx + 1
            );
        }
    }
}

fn strip_comments_and_strings(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn contains_unsafe_keyword(code: &str) -> bool {
    code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|tok| tok == "unsafe")
}

#[test]
fn no_use_outside_crate() {
    let root = manifest_dir();
    let mut src_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut src_files);
    assert!(!src_files.is_empty(), "src/ must contain Rust source files");

    let mut example_files = Vec::new();
    collect_rs_files(&root.join("examples"), &mut example_files);

    let mut all_files = Vec::new();
    all_files.extend(src_files.iter().cloned());
    all_files.extend(example_files.iter().cloned());

    let allowed_roots = ["std", "core", "alloc", "crate", "super", "self", "editor_shell"];
    let forbidden_groups = [
        "render::",
        "physics::",
        "gpu::",
        "vector2d::",
        "text::",
        "window_input::",
        "nodegraph::",
        "timeline::",
        "mesh_kernel::",
        "scene::",
    ];

    for path in &all_files {
        let rel = path
            .strip_prefix(&root)
            .expect("strip prefix")
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read_to_string(path).expect("read source");
        let code = strip_comments_and_strings(&raw);

        for fg in &forbidden_groups {
            assert!(
                !code.contains(fg),
                "{rel} references outside group/crate '{fg}'"
            );
        }

        let mut file_local_mods = Vec::new();
        for line in code.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("mod ") {
                if let Some(name) = rest.split([';', ' ', '{']).next() {
                    let name = name.trim();
                    if !name.is_empty() {
                        file_local_mods.push(name.to_string());
                    }
                }
            }
        }

        for line in code.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("use ") {
                let first_seg = rest
                    .split([':', ';', ' ', '{'])
                    .next()
                    .unwrap_or("")
                    .trim();
                if !first_seg.is_empty()
                    && !allowed_roots.contains(&first_seg)
                    && !file_local_mods.iter().any(|m| m == first_seg)
                {
                    panic!("{rel} has forbidden `use` root '{first_seg}': {trimmed}");
                }
            }
            if let Some(rest) = trimmed.strip_prefix("extern crate ") {
                let name = rest.split([';', ' ']).next().unwrap_or("").trim();
                assert!(
                    matches!(name, "std" | "core" | "alloc"),
                    "{rel} has forbidden `extern crate {name}`"
                );
            }
        }

        let unsafe_allowed = rel == "src/win32.rs"
            || rel == "src/plugin_dll.rs"
            || rel.starts_with("examples/plugins/");
        if !unsafe_allowed {
            assert!(
                !contains_unsafe_keyword(&code),
                "{rel} contains `unsafe`, which is restricted to src/win32.rs, src/plugin_dll.rs, and examples/plugins/*.rs"
            );
        }

        if rel.starts_with("examples/plugins/") {
            assert!(
                !code.contains("editor_shell"),
                "{rel} must not use `editor_shell` (plugins use C ABI only)"
            );
        }
    }
}
