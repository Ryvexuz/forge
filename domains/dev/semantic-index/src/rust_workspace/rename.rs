//! Conservative, CST-checked workspace rename for structs, free functions and
//! inherent methods. See the module docs of `rust_workspace` for the trust model.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use code_editor::sha256_hex;
use tree_sitter::Node;

use super::{
    Result, Role, RustWorkspaceIndex, WorkspaceItemKind, WorkspaceLocation, error_count,
    for_each_node, is_ident_kind, manifest::to_path, parse_rust, text,
};
use crate::{SymbolKind, lexer::is_rust_keyword};

/// A checked rename plan. Nothing is written until [`WorkspaceRename::apply`].
#[derive(Debug, Clone)]
pub struct WorkspaceRename {
    pub old_name: String,
    pub new_name: String,
    pub kind: SymbolKind,
    pub item: WorkspaceItemKind,
    pub definition: WorkspaceLocation,
    /// Byte spans (end exclusive, ascending) to replace, per relative file.
    pub edits: BTreeMap<String, Vec<(usize, usize)>>,
    /// SHA-256 of each edited file's content at planning time.
    base: BTreeMap<String, String>,
}

enum Mode {
    /// Struct or free function: every unqualified or workspace-path-qualified use.
    Item,
    /// Inherent method of the given self type.
    Method(String),
}

/// Strict and reserved keywords that cannot be plain identifiers (2015-2024).
fn is_reserved(name: &str) -> bool {
    is_rust_keyword(name)
        || matches!(
            name,
            "abstract"
                | "become"
                | "box"
                | "do"
                | "final"
                | "gen"
                | "macro"
                | "override"
                | "priv"
                | "try"
                | "typeof"
                | "unsized"
                | "virtual"
                | "yield"
                | "_"
        )
}

fn validate_identifier(name: &str) -> Result<()> {
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || is_reserved(name)
    {
        return Err(format!(
            "invalid destination identifier `{name}` (keyword or not an identifier)"
        ));
    }
    Ok(())
}

fn splice(src: &str, spans: &[(usize, usize)], new_name: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut last = 0;
    for &(start, end) in spans {
        out.push_str(&src[last..start]);
        out.push_str(new_name);
        last = end;
    }
    out.push_str(&src[last..]);
    out
}

