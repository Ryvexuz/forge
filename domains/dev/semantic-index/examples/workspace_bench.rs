//! `workspace_bench FOLDER`: how long it takes to read the Rust workspace there. Run it with
//! `taskset -c 0` to see how long one thread needs.
use semantic_index::RustWorkspaceIndex;
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .expect("a folder");
    let begin = Instant::now();
    let mut index = RustWorkspaceIndex::load(&root).expect("a Rust workspace");
    let loaded = begin.elapsed();
    let (files, bytes) =
        (index.files()).fold((0, 0), |(n, all), (_, text)| (n + 1, all + text.len()));
    println!("{files} files with {bytes} bytes: {loaded:.0?}");
    let begin = Instant::now();
    let all = index.semantic_index();
    println!(
        "{} definitions, {} references, {} callers: {:.0?}",
        all.definitions.len(),
        all.references.len(),
        all.call_edges.len(),
        begin.elapsed()
    );
    let begin = Instant::now();
    let stats = index.refresh_changed().expect("it is still there");
    println!("{stats:?}: {:.0?}", begin.elapsed());
    let begin = Instant::now();
    let found = index.implementations_of("SyntaxBackend").len();
    println!("{found} implementations: {:.0?}", begin.elapsed());
    // In Forge itself.
    let file = "domains/dev/semantic-index/src/syntax.rs";
    if let Some(at) = index
        .source(file)
        .and_then(|text| text.find("TreeSitterBackend;"))
    {
        let begin = Instant::now();
        let found = index.references_at(file, at, true).map(|all| all.len());
        println!("{found:?} references: {:.0?}", begin.elapsed());
    }
}
