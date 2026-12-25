//! Real Cargo workspace rename: rust-analyzer resolved edits across a library,
//! two binaries, unit tests and an integration test, verified by `cargo test`.
//! Needs a working `rust-analyzer`; without one the rename tests fail.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use semantic_index::{
    Lang, RefreshStats, RustWorkspaceIndex, SymbolKind, SyntaxBackend, SyntaxNode, SyntaxTree,
    TreeSitterBackend, WorkspaceItemKind,
};

const ROOT_MANIFEST: &str = "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n";

const CORE_MANIFEST: &str =
    "[package]\nname = \"core_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n";

const APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ncore_lib = { path = \"../core_lib\" }\n";

const CORE_LIB: &str = r##"//! Core library. The `Widget` type and `build_widget` live here.

/// A rectangular Widget. Call `Widget::area` to get its area.
#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    pub width: u32,
    pub height: u32,
}

impl Widget {
    /// Creates a Widget; see build_widget for the default.
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    // Widget area is computed by build_widget
    pub fn area(&self) -> u32 {
        /* area of a Widget */
        self.width * self.height
    }

    pub fn describe(&self) -> String {
        format!("Widget area {} via {}", self.area(), "build_widget")
    }

    pub fn doubled(&self) -> u32 {
        Self::area(self) * 2
    }
}

/// A second type: `describe` is defined in two impls (ambiguous by name).
pub struct Gizmo;

impl Gizmo {
    pub fn describe(&self) -> String {
        "Gizmo".to_string()
    }

    /// `start` collides with the std `Range::start` field access below.
    pub fn start(&self) -> u32 {
        let r = 0..3u32;
        r.start
    }
}

/// Swaps two values (shares its name with `std::mem::swap`).
pub fn swap(a: &mut u32, b: &mut u32) {
    std::mem::swap(a, b)
}

/// Builds a square Widget (doc mentions area and build_widget).
pub fn build_widget(side: u32) -> Widget {
    let label = "Widget area";
    let _ = label;
    Widget::new(side, side)
}

pub fn summary(items: &[Widget]) -> u32 {
    let widgets: Vec<Widget> = vec![Widget::new(1, 1), build_widget(2)];
    println!("{} {}", "build_widget", widgets[1].area());
    items.iter().map(|w| w.area()).sum::<u32>() + widgets.iter().map(Widget::area).sum::<u32>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_area_works() {
        // build_widget(3) has area 9
        let w = build_widget(3);
        assert_eq!(w.area(), 9, "Widget area mismatch for build_widget");
        assert_eq!(Widget::area(&w), 9);
        assert_eq!(w.doubled(), 18);
        assert_eq!(summary(&[w.clone()]), 9 + 1 + 4);
        assert!(w.describe().starts_with("Widget area 9"));
        let raw = r#"Widget::area build_widget"#;
        assert!(raw.contains("Widget"));
        assert_eq!('W', 'W');
        let (mut a, mut b) = (1, 2);
        swap(&mut a, &mut b);
        assert_eq!((a, b, Gizmo.start()), (2, 1, 0));
        assert_eq!(Gizmo.describe(), "Gizmo");
    }
}
"##;

const APP_MAIN: &str = r#"use core_lib::{build_widget, Widget};

// main prints the Widget area from build_widget
fn main() {
    let w: Widget = build_widget(4);
    let other = core_lib::Widget::new(2, 3);
    println!("Widget area = {}", w.area() + other.area());
    let text = "build_widget makes a Widget with an area";
    println!("{text}");
}
"#;

const APP_EXTRA: &str = r#"use core_lib::Widget;

/* extra: Widget::area via core_lib::build_widget */
fn main() {
    let w = core_lib::build_widget(5);
    let v = vec![Widget::new(1, 2), w];
    let total: u32 = v.iter().map(|x| x.area()).sum();
    assert_eq!(total, 27, "{}", "area of each Widget");
}
"#;

const APP_IT: &str = r#"use core_lib::{build_widget, Widget};

