//! Explicit, compiler-backed operations on one trusted Rust 2024 library.
//! Only supplied src/*.rs documents enter a fresh scratch tree. There are no
//! dependencies, build scripts or proc macros. This is not an untrusted-code sandbox.

mod analyzer;
mod compiler;
use crate::{Lang, SemanticIndex, SymbolKind};
use code_editor::{Document, EditOp, Selection, sha256_hex};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub type RustDocuments = BTreeMap<String, Document>;
type Result<T> = std::result::Result<T, String>;

/// Zero-based UTF-8 byte offsets. End is exclusive.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RustSite {
    pub file: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub struct RustSymbol {
    pub name: String,
    pub definition: RustSite,
    /// Includes the selected declaration.
    pub sites: BTreeSet<RustSite>,
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    revision: u64,
    content: String,
    cursors: Vec<Selection>,
    undo: usize,
    redo: usize,
}

fn stamps(files: &RustDocuments) -> BTreeMap<String, Stamp> {
    files
        .iter()
        .map(|(file, doc)| {
            (
                file.clone(),
                Stamp {
                    revision: doc.revision(),
                    content: sha256_hex(doc.buffer().to_text().as_bytes()),
                    cursors: doc.cursors().to_vec(),
                    undo: doc.undo_depth(),
                    redo: doc.redo_depth(),
                },
            )
        })
        .collect()
}

/// A checked, single-use edit. Applying it runs no external programs.
#[derive(Debug)]
pub struct RustRename {
    pub symbol: RustSymbol,
    base: BTreeMap<String, Stamp>,
    changes: BTreeMap<String, Vec<EditOp>>,
}

impl RustRename {
    /// Rechecks every document, then publishes all replacements together.
    /// No writes to source files. The editor owns persistence and undo.
    pub fn apply(self, files: &mut RustDocuments) -> Result<()> {
        if self.base != stamps(files) {
            return Err("project changed since analysis".into());
        }
        *files = apply_changes(files, &self.changes)?;
        Ok(())
    }
}

fn apply_changes(
    files: &RustDocuments,
    changes: &BTreeMap<String, Vec<EditOp>>,
) -> Result<RustDocuments> {
    let mut next = files.clone();
    for (name, ops) in changes {
        next.get_mut(name)
            .ok_or("unknown edit file")?
            .apply_edits(ops, None)
            .map_err(|e| e.to_string())?;
    }
    Ok(next)
}

struct Stage {
    dir: PathBuf,
    toolchain: String,
}

impl Stage {
    fn create(files: &RustDocuments, scratch: &Path, toolchain: &str) -> Result<Self> {
        validate(files)?;
        if !toolchain.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !toolchain
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            return Err("select an installed Rust toolchain".into());
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = scratch.canonicalize().map_err(|e| e.to_string())?;
        let dir = loop {
            let dir = root.join(format!(
                "rust-project-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        };
        let manifest = "[package]\nname=\"editor_analysis\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[workspace]\n";
        fs::write(dir.join("Cargo.toml"), manifest).map_err(|e| e.to_string())?;
        for (name, doc) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().expect("src/")).map_err(|e| e.to_string())?;
            fs::write(path, doc.buffer().to_text()).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            dir,
            toolchain: toolchain.into(),
        })
    }

    fn command(&self, program: &str) -> Command {
        // Without rustup the toolchain cannot be selected; fall back to the
        // PATH program (RUSTUP_TOOLCHAIN below is then inert).
        let mut cmd = if crate::rust_toolchain::rustup_available() {
            let mut cmd = Command::new("rustup");
            cmd.args(["run", &self.toolchain, program]);
            cmd
        } else {
            crate::rust_toolchain::rust_tool_command(program, None)
        };
        cmd.env_clear().current_dir(&self.dir);
        for name in [
            "PATH",
            "PATHEXT",
            "SYSTEMROOT",
            "SYSTEMDRIVE",
            "WINDIR",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
            "USERPROFILE",
            "HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "CARGO_TARGET_DIR",
        ] {
            if let Some(v) = std::env::var_os(name) {
                cmd.env(name, v);
            }
        }
        cmd.env("TEMP", &self.dir)
            .env("TMP", &self.dir)
            .env("TMPDIR", &self.dir)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_BUILD_JOBS", "1")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("RUSTUP_TOOLCHAIN", &self.toolchain);
        cmd
    }
}

fn validate(files: &RustDocuments) -> Result<()> {
    if !files.contains_key("src/lib.rs") || files.len() > 64 {
        return Err("expected src/lib.rs and at most 64 documents".into());
    }
    let mut seen = BTreeSet::new();
    let mut bytes = 0;
    for (name, doc) in files {
        let relative = name
            .strip_prefix("src/")
            .and_then(|s| s.strip_suffix(".rs"))
            .ok_or("expected src/*.rs")?;
        if !relative.split('/').all(|s| {
            let upper = s.to_ascii_uppercase();
            !s.is_empty()
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !matches!(upper.as_str(), "CON" | "AUX" | "PRN" | "NUL")
                && !matches!(
                    upper.as_bytes(),
                    [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
                )
        }) || !seen.insert(name.to_ascii_lowercase())
            || name == "src/main.rs"
            || name.starts_with("src/bin/")
        {
            return Err(format!("invalid or duplicate library path: {name}"));
        }
        bytes += doc.buffer().len_bytes();
        if bytes > 2 * 1024 * 1024 {
            return Err("library exceeds 2 MiB".into());
        }
    }
    Ok(())
}

fn index(files: &RustDocuments) -> SemanticIndex {
    let text: Vec<_> = files
        .iter()
        .map(|(name, doc)| (name, doc.buffer().to_text()))
        .collect();
    SemanticIndex::build(
        &text
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str(), Lang::Rust))
            .collect::<Vec<_>>(),
    )
}

