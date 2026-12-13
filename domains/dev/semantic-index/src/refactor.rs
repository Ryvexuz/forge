//! Atomic collision-checked project-wide rename refactoring.

use std::collections::BTreeMap;

use crate::index::SemanticIndex;
use crate::lexer::{Lang, is_rust_keyword};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    InvalidIdentifier(String),
    TargetNotFound(String),
    NameCollision {
        existing: String,
        scope: String,
    },
}

/// Legacy name and scope heuristic. Use [`crate::RustLibrary::plan_rename`]
/// for compiler-checked Rust function edits.
pub fn safe_rename(
    files: &[(&str, &str, Lang)],
    target_name: &str,
    new_name: &str,
    scope_filter: Option<&str>,
) -> Result<Vec<(String, String)>, RenameError> {
    if !is_valid_symbol_name(new_name) {
        return Err(RenameError::InvalidIdentifier(new_name.to_string()));
    }
    let idx = SemanticIndex::build(files);
    let target_defs: Vec<_> = idx
        .definitions_named(target_name)
        .into_iter()
        .filter(|d| scope_filter.is_none_or(|s| d.scope == s))
        .collect();
    if target_defs.is_empty() {
        return Err(RenameError::TargetNotFound(target_name.to_string()));
    }

    let target_scopes: Vec<&str> = target_defs.iter().map(|d| d.scope.as_str()).collect();
    let is_local_only = scope_filter.is_some();

    // Check shadowing / collision against definitions and locals in overlapping scopes.
    for def in &idx.definitions {
        if def.name != new_name {
            continue;
        }
        let overlaps = target_scopes.iter().any(|ts| {
            def.scope == *ts
                || (!is_local_only && (def.scope.starts_with(&format!("{ts}::")) || ts.starts_with(&format!("{}::", def.scope))))
                || (!is_local_only && def.is_entry)
        });
        if overlaps {
            return Err(RenameError::NameCollision {
                existing: def.name.clone(),
                scope: def.scope.clone(),
            });
        }
    }

    // Collect non-overlapping byte spans per file.
    let mut edits_by_file: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    for r in idx.references_named(target_name) {
        if let Some(sf) = scope_filter
            && r.scope != sf
        {
            continue;
        }
        edits_by_file.entry(r.file.as_str()).or_default().push(r.span);
    }

    let mut result = Vec::with_capacity(files.len());
    for &(path, src, _) in files {
        let mut updated = src.to_string();
        if let Some(spans) = edits_by_file.get_mut(path) {
            spans.sort_by_key(|a| std::cmp::Reverse(a.0));
            spans.dedup();
            for &(start, end) in spans.iter() {
                updated.replace_range(start..end, new_name);
            }
        }
        result.push((path.to_string(), updated));
    }
    Ok(result)
}

fn is_valid_symbol_name(name: &str) -> bool {
    let bare = name.strip_prefix('@').or_else(|| name.strip_prefix('%')).unwrap_or(name);
    let mut chars = bare.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !is_rust_keyword(name)
}