impl RustWorkspaceIndex {
    /// Plans renaming the struct, free function or inherent method whose name
    /// (definition or any use) is at `file`/`offset` to `new_name`.
    ///
    /// Rejected (never guessed): invalid or keyword destinations; a
    /// destination already used as an identifier anywhere (capture); more than
    /// one workspace definition of the old name (of any kind: e.g. two structs,
    /// a method in two impls, a struct and a fn, a field and a method); trait
    /// methods; field uses of a renamed method (`x.m` without a call, struct
    /// literals and patterns); uses qualified by a path that does not go
    /// through `crate`/`self`/`super`/a workspace library/a workspace module
    /// (struct, fn) or through the method's own type or `Self` (method); and
    /// edits that would introduce new parse errors.
    pub fn plan_rename(
        &self,
        file: &str,
        offset: usize,
        new_name: &str,
    ) -> Result<WorkspaceRename> {
        validate_identifier(new_name)?;
        let (old_name, role, _) = self.occurrence_at(file, offset)?;
        let target = self.resolve(file, &old_name, &role)?;
        let def = &self.defs[target];
        let mode = match def.item {
            WorkspaceItemKind::Struct | WorkspaceItemKind::Function if def.container.is_none() => {
                Mode::Item
            }
            WorkspaceItemKind::Method if def.inherent => {
                Mode::Method(def.container.clone().unwrap_or_default())
            }
            WorkspaceItemKind::Method => {
                return Err(format!(
                    "`{old_name}` is a trait or trait-impl method; only inherent methods are supported"
                ));
            }
            other => {
                return Err(format!(
                    "renaming {other:?} `{old_name}` is not supported (struct, fn and inherent method only)"
                ));
            }
        };
        if old_name == new_name {
            return Err("destination equals the current name".into());
        }
        let same_name: Vec<String> = self
            .defs
            .iter()
            .filter(|d| d.name == old_name)
            .map(|d| format!("{:?} at {}:{}", d.item, d.file, d.line + 1))
            .collect();
        if same_name.len() != 1 {
            return Err(format!(
                "ambiguous `{old_name}`: {} definitions ({})",
                same_name.len(),
                same_name.join(", ")
            ));
        }

        let raw_old = format!("r#{old_name}");
        let raw_new = format!("r#{new_name}");
        let mut edits: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (rel, sf) in &self.files {
            let mut failure: Option<String> = None;
            let mut spans = Vec::new();
            for_each_node(&sf.tree, |node| {
                if failure.is_some() || !is_ident_kind(node.kind()) {
                    return;
                }
                let t = text(node, &sf.text);
                let at = || format!("{rel}:{}", node.start_position().row + 1);
                if t == new_name || t == raw_new {
                    if !node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "lifetime" | "label"))
                    {
                        failure = Some(format!(
                            "`{new_name}` is already used as an identifier at {}",
                            at()
                        ));
                    }
                    return;
                }
                if t == raw_old {
                    failure = Some(format!(
                        "raw identifier `{raw_old}` at {} is not supported",
                        at()
                    ));
                    return;
                }
                if t != old_name {
                    return;
                }
                match self.decide(&mode, target, rel, &sf.text, node) {
                    Ok(true) => spans.push((node.start_byte(), node.end_byte())),
                    Ok(false) => {}
                    Err(why) => failure = Some(format!("{}: {why}", at())),
                }
            });
            if let Some(why) = failure {
                return Err(why);
            }
            if !spans.is_empty() {
                spans.sort_unstable();
                edits.insert(rel.clone(), spans);
            }
        }

        let mut base = BTreeMap::new();
        for (rel, spans) in &edits {
            let src = &self.files[rel].text;
            let updated = splice(src, spans, new_name);
            let before = error_count(&self.files[rel].tree);
            let after = error_count(&parse_rust(&updated)?);
            if after > before {
                return Err(format!("rename would introduce parse errors in {rel}"));
            }
            base.insert(rel.clone(), sha256_hex(src.as_bytes()));
        }
        Ok(WorkspaceRename {
            old_name,
            new_name: new_name.to_string(),
            kind: def.item.symbol_kind(),
            item: def.item,
            definition: self.location(target),
            edits,
            base,
        })
    }

    /// Whether one occurrence of the old name is renamed (`Ok(true)`), left
    /// alone because it cannot denote the target (`Ok(false)`), or makes the
    /// rename unsafe (`Err`).
    fn decide(
        &self,
        mode: &Mode,
        target: usize,
        file: &str,
        src: &str,
        node: Node<'_>,
    ) -> Result<bool> {
        let role = self.classify(file, src, node);
        match (mode, role) {
            (_, Role::Definition(d)) if d == target => Ok(true),
            (_, Role::Definition(_)) => Err("another definition with the same name".into()),
            (_, Role::Lifetime) => Ok(false),
            (Mode::Item, Role::MethodCall | Role::FieldLike) => {
                Err("the name is also used as a field or method name".into())
            }
            (Mode::Item, Role::MacroName) => Err("the name is also used as a macro name".into()),
            (Mode::Item, Role::Path { qualifier, .. }) => {
                if qualifier.iter().all(|seg| self.is_module_segment(seg)) {
                    Ok(true)
                } else {
                    Err(format!(
                        "qualified by `{}`, which is not a workspace crate or module",
                        qualifier.join("::")
                    ))
                }
            }
            (Mode::Method(_), Role::MethodCall) => Ok(true),
            (Mode::Method(_), Role::FieldLike) => {
                Err("the method name is also used as a field (access, literal or pattern)".into())
            }
            (Mode::Method(_), Role::MacroName) => Ok(false),
            (Mode::Method(owner), Role::Path { qualifier, .. }) => match qualifier.last() {
                // A bare name cannot denote a method: it is a local, parameter or other binding.
                None => Ok(false),
                Some(last) if last == owner => Ok(true),
                Some(_) => Err(format!(
                    "path `{}::…` does not go through `{owner}` or `Self`",
                    qualifier.join("::")
                )),
            },
        }
    }
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

