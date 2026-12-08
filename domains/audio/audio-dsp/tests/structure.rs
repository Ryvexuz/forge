use std::fs;
use std::path::Path;

#[test]
fn cargo_toml_has_no_dependencies() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let content = fs::read_to_string(&manifest_path).expect("read Cargo.toml");

    let mut in_deps = false;
    let mut dep_lines = Vec::new();
    let mut has_workspace = false;

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[workspace]" {
                has_workspace = true;
            }
            in_deps = line == "[dependencies]"
                || line == "[dev-dependencies]"
                || line == "[build-dependencies]";
            continue;
        }
        if in_deps {
            dep_lines.push(line.to_string());
        }
    }

    assert!(
        !has_workspace,
        "domains/audio/audio-dsp/Cargo.toml must not define [workspace]"
    );
    assert!(
        dep_lines.is_empty(),
        "audio-dsp Cargo.toml must have empty dependencies, found: {dep_lines:?}"
    );
}
