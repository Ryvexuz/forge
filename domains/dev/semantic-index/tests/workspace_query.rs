//! Symbol queries over a multi-crate workspace indexed purely through the
//! tree-sitter backend: document outlines, ranked workspace symbol search
//! and bare-name call-graph neighbours.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use semantic_index::{RustWorkspaceIndex, WorkspaceItemKind, WorkspaceSymbol};

const ROOT_MANIFEST: &str = "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n";

const ALPHA_MANIFEST: &str =
    "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n";

const BETA_MANIFEST: &str = "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\nalpha = { path = \"../alpha\" }\n";

// Line numbers (zero-based) are relied on by the tests below.
const ALPHA_LIB: &str = "pub mod shapes;

pub struct Parser {
    pub depth: u32,
    cursor: usize,
}

impl Parser {
    pub fn parse(&self) -> u32 {
        helper(self.depth) + parse_item()
    }
}

pub(crate) fn helper(x: u32) -> u32 {
    x + 1
}

fn parse_item() -> u32 {
    helper(2)
}

pub enum Token {
    Word { text: String },
    End,
}

pub trait Visit {
    fn visit(&self);
}

mod inner {
    pub fn parse_deep() -> u32 {
        super::helper(3)
    }

    pub fn area() -> u32 {
        0
    }
}
";

const ALPHA_SHAPES: &str = "pub fn area() -> u32 {
    1
}
";

const BETA_MAIN: &str = "const PARSE: u8 = 0;

struct Square;

impl Square {
    fn area(&self) -> u32 {
        4
    }
}

fn area() -> u32 {
    alpha::shapes::area() + Square.area()
}

fn reparse() -> u32 {
    area()
}

fn main() {
    let _ = reparse() + u32::from(PARSE);
}
";

const BETA_FLOW_MAIN: &str = "mod util;

#[test]
fn flow() {
    let doubled = util::twice(1);
    assert_eq!(doubled, 2);
}
";

const BETA_FLOW_UTIL: &str = "pub fn twice(x: u32) -> u32 {
    x * 2
}
";

const ALPHA_LIB_PATH: &str = "crates/alpha/src/lib.rs";
const ALPHA_SHAPES_PATH: &str = "crates/alpha/src/shapes.rs";
const BETA_MAIN_PATH: &str = "crates/beta/src/main.rs";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch_root() -> Scratch {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let base = std::env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    Scratch(base.join(format!(
        "semantic-index-query-{}-{nanos}-{n}",
        std::process::id()
    )))
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn load_workspace() -> (Scratch, RustWorkspaceIndex) {
    let scratch = scratch_root();
    let root = &scratch.0;
    write(root, "Cargo.toml", ROOT_MANIFEST);
    write(root, "crates/alpha/Cargo.toml", ALPHA_MANIFEST);
    write(root, ALPHA_LIB_PATH, ALPHA_LIB);
    write(root, ALPHA_SHAPES_PATH, ALPHA_SHAPES);
    write(root, "crates/beta/Cargo.toml", BETA_MANIFEST);
    write(root, BETA_MAIN_PATH, BETA_MAIN);
    write(root, "crates/beta/tests/flow/main.rs", BETA_FLOW_MAIN);
    write(root, "crates/beta/tests/flow/util.rs", BETA_FLOW_UTIL);
    let ws = RustWorkspaceIndex::load(root).expect("workspace loads");
    assert_eq!(ws.backend_name(), "tree-sitter");
    (scratch, ws)
}

/// Zero-based (line, byte column) of byte `offset` in `src`.
fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let before = &src[..offset];
    let line = before.matches('\n').count();
    let col = offset - before.rfind('\n').map_or(0, |i| i + 1);
    (line, col)
}

