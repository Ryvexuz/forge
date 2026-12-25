//! Compiler-aware workspace-wide `dead_code` inspection (`RustWorkspaceIndex::workspace_dead_code`).
//!
//! Unlike [`crate::RustLibrary::dead_functions`], which stages synthetic single-crate
//! `RustDocuments` into a scratch directory, this module runs `cargo check --workspace`
//! with `--message-format=json` and `--force-warn=dead_code` against the real Cargo
//! workspace on disk. Normal and `--tests` targets are cross-checked so helpers used
//! only by `#[test]` or by `main()` are not falsely flagged while truly unused items
//! across any workspace crate are reported.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Output},
};

use code_editor::JsonValue as Json;

use super::{Result, RustWorkspaceIndex, WorkspaceItemKind};
use crate::rust_toolchain::{is_valid_toolchain_name, rust_tool_command};

/// Upper bound on a single JSON message line parsed from Cargo stdout.
const MAX_JSON_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;

/// A compiler-verified dead item reported across a Cargo workspace by
/// `cargo check --workspace --message-format=json` with `--force-warn=dead_code`.
///
/// Byte offsets (`start`, `end`) are UTF-8 byte offsets (end exclusive);
/// `line` and `column` are zero-based, matching [`super::WorkspaceLocation`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkspaceDeadItem {
    /// Workspace-relative `/`-separated source file path.
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
    /// Identifier name of the dead item.
    pub name: String,
    /// Cargo target / crate name owning this item.
    pub crate_name: String,
    /// Indexed workspace item kind when the primary span matches a definition.
    pub item: Option<WorkspaceItemKind>,
    /// Compiler diagnostic message (e.g. `"function `foo` is never used"`).
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TargetKey {
    manifest_path: String,
    name: String,
    src_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DeadSpanKey {
    file: String,
    start: usize,
    end: usize,
}

#[derive(Debug, Default)]
struct PassOutput {
    artifact_counts: BTreeMap<TargetKey, usize>,
    dead_counts: BTreeMap<(TargetKey, DeadSpanKey), usize>,
    items: BTreeMap<(TargetKey, DeadSpanKey), WorkspaceDeadItem>,
}

impl RustWorkspaceIndex {
    /// Runs compiler-aware workspace-wide `dead_code` inspection using
    /// `cargo check --workspace --offline --message-format=json` with
    /// `--force-warn=dead_code`.
    ///
    /// Builds run workspace build scripts and proc macros: only call this on
    /// trusted workspaces.
    pub fn workspace_dead_code(&self, target_dir: &Path) -> Result<Vec<WorkspaceDeadItem>> {
        self.workspace_dead_code_with_toolchain(target_dir, None)
    }

    /// Same as [`Self::workspace_dead_code`], selecting `toolchain` through
    /// `rustup` when available.
    pub fn workspace_dead_code_with_toolchain(
        &self,
        target_dir: &Path,
        toolchain: Option<&str>,
    ) -> Result<Vec<WorkspaceDeadItem>> {
        self.workspace_dead_code_with_runner(target_dir, toolchain, |command| {
            command
                .output()
                .map_err(|e| format!("failed to run cargo check: {e}"))
        })
    }

    /// Same as [`Self::workspace_dead_code_with_toolchain`], with the caller
    /// running each prepared Cargo command, so it can own, cancel and bound
    /// the child. `run` is called once per check pass.
    pub fn workspace_dead_code_with_runner(
        &self,
        target_dir: &Path,
        toolchain: Option<&str>,
        mut run: impl FnMut(&mut Command) -> Result<Output>,
    ) -> Result<Vec<WorkspaceDeadItem>> {
        if let Some(tc) = toolchain
            && !is_valid_toolchain_name(tc)
        {
            return Err(format!("invalid toolchain name: {tc}"));
        }

        let mut pass = |extra_args: &[&str]| {
            run_cargo_check_json(&self.root, target_dir, toolchain, extra_args, &mut run)
        };
        let normal_stdout = pass(&[])?;
        let tests_stdout = pass(&["--tests"])?;

        let normal = parse_cargo_json(self, &normal_stdout)?;
        let tests = parse_cargo_json(self, &tests_stdout)?;

        Ok(intersect_normal_and_test_passes(normal, &tests))
    }
}

fn run_cargo_check_json(
    root: &Path,
    target_dir: &Path,
    toolchain: Option<&str>,
    extra_args: &[&str],
    run: &mut impl FnMut(&mut Command) -> Result<Output>,
) -> Result<String> {
    let mut cmd = rust_tool_command("cargo", toolchain);
    cmd.args(["check", "--workspace", "--offline", "--message-format=json"])
        .args(extra_args)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", "--force-warn=dead_code")
        .env_remove("RUSTFLAGS");

    let out = run(&mut cmd)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let mut details = extract_error_messages(&stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.trim().is_empty() {
            if !details.is_empty() {
                details.push('\n');
            }
            details.push_str(stderr.trim());
        }
        return Err(format!(
            "cargo check --workspace failed ({}):\n{details}",
            out.status
        ));
    }
    Ok(stdout)
}

fn extract_error_messages(stdout: &str) -> String {
    let mut errors = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = Json::parse(trimmed, MAX_JSON_LINE_BYTES, MAX_JSON_DEPTH) else {
            continue;
        };
        if obj.get("reason").and_then(Json::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = obj.get("message") else {
            continue;
        };
        if msg.get("level").and_then(Json::as_str) == Some("error") {
            if let Some(rendered) = msg.get("rendered").and_then(Json::as_str) {
                errors.push(rendered.trim().to_string());
            } else if let Some(text) = msg.get("message").and_then(Json::as_str) {
                errors.push(text.to_string());
            }
        }
    }
    errors.join("\n")
}

fn parse_cargo_json(index: &RustWorkspaceIndex, stdout: &str) -> Result<PassOutput> {
    let canonical_root = index.root().canonicalize().ok();
    let workspace_manifests = workspace_manifest_set(index, canonical_root.as_deref());
    let mut pass = PassOutput::default();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let obj = Json::parse(trimmed, MAX_JSON_LINE_BYTES, MAX_JSON_DEPTH)
            .map_err(|e| format!("failed to parse cargo JSON output: {e}"))?;
        let Some(reason) = obj.get("reason").and_then(Json::as_str) else {
            continue;
        };

        match reason {
            "compiler-artifact" => {
                if let Some(target_key) = extract_workspace_target_key(
                    &obj,
                    index.root(),
                    canonical_root.as_deref(),
                    &workspace_manifests,
                ) {
                    *pass.artifact_counts.entry(target_key).or_insert(0) += 1;
                }
            }
            "compiler-message" => {
                let Some(target_key) = extract_workspace_target_key(
                    &obj,
                    index.root(),
                    canonical_root.as_deref(),
                    &workspace_manifests,
                ) else {
                    continue;
                };
                let Some(msg) = obj.get("message") else {
                    continue;
                };
                if msg
                    .get("code")
                    .and_then(|c| c.get("code"))
                    .and_then(Json::as_str)
                    != Some("dead_code")
                {
                    continue;
                }
                let diag_message = msg
                    .get("message")
                    .and_then(Json::as_str)
                    .unwrap_or("dead_code")
                    .to_string();
                let Some(spans) = msg.get("spans").and_then(Json::as_array) else {
                    continue;
                };
                for span in spans {
                    if span.get("is_primary").and_then(Json::as_bool) != Some(true) {
                        continue;
                    }
                    let Some(raw_file) = span.get("file_name").and_then(Json::as_str) else {
                        continue;
                    };
                    let Some(file) =
                        normalize_workspace_file(raw_file, index.root(), canonical_root.as_deref())
                    else {
                        continue;
                    };
                    let Some(start) = span.get("byte_start").and_then(Json::as_u64) else {
                        continue;
                    };
                    let Some(end) = span.get("byte_end").and_then(Json::as_u64) else {
                        continue;
                    };
                    let start = start as usize;
                    let end = end as usize;
                    let line_zero = span
                        .get("line_start")
                        .and_then(Json::as_u64)
                        .unwrap_or(1)
                        .saturating_sub(1) as usize;
                    let fallback_col = span
                        .get("column_start")
                        .and_then(Json::as_u64)
                        .unwrap_or(1)
                        .saturating_sub(1) as usize;
                    let column =
                        byte_column_for(index.source(&file), start).unwrap_or(fallback_col);
                    let name = extract_item_name(index.source(&file), start, end, &diag_message);
                    let item = index.item_kind_at(&file, start, end);

                    let span_key = DeadSpanKey {
                        file: file.clone(),
                        start,
                        end,
                    };
                    let entry_key = (target_key.clone(), span_key);
                    *pass.dead_counts.entry(entry_key.clone()).or_insert(0) += 1;
                    pass.items
                        .entry(entry_key)
                        .or_insert_with(|| WorkspaceDeadItem {
                            file,
                            start,
                            end,
                            line: line_zero,
                            column,
                            name,
                            crate_name: target_key.name.clone(),
                            item,
                            message: diag_message.clone(),
                        });
                }
            }
            _ => {}
        }
    }

    Ok(pass)
}