impl WorkspaceRename {
    /// New full text of every edited file, computed from `idx`. Fails when
    /// `idx` does not hold the exact content this plan was made from.
    pub fn preview(&self, idx: &RustWorkspaceIndex) -> Result<BTreeMap<String, String>> {
        self.edits
            .iter()
            .map(|(rel, spans)| {
                let src = idx
                    .source(rel)
                    .ok_or_else(|| format!("{rel} is not indexed"))?;
                if sha256_hex(src.as_bytes()) != self.base[rel] {
                    return Err(format!("{rel} differs from the planned content"));
                }
                Ok((rel.clone(), splice(src, spans, &self.new_name)))
            })
            .collect()
    }

    /// Re-reads every edited file under `root`, refuses if any changed since
    /// planning, then replaces each through a temp file in the same directory
    /// and an atomic rename. Returns the changed relative paths.
    pub fn apply(&self, root: &Path) -> Result<Vec<String>> {
        let mut staged: Vec<(String, PathBuf, String, fs::Permissions)> = Vec::new();
        for (rel, spans) in &self.edits {
            let path = to_path(root, rel);
            let meta = fs::symlink_metadata(&path).map_err(|e| format!("{rel}: {e}"))?;
            if !meta.is_file() {
                return Err(format!("{rel} is no longer a regular file"));
            }
            let current = fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"))?;
            if sha256_hex(current.as_bytes()) != self.base[rel] {
                return Err(format!(
                    "{rel} changed since the workspace was indexed; reload and re-plan"
                ));
            }
            staged.push((
                rel.clone(),
                path,
                splice(&current, spans, &self.new_name),
                meta.permissions(),
            ));
        }

        let mut temps: Vec<PathBuf> = Vec::new();
        let written = staged.iter().try_for_each(|(rel, path, updated, perms)| {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
            let tmp = path.with_file_name(format!(
                ".{file_name}.rename-{}-{}.tmp",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| format!("{rel}: {e}"))?;
            temps.push(tmp.clone());
            f.write_all(updated.as_bytes())
                .map_err(|e| format!("{rel}: {e}"))?;
            f.sync_all().map_err(|e| format!("{rel}: {e}"))?;
            drop(f);
            fs::set_permissions(&tmp, perms.clone()).map_err(|e| format!("{rel}: {e}"))
        });
        if let Err(e) = written {
            for tmp in &temps {
                let _ = fs::remove_file(tmp);
            }
            return Err(e);
        }

        let mut changed = Vec::new();
        for ((rel, path, _, _), tmp) in staged.iter().zip(&temps) {
            if let Err(e) = fs::rename(tmp, path) {
                for rest in temps.iter().skip(changed.len()) {
                    let _ = fs::remove_file(rest);
                }
                return Err(format!(
                    "{rel}: {e} (already replaced: {})",
                    if changed.is_empty() {
                        "none".to_string()
                    } else {
                        changed.join(", ")
                    }
                ));
            }
            changed.push(rel.clone());
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_identifiers_are_validated() {
        for bad in [
            "", "1abc", "a-b", "fn", "Self", "self", "_", "gen", "try", "café",
        ] {
            assert!(validate_identifier(bad).is_err(), "{bad}");
        }
        for ok in ["Gadget", "make_gadget", "_private", "x1"] {
            assert!(validate_identifier(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn splice_replaces_spans_in_order() {
        assert_eq!(
            splice("a Old b Old", &[(2, 5), (8, 11)], "New"),
            "a New b New"
        );
    }
}