fn names(symbols: &[WorkspaceSymbol]) -> Vec<&str> {
    symbols.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn document_symbols_are_ordered_with_zero_based_coordinates() {
    let (_scratch, ws) = load_workspace();
    let syms = ws.document_symbols(ALPHA_LIB_PATH).unwrap();

    type Row<'a> = (
        &'a str,
        WorkspaceItemKind,
        usize,
        usize,
        Option<&'a str>,
        &'a str,
        bool,
    );
    let expected: Vec<Row> = vec![
        ("shapes", WorkspaceItemKind::Module, 0, 8, None, "", true),
        ("Parser", WorkspaceItemKind::Struct, 2, 11, None, "", true),
        (
            "depth",
            WorkspaceItemKind::Field,
            3,
            8,
            Some("Parser"),
            "",
            true,
        ),
        (
            "cursor",
            WorkspaceItemKind::Field,
            4,
            4,
            Some("Parser"),
            "",
            false,
        ),
        (
            "parse",
            WorkspaceItemKind::Method,
            8,
            11,
            Some("Parser"),
            "",
            true,
        ),
        (
            "helper",
            WorkspaceItemKind::Function,
            13,
            14,
            None,
            "",
            false,
        ),
        (
            "parse_item",
            WorkspaceItemKind::Function,
            17,
            3,
            None,
            "",
            false,
        ),
        ("Token", WorkspaceItemKind::Enum, 21, 9, None, "", true),
        (
            "Word",
            WorkspaceItemKind::Variant,
            22,
            4,
            Some("Token"),
            "",
            true,
        ),
        (
            "text",
            WorkspaceItemKind::Field,
            22,
            11,
            Some("Word"),
            "",
            true,
        ),
        (
            "End",
            WorkspaceItemKind::Variant,
            23,
            4,
            Some("Token"),
            "",
            true,
        ),
        ("Visit", WorkspaceItemKind::Trait, 26, 10, None, "", true),
        (
            "visit",
            WorkspaceItemKind::Method,
            27,
            7,
            Some("Visit"),
            "",
            true,
        ),
        ("inner", WorkspaceItemKind::Module, 30, 4, None, "", false),
        (
            "parse_deep",
            WorkspaceItemKind::Function,
            31,
            11,
            None,
            "inner",
            true,
        ),
        (
            "area",
            WorkspaceItemKind::Function,
            35,
            11,
            None,
            "inner",
            true,
        ),
    ];
    assert_eq!(syms.len(), expected.len(), "{:?}", names(&syms));
    for (sym, (name, kind, line, column, container, module, is_pub)) in syms.iter().zip(&expected) {
        assert_eq!(sym.name, *name);
        assert_eq!(sym.kind, *kind, "{name}");
        assert_eq!(
            (sym.location.line, sym.location.column),
            (*line, *column),
            "{name}"
        );
        assert_eq!(sym.container.as_deref(), *container, "{name}");
        assert_eq!(sym.module_path, *module, "{name}");
        assert_eq!(sym.is_pub, *is_pub, "{name}");
        assert_eq!(sym.crate_name, "alpha");
        // The location agrees with the byte span and the source text.
        assert_eq!(sym.location.file, ALPHA_LIB_PATH);
        assert_eq!(&ALPHA_LIB[sym.location.start..sym.location.end], *name);
        assert_eq!(
            line_col(ALPHA_LIB, sym.location.start),
            (sym.location.line, sym.location.column)
        );
        assert_eq!(sym.location.name, sym.name);
        assert_eq!(sym.location.item, sym.kind);
        assert_eq!(sym.location.kind, sym.kind.symbol_kind());
        assert_eq!(sym.location.container, sym.container);
    }
    // Strictly increasing (line, column) order.
    for pair in syms.windows(2) {
        assert!(
            (pair[0].location.line, pair[0].location.column)
                < (pair[1].location.line, pair[1].location.column)
        );
    }

    // File-derived module paths for submodule files and multi-file test targets.
    let shapes = ws.document_symbols(ALPHA_SHAPES_PATH).unwrap();
    assert_eq!(names(&shapes), ["area"]);
    assert_eq!(shapes[0].module_path, "shapes");
    assert_eq!((shapes[0].location.line, shapes[0].location.column), (0, 7));

    let flow = ws
        .document_symbols("crates/beta/tests/flow/main.rs")
        .unwrap();
    assert_eq!(names(&flow), ["util", "flow"]);
    assert!(flow.iter().all(|s| s.module_path.is_empty()));
    assert!(flow.iter().all(|s| s.crate_name == "beta"));
    let util = ws
        .document_symbols("crates/beta/tests/flow/util.rs")
        .unwrap();
    assert_eq!(names(&util), ["twice"]);
    assert_eq!(util[0].module_path, "util");
    assert!(util[0].is_pub);

    let beta = ws.document_symbols(BETA_MAIN_PATH).unwrap();
    assert_eq!(
        names(&beta),
        ["PARSE", "Square", "area", "area", "reparse", "main"]
    );
    assert_eq!(beta[2].kind, WorkspaceItemKind::Method);
    assert_eq!(beta[2].container.as_deref(), Some("Square"));
    assert_eq!(beta[3].kind, WorkspaceItemKind::Function);
    assert!(beta.iter().all(|s| !s.is_pub && s.module_path.is_empty()));
}

