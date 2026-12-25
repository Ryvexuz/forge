//! Opt-in example and bench discovery, checked against a real Cargo workspace.

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use code_editor::JsonValue;
use semantic_index::{RefreshStats, RustWorkspaceIndex};

const MANIFEST: &str = r#"[package]
name = "math"
version = "0.1.0"
edition = "2021"

[[example]]
name = "show"
path = "tools/show.rs"

[[bench]]
name = "measure"
path = 'perf/measure.rs'
"#;

const LIB: &str = "math/src/lib.rs";
const SHOW: &str = "math/tools/show.rs";
const MEASURE: &str = "math/perf/measure.rs";

const LIB_SRC: &str = "/// double the input\npub fn double(n: u32) -> u32 { n * 2 }\n";
const SHOW_SRC: &str = r#"fn main() {
    // math::double(21)
    let value = math::double(21);
    println!("double = {value}");
}
"#;
const MEASURE_SRC: &str = r#"#[test]
fn check_measurement() {
    let measured = math::double(5);
    assert_eq!(measured, 10, r"double(5)");
}
"#;

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::var_os("FORGE_SCRATCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!(
            "semantic-custom-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let ws = Self {
            root: dir.join("ws"),
        };
        ws.write(
            "Cargo.toml",
            "[workspace]\nmembers = ['math']\nresolver = '2'\n",
        );
        ws.write("math/Cargo.toml", MANIFEST);
        ws.write(LIB, LIB_SRC);
        ws.write(SHOW, SHOW_SRC);
        ws.write(MEASURE, MEASURE_SRC);
        ws
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn cargo(&self, args: &[&str]) -> String {
        let out = RustWorkspaceIndex::cargo(&self.root, args, &self.root.join("target"), None)
            .expect("launch Cargo");
        assert!(
            out.status.success(),
            "cargo {args:?} failed ({})\n{}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn check_metadata(&self, index: &RustWorkspaceIndex) {
        let stdout = self.cargo(&[
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ]);
        let metadata = JsonValue::parse(&stdout, stdout.len(), 64).unwrap();
        let packages = metadata.get("packages").unwrap().as_array().unwrap();
        assert_eq!(packages.len(), 1);
        let targets = packages[0].get("targets").unwrap().as_array().unwrap();
        let mut expected: Vec<_> = targets
            .iter()
            .map(|target| {
                let path = target.get("src_path").unwrap().as_str().unwrap();
                fs::canonicalize(path).unwrap()
            })
            .collect();
        let mut actual: Vec<_> = index
            .files()
            .map(|(file, _)| self.root.join(file).canonicalize().unwrap())
            .collect();
        expected.sort();
        actual.sort();
        assert_eq!(actual, expected);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(self.root.parent().unwrap()).unwrap();
    }
}

#[test]
fn cargo_targets_resolve_rename_and_run() {
    let ws = Workspace::new();
    ws.write("math/tools/unused.rs", SHOW_SRC);
    let default = RustWorkspaceIndex::load(&ws.root).unwrap();
    assert_eq!(default.files().collect::<Vec<_>>(), [(LIB, LIB_SRC)]);
    let index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    assert_eq!(index.crates(), default.crates());
    ws.check_metadata(&index);

    let definition = index
        .definition_at(LIB, LIB_SRC.find("double(").unwrap())
        .unwrap();
    for caller in [SHOW, MEASURE] {
        let offset = index.source(caller).unwrap().rfind("::double").unwrap() + 2;
        assert_eq!(index.definition_at(caller, offset).unwrap(), definition);
    }

    let plan = index.plan_rename(LIB, definition.start, "twice").unwrap();
    let expected = BTreeMap::from([
        (LIB.to_owned(), LIB_SRC.replace("fn double", "fn twice")),
        (
            SHOW.to_owned(),
            SHOW_SRC.replace("= math::double", "= math::twice"),
        ),
        (
            MEASURE.to_owned(),
            MEASURE_SRC.replace("= math::double", "= math::twice"),
        ),
    ]);
    assert_eq!(plan.preview(&index).unwrap(), expected);
    assert_eq!(plan.apply(&ws.root).unwrap(), [MEASURE, LIB, SHOW]);
    for (file, text) in expected {
        assert_eq!(fs::read_to_string(ws.root.join(file)).unwrap(), text);
    }
    assert_eq!(
        fs::read_to_string(ws.root.join("math/tools/unused.rs")).unwrap(),
        SHOW_SRC
    );

    let tests = ws.cargo(&["test", "--offline", "--workspace", "--all-targets", "-j2"]);
    assert!(tests.contains("test check_measurement ... ok"), "{tests}");
    let output = ws.cargo(&["run", "--offline", "--example", "show", "-j2"]);
    assert_eq!(output.trim(), "double = 42");
}