fn intersect_normal_and_test_passes(
    normal: PassOutput,
    tests: &PassOutput,
) -> Vec<WorkspaceDeadItem> {
    let mut deduped: BTreeMap<DeadSpanKey, WorkspaceDeadItem> = BTreeMap::new();
    for ((target_key, span_key), item) in normal.items {
        let test_artifacts = tests.artifact_counts.get(&target_key).copied().unwrap_or(0);
        let keep = if test_artifacts == 0 {
            // Target was not compiled in `--tests` (e.g. `test = false`): keep normal result.
            true
        } else {
            let test_dead = tests
                .dead_counts
                .get(&(target_key, span_key.clone()))
                .copied()
                .unwrap_or(0);
            test_dead >= test_artifacts
        };
        if keep {
            deduped.entry(span_key).or_insert(item);
        }
    }
    deduped.into_values().collect()
}

fn workspace_manifest_set(
    index: &RustWorkspaceIndex,
    canonical_root: Option<&Path>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for krate in index.crates() {
        let rel = if krate.dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{}/Cargo.toml", krate.dir)
        };
        out.insert(rel.clone());
        let joined = index.root().join(&rel);
        out.insert(normalize_slashes(&joined.to_string_lossy()));
        if let Some(canon) = canonical_root {
            out.insert(normalize_slashes(&canon.join(&rel).to_string_lossy()));
        }
    }
    out
}

