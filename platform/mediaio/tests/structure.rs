use std::path::Path;

const ALLOWED_DEPS: [&str; 6] = [
    "exr",
    "foundation",
    "jpeg-encoder",
    "png",
    "threads",
    "zune-jpeg",
];
const WORKSPACE_PATH_DEPS: [(&str, &str); 2] = [
    ("foundation", "{ path = \"../../core/foundation\" }"),
    ("threads", "{ path = \"../../core/threads\" }"),
];

#[test]
fn structure_dependencies_pinned_and_allowed() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let toml_text = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();

    let mut in_deps = false;
    let mut found = Vec::new();
    for raw_line in toml_text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_deps = line == "[dependencies]" || line == "[dev-dependencies]" || line == "[build-dependencies]";
            continue;
        }
        if !in_deps || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("malformed dep line: {line}"));
        let name = k.trim();
        let val = v.trim();
        assert!(
            ALLOWED_DEPS.contains(&name),
            "dependency '{name}' not in APPROVED allow-list"
        );
        if let Some((_, expected_path)) = WORKSPACE_PATH_DEPS.iter().find(|(dep, _)| *dep == name) {
            assert_eq!(
                val, *expected_path,
                "workspace dependency '{name}' must match '{expected_path}', got {val}"
            );
        } else {
            assert!(
                !val.contains("path") && !val.contains("git"),
                "path/git dependency forbidden in mediaio: {line}"
            );
            assert!(
                val.starts_with("\"=") && val.ends_with('"'),
                "dependency '{name}' must use exact `=x.y.z` pin, got {val}"
            );
        }
        found.push(name.to_string());
    }
    found.sort();
    assert_eq!(found, ALLOWED_DEPS);
}

#[test]
fn structure_no_absolute_paths_or_other_repos() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let name = entry.file_name();
            if name == ".git" || name == "target" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
                && matches!(ext, "rs" | "py" | "toml" | "h" | "md")
            {
                out.push(path);
            }
        }
    }
    walk(manifest_dir, &mut files);
    println!("structure: scanned {} files", files.len());

    let rels: Vec<String> = files
        .iter()
        .map(|p| {
            p.strip_prefix(manifest_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert!(rels.iter().any(|r| r == "Cargo.toml"));
    assert!(rels.iter().any(|r| r == "src/lib.rs"));
    assert!(rels.iter().any(|r| r == "tests/structure.rs"));

    for (path, rel) in files.iter().zip(rels.iter()) {
        if rel == "tests/structure.rs" {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        let bytes = text.as_bytes();
        for i in 0..bytes.len().saturating_sub(2) {
            if bytes[i].is_ascii_alphabetic()
                && bytes[i + 1] == b':'
                && (bytes[i + 2] == b'/' || bytes[i + 2] == b'\\')
            {
                let prev_ok = i == 0
                    || (!bytes[i - 1].is_ascii_alphanumeric()
                        && bytes[i - 1] != b'.'
                        && bytes[i - 1] != b'_');
                assert!(
                    !prev_ok,
                    "drive-letter path found in {rel}: {}",
                    &text[i..text.len().min(i + 32)]
                );
            }
        }
        for forbidden in ["projects/foundation", "projects/render", "projects/crash-sim"] {
            assert!(
                !text.contains(forbidden),
                "forbidden cross-repo reference '{forbidden}' in {rel}"
            );
        }
    }
}