#[test]
fn integration_area() {
    // integration: build_widget(6).area() == 36
    let w: Widget = build_widget(6);
    assert_eq!(w.area(), 36, "Widget area via build_widget");
}
"#;

fn scratch_root() -> PathBuf {
    let base = std::env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    base.join(format!("semantic-index-ws-{}-{nanos}", std::process::id()))
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn create_workspace(root: &Path) {
    write(root, "Cargo.toml", ROOT_MANIFEST);
    write(root, "crates/core_lib/Cargo.toml", CORE_MANIFEST);
    write(root, "crates/core_lib/src/lib.rs", CORE_LIB);
    write(root, "crates/app/Cargo.toml", APP_MANIFEST);
    write(root, "crates/app/src/main.rs", APP_MAIN);
    write(root, "crates/app/src/bin/extra.rs", APP_EXTRA);
    write(root, "crates/app/tests/it.rs", APP_IT);
    // Never indexed: build output and hidden directories.
    write(root, "crates/app/target/stale.rs", "struct Widget;");
    write(root, "crates/app/.hidden/x.rs", "struct Widget;");
}

/// Every comment and string/char literal token, in order, per file.
fn trivia(idx: &RustWorkspaceIndex) -> BTreeMap<String, Vec<String>> {
    let backend = TreeSitterBackend::new();
    idx.files()
        .map(|(file, src)| {
            let tree = backend.parse(Lang::Rust, src).unwrap();
            let mut out = Vec::new();
            collect_kinds(
                tree.root_node(),
                src,
                &[
                    "line_comment",
                    "block_comment",
                    "string_literal",
                    "raw_string_literal",
                    "char_literal",
                ],
                &mut out,
            );
            (file.to_string(), out)
        })
        .collect()
}

/// Identifier-like token texts per file.
fn identifiers(idx: &RustWorkspaceIndex) -> Vec<String> {
    let backend = TreeSitterBackend::new();
    let mut out = Vec::new();
    for (_, src) in idx.files() {
        let tree = backend.parse(Lang::Rust, src).unwrap();
        collect_kinds(
            tree.root_node(),
            src,
            &["identifier", "type_identifier", "field_identifier"],
            &mut out,
        );
    }
    out
}

fn collect_kinds(node: SyntaxNode<'_>, src: &str, kinds: &[&str], out: &mut Vec<String>) {
    if kinds.contains(&node.kind()) {
        out.push(node.text(src).to_string());
        return;
    }
    for child in node.children() {
        collect_kinds(child, src, kinds, out);
    }
}

fn offset_of(idx: &RustWorkspaceIndex, file: &str, needle: &str, within: usize) -> usize {
    idx.source(file)
        .unwrap()
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {file}"))
        + within
}

fn rename(root: &Path, file: &str, needle: &str, within: usize, new_name: &str) -> Vec<String> {
    let idx = RustWorkspaceIndex::load(root).unwrap();
    let plan = idx
        .plan_rename(file, offset_of(&idx, file, needle, within), new_name)
        .unwrap_or_else(|e| panic!("rename to {new_name}: {e}"));
    let preview = plan.preview(&idx).unwrap();
    let changed = plan.apply(root).unwrap();
    assert_eq!(changed, preview.keys().cloned().collect::<Vec<_>>());
    for (file, text) in &preview {
        assert_eq!(
            &fs::read_to_string(root.join(file)).unwrap(),
            text,
            "{file}"
        );
    }
    changed
}

#[test]
fn cargo_workspace_rename_preserves_comments_and_strings_and_builds() {
    let root = scratch_root();
    create_workspace(&root);
    let lib = "crates/core_lib/src/lib.rs";
    let main = "crates/app/src/main.rs";

    let idx = RustWorkspaceIndex::load(&root).unwrap();
    let files: Vec<&str> = idx.files().map(|(f, _)| f).collect();
    assert_eq!(
        files,
        [
            "crates/app/src/bin/extra.rs",
            "crates/app/src/main.rs",
            "crates/app/tests/it.rs",
            lib
        ]
    );
    let crates = idx.crates();
    assert_eq!(crates.len(), 2);
    assert_eq!(crates[0].name, "app");
    assert_eq!(crates[0].dir, "crates/app");
    assert!(!crates[0].has_lib);
    assert_eq!(crates[0].bins, ["app", "extra"]);
    assert_eq!(crates[0].tests, ["it"]);
    assert_eq!(crates[1].name, "core_lib");
    assert!(crates[1].has_lib);
    assert!(crates[1].bins.is_empty() && crates[1].tests.is_empty());
    assert!(
        !idx.semantic_index()
            .definitions_named("build_widget")
            .is_empty()
    );

    // Go to definition across crates.
    let def = idx
        .definition_at(main, offset_of(&idx, main, "w: Widget", 4))
        .unwrap();
    assert_eq!(
        (def.file.as_str(), def.line, def.column, def.name.as_str()),
        (lib, 4, 11, "Widget")
    );
    assert_eq!(
        (def.kind, def.item),
        (SymbolKind::Struct, WorkspaceItemKind::Struct)
    );
    assert_eq!(&CORE_LIB[def.start..def.end], "Widget");
    let method = idx
        .definition_at(main, offset_of(&idx, main, "w.area()", 2))
        .unwrap();
    assert_eq!(
        (method.file.as_str(), method.line, method.column),
        (lib, 16, 11)
    );
    assert_eq!(method.item, WorkspaceItemKind::Method);
    assert_eq!(method.container.as_deref(), Some("Widget"));
    let it = "crates/app/tests/it.rs";
    let func = idx
        .definition_at(it, offset_of(&idx, it, "= build_widget(6)", 2))
        .unwrap();
    let build_line = CORE_LIB
        .lines()
        .position(|l| l.starts_with("pub fn build_widget"))
        .unwrap();
    assert_eq!(
        (func.file.as_str(), func.line, func.column, func.item),
        (lib, build_line, 7, WorkspaceItemKind::Function)
    );
    // Cursor directly after an identifier still resolves; comments never do.
    let after = idx
        .definition_at(main, offset_of(&idx, main, "w: Widget", 9))
        .unwrap();
    assert_eq!(after.start, def.start);
    assert!(
        idx.definition_at(main, offset_of(&idx, main, "// main prints the Widget", 20))
            .is_err()
    );
    assert!(
        idx.definition_at(main, offset_of(&idx, main, "\"build_widget makes", 3))
            .is_err()
    );
    // `describe` exists in two impls.
    assert!(
        idx.definition_at(lib, offset_of(&idx, lib, "Gizmo.describe()", 6))
            .unwrap_err()
            .contains("ambiguous")
    );

    // Rejections.
    let widget_at = offset_of(&idx, main, "w: Widget", 4);
    let rejected = |file: &str, at: usize, new_name: &str| {
        idx.plan_rename(file, at, new_name).unwrap_err().to_string()
    };
    let err = rejected(main, widget_at, "summary");
    assert!(err.contains("already used"), "{err}");
    let err = rejected(main, widget_at, "height");
    assert!(err.contains("already used"), "{err}");
    for keyword in ["fn", "struct", "Self", "async", "gen", "_", "9lives", "a-b"] {
        let err = rejected(main, widget_at, keyword);
        assert!(err.contains("invalid destination"), "{keyword}: {err}");
    }
    let err = rejected(lib, offset_of(&idx, lib, "pub width", 4), "w2");
    assert!(err.contains("not supported"), "{err}");

    // Names alone cannot tell these apart, so the syntax-only plan refuses.
    // rust-analyzer can, and changes only the chosen item.
    for (needle, new_name, reason, edits, kept) in [
        (
            "pub fn describe",
            "explain",
            "ambiguous",
            2,
            "Gizmo.describe(), \"Gizmo\"",
        ),
        ("pub fn start", "begin", "field", 2, "r.start"),
        (
            "pub fn swap",
            "exchange",
            "std::mem",
            2,
            "std::mem::swap(a, b)",
        ),
    ] {
        let at = offset_of(&idx, lib, needle, 7);
        let err = idx.plan_rename_syntax_only(lib, at, new_name).unwrap_err();
        assert!(err.contains(reason), "{err}");
        let plan = idx.plan_rename(lib, at, new_name).unwrap();
        assert_eq!(plan.edits.keys().collect::<Vec<_>>(), [lib], "{needle}");
        assert_eq!(plan.edits[lib].len(), edits, "{needle}");
        let preview = plan.preview(&idx).unwrap();
        assert!(preview[lib].contains(kept), "{kept}\n{}", preview[lib]);
    }

    // Stale apply: the file changes on disk after planning.
    let plan = idx.plan_rename(main, widget_at, "Gadget").unwrap();
    assert_eq!(plan.kind, SymbolKind::Struct);
    assert_eq!(plan.edits.len(), 4);
    let touched = format!("{CORE_LIB}// edited elsewhere\n");
    fs::write(root.join(lib), &touched).unwrap();
    let err = plan.apply(&root).unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    assert_eq!(fs::read_to_string(root.join(lib)).unwrap(), touched);
    assert_eq!(
        fs::read_to_string(root.join(main)).unwrap(),
        APP_MAIN,
        "nothing written"
    );
    fs::write(root.join(lib), CORE_LIB).unwrap();

    let before = trivia(&idx);
    RustWorkspaceIndex::cargo_check(&root, &root.join("target"), None)
        .expect("fixture builds before renaming");

    // Struct, method and free function renames, reloading after each apply.
    let changed = rename(&root, main, "w: Widget", 4, "Gadget");
    assert_eq!(changed.len(), 4);
    let changed = rename(&root, lib, "pub fn area", 7, "surface");
    assert_eq!(changed.len(), 4, "{changed:?}");
    let changed = rename(
        &root,
        "crates/app/tests/it.rs",
        "= build_widget(6)",
        2,
        "make_gadget",
    );
    assert_eq!(changed.len(), 4, "{changed:?}");

    let idx = RustWorkspaceIndex::load(&root).unwrap();
    assert_eq!(
        trivia(&idx),
        before,
        "comments and literals are byte-identical"
    );
    let lib_text = idx.source(lib).unwrap();
    for original in [
        "// Widget area is computed by build_widget",
        "/* area of a Widget */",
        "/// A rectangular Widget. Call `Widget::area` to get its area.",
        "//! Core library. The `Widget` type and `build_widget` live here.",
        "\"Widget area\"",
        "\"Widget area {} via {}\"",
        "r#\"Widget::area build_widget\"#",
        "\"Widget area mismatch for build_widget\"",
    ] {
        assert!(lib_text.contains(original), "{original}");
    }
    for renamed in [
        "pub struct Gadget {",
        "impl Gadget {",
        "pub fn surface(&self) -> u32",
        "Self::surface(self) * 2",
        "pub fn make_gadget(side: u32) -> Gadget",
        "vec![Gadget::new(1, 1), make_gadget(2)]",
        "widgets[1].surface()",
        "widgets.iter().map(Gadget::surface)",
        "self.surface(), \"build_widget\")",
        "assert_eq!(Gadget::surface(&w), 9);",
        "let r = 0..3u32;\n        r.start",
    ] {
        assert!(lib_text.contains(renamed), "{renamed}\n{lib_text}");
    }
    let main_text = idx.source(main).unwrap();
    assert!(main_text.contains("use core_lib::{make_gadget, Gadget};"));
    assert!(main_text.contains("core_lib::Gadget::new(2, 3)"));
    assert!(main_text.contains("w.surface() + other.surface()"));
    assert!(main_text.contains("// main prints the Widget area from build_widget"));
    assert!(main_text.contains("\"build_widget makes a Widget with an area\""));
    let extra = idx.source("crates/app/src/bin/extra.rs").unwrap();
    assert!(extra.contains("/* extra: Widget::area via core_lib::build_widget */"));
    assert!(extra.contains("core_lib::make_gadget(5)"));
    assert!(extra.contains("vec![Gadget::new(1, 2), w]"));
    let ids = identifiers(&idx);
    for gone in ["Widget", "area", "build_widget"] {
        assert!(!ids.iter().any(|i| i == gone), "identifier {gone} remains");
    }
    // Untouched: build output and hidden dirs were never indexed.
    assert_eq!(
        fs::read_to_string(root.join("crates/app/target/stale.rs")).unwrap(),
        "struct Widget;"
    );

    // The compiler agrees: the whole workspace (lib, bins, unit and integration tests) passes.
    let out = RustWorkspaceIndex::cargo(
        &root,
        &["test", "--offline", "-j2", "-q"],
        &root.join("target"),
        None,
    )
    .expect("cargo runs");
    assert!(
        out.status.success(),
        "cargo test failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test result: ok"), "{stdout}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn load_reports_root_package_and_rejects_missing_manifest() {
    let root = scratch_root().with_extension("single");
    write(
        &root,
        "Cargo.toml",
        "[package]\nname = \"solo-tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"custom\"\npath = \"tools/custom.rs\"\n",
    );
    write(
        &root,
        "src/lib.rs",
        "pub fn helper() -> u8 { 1 }\npub trait Named { fn label(&self) -> u8; }\n\
         impl Named for &u8 { fn label(&self) -> u8 { 1 } }\n",
    );
    write(&root, "src/main.rs", "fn main() { solo_tool::helper(); }\n");
    write(
        &root,
        "src/bin/second/main.rs",
        "fn main() { solo_tool::helper(); }\n",
    );
    write(
        &root,
        "tools/custom.rs",
        "fn main() { solo_tool::helper(); }\n",
    );
    let idx = RustWorkspaceIndex::load(&root).unwrap();
    let krate = &idx.crates()[0];
    assert_eq!(
        (krate.name.as_str(), krate.dir.as_str(), krate.has_lib),
        ("solo-tool", "", true)
    );
    assert_eq!(krate.bins, ["custom", "second", "solo-tool"]);
    assert!(idx.source("tools/custom.rs").is_some());
    let plan = idx.plan_rename("tools/custom.rs", 25, "assist").unwrap();
    assert_eq!(plan.edits.len(), 4);
    assert_eq!(plan.definition.file, "src/lib.rs");
    let lib_src = idx.source("src/lib.rs").unwrap();
    let impl_label = lib_src.rfind("fn label").unwrap() + 3;
    let def = idx.definition_at("src/lib.rs", impl_label).unwrap();
    assert_eq!(def.item, WorkspaceItemKind::Method);
    assert_eq!(def.container.as_deref(), Some("<>"));
    let err = idx
        .plan_rename_syntax_only("src/lib.rs", impl_label, "tag")
        .unwrap_err();
    assert!(err.contains("trait"), "{err}");
    // Resolved, a trait method renames with its declaration.
    let plan = idx.plan_rename("src/lib.rs", impl_label, "tag").unwrap();
    assert_eq!(
        plan.preview(&idx).unwrap()["src/lib.rs"],
        lib_src.replace("fn label", "fn tag")
    );
    assert!(RustWorkspaceIndex::load(&root.join("src")).is_err());
    fs::remove_dir_all(&root).unwrap();
}

struct CountingBackend {
    inner: TreeSitterBackend,
    parse_calls: AtomicUsize,
}

impl CountingBackend {
    fn new() -> Self {
        Self {
            inner: TreeSitterBackend::new(),
            parse_calls: AtomicUsize::new(0),
        }
    }

    fn take_calls(&self) -> usize {
        self.parse_calls.swap(0, Ordering::SeqCst)
    }
}

impl SyntaxBackend for CountingBackend {
    fn name(&self) -> &'static str {
        "counting-tree-sitter"
    }

    fn supports_lang(&self, lang: Lang) -> bool {
        self.inner.supports_lang(lang)
    }

    fn parse(&self, lang: Lang, src: &str) -> Result<SyntaxTree, String> {
        self.parse_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.parse(lang, src)
    }
}