fn extract_workspace_target_key(
    obj: &Json,
    root: &Path,
    canonical_root: Option<&Path>,
    workspace_manifests: &BTreeSet<String>,
) -> Option<TargetKey> {
    let raw_manifest = obj.get("manifest_path").and_then(Json::as_str)?;
    let norm_manifest = normalize_workspace_file(raw_manifest, root, canonical_root)
        .unwrap_or_else(|| normalize_slashes(raw_manifest));
    if !workspace_manifests.contains(&norm_manifest)
        && !workspace_manifests.contains(&normalize_slashes(raw_manifest))
    {
        return None;
    }

    let target = obj.get("target")?;
    if let Some(kinds) = target.get("kind").and_then(Json::as_array)
        && kinds.iter().any(|k| k.as_str() == Some("custom-build"))
    {
        return None;
    }
    let name = target.get("name").and_then(Json::as_str)?.to_string();
    let raw_src = target.get("src_path").and_then(Json::as_str)?;
    let src_path = normalize_workspace_file(raw_src, root, canonical_root)
        .unwrap_or_else(|| normalize_slashes(raw_src));
    Some(TargetKey {
        manifest_path: norm_manifest,
        name,
        src_path,
    })
}

fn normalize_slashes(s: &str) -> String {
    s.replace('\\', "/")
}

