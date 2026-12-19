//! Find references, trait implementations and the crate dependency graph over
//! multi-crate workspaces indexed through the tree-sitter backend.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use semantic_index::{
    CrateGraph, ReferenceKind, RustWorkspaceIndex, WorkspaceItemKind, WorkspaceReference,
};

const ROOT_MANIFEST: &str = "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n\
[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n";

const GEO_MANIFEST: &str = "[package]\nname = \"geo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ngeo.workspace = true\nserde = \"1\"\n";

const TOOLS_MANIFEST: &str = "[package]\nname = \"tools\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ngeo = { path = \"../geo\" }\n\n\
[dev-dependencies]\napp = { path = \"../app\" }\n";

const GEO_LIB: &str = "pub mod shapes;

pub struct Point {
    pub x: i32,
}

impl Point {
    pub fn new(x: i32) -> Self {
        Self { x }
    }

    pub fn shifted(&self, d: i32) -> Point {
        Point::new(self.x + d)
    }
}

pub fn origin() -> Point {
    let p = Point::new(0);
    p.shifted(0)
}

pub trait Draw {
    fn draw(&self) -> String;
}

impl Draw for Point {
    fn draw(&self) -> String {
        String::new()
    }
}

pub mod inner {
    pub fn area() -> u32 {
        0
    }
}

pub use shapes::corner;
";

const GEO_SHAPES: &str = "use crate::Point;

pub fn area() -> u32 {
    1
}

pub fn corner() -> Point {
    crate::origin()
}
";

const APP_MAIN: &str = "use geo::{origin, Point};
use geo::shapes::area;

struct Canvas;