/// An explicit opt-in to analyze trusted Rust sources with the chosen installed tools.
/// Rustc checks metadata for normal and test builds and never executes tests.
/// Scratch snapshots are retained under the caller's scratch directory.
pub struct RustLibrary<'a> {
    files: &'a RustDocuments,
    scratch: &'a Path,
    toolchain: &'a str,
}
impl<'a> RustLibrary<'a> {
    pub fn trusted(files: &'a RustDocuments, scratch: &'a Path, toolchain: &'a str) -> Self {
        Self {
            files,
            scratch,
            toolchain,
        }
    }

    /// Functions with primary dead_code diagnostics on the same declaration
    /// span in both normal and test builds. This is not whole-program reachability.
    pub fn dead_functions(&self) -> Result<Vec<RustSite>> {
        let staged = Stage::create(self.files, self.scratch, self.toolchain)?;
        compiler::inspect(&staged, &index(self.files))
    }

    pub fn resolve(&self, file: &str, offset: usize) -> Result<RustSymbol> {
        let staged = Stage::create(self.files, self.scratch, self.toolchain)?;
        let index = index(self.files);
        compiler::inspect(&staged, &index)?;
        analyzer::query(&staged, self.files, &index, file, offset, None).map(|(symbol, _)| symbol)
    }

    /// Only indexed Rust functions are supported. Requires a fresh ASCII name
    /// (even occurrences in comments or strings can conservatively reject it).
    pub fn plan_rename(&self, file: &str, offset: usize, new_name: &str) -> Result<RustRename> {
        validate(self.files)?;
        // Conservative capture rejection also covers bindings omitted from the CST index.
        if !new_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || new_name == "_"
            || !new_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            || crate::lexer::is_rust_keyword(new_name)
            || self.files.values().any(|doc| {
                doc.buffer()
                    .to_text()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|token| token == new_name)
            })
        {
            return Err("invalid or already present destination identifier".into());
        }
        let staged = Stage::create(self.files, self.scratch, self.toolchain)?;
        let before = index(self.files);
        compiler::inspect(&staged, &before)?;
        let (symbol, changes) =
            analyzer::query(&staged, self.files, &before, file, offset, Some(new_name))?;
        let after = apply_changes(self.files, &changes)?;
        let candidate = Stage::create(&after, self.scratch, self.toolchain)?;
        let updated = index(&after);
        compiler::inspect(&candidate, &updated)?;
        // A capture may still type-check. Re-resolve the candidate and require
        // an exact bijection with the original references, shifted by the edits.
        let mut expected = BTreeSet::new();
        let mut declaration = None;
        let mut file_shift = BTreeMap::new();
        for old in &symbol.sites {
            let shift = file_shift.entry(&old.file).or_insert(0isize);
            let start = old
                .start
                .checked_add_signed(*shift)
                .ok_or("invalid shifted site")?;
            let site = RustSite {
                file: old.file.clone(),
                start,
                end: start + new_name.len(),
            };
            if old == &symbol.definition {
                declaration = Some(site.clone());
            }
            expected.insert(site);
            *shift += new_name.len() as isize - (old.end - old.start) as isize;
        }
        let declaration = declaration.ok_or("missing definition")?;
        let (resolved, _) = analyzer::query(
            &candidate,
            &after,
            &updated,
            &declaration.file,
            declaration.start,
            None,
        )?;
        if resolved.definition != declaration
            || resolved.name != new_name
            || resolved.sites != expected
        {
            return Err("renamed symbol no longer resolves to the same sites".into());
        }
        Ok(RustRename {
            symbol,
            base: stamps(self.files),
            changes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use code_editor::EditorConfig;

    #[test]
    fn rejects_paths_options_and_invalid_or_captured_destinations_before_running_tools() {
        let doc =
            Document::from_str_with_config("fn sum() { let total = 0; }", &EditorConfig::default());
        let files = RustDocuments::from([("src/lib.rs".into(), doc.clone())]);
        for path in [
            "../lib.rs",
            "src/../lib.rs",
            "src/CON.rs",
            "src/lib.RS",
            "src/bin/one.rs",
            "src/Lib.rs",
            "src//lib.rs",
            "build.rs",
        ] {
            let mut bad = files.clone();
            bad.insert(path.to_string(), doc.clone());
            assert!(validate(&bad).is_err(), "{path}");
        }
        let scratch = Path::new("not-a-real-scratch-target");
        for invalid in ["--install", "../stable", ""] {
            assert!(
                matches!(Stage::create(&files,scratch,invalid),Err(msg) if msg.contains("toolchain"))
            );
        }
        let lib = RustLibrary::trusted(&files, scratch, "stable");
        for invalid in ["", "sum", "total", "a-b", "fn", "_"] {
            assert!(
                lib.plan_rename("src/lib.rs", 3, invalid)
                    .unwrap_err()
                    .contains("identifier")
            );
        }
    }

    #[test]
    fn compiler_diagnostics_reject_wrong_record_and_truncation() {
        let index = SemanticIndex::default();
        for log in [
            "{\"$message_type\":\"diagnostic\",\"level\":\"warning\"}",
            "{bad}\n",
            "{\"$message_type\":\"diagnostic\",\"level\":\"error\"}\n",
        ] {
            assert!(compiler::diagnostics(log, &index).is_err());
        }
    }
}