#[test]
fn refresh_tracks_manifest_retargeting_even_when_old_entry_still_exists() {
    let ws = Workspace::new();
    let mut index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    ws.write("math/tools/new.rs", SHOW_SRC);
    ws.write("math/Cargo.toml", &MANIFEST.replace("show.rs", "new.rs"));
    assert_eq!(
        index.refresh_changed().unwrap(),
        RefreshStats {
            added_files: 1,
            removed_files: 1,
            reparsed_files: 1,
            cached_files: 2,
        }
    );
    assert!(ws.root.join(SHOW).is_file());
    assert_eq!(index.source(SHOW), None);
    assert_eq!(index.source("math/tools/new.rs"), Some(SHOW_SRC));
    ws.check_metadata(&index);
}

#[test]
fn bench_only_collision_blocks_rename() {
    let ws = Workspace::new();
    ws.write(MEASURE, &MEASURE_SRC.replace("measured", "twice"));
    let index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    let error = index
        .plan_rename(LIB, LIB_SRC.find("double(").unwrap(), "twice")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("`twice` is already used") && error.contains(MEASURE),
        "{error}"
    );
}

#[test]
fn duplicate_declarations_and_conventional_paths_are_indexed_once() {
    let ws = Workspace::new();
    ws.write("math/examples/demo.rs", SHOW_SRC);
    ws.write(
        "math/Cargo.toml",
        &format!(
            r#"{MANIFEST}
[[example]]
name = "demo"
path = "./examples/demo.rs"
[[bench]]
name = "again"
path = "./perf/./measure.rs"
"#
        ),
    );
    let index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    assert_eq!(
        index.files().map(|(p, _)| p).collect::<Vec<_>>(),
        ["math/examples/demo.rs", MEASURE, LIB, SHOW]
    );
    let plan = index
        .plan_rename(LIB, LIB_SRC.find("double(").unwrap(), "twice")
        .unwrap();
    assert_eq!(plan.edits.len(), 4);
    assert!(plan.edits.values().all(|spans| spans.len() == 1));
}

#[test]
fn traversal_and_oversized_entries_fail_without_losing_the_cached_index() {
    let ws = Workspace::new();
    let mut index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    let sentinel = ws.root.parent().unwrap().join("outside.rs");
    fs::write(&sentinel, SHOW_SRC).unwrap();
    ws.write(
        "math/Cargo.toml",
        &MANIFEST.replace("tools/show.rs", "../../outside.rs"),
    );
    assert!(index.refresh_changed().unwrap_err().contains("escapes"));
    assert_eq!(index.source(SHOW), Some(SHOW_SRC));
    assert!(RustWorkspaceIndex::load(&ws.root).is_ok());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), SHOW_SRC);

    ws.write("math/Cargo.toml", MANIFEST);
    fs::File::create(ws.root.join(MEASURE))
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    assert!(index.refresh_changed().unwrap_err().contains("exceeds"));
    assert_eq!(index.source(MEASURE), Some(MEASURE_SRC));
}

#[test]
fn hidden_build_and_non_rust_entries_are_excluded() {
    let ws = Workspace::new();
    for path in [
        "tools/.cache/demo.rs",
        "perf/target/demo.rs",
        "tools/demo.txt",
    ] {
        ws.write(&format!("math/{path}"), SHOW_SRC);
        ws.write("math/Cargo.toml", &MANIFEST.replace("tools/show.rs", path));
        let index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
        assert_eq!(
            index.files().collect::<Vec<_>>(),
            [(MEASURE, MEASURE_SRC), (LIB, LIB_SRC)]
        );
    }
}

#[cfg(unix)]
#[test]
fn parent_and_leaf_symlinks_never_reach_rename() {
    use std::os::unix::fs::symlink;

    let ws = Workspace::new();
    let external = ws.root.parent().unwrap().join("outside");
    fs::create_dir_all(external.join("nested")).unwrap();
    let sentinel = external.join("nested/show.rs");
    fs::write(&sentinel, SHOW_SRC).unwrap();
    let package = ws.root.join("math");
    symlink(&external, package.join("tools/link")).unwrap();
    symlink(&external, package.join("examples")).unwrap();
    symlink(&sentinel, package.join("perf/link.rs")).unwrap();
    let manifest = MANIFEST
        .replace("tools/show.rs", "tools/link/nested/show.rs")
        .replace("perf/measure.rs", "perf/link.rs");
    ws.write("math/Cargo.toml", &manifest);
    let index = RustWorkspaceIndex::load_with_custom_targets(&ws.root).unwrap();
    assert_eq!(index.files().collect::<Vec<_>>(), [(LIB, LIB_SRC)]);
    // Cargo still builds the linked targets, so a resolved rename would have to
    // change them. It refuses instead.
    let error = index
        .plan_rename(LIB, LIB_SRC.find("double(").unwrap(), "twice")
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside the indexed sources"), "{error}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), SHOW_SRC);
    let plan = index
        .plan_rename_syntax_only(LIB, LIB_SRC.find("double(").unwrap(), "twice")
        .unwrap();
    assert_eq!(plan.apply(&ws.root).unwrap(), [LIB]);
    assert_eq!(fs::read_to_string(sentinel).unwrap(), SHOW_SRC);
}