impl geo::Draw for Canvas {
    fn draw(&self) -> String {
        String::from(\"canvas\")
    }
}

fn total() -> u32 {
    area() + geo::inner::area()
}

fn main() {
    let p: Point = origin();
    let q = Point::new(2).shifted(1);
    let c = geo::corner();
    let _ = (p.x, q.x, c.x, total(), geo::shapes::area());
    println!(\"{}\", origin().x);
}
";

const TOOLS_LIB: &str = "pub struct Point;

impl geo::Draw for Point {
    fn draw(&self) -> String {
        String::from(\"tool\")
    }
}

pub mod one {
    pub struct Dup;
}

pub mod two {
    pub struct Dup;
}

pub fn take(_d: Dup) {}
";

const GEO_LIB_PATH: &str = "crates/geo/src/lib.rs";
const GEO_SHAPES_PATH: &str = "crates/geo/src/shapes.rs";
const APP_MAIN_PATH: &str = "crates/app/src/main.rs";
const TOOLS_LIB_PATH: &str = "crates/tools/src/lib.rs";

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
        "semantic-index-navigation-{}-{nanos}-{n}",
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
    write(root, "crates/geo/Cargo.toml", GEO_MANIFEST);
    write(root, GEO_LIB_PATH, GEO_LIB);
    write(root, GEO_SHAPES_PATH, GEO_SHAPES);
    write(root, "crates/app/Cargo.toml", APP_MANIFEST);
    write(root, APP_MAIN_PATH, APP_MAIN);
    write(root, "crates/tools/Cargo.toml", TOOLS_MANIFEST);
    write(root, TOOLS_LIB_PATH, TOOLS_LIB);
    let ws = RustWorkspaceIndex::load(root).expect("workspace loads");
    assert_eq!(ws.backend_name(), "tree-sitter");
    (scratch, ws)
}

/// Byte offset of the `nth` (zero-based) occurrence of `needle` in `src`.
fn nth_offset(src: &str, needle: &str, nth: usize) -> usize {
    src.match_indices(needle)
        .nth(nth)
        .unwrap_or_else(|| panic!("occurrence {nth} of {needle:?}"))
        .0
}

/// `(file, zero-based line, kind)` of each reference, checking that every
/// span covers exactly `name`.
fn rows<'a>(
    ws: &RustWorkspaceIndex,
    refs: &'a [WorkspaceReference],
    name: &str,
) -> Vec<(&'a str, usize, ReferenceKind)> {
    refs.iter()
        .map(|r| {
            let src = ws.source(&r.location.file).unwrap();
            assert_eq!(&src[r.location.start..r.location.end], name, "{r:?}");
            assert_eq!(r.location.name, name);
            let before = &src[..r.location.start];
            assert_eq!(r.location.line, before.matches('\n').count());
            assert_eq!(
                r.location.column,
                r.location.start - before.rfind('\n').map_or(0, |i| i + 1)
            );
            (r.location.file.as_str(), r.location.line, r.kind)
        })
        .collect()
}

#[test]
fn struct_references_cover_imports_types_and_skip_same_named_struct() {
    use ReferenceKind::*;
    let (_scratch, ws) = load_workspace();
    let at = nth_offset(GEO_LIB, "Point", 0) + 2;
    let refs = ws.references_at(GEO_LIB_PATH, at, true).unwrap();
    assert!(refs.iter().all(|r| r.location.item == WorkspaceItemKind::Struct
        && r.location.container.is_none()));
    assert_eq!(
        rows(&ws, &refs, "Point"),
        [
            (APP_MAIN_PATH, 0, Import),
            (APP_MAIN_PATH, 16, TypeUse),
            (APP_MAIN_PATH, 17, TypeUse),
            (GEO_LIB_PATH, 2, Definition),
            (GEO_LIB_PATH, 6, TypeUse),
            (GEO_LIB_PATH, 11, TypeUse),
            (GEO_LIB_PATH, 12, TypeUse),
            (GEO_LIB_PATH, 16, TypeUse),
            (GEO_LIB_PATH, 17, TypeUse),
            (GEO_LIB_PATH, 25, TypeUse),
            (GEO_SHAPES_PATH, 0, Import),
            (GEO_SHAPES_PATH, 6, TypeUse),
        ]
    );

    // The same-named struct in `tools` has only its own definition.
    let tools_at = nth_offset(TOOLS_LIB, "Point", 0);
    let tools_refs = ws.references_at(TOOLS_LIB_PATH, tools_at, true).unwrap();
    assert_eq!(
        rows(&ws, &tools_refs, "Point"),
        [
            (TOOLS_LIB_PATH, 0, Definition),
            (TOOLS_LIB_PATH, 2, TypeUse)
        ]
    );
}

#[test]
fn free_function_references_from_any_use_site_match() {
    use ReferenceKind::*;
    let (scratch, ws) = load_workspace();
    let expected = [
        (APP_MAIN_PATH, 0, Import),
        (APP_MAIN_PATH, 16, Call),
        (APP_MAIN_PATH, 20, Call),
        (GEO_LIB_PATH, 16, Definition),
        (GEO_SHAPES_PATH, 7, Call),
    ];
    let from_def = ws
        .references_at(GEO_LIB_PATH, nth_offset(GEO_LIB, "origin", 0), true)
        .unwrap();
    assert_eq!(rows(&ws, &from_def, "origin"), expected);

    // Querying from a call in another crate (via an absolute path) and from
    // inside a macro gives the same answer.
    let abs = scratch.0.join(APP_MAIN_PATH);
    let call_at = nth_offset(APP_MAIN, "origin()", 0) + "origin".len();
    let from_call = ws
        .references_at(abs.to_str().unwrap(), call_at, true)
        .unwrap();
    assert_eq!(from_call, from_def);
    let in_macro = nth_offset(APP_MAIN, "origin().x", 0) + 1;
    assert_eq!(
        ws.references_at(APP_MAIN_PATH, in_macro, true).unwrap(),
        from_def
    );
}

#[test]
fn include_declaration_toggles_the_definition() {
    let (_scratch, ws) = load_workspace();
    let at = nth_offset(GEO_LIB, "origin", 0);
    let with = ws.references_at(GEO_LIB_PATH, at, true).unwrap();
    let without = ws.references_at(GEO_LIB_PATH, at, false).unwrap();
    assert_eq!(with.len(), without.len() + 1);
    assert!(without.iter().all(|r| r.kind != ReferenceKind::Definition));
    let mut rest = with.clone();
    rest.retain(|r| r.kind != ReferenceKind::Definition);
    assert_eq!(rest, without);
}

#[test]
fn inherent_method_references_include_calls_and_type_paths() {
    use ReferenceKind::*;
    let (_scratch, ws) = load_workspace();
    // From the method call in `app`.
    let at = nth_offset(APP_MAIN, "shifted", 0);
    let refs = ws.references_at(APP_MAIN_PATH, at, true).unwrap();
    assert!(
        refs.iter()
            .all(|r| r.location.item == WorkspaceItemKind::Method
                && r.location.container.as_deref() == Some("Point"))
    );
    assert_eq!(
        rows(&ws, &refs, "shifted"),
        [
            (APP_MAIN_PATH, 17, Call),
            (GEO_LIB_PATH, 11, Definition),
            (GEO_LIB_PATH, 18, Call),
        ]
    );

    // `Point::new` calls; `String::new()` and `Self { .. }` are not uses.
    let new_at = nth_offset(GEO_LIB, "fn new", 0) + 3;
    let refs = ws.references_at(GEO_LIB_PATH, new_at, false).unwrap();
    assert_eq!(
        rows(&ws, &refs, "new"),
        [
            (APP_MAIN_PATH, 17, Call),
            (GEO_LIB_PATH, 12, Call),
            (GEO_LIB_PATH, 17, Call),
        ]
    );
}

#[test]
fn paths_disambiguate_same_named_functions() {
    use ReferenceKind::*;
    let (_scratch, ws) = load_workspace();
    let shapes_area = ws
        .references_at(GEO_SHAPES_PATH, nth_offset(GEO_SHAPES, "area", 0), true)
        .unwrap();
    assert_eq!(
        rows(&ws, &shapes_area, "area"),
        [
            (APP_MAIN_PATH, 1, Import),
            (APP_MAIN_PATH, 12, Call),
            (APP_MAIN_PATH, 19, Call),
            (GEO_SHAPES_PATH, 2, Definition),
        ]
    );
    // The bare call bound by `use geo::shapes::area` and the full path;
    // `geo::inner::area()` on line 12 belongs to the other `area`.
    assert_eq!(
        shapes_area[1].location.start,
        nth_offset(APP_MAIN, "area()", 0)
    );
    assert_eq!(
        shapes_area[2].location.start,
        nth_offset(APP_MAIN, "geo::shapes::area()", 0) + "geo::shapes::".len()
    );

    let inner_at = nth_offset(GEO_LIB, "fn area", 0) + 3;
    let inner_area = ws.references_at(GEO_LIB_PATH, inner_at, true).unwrap();
    assert_eq!(
        rows(&ws, &inner_area, "area"),
        [(APP_MAIN_PATH, 12, Call), (GEO_LIB_PATH, 32, Definition)]
    );
    assert_eq!(
        inner_area[0].location.start,
        nth_offset(APP_MAIN, "geo::inner::area", 0) + "geo::inner::".len()
    );
}

#[test]
fn reexports_are_followed() {
    use ReferenceKind::*;
    let (_scratch, ws) = load_workspace();
    let at = nth_offset(GEO_SHAPES, "corner", 0);
    let refs = ws.references_at(GEO_SHAPES_PATH, at, true).unwrap();
    assert_eq!(
        rows(&ws, &refs, "corner"),
        [
            (APP_MAIN_PATH, 18, Call),
            (GEO_LIB_PATH, 37, Import),
            (GEO_SHAPES_PATH, 6, Definition),
        ]
    );
}

#[test]
fn invalid_queries_are_rejected() {
    let (scratch, ws) = load_workspace();
    // Whitespace / punctuation, not an identifier.
    let brace = nth_offset(GEO_SHAPES, "{\n    1", 0);
    let err = ws.references_at(GEO_SHAPES_PATH, brace, true).unwrap_err();
    assert!(err.contains("no identifier"), "{err}");
    let literal = nth_offset(GEO_SHAPES, "    1\n", 0) + 4;
    assert!(ws.references_at(GEO_SHAPES_PATH, literal, true).is_err());

    // Files outside the workspace or not indexed.
    for file in [
        "../outside.rs".to_string(),
        "crates/geo/src/missing.rs".to_string(),
        scratch
            .0
            .parent()
            .unwrap()
            .join("elsewhere.rs")
            .to_string_lossy()
            .into_owned(),
    ] {
        assert!(ws.references_at(&file, 0, true).is_err(), "{file}");
    }

    // `Dup` in `take` could be either `one::Dup` or `two::Dup`.
    let dup = nth_offset(TOOLS_LIB, "_d: Dup", 0) + "_d: ".len();
    let err = ws.references_at(TOOLS_LIB_PATH, dup, true).unwrap_err();
    assert!(err.contains("ambiguous `Dup`"), "{err}");
    // From one definition, the ambiguous use is an error, not a guess.
    let one = nth_offset(TOOLS_LIB, "Dup", 0);
    let err = ws.references_at(TOOLS_LIB_PATH, one, true).unwrap_err();
    assert!(err.contains("ambiguous use of `Dup`"), "{err}");

    // An offset beyond the file.
    assert!(
        ws.references_at(TOOLS_LIB_PATH, TOOLS_LIB.len() + 10, true)
            .is_err()
    );
}

#[test]
fn trait_implementations_across_crates() {
    let (_scratch, ws) = load_workspace();
    let sites = ws.implementations_of("Draw");
    let summary: Vec<(&str, &str, &str, usize)> = sites
        .iter()
        .map(|s| {
            assert_eq!(s.trait_name, "Draw");
            let src = ws.source(&s.location.file).unwrap();
            assert_eq!(&src[s.location.start..s.location.end], "Draw");
            assert_eq!(s.location.item, WorkspaceItemKind::Trait);
            assert_eq!(s.location.container.as_deref(), Some(s.self_type.as_str()));
            (
                s.crate_name.as_str(),
                s.self_type.as_str(),
                s.location.file.as_str(),
                s.location.line,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("app", "Canvas", APP_MAIN_PATH, 5),
            ("geo", "Point", GEO_LIB_PATH, 25),
            ("tools", "Point", TOOLS_LIB_PATH, 2),
        ]
    );
    assert_eq!(ws.implementations_of("geo::Draw"), sites);
    assert!(ws.implementations_of("Missing").is_empty());
    assert!(ws.implementations_of("Point").is_empty());
}

#[test]
fn crate_graph_edges_and_topological_order() {
    let (_scratch, ws) = load_workspace();
    let graph = ws.crate_graph();
    assert_eq!(graph.nodes, ["app", "geo", "tools"]);
    let edges: Vec<(&str, &str)> = graph
        .edges
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    // Workspace-inherited and direct path dependencies; the dev-dependency
    // `tools -> app` and the registry dependency `serde` are not edges.
    assert_eq!(edges, [("app", "geo"), ("tools", "geo")]);
    assert_eq!(graph.topo_order().unwrap(), ["geo", "app", "tools"]);
}

#[test]
fn crate_graph_reports_a_cycle_and_tracks_refresh() {
    let scratch = scratch_root();
    let root = &scratch.0;
    write(root, "Cargo.toml", "[workspace]\nmembers = [\"c/*\"]\n");
    let manifest = |name: &str, deps: &[&str]| {
        let mut text = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
        if !deps.is_empty() {
            text.push_str("\n[dependencies]\n");
            for dep in deps {
                text.push_str(&format!("{dep} = {{ path = \"../{dep}\" }}\n"));
            }
        }
        text
    };
    for (name, deps) in [
        ("a", &["b"][..]),
        ("b", &["c"][..]),
        ("c", &["a"][..]),
        ("d", &["a"][..]),
    ] {
        write(root, &format!("c/{name}/Cargo.toml"), &manifest(name, deps));
        write(root, &format!("c/{name}/src/lib.rs"), "pub fn f() {}\n");
    }
    let mut ws = RustWorkspaceIndex::load(root).unwrap();
    let graph = ws.crate_graph();
    assert_eq!(graph.nodes, ["a", "b", "c", "d"]);
    assert_eq!(graph.edges.len(), 4);
    assert_eq!(graph.topo_order().unwrap_err(), ["a", "b", "c"]);

    // Breaking the cycle on disk is picked up by an incremental refresh.
    write(root, "c/c/Cargo.toml", &manifest("c", &[]));
    ws.refresh_changed().unwrap();
    let graph = ws.crate_graph();
    assert_eq!(graph.topo_order().unwrap(), ["c", "b", "a", "d"]);
    assert_eq!(
        graph,
        CrateGraph {
            nodes: graph.nodes.clone(),
            edges: [("a", "b"), ("b", "c"), ("d", "a")]
                .iter()
                .map(|(x, y)| (x.to_string(), y.to_string()))
                .collect(),
        }
    );
}

/// Workspace of library crates under `c/`, each `(name, deps, lib.rs)`.
fn load_libs(libs: &[(&str, &[&str], &str)]) -> (Scratch, RustWorkspaceIndex) {
    let scratch = scratch_root();
    let root = &scratch.0;
    write(root, "Cargo.toml", "[workspace]\nmembers = [\"c/*\"]\n");
    for (name, deps, lib) in libs {
        let mut manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        if !deps.is_empty() {
            manifest.push_str("\n[dependencies]\n");
            for dep in *deps {
                manifest.push_str(&format!("{dep} = {{ path = \"../{dep}\" }}\n"));
            }
        }
        write(root, &format!("c/{name}/Cargo.toml"), &manifest);
        write(root, &format!("c/{name}/src/lib.rs"), lib);
    }
    let ws = RustWorkspaceIndex::load(root).expect("workspace loads");
    (scratch, ws)
}

fn lib(name: &str) -> String {
    format!("c/{name}/src/lib.rs")
}

#[test]
fn deep_reexport_chains_resolve_independently_of_visit_order() {
    use ReferenceKind::*;
    const E: &str = "pub use f::target;\n\npub fn call_e() {\n    target();\n}\n";
    // `a` is visited first and reaches `e` at the hop limit; that truncated
    // resolution must not hide `e`'s own call when `e` is visited later.
    let (_scratch, ws) = load_libs(&[
        ("a", &["b"], "pub use b::target;\n"),
        ("b", &["c"], "pub use c::target;\n"),
        ("c", &["d"], "pub use d::target;\n"),
        ("d", &["e"], "pub use e::target;\n"),
        ("e", &["f"], E),
        ("f", &["g"], "pub use g::target;\n"),
        ("g", &[], "pub fn target() {}\n"),
    ]);
    let (b, c, d, e, f, g) = (lib("b"), lib("c"), lib("d"), lib("e"), lib("f"), lib("g"));
    let expected = [
        (b.as_str(), 0, Import),
        (c.as_str(), 0, Import),
        (d.as_str(), 0, Import),
        (e.as_str(), 0, Import),
        (e.as_str(), 3, Call),
        (f.as_str(), 0, Import),
        (g.as_str(), 0, Definition),
    ];
    let from_def = ws.references_at(&g, 7, true).unwrap();
    assert_eq!(rows(&ws, &from_def, "target"), expected);
    let from_call = ws
        .references_at(&e, nth_offset(E, "target", 1), true)
        .unwrap();
    assert_eq!(from_call, from_def);
    let from_import = ws.references_at(&f, 11, true).unwrap();
    assert_eq!(from_import, from_def);
}

#[test]
fn function_local_use_is_scoped_to_its_block() {
    use ReferenceKind::*;
    const HOST: &str = "pub fn run() {}

fn helper() {
    use other::run;
    run();
    {
        run();
    }
}

fn caller() {
    run();
}

pub fn nested() {
    fn inner() {
        run();
    }
    use other::run as _;
    inner();
}
";
    const OTHER: &str = "pub fn run() {}\n";
    let (_scratch, ws) = load_libs(&[("host", &["other"], HOST), ("other", &[], OTHER)]);
    let (host, other) = (lib("host"), lib("other"));

    // The module's own `run`: `caller` and `inner` see it, `helper` does not.
    let refs = ws.references_at(&host, 7, true).unwrap();
    assert_eq!(
        rows(&ws, &refs, "run"),
        [
            (host.as_str(), 0, Definition),
            (host.as_str(), 11, Call),
            (host.as_str(), 16, Call),
        ]
    );
    // Same set when queried from the call in `caller`.
    let at = nth_offset(HOST, "run", 5);
    assert_eq!(ws.references_at(&host, at, true).unwrap(), refs);

    // `other::run`: only the block-local import and the calls it covers,
    // including the nested block, plus the anonymous `as _` import.
    let refs = ws.references_at(&other, 7, true).unwrap();
    assert_eq!(
        rows(&ws, &refs, "run"),
        [
            (host.as_str(), 3, Import),
            (host.as_str(), 4, Call),
            (host.as_str(), 6, Call),
            (host.as_str(), 18, Import),
            (other.as_str(), 0, Definition),
        ]
    );
    let at = nth_offset(HOST, "run", 2);
    assert_eq!(ws.references_at(&host, at, true).unwrap(), refs);
}

#[test]
fn only_visible_use_declarations_are_reexports() {
    use ReferenceKind::*;
    const SRC: &str = "pub fn run() {}\n";
    const MID: &str = "use src::run;

pub(crate) use src::run as _;

pub mod open {
    pub use src::run;
}

pub mod hidden {
    pub(crate) use src::run;
}

pub mod local {
    pub fn f() {
        pub use src::run;
    }
}

pub mod child {
    pub fn g() {
        super::run();
        crate::hidden::run();
    }
}
";
    const APP: &str = "pub fn go() {
    mid::run();
    mid::open::run();
    mid::hidden::run();
    mid::local::run();
}
";
    let (_scratch, ws) = load_libs(&[
        ("app", &["mid"], APP),
        ("mid", &["src"], MID),
        ("src", &[], SRC),
    ]);
    let (app, mid, src) = (lib("app"), lib("mid"), lib("src"));
    let refs = ws.references_at(&src, 7, true).unwrap();
    // From another crate only `pub use` (`mid::open::run`) re-exports; the
    // private root `use`, `pub(crate) use` and the block-local `pub use` do
    // not. Inside `mid`, the private root import is visible to `child`
    // through `super::` and the `pub(crate)` one through `crate::hidden`.
    assert_eq!(
        rows(&ws, &refs, "run"),
        [
            (app.as_str(), 2, Call),
            (mid.as_str(), 0, Import),
            (mid.as_str(), 2, Import),
            (mid.as_str(), 5, Import),
            (mid.as_str(), 9, Import),
            (mid.as_str(), 14, Import),
            (mid.as_str(), 20, Call),
            (mid.as_str(), 21, Call),
            (src.as_str(), 0, Definition),
        ]
    );
}
