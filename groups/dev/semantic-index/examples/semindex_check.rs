use semantic_index::{Lang, SemanticIndex, safe_rename};

fn main() {
    let files = [
        ("src/main.rs", "fn main() { let v = calc_step(10); }\nfn unused_dbg() {}", Lang::Rust),
        ("src/math.rs", "fn calc_step(x: i32) -> i32 { x * 2 }", Lang::Rust),
    ];
    let idx = SemanticIndex::build(&files);
    let dead: Vec<_> = idx.dead_functions().into_iter().map(|d| d.name.as_str()).collect();
    let renamed = safe_rename(&files, "calc_step", "compute_step", None).expect("safe rename");
    let refs = SemanticIndex::build(&[
        ("src/main.rs", renamed[0].1.as_str(), Lang::Rust),
        ("src/math.rs", renamed[1].1.as_str(), Lang::Rust),
    ])
    .references_named("compute_step")
    .len();
    println!("semindex_check: ok defs={} refs_after_rename={} dead={:?}", idx.definitions.len(), refs, dead);
}