#[test]
fn refresh_changed_reparses_only_modified_file_and_updates_navigation_and_rename() {
    let root = scratch_root().with_extension("incremental");
    create_workspace(&root);
    let lib = "crates/core_lib/src/lib.rs";
    let main = "crates/app/src/main.rs";

    let counter = Arc::new(CountingBackend::new());
    let mut idx = RustWorkspaceIndex::load_with_backend(
        &root,
        Arc::clone(&counter) as Arc<dyn SyntaxBackend>,
    )
    .unwrap();
    assert_eq!(idx.backend_name(), "counting-tree-sitter");
    assert_eq!(
        counter.take_calls(),
        4,
        "initial load parses all 4 files once"
    );

    // No-op refresh parses zero files and keeps all 4 cached.
    let noop = idx.refresh_changed().unwrap();
    assert_eq!(
        noop,
        RefreshStats {
            reparsed_files: 0,
            cached_files: 4,
            added_files: 0,
            removed_files: 0,
        }
    );
    assert_eq!(counter.take_calls(), 0, "no-op refresh must not call parse");

    // Edit ONLY `crates/core_lib/src/lib.rs`, adding a new cross-crate helper function.
    let edited_lib = format!(
        "{CORE_LIB}\npub fn default_square(side: u32) -> Widget {{\n    build_widget(side)\n}}\n"
    );
    write(&root, lib, &edited_lib);

    let stats = idx.refresh_changed().unwrap();
    assert_eq!(stats.reparsed_files, 1);
    assert!(
        stats.cached_files >= 3,
        "expected >= 3 cached files, got {}",
        stats.cached_files
    );
    assert_eq!(stats.cached_files, 3);
    assert_eq!(stats.added_files, 0);
    assert_eq!(stats.removed_files, 0);
    assert_eq!(
        counter.take_calls(),
        1,
        "incremental refresh must re-parse only the 1 changed file"
    );

    // Go-to-definition resolves both the newly added function and existing cross-crate items.
    let new_fn_def = idx
        .definition_at(lib, offset_of(&idx, lib, "pub fn default_square", 7))
        .unwrap();
    assert_eq!(new_fn_def.name, "default_square");
    assert_eq!(new_fn_def.item, WorkspaceItemKind::Function);
    assert!(
        !idx.semantic_index()
            .definitions_named("default_square")
            .is_empty()
    );
    let widget_from_main = idx
        .definition_at(main, offset_of(&idx, main, "w: Widget", 4))
        .unwrap();
    assert_eq!(
        (
            widget_from_main.file.as_str(),
            widget_from_main.name.as_str()
        ),
        (lib, "Widget")
    );

    // Edit `crates/app/src/main.rs` to call `default_square`, refresh incrementally again,
    // then run a cross-crate safe rename on `default_square` -> `unit_square`.
    let edited_main = APP_MAIN.replace(
        "let w: Widget = build_widget(4);",
        "let w: Widget = core_lib::default_square(4);",
    );
    write(&root, main, &edited_main);
    let stats2 = idx.refresh_changed().unwrap();
    assert_eq!(stats2.reparsed_files, 1);
    assert_eq!(stats2.cached_files, 3);
    assert_eq!(counter.take_calls(), 1);

    let cross_def = idx
        .definition_at(
            main,
            offset_of(&idx, main, "core_lib::default_square(4)", 12),
        )
        .unwrap();
    assert_eq!(
        (cross_def.file.as_str(), cross_def.name.as_str()),
        (lib, "default_square")
    );

    let plan = idx
        .plan_rename(
            main,
            offset_of(&idx, main, "core_lib::default_square(4)", 12),
            "unit_square",
        )
        .unwrap();
    let changed = plan.apply(&root).unwrap();
    assert_eq!(changed, vec![main.to_string(), lib.to_string()]);
    assert!(
        fs::read_to_string(root.join(lib))
            .unwrap()
            .contains("pub fn unit_square(")
    );
    assert!(
        fs::read_to_string(root.join(main))
            .unwrap()
            .contains("core_lib::unit_square(4)")
    );

    // Refresh after rename sees only the 2 modified files reparsed and 2 cached.
    let _ = counter.take_calls();
    let stats3 = idx.refresh_changed().unwrap();
    assert_eq!(stats3.reparsed_files, 2);
    assert_eq!(stats3.cached_files, 2);
    assert_eq!(counter.take_calls(), 2);

    // Adding and removing a file updates `added_files` / `removed_files` cleanly.
    let extra_mod = "crates/core_lib/src/extra_helper.rs";
    write(&root, extra_mod, "pub fn extra_val() -> u32 { 42 }\n");
    let stats_add = idx.refresh_changed().unwrap();
    assert_eq!(stats_add.added_files, 1);
    assert_eq!(stats_add.reparsed_files, 1);
    assert_eq!(stats_add.cached_files, 4);
    assert!(idx.source(extra_mod).is_some());

    fs::remove_file(root.join(extra_mod)).unwrap();
    let stats_rm = idx.refresh_changed().unwrap();
    assert_eq!(stats_rm.removed_files, 1);
    assert_eq!(stats_rm.reparsed_files, 0);
    assert_eq!(stats_rm.cached_files, 4);
    assert!(idx.source(extra_mod).is_none());

    RustWorkspaceIndex::cargo_check(&root, &root.join("target"), None)
        .expect("workspace builds cleanly after incremental refresh and rename");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn workspace_dead_code_reports_only_seeded_dead_private_fn() {
    let root = scratch_root().with_extension("deadcode");
    write(&root, "Cargo.toml", ROOT_MANIFEST);
    write(&root, "crates/core_lib/Cargo.toml", CORE_MANIFEST);
    write(&root, "crates/app/Cargo.toml", APP_MANIFEST);
    write(
        &root,
        "crates/core_lib/src/lib.rs",
        r#"pub fn cross_crate_api(v: u32) -> u32 {
    live_private_helper(v)
}

fn live_private_helper(v: u32) -> u32 {
    v + 1
}

fn test_only_helper() -> u32 {
    7
}

fn seeded_dead_private(v: u32) -> u32 {
    v * 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exercises_helpers() {
        assert_eq!(cross_crate_api(test_only_helper()), 8);
    }
}
"#,
    );
    write(
        &root,
        "crates/app/src/main.rs",
        r#"fn main() {
    let v = app_live_helper(core_lib::cross_crate_api(41));
    println!("{v}");
}

fn app_live_helper(v: u32) -> u32 {
    v * 2
}
"#,
    );

    let idx = RustWorkspaceIndex::load(&root).unwrap();
    let target_dir = root.join("target");
    let dead = idx.workspace_dead_code(&target_dir).unwrap();

    assert_eq!(
        dead.len(),
        1,
        "expected ONLY seeded_dead_private to be reported, got: {dead:#?}"
    );
    assert_eq!(dead[0].name, "seeded_dead_private");
    assert_eq!(dead[0].file, "crates/core_lib/src/lib.rs");
    assert_eq!(dead[0].crate_name, "core_lib");
    assert_eq!(dead[0].item, Some(WorkspaceItemKind::Function));
    assert!(dead[0].message.contains("seeded_dead_private"));

    // Verify warm target_dir produces identical results on a second inspection.
    let dead_second = idx.workspace_dead_code(&target_dir).unwrap();
    assert_eq!(dead_second, dead);

    // Verify `--force-warn=dead_code` still catches a dead function marked `#[allow(dead_code)]`.
    let with_allow = idx.source("crates/core_lib/src/lib.rs").unwrap().replace(
        "fn seeded_dead_private",
        "#[allow(dead_code)]\nfn seeded_dead_private",
    );
    write(&root, "crates/core_lib/src/lib.rs", &with_allow);
    let mut idx = idx;
    idx.refresh_changed().unwrap();
    let dead_allowed = idx.workspace_dead_code(&target_dir).unwrap();
    assert_eq!(dead_allowed.len(), 1, "{dead_allowed:#?}");
    assert_eq!(dead_allowed[0].name, "seeded_dead_private");

    // Fail-closed: broken workspace must return Err, never empty Ok.
    write(
        &root,
        "crates/app/src/main.rs",
        "fn main() { let _: u32 = \"broken\"; }\n",
    );
    assert!(idx.workspace_dead_code(&target_dir).is_err());

    fs::remove_dir_all(&root).unwrap();
}
