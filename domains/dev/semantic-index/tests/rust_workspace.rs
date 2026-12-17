//! Real Cargo workspace rename: CST-planned edits across a library, two
//! binaries, unit tests and an integration test, verified by `cargo test`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use semantic_index::{RustWorkspaceIndex, SymbolKind, WorkspaceItemKind};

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
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    idx.files()
        .map(|(file, src)| {
            let tree = parser.parse(src, None).unwrap();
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
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let mut out = Vec::new();
    for (_, src) in idx.files() {
        let tree = parser.parse(src, None).unwrap();
        collect_kinds(
            tree.root_node(),
            src,
            &["identifier", "type_identifier", "field_identifier"],
            &mut out,
        );
    }
    out
}

fn collect_kinds(node: tree_sitter::Node<'_>, src: &str, kinds: &[&str], out: &mut Vec<String>) {
    if kinds.contains(&node.kind()) {
        out.push(src[node.start_byte()..node.end_byte()].to_string());
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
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
    let err = idx.plan_rename(main, widget_at, "summary").unwrap_err();
    assert!(err.contains("already used"), "{err}");
    let err = idx.plan_rename(main, widget_at, "height").unwrap_err();
    assert!(err.contains("already used"), "{err}");
    for keyword in ["fn", "struct", "Self", "async", "gen", "_", "9lives", "a-b"] {
        let err = idx.plan_rename(main, widget_at, keyword).unwrap_err();
        assert!(err.contains("invalid destination"), "{keyword}: {err}");
    }
    let err = idx
        .plan_rename(lib, offset_of(&idx, lib, "pub fn describe", 7), "explain")
        .unwrap_err();
    assert!(err.contains("ambiguous"), "{err}");
    let err = idx
        .plan_rename(lib, offset_of(&idx, lib, "pub fn start", 7), "begin")
        .unwrap_err();
    assert!(err.contains("field"), "{err}");
    let err = idx
        .plan_rename(lib, offset_of(&idx, lib, "pub fn swap", 7), "exchange")
        .unwrap_err();
    assert!(err.contains("std::mem"), "{err}");
    let err = idx
        .plan_rename(lib, offset_of(&idx, lib, "pub width", 4), "w2")
        .unwrap_err();
    assert!(err.contains("not supported"), "{err}");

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
        .plan_rename("src/lib.rs", impl_label, "tag")
        .unwrap_err();
    assert!(err.contains("trait"), "{err}");
    assert!(RustWorkspaceIndex::load(&root.join("src")).is_err());
    fs::remove_dir_all(&root).unwrap();
}
