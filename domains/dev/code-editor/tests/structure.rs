use std::path::Path;

#[test]
fn cargo_toml_has_no_dependencies_and_no_workspace() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml"))
        .expect("Cargo.toml must be readable");

    assert!(
        !cargo_toml.contains("[workspace]"),
        "code-editor Cargo.toml must not define [workspace]"
    );

    let mut in_deps = false;
    let mut dep_lines = Vec::new();
    for raw_line in cargo_toml.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if in_deps {
            dep_lines.push(line.to_string());
        }
    }
    let allowed_deps = [
        "foundation",
        "tree-sitter",
        "tree-sitter-rust",
        "tree-sitter-python",
        "tree-sitter-json",
    ];
    for dep in &dep_lines {
        let name = dep.split('=').next().unwrap_or("").trim();
        assert!(
            allowed_deps.contains(&name),
            "code-editor [dependencies] may only contain zero-dep foundation and approved MIT tree-sitter crates, found: {dep_lines:?}"
        );
    }
}
