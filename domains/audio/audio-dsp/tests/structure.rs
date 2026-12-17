use std::fs;
use std::path::Path;

/// The live `DeviceSink` is Linux-only and may use exactly the platform
/// `audio-device` crate (layer rule: domains use core and platform).
const LINUX_DEPS: &str = "[target.'cfg(target_os = \"linux\")'.dependencies]";
const AUDIO_DEVICE: &str = "audio-device = { path = \"../../../platform/audio-device\" }";

fn check_manifest_only_foundation(manifest: &str) -> Result<(), String> {
    let mut section = "";
    let mut has_workspace = false;
    let mut dep_lines = Vec::new();
    let mut has_foundation = false;
    let mut has_device = false;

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
        if section == LINUX_DEPS {
            if line == AUDIO_DEVICE && !has_device {
                has_device = true;
            } else {
                dep_lines.push(line.to_string());
            }
            continue;
        }
        if section.starts_with("[target.") && section.contains("dependencies") {
            dep_lines.push(line.to_string());
            continue;
        }
        if matches!(
            section,
            "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
        ) {
            if section == "[dependencies]"
                && let Some((key, value)) = line.split_once('=')
            {
                if key.trim() == "foundation" && !has_foundation {
                    let inner = value
                        .trim()
                        .strip_prefix('{')
                        .and_then(|v| v.strip_suffix('}'))
                        .ok_or_else(|| {
                            "foundation dependency must be an inline path table".to_string()
                        })?;
                    let (field, path_val) = inner
                        .split_once('=')
                        .ok_or_else(|| "foundation dependency must specify path".to_string())?;
                    if field.trim() == "path" && path_val.trim() == "\"../../../core/foundation\"" {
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
                    let (field, path_val) = inner
                        .split_once('=')
                        .ok_or_else(|| "numerics dependency must specify path".to_string())?;
                    if field.trim() == "path" && path_val.trim() == "\"../../../core/numerics\"" {
                        continue;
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
            "audio-dsp Cargo.toml may only depend on core/foundation, core/numerics and (Linux) platform/audio-device, found: {dep_lines:?}"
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
    let live = format!("{valid}{LINUX_DEPS}\n{AUDIO_DEVICE}\n");
    assert!(check_manifest_only_foundation(&live).is_ok());
    for invalid in [
        format!("{live}{AUDIO_DEVICE}\n"),
        format!("{valid}{LINUX_DEPS}\naudio-device = {{ path = \"../elsewhere\" }}\n"),
        format!(
            "{valid}{LINUX_DEPS}\nwindow-input = {{ path = \"../../../platform/window-input\" }}\n"
        ),
        format!("{valid}[target.'cfg(windows)'.dependencies]\n{AUDIO_DEVICE}\n"),
        format!("{valid}[target.'cfg(target_os = \"linux\")'.dev-dependencies]\nserde = \"1\"\n"),
    ] {
        assert!(
            check_manifest_only_foundation(&invalid).is_err(),
            "guard should reject: {invalid}"
        );
    }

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
