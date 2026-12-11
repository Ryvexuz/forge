use std::fs;
use std::path::Path;

fn check_manifest_only_foundation(manifest: &str) -> Result<(), String> {
    let mut section = "";
    let mut has_workspace = false;
    let mut dep_lines = Vec::new();
    let mut has_foundation = false;

    for raw_line in manifest.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[workspace]" {
                has_workspace = true;
            }
            section = line;
            continue;
        }
        if matches!(
            section,
            "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
        ) {
            if section == "[dependencies]" {
                if let Some((key, value)) = line.split_once('=') {
                    if key.trim() == "foundation" && !has_foundation {
                        let inner = value
                            .trim()
                            .strip_prefix('{')
                            .and_then(|v| v.strip_suffix('}'))
                            .ok_or_else(|| {
                                "foundation dependency must be an inline path table".to_string()
                            })?;
                        let (field, path_val) = inner.split_once('=').ok_or_else(|| {
                            "foundation dependency must specify path".to_string()
                        })?;
                        if field.trim() == "path"
                            && path_val.trim() == "\"../../../core/foundation\""
                        {
                            has_foundation = true;
                            continue;
                        }
                    } else if key.trim() == "numerics" {
                        let inner = value
                            .trim()
                            .strip_prefix('{')
                            .and_then(|v| v.strip_suffix('}'))
                            .ok_or_else(|| {
                                "numerics dependency must be an inline path table".to_string()
                            })?;
                        let (field, path_val) = inner.split_once('=').ok_or_else(|| {
                            "numerics dependency must specify path".to_string()
                        })?;
                        if field.trim() == "path"
                            && path_val.trim() == "\"../../../core/numerics\""
                        {
                            continue;
                        }
                    }
                }
            }
            dep_lines.push(line.to_string());
        }
    }

    if has_workspace {
        return Err("domains/audio/audio-dsp/Cargo.toml must not define [workspace]".into());
    }
    if !dep_lines.is_empty() {
        return Err(format!(
            "audio-dsp Cargo.toml may only depend on core/foundation and core/numerics, found: {dep_lines:?}"
        ));
    }
    Ok(())
}

#[test]
fn cargo_toml_depends_only_on_foundation() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let content = fs::read_to_string(&manifest_path).expect("read Cargo.toml");
    check_manifest_only_foundation(&content).expect("manifest guard");
}

#[test]
fn manifest_guard_rejects_unexpected_dependencies() {
    let valid = "[package]\nname = \"audio-dsp\"\n[dependencies]\nfoundation = { path = \"../../../core/foundation\" }\n";
    assert!(check_manifest_only_foundation(valid).is_ok());

    for invalid in [
        "[package]\nname = \"audio-dsp\"\n[workspace]\n",
        "[package]\nname = \"audio-dsp\"\n[dependencies]\nserde = \"1\"\n",
        "[package]\nname = \"audio-dsp\"\n[dev-dependencies]\nfoundation = { path = \"../../../core/foundation\" }\n",
        "[package]\nname = \"audio-dsp\"\n[dependencies]\nfoundation = { path = \"../other\" }\n",
    ] {
        assert!(
            check_manifest_only_foundation(invalid).is_err(),
            "guard should reject: {invalid}"
        );
    }
}