fn normalize_workspace_file(
    raw: &str,
    root: &Path,
    canonical_root: Option<&Path>,
) -> Option<String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        let norm = normalize_slashes(raw);
        let stripped = norm.trim_start_matches("./");
        if stripped.starts_with("../") || stripped == ".." || stripped.is_empty() {
            return None;
        }
        return Some(stripped.to_string());
    }
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(normalize_slashes(&rel.to_string_lossy()));
    }
    if let Some(canon_root) = canonical_root {
        if let Ok(rel) = path.strip_prefix(canon_root) {
            return Some(normalize_slashes(&rel.to_string_lossy()));
        }
        if let Ok(canon_path) = path.canonicalize()
            && let Ok(rel) = canon_path.strip_prefix(canon_root)
        {
            return Some(normalize_slashes(&rel.to_string_lossy()));
        }
    }
    None
}

fn byte_column_for(src: Option<&str>, byte_offset: usize) -> Option<usize> {
    let src = src?;
    if byte_offset > src.len() {
        return None;
    }
    let prefix = &src.as_bytes()[..byte_offset];
    let line_start = prefix
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    Some(byte_offset - line_start)
}

fn extract_item_name(src: Option<&str>, start: usize, end: usize, message: &str) -> String {
    if let Some(src) = src
        && let Some(slice) = src.get(start..end)
    {
        let trimmed = slice.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    // Fallback: rustc dead_code messages format the item name inside backticks,
    // e.g. "function `unused_helper` is never used".
    if let Some((_, rest)) = message.split_once('`')
        && let Some((name, _)) = rest.split_once('`')
        && !name.is_empty()
    {
        return name.to_string();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_item_name_from_source_and_fallback_message() {
        let src = "fn dead_helper() {}\n";
        assert_eq!(
            extract_item_name(Some(src), 3, 14, "function `dead_helper` is never used"),
            "dead_helper"
        );
        assert_eq!(
            extract_item_name(None, 3, 14, "function `dead_helper` is never used"),
            "dead_helper"
        );
    }

    #[test]
    fn intersect_filters_test_only_helpers_and_keeps_truly_dead_items() {
        let lib_target = TargetKey {
            manifest_path: "crates/core/Cargo.toml".into(),
            name: "core".into(),
            src_path: "crates/core/src/lib.rs".into(),
        };
        let dead_span = DeadSpanKey {
            file: "crates/core/src/lib.rs".into(),
            start: 10,
            end: 20,
        };
        let test_only_span = DeadSpanKey {
            file: "crates/core/src/lib.rs".into(),
            start: 40,
            end: 55,
        };
        let make_item = |span: &DeadSpanKey, name: &str| WorkspaceDeadItem {
            file: span.file.clone(),
            start: span.start,
            end: span.end,
            line: 0,
            column: 0,
            name: name.into(),
            crate_name: "core".into(),
            item: Some(WorkspaceItemKind::Function),
            message: format!("function `{name}` is never used"),
        };

        let mut normal = PassOutput::default();
        normal.artifact_counts.insert(lib_target.clone(), 1);
        normal
            .dead_counts
            .insert((lib_target.clone(), dead_span.clone()), 1);
        normal.items.insert(
            (lib_target.clone(), dead_span.clone()),
            make_item(&dead_span, "truly_dead"),
        );
        normal
            .dead_counts
            .insert((lib_target.clone(), test_only_span.clone()), 1);
        normal.items.insert(
            (lib_target.clone(), test_only_span.clone()),
            make_item(&test_only_span, "used_in_tests"),
        );

        // In `--tests`, `core` compiled twice (normal dep + unit test harness):
        // `truly_dead` warned in both (count 2); `used_in_tests` warned only in normal dep (count 1).
        let mut tests = PassOutput::default();
        tests.artifact_counts.insert(lib_target.clone(), 2);
        tests
            .dead_counts
            .insert((lib_target.clone(), dead_span.clone()), 2);
        tests
            .dead_counts
            .insert((lib_target.clone(), test_only_span.clone()), 1);

        let result = intersect_normal_and_test_passes(normal, &tests);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "truly_dead");
    }
}
