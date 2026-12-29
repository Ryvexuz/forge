use semantic_index::{Lang, RenameError, SemanticIndex, SymbolKind, safe_rename};

#[test]
fn indexes_multifile_rust_and_ll_definitions_and_references() {
    let files = [
        (
            "src/math.rs",
            "pub fn compute_energy(mass: f64) -> f64 { let x = helper_scale(mass); x }",
            Lang::Rust,
        ),
        (
            "src/helpers.rs",
            "fn helper_scale(v: f64) -> f64 { v * 2.0 }\nfn unused_legacy() -> i32 { 0 }",
            Lang::Rust,
        ),
        (
            "src/kern.ll",
            "fn @main() {\n  call helper_scale\n}\n",
            Lang::Ll,
        ),
    ];
    let idx = SemanticIndex::build(&files);
    assert!(!idx.definitions_named("compute_energy").is_empty());
    assert_eq!(
        idx.definitions_named("helper_scale")[0].kind,
        SymbolKind::Function
    );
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
        ("b.rs", "fn main() { let y = old_helper(41); }", Lang::Rust),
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
    let dead: Vec<&str> = idx
        .dead_functions()
        .into_iter()
        .map(|d| d.name.as_str())
        .collect();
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

#[test]
fn indexes_python_and_json_and_preserves_python_strings_in_rename() {
    let files = [
        (
            "app/worker.py",
            "class Pipeline:\n    def run_job(self, item):\n        label = \"scale_val\"\n        # scale_val\n        return scale_val(item)\n\ndef unused_helper():\n    return 0\n",
            Lang::Python,
        ),
        (
            "app/math_ops.py",
            "def scale_val(v):\n    return v * 2\n\ndef main():\n    return Pipeline().run_job(5)\n",
            Lang::Python,
        ),
        (
            "app/config.json",
            "{\n  \"render\": {\n    \"width\": 1920,\n    \"height\": 1080\n  }\n}\n",
            Lang::Json,
        ),
    ];

    let idx = SemanticIndex::build(&files);
    assert_eq!(idx.definitions_named("Pipeline")[0].kind, SymbolKind::Class);
    assert_eq!(
        idx.definitions_named("scale_val")[0].kind,
        SymbolKind::Function
    );
    assert!(idx.call_edges["run_job"].contains("scale_val"));
    assert!(idx.call_edges["main"].contains("run_job"));

    let width_defs = idx.definitions_named("width");
    assert_eq!(width_defs.len(), 1);
    assert_eq!(width_defs[0].kind, SymbolKind::Key);
    assert_eq!(width_defs[0].scope, "config.render");

    let dead: Vec<&str> = idx
        .dead_functions()
        .into_iter()
        .map(|d| d.name.as_str())
        .collect();
    assert!(dead.contains(&"unused_helper"));
    assert!(!dead.contains(&"scale_val"));

    let renamed = safe_rename(&files[..2], "scale_val", "rescale_val", None).unwrap();
    assert!(renamed[0].1.contains("return rescale_val(item)"));
    assert!(renamed[0].1.contains("\"scale_val\""));
    assert!(renamed[0].1.contains("# scale_val"));
    assert!(renamed[1].1.contains("def rescale_val(v):"));
}

#[test]
fn cst_index_recovers_symbols_and_calls_across_malformed_rust_edits() {
    let malformed = r####"
pub fn broken_edit(x: i32) {
    let raw = r#"fmt "{" ok"#;
    if x > 0 {
        let incomplete = 
}

pub fn healthy_after(v: i32) -> i32 {
    let out = target_calc::<i32>(v);
    out
}

fn target_calc<T>(n: i32) -> i32 {
    n + 1
}

fn unreachable_after_err() -> i32 { 42 }
"####;
    let files = [("src/broken.rs", malformed, Lang::Rust)];
    let cst_idx = SemanticIndex::build(&files);
    let legacy_idx = SemanticIndex::build_legacy_lexical(&files);

    // CST recovers healthy_after, target_calc, and turbofish call edge despite raw string + unmatched `{` + incomplete `let`!
    assert!(!cst_idx.definitions_named("healthy_after").is_empty());
    assert!(!cst_idx.definitions_named("target_calc").is_empty());
    assert!(
        cst_idx
            .call_edges
            .get("healthy_after")
            .is_some_and(|s| s.contains("target_calc")),
        "CST index must recover call edge healthy_after -> target_calc after syntax error"
    );
    let cst_dead: Vec<&str> = cst_idx
        .dead_functions()
        .into_iter()
        .map(|d| d.name.as_str())
        .collect();
    assert!(cst_dead.contains(&"unreachable_after_err"));
    assert!(!cst_dead.contains(&"target_calc"));

    // Legacy lexical/brace-depth parser fails on raw string parity + unmatched brace + turbofish call.
    assert!(
        !legacy_idx
            .call_edges
            .get("healthy_after")
            .is_some_and(|s| s.contains("target_calc")),
        "legacy brace parser expected to fail attributing healthy_after -> target_calc"
    );
}

/// Many files are read at the same time. Nothing shows that.
#[test]
fn many_files_together_are_as_one_after_another() {
    let files: Vec<(String, String, Lang)> = (0..300)
        .map(|n| {
            let (path, text, lang) = match n % 3 {
                0 => (
                    "rs",
                    format!(
                        "pub fn f{n}() {{ shared(); f{}(); }}\nfn shared() {{}}\n",
                        n / 2
                    ),
                    Lang::Rust,
                ),
                1 => ("py", format!("def f{n}():\n    shared()\n"), Lang::Python),
                _ => (
                    "json",
                    format!("{{\"k{n}\": {{\"inner\": {n}}}}}"),
                    Lang::Json,
                ),
            };
            (format!("part{n}/file.{path}"), text, lang)
        })
        .collect();
    let files: Vec<_> = (files.iter())
        .map(|(path, text, lang)| (path.as_str(), text.as_str(), *lang))
        .collect();
    let together = SemanticIndex::build(&files);
    let mut one_by_one = SemanticIndex::default();
    let indexer = semantic_index::CstIndex::<semantic_index::TreeSitterBackend>::default();
    for (path, text, lang) in &files {
        indexer.index_file(&mut one_by_one, path, text, *lang);
    }
    assert!(together.definitions.len() > 300);
    assert_eq!(together.definitions, one_by_one.definitions);
    assert_eq!(together.references, one_by_one.references);
    assert_eq!(together.call_edges, one_by_one.call_edges);
}
