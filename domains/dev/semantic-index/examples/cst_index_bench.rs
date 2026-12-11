use semantic_index::{Lang, SemanticIndex, SymbolKind};
use std::time::Instant;

fn main() {
    let desktop_lib = include_str!("../../../../host/desktop-studio/src/lib.rs");
    let files = [("host/desktop-studio/src/lib.rs", desktop_lib, Lang::Rust)];

    let t_before = Instant::now();
    let legacy = SemanticIndex::build_legacy_lexical(&files);
    let before_ms = t_before.elapsed().as_secs_f64() * 1e3;

    let t_after = Instant::now();
    let cst = SemanticIndex::build(&files);
    let after_ms = t_after.elapsed().as_secs_f64() * 1e3;

    let legacy_fns = legacy
        .definitions
        .iter()
        .filter(|d| d.kind == SymbolKind::Function)
        .count();
    let cst_fns = cst
        .definitions
        .iter()
        .filter(|d| d.kind == SymbolKind::Function)
        .count();

    println!(
        "cst_index_bench file=host/desktop-studio/src/lib.rs bytes={}",
        desktop_lib.len()
    );
    println!(
        "BEFORE(legacy_lexical): time={before_ms:.3} ms defs={} fns={legacy_fns} refs={} call_callers={}",
        legacy.definitions.len(),
        legacy.references.len(),
        legacy.call_edges.len()
    );
    println!(
        "AFTER(tree-sitter): time={after_ms:.3} ms defs={} fns={cst_fns} refs={} call_callers={}",
        cst.definitions.len(),
        cst.references.len(),
        cst.call_edges.len()
    );

    // Malformed edit precision/recall check:
    let malformed = [(
        "broken.rs",
        r####"
pub fn broken(x: i32) {
    let raw = r#"fmt "{" ok"#;
    if x > 0 {
        let partial =
}
pub fn healthy_one() { helper_target::<i32>(); }
fn helper_target<T>() {}
pub fn healthy_two() { helper_target::<i32>(); }
"####,
        Lang::Rust,
    )];
    let bad_legacy = SemanticIndex::build_legacy_lexical(&malformed);
    let bad_cst = SemanticIndex::build(&malformed);

    let legacy_hits = ["healthy_one", "healthy_two"]
        .iter()
        .filter(|caller| {
            bad_legacy
                .call_edges
                .get(**caller)
                .is_some_and(|e| e.contains("helper_target"))
        })
        .count();
    let cst_hits = ["healthy_one", "healthy_two"]
        .iter()
        .filter(|caller| {
            bad_cst
                .call_edges
                .get(**caller)
                .is_some_and(|e| e.contains("helper_target"))
        })
        .count();

    println!(
        "malformed_call_edge_recall: BEFORE={legacy_hits}/2 AFTER={cst_hits}/2"
    );
}
