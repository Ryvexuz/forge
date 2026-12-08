use semantic_index::{Lang, RenameError, SemanticIndex, SymbolKind, safe_rename};

#[test]
fn indexes_multifile_rust_and_ll_definitions_and_references() {
    let files = [
        ("src/math.rs", "pub fn compute_energy(mass: f64) -> f64 { let x = helper_scale(mass); x }", Lang::Rust),
        ("src/helpers.rs", "fn helper_scale(v: f64) -> f64 { v * 2.0 }\nfn unused_legacy() -> i32 { 0 }", Lang::Rust),
        ("src/kern.ll", "fn @main() {\n  call helper_scale\n}\n", Lang::Ll),
    ];
    let idx = SemanticIndex::build(&files);
    assert!(!idx.definitions_named("compute_energy").is_empty());
    assert_eq!(idx.definitions_named("helper_scale")[0].kind, SymbolKind::Function);
    assert_eq!(idx.references_named("helper_scale").len(), 3);
    assert!(idx.call_edges["compute_energy"].contains("helper_scale"));
    assert!(idx.call_edges["@main"].contains("helper_scale"));
}

#[test]
fn safe_rename_updates_all_files_preserving_strings_and_comments() {
    let files = [
        (
            "a.rs",
            "pub fn old_helper(v: i32) -> i32 { let msg = \"old_helper\"; // old_helper\n v + 1 }",
            Lang::Rust,
        ),
        (
            "b.rs",
            "fn main() { let y = old_helper(41); }",
            Lang::Rust,
        ),
    ];
    let renamed = safe_rename(&files, "old_helper", "new_helper", None).expect("rename succeeds");
    assert!(renamed[0].1.contains("pub fn new_helper("));
    assert!(renamed[0].1.contains("\"old_helper\""));
    assert!(renamed[0].1.contains("// old_helper"));
    assert!(renamed[1].1.contains("new_helper(41)"));
}

#[test]
fn safe_rename_rejects_collisions_and_keywords() {
    let files = [(
        "a.rs",
        "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { alpha() }",
        Lang::Rust,
    )];
    let col = safe_rename(&files, "alpha", "beta", None);
    assert!(matches!(col, Err(RenameError::NameCollision { .. })));

    let kw = safe_rename(&files, "alpha", "struct", None);
    assert!(matches!(kw, Err(RenameError::InvalidIdentifier(_))));
}

#[test]
fn dead_code_inspection_finds_unreachable_private_functions() {
    let files = [(
        "src/lib.rs",
        "pub fn api_entry() { live_helper(); }\n\
         fn live_helper() { nested_live(); }\n\
         fn nested_live() {}\n\
         fn dead_island_a() { dead_island_b(); }\n\
         fn dead_island_b() {}\n\
         fn orphan_fn() {}",
        Lang::Rust,
    )];
    let idx = SemanticIndex::build(&files);
    let dead: Vec<&str> = idx.dead_functions().into_iter().map(|d| d.name.as_str()).collect();
    assert!(dead.contains(&"dead_island_a"));
    assert!(dead.contains(&"dead_island_b"));
    assert!(dead.contains(&"orphan_fn"));
    assert!(!dead.contains(&"api_entry"));
    assert!(!dead.contains(&"live_helper"));
    assert!(!dead.contains(&"nested_live"));
}

#[test]
fn indexer_handles_self_source_cleanly() {
    let self_src = include_str!("../src/lib.rs");
    let files = [("src/lib.rs", self_src, Lang::Rust)];
    let idx = SemanticIndex::build(&files);
    assert!(!idx.references.is_empty());
}