#[test]
fn document_symbols_normalizes_paths_and_rejects_unknown_files() {
    let (scratch, ws) = load_workspace();
    let canonical = ws.document_symbols(ALPHA_LIB_PATH).unwrap();
    assert!(!canonical.is_empty());

    let dotted = ws.document_symbols("./crates/alpha/./src/lib.rs").unwrap();
    assert_eq!(dotted, canonical);
    let backslashed = ws.document_symbols("crates\\alpha\\src\\lib.rs").unwrap();
    assert_eq!(backslashed, canonical);
    let absolute = scratch.0.join(ALPHA_LIB_PATH);
    let absolute = ws.document_symbols(absolute.to_str().unwrap()).unwrap();
    assert_eq!(absolute, canonical);

    let missing = ws
        .document_symbols("crates/alpha/src/missing.rs")
        .unwrap_err();
    assert!(missing.contains("not indexed"), "{missing}");
    assert!(missing.contains("crates/alpha/src/missing.rs"), "{missing}");

    // Manifests exist on disk but are not Rust sources.
    assert!(ws.document_symbols("crates/alpha/Cargo.toml").is_err());

    let escape = ws
        .document_symbols("../crates/alpha/src/lib.rs")
        .unwrap_err();
    assert!(escape.contains("escapes"), "{escape}");
    assert!(ws.document_symbols("/definitely/not/in/root.rs").is_err());
}

#[test]
fn workspace_symbols_rank_exact_then_prefix_then_substring() {
    let (_scratch, ws) = load_workspace();

    let hits = ws.workspace_symbols("parse", usize::MAX);
    assert_eq!(
        names(&hits),
        // tier 0 (exact, case-insensitive), tier 1 (prefix), tier 2 (substring);
        // ties broken by name (byte order, so uppercase first).
        [
            "PARSE",
            "parse",
            "Parser",
            "parse_deep",
            "parse_item",
            "reparse"
        ]
    );
    assert_eq!(hits[0].crate_name, "beta");
    assert_eq!(hits[0].kind, WorkspaceItemKind::Const);
    assert_eq!(hits[1].crate_name, "alpha");
    assert_eq!(hits[1].kind, WorkspaceItemKind::Method);
    assert_eq!(hits[5].crate_name, "beta");

    // Case-insensitive: every spelling of the query yields the same ranking.
    assert_eq!(ws.workspace_symbols("PARSE", usize::MAX), hits);
    assert_eq!(ws.workspace_symbols("pArSe", usize::MAX), hits);

    // A query that is only a substring has no exact or prefix tiers.
    assert_eq!(names(&ws.workspace_symbols("arse", 10)), {
        let mut all = vec![
            "PARSE",
            "parse",
            "Parser",
            "parse_deep",
            "parse_item",
            "reparse",
        ];
        all.sort();
        all
    });
    assert!(ws.workspace_symbols("zzz_no_match", 10).is_empty());

    // limit == 0 and truncation.
    assert!(ws.workspace_symbols("parse", 0).is_empty());
    assert!(ws.workspace_symbols("", 0).is_empty());
    assert_eq!(ws.workspace_symbols("parse", 2), hits[..2].to_vec());
    assert_eq!(ws.workspace_symbols("parse", 4), hits[..4].to_vec());
}

