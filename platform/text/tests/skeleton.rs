use std::path::Path;

#[test]
fn skeleton_modules_exist() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let required_src = [
        "src/lib.rs",
        "src/error.rs",
        "src/font.rs",
        "src/shape.rs",
        "src/bidi.rs",
        "src/fallback.rs",
        "src/raster.rs",
        "src/layout.rs",
        "src/draw.rs",
        "src/image.rs",
        "src/doc.rs",
        "src/viewport.rs",
        "src/wire.rs",
        "src/ffi.rs",
    ];
    for rel in required_src {
        assert!(manifest.join(rel).is_file(), "missing {rel}");
    }
    let required_examples = [
        "examples/textcheck/main.rs",
        "examples/textcheck/paths.rs",
        "examples/textcheck/fonts.rs",
        "examples/textcheck/shape.rs",
        "examples/textcheck/bidi.rs",
        "examples/textcheck/mixed.rs",
        "examples/textcheck/render.rs",
        "examples/textcheck/scroll.rs",
        "examples/textcheck/abi.rs",
    ];
    for rel in required_examples {
        assert!(manifest.join(rel).is_file(), "missing {rel}");
    }
}

#[test]
fn cargo_toml_strict_dependencies_and_no_workspace() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = std::fs::read_to_string(manifest.join("Cargo.toml")).unwrap();
    assert!(
        !cargo_toml.contains("[workspace]"),
        "member crate must not contain [workspace]"
    );
    let ws_cargo_toml = std::fs::read_to_string(
        manifest.parent().unwrap().parent().unwrap().join("Cargo.toml"),
    )
    .unwrap();
    assert!(
        cargo_toml.contains("rustybuzz = \"=0.20.1\"")
            || (cargo_toml.contains("rustybuzz = { workspace = true }")
                && ws_cargo_toml.contains("rustybuzz = \"=0.20.1\""))
    );
    assert!(
        cargo_toml.contains("ttf-parser = \"=0.25.1\"")
            || (cargo_toml.contains("ttf-parser = { workspace = true }")
                && ws_cargo_toml.contains("ttf-parser = \"=0.25.1\""))
    );
    assert!(
        cargo_toml.contains("unicode-bidi = \"=0.3.18\"")
            || (cargo_toml.contains("unicode-bidi = { workspace = true }")
                && ws_cargo_toml.contains("unicode-bidi = \"=0.3.18\""))
    );

    for forbidden in ["gpu", "vector2d", "editor-shell", "window-input", "render", "crash-sim", "foundation"] {
        assert!(
            !cargo_toml.contains(forbidden),
            "forbidden cross-group/cross-repo dep {forbidden} in Cargo.toml"
        );
    }

    // Verify no `groups/` or forbidden crate imports appear in src/
    for entry in std::fs::read_dir(manifest.join("src")).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            let content = std::fs::read_to_string(&p).unwrap();
            for pat in ["vector2d::", "gpu::", "editor_shell::", "window_input::"] {
                assert!(
                    !content.contains(pat),
                    "forbidden import {pat} in {}",
                    p.display()
                );
            }
        }
    }
}

#[test]
fn raster_module_does_not_import_font() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raster_src = std::fs::read_to_string(manifest.join("src/raster.rs")).unwrap();
    assert!(!raster_src.contains("crate::font"));
    assert!(!raster_src.contains("ttf_parser"));
    assert!(!raster_src.contains("rustybuzz"));
}
