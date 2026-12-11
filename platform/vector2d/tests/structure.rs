use std::fs;
use std::path::Path;

const ALLOWED_REGISTRY_DEPS: &[&str] = &["bytemuck", "pollster", "wgpu"];
const ALLOWED_WORKSPACE_DEPS: &[(&str, &str)] = &[
    ("foundation", "../../core/foundation"),
    ("gpu", "../gpu"),
    ("mediaio", "../mediaio"),
];

#[test]
fn cargo_toml_has_no_dependencies() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();
    assert!(
        !cargo_toml.contains("[workspace]"),
        "vector2d/Cargo.toml must not define a crate-local [workspace] table"
    );

    let mut active_section = String::new();
    for raw in cargo_toml.lines() {
        let line = raw.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            active_section = line.to_owned();
            continue;
        }
        if matches!(
            active_section.as_str(),
            "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
        ) {
            let dep_name = line.split('=').next().unwrap().trim();
            assert!(!line.contains("git"), "git dependencies forbidden: {line}");
            if let Some((_, expected_path)) =
                ALLOWED_WORKSPACE_DEPS.iter().find(|&&(name, _)| name == dep_name)
            {
                assert!(
                    line.contains(expected_path),
                    "workspace dep '{dep_name}' must use ADR 0005 path '{expected_path}': {line}"
                );
            } else {
                assert!(
                    ALLOWED_REGISTRY_DEPS.contains(&dep_name),
                    "unexpected dependency in {active_section}: {line}"
                );
                assert!(
                    !line.contains("path"),
                    "path dependencies forbidden in {active_section}: {line}"
                );
            }
        }
    }
}

#[test]
fn no_use_outside_crate() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    for entry in fs::read_dir(&src_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for forbidden in [
            "projects/",
            "extern crate",
            "broadsword",
            "groups/",
            "platform/",
            "domains/",
            "host/",
            "use render",
            "use text",
            "use window_input",
            "use editor_shell",
        ] {
            assert!(
                !text.contains(forbidden),
                "{} contains forbidden cross-crate reference '{forbidden}'",
                path.display()
            );
        }
    }
}