#[test]
fn workspace_symbols_tie_break_is_deterministic() {
    let (_scratch, ws) = load_workspace();

    let areas = ws.workspace_symbols("Area", 10);
    let keys: Vec<(&str, &str, usize, usize, &str)> = areas
        .iter()
        .map(|s| {
            (
                s.crate_name.as_str(),
                s.location.file.as_str(),
                s.location.line,
                s.location.column,
                s.module_path.as_str(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("alpha", ALPHA_LIB_PATH, 35, 11, "inner"),
            ("alpha", ALPHA_SHAPES_PATH, 0, 7, "shapes"),
            ("beta", BETA_MAIN_PATH, 5, 7, ""),
            ("beta", BETA_MAIN_PATH, 10, 3, ""),
        ]
    );
    assert_eq!(areas[2].kind, WorkspaceItemKind::Method);
    assert_eq!(areas[3].kind, WorkspaceItemKind::Function);
    assert_eq!(ws.workspace_symbols("area", 3), areas[..3].to_vec());

    // Empty query: every definition, ordered by (name, crate, file, line, column).
    let all = ws.workspace_symbols("", usize::MAX);
    let total: usize = ws
        .files()
        .map(|(path, _)| ws.document_symbols(path).unwrap().len())
        .sum();
    assert_eq!(all.len(), total);
    for pair in all.windows(2) {
        let key = |s: &WorkspaceSymbol| {
            (
                s.name.clone(),
                s.crate_name.clone(),
                s.location.file.clone(),
                s.location.line,
                s.location.column,
            )
        };
        assert!(key(&pair[0]) < key(&pair[1]), "{pair:?}");
    }
    assert_eq!(ws.workspace_symbols("", 5), all[..5].to_vec());
    // Repeated queries are identical.
    assert_eq!(ws.workspace_symbols("", usize::MAX), all);
}

#[test]
fn callers_and_callees_use_bare_name_edges() {
    let (_scratch, ws) = load_workspace();

    assert_eq!(
        ws.callers_of("helper"),
        ["parse", "parse_deep", "parse_item"]
    );
    assert_eq!(ws.callees_of("parse"), ["helper", "parse_item"]);
    assert_eq!(ws.callees_of("parse_deep"), ["helper"]);
    assert_eq!(ws.callers_of("parse_item"), ["parse"]);

    // `alpha::shapes::area()` and `Square.area()` both collapse to `area`,
    // and the method and free fn named `area` share one caller node.
    assert_eq!(ws.callees_of("area"), ["area"]);
    assert_eq!(ws.callers_of("area"), ["area", "reparse"]);
    assert_eq!(ws.callees_of("main"), ["from", "reparse"]);
    assert_eq!(ws.callers_of("reparse"), ["main"]);

    // Cross-file: the integration test calls `util::twice`. Calls inside
    // macro token trees (`assert_eq!(..)`) are not call expressions.
    assert_eq!(ws.callers_of("twice"), ["flow"]);
    assert_eq!(ws.callees_of("flow"), ["twice"]);

    // Known functions without calls, and unknown symbols.
    assert!(ws.callees_of("helper").is_empty());
    assert!(ws.callers_of("main").is_empty());
    assert!(ws.callers_of("no_such_fn").is_empty());
    assert!(ws.callees_of("no_such_fn").is_empty());

    // Edges are consistent in both directions.
    for caller in ws.callers_of("helper") {
        assert!(ws.callees_of(&caller).contains(&"helper".to_string()));
    }
}
