use foundation::native::{
    find_config, parse_flat_toml, resolve_from_dir, resolve_from_manifest_or_cwd, resolve_under_root,
    resolve_with_env, validate_relative_path, NativeError, NativeLib, NativeLocator,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "foundation_native_test_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn native_lib_metadata_and_walk_up_resolution() {
    assert_eq!(NativeLib::Base.env_var(), "BROADSWORD_NATIVE_DIR");
    assert_eq!(NativeLib::Ffmpeg.env_var(), "BROADSWORD_FFMPEG_DIR");
    assert_eq!(NativeLib::Ocio.env_var(), "BROADSWORD_OCIO_DIR");
    assert_eq!(NativeLib::Clap.env_var(), "BROADSWORD_CLAP_DIR");
    assert_eq!(NativeLib::LldbDap.env_var(), "BROADSWORD_LLDB_DAP_DIR");
    assert_eq!(NativeLib::Occt.env_var(), "BROADSWORD_OCCT_DIR");
    assert_eq!(NativeLib::ProjGdal.env_var(), "BROADSWORD_PROJ_GDAL_DIR");
    assert_eq!(NativeLib::UsdFixtures.env_var(), "BROADSWORD_USD_FIXTURES_DIR");
    assert_eq!(NativeLib::OpenUsd.env_var(), "BROADSWORD_OPENUSD_DIR");
    assert_eq!(NativeLib::Oidn.env_var(), "BROADSWORD_OIDN_DIR");
    assert_eq!(NativeLib::Embree.env_var(), "BROADSWORD_EMBREE_DIR");

    assert_eq!(NativeLib::Base.config_key(), "native_dir");
    assert_eq!(NativeLib::Ffmpeg.config_key(), "native_ffmpeg_dir");
    assert_eq!(NativeLib::Ocio.config_key(), "native_ocio_dir");
    assert_eq!(NativeLib::Clap.config_key(), "native_clap_dir");
    assert_eq!(NativeLib::LldbDap.config_key(), "native_lldb_dap_dir");
    assert_eq!(NativeLib::Occt.config_key(), "native_occt_dir");
    assert_eq!(NativeLib::ProjGdal.config_key(), "native_proj_gdal_dir");
    assert_eq!(NativeLib::UsdFixtures.config_key(), "native_usd_fixtures_dir");
    assert_eq!(NativeLib::OpenUsd.config_key(), "native_openusd_dir");
    assert_eq!(NativeLib::Oidn.config_key(), "native_oidn_dir");
    assert_eq!(NativeLib::Embree.config_key(), "native_embree_dir");
    assert_eq!(NativeLib::ALL.len(), 11);

    let tmp = TempDir::new("walkup");
    let toml_path = tmp.path().join("broadsword.toml");
    fs::write(
        &toml_path,
        r#"# header comment
disk_floor_gb = 20
native_dir = "shared/native"
native_ffmpeg_dir = "shared/native/ffmpeg-lgpl-7.1" # inline comment
native_ocio_dir = "shared/native/ocio-2.4"
native_clap_dir = "shared/native/clap-1.2"
native_lldb_dap_dir = "shared/native/lldb-dap-19"
native_occt_dir = "shared/native/occt-8.0.2"
native_proj_gdal_dir = "shared/native/proj-gdal-3.13.3"
native_usd_fixtures_dir = "shared/native/openusd-fixtures"
native_openusd_dir = "shared/native/openusd-26.08"
native_oidn_dir = "shared/native/oidn-2.5.1"
native_embree_dir = "shared/native/embree-4.5.0"
"#,
    )
    .unwrap();

    let nested = tmp.path().join("worktrees").join("forge").join("core").join("foundation");
    fs::create_dir_all(&nested).unwrap();

    let found = find_config(&nested).unwrap();
    assert_eq!(found, toml_path);

    let locator = NativeLocator::discover(&nested).unwrap();
    assert_eq!(locator.root(), tmp.path());
    assert_eq!(
        resolve_from_manifest_or_cwd(NativeLib::Base, Some(nested.to_str().unwrap())).unwrap(),
        tmp.path().join("shared").join("native")
    );

    assert_eq!(
        locator.resolve_with_env(NativeLib::Ffmpeg, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("ffmpeg-lgpl-7.1")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::Clap, |_| Some(String::new())).unwrap(),
        tmp.path().join("shared").join("native").join("clap-1.2")
    );
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Ocio, |k| {
                (k == "BROADSWORD_OCIO_DIR").then(|| "shared/native/ocio-override".to_string())
            })
            .unwrap(),
        tmp.path().join("shared").join("native").join("ocio-override")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::Occt, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("occt-8.0.2")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::ProjGdal, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("proj-gdal-3.13.3")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::UsdFixtures, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("openusd-fixtures")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::OpenUsd, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("openusd-26.08")
    );
    assert_eq!(
        locator.resolve_with_env(NativeLib::Embree, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("embree-4.5.0")
    );
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Occt, |k| {
                (k == "BROADSWORD_OCCT_DIR").then(|| "shared/native/occt-override".to_string())
            })
            .unwrap(),
        tmp.path().join("shared").join("native").join("occt-override")
    );
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::ProjGdal, |k| {
                (k == "BROADSWORD_PROJ_GDAL_DIR").then(|| "shared/native/proj-override".to_string())
            })
            .unwrap(),
        tmp.path().join("shared").join("native").join("proj-override")
    );
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::UsdFixtures, |k| {
                (k == "BROADSWORD_USD_FIXTURES_DIR").then(|| "shared/native/usd-override".to_string())
            })
            .unwrap(),
        tmp.path().join("shared").join("native").join("usd-override")
    );

    // Non-empty env override succeeds even when the key is absent from broadsword.toml.
    let minimal = TempDir::new("env_only");
    fs::write(minimal.path().join("broadsword.toml"), "disk_floor_gb = 20\n").unwrap();
    assert_eq!(
        resolve_with_env(NativeLib::Ffmpeg, minimal.path(), |k| {
            (k == "BROADSWORD_FFMPEG_DIR").then(|| "shared/native/ffmpeg-env".to_string())
        })
        .unwrap(),
        minimal.path().join("shared").join("native").join("ffmpeg-env")
    );
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, minimal.path(), |_| None),
        Err(NativeError::MissingKey { key, .. }) if key == "native_ffmpeg_dir"
    ));
    assert_eq!(
        resolve_with_env(NativeLib::Embree, minimal.path(), |k| {
            (k == "BROADSWORD_EMBREE_DIR").then(|| "shared/native/embree-4.5.0".to_string())
        })
        .unwrap(),
        minimal.path().join("shared").join("native").join("embree-4.5.0")
    );
}

#[test]
fn native_rejects_traversal_drive_prefixes_leading_slashes_and_syntax_errors() {
    let tmp = TempDir::new("reject");
    let toml_path = tmp.path().join("broadsword.toml");

    for bad_path in [
        "",
        "   ",
        "../outside",
        "shared/../../outside",
        "shared\\..\\outside",
        "..",
        "/usr/local/lib",
        "\\Windows\\System32",
        "\\\\server\\share\\native",
        "C:relative",
        "C:/native/ffmpeg",
        "c:\\native\\ffmpeg",
        "shared/\0bad",
    ] {
        assert!(
            matches!(
                validate_relative_path("test", bad_path),
                Err(NativeError::InvalidRelativePath { .. })
            ),
            "expected rejection for `{bad_path:?}`"
        );
        assert!(
            matches!(
                resolve_under_root(tmp.path(), "test", bad_path),
                Err(NativeError::InvalidRelativePath { .. })
            ),
            "expected root rejection for `{bad_path:?}`"
        );
    }

    // Config containing traversal or absolute paths must be rejected loudly.
    fs::write(&toml_path, "native_ffmpeg_dir = \"../escape\"\n").unwrap();
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| None),
        Err(NativeError::InvalidRelativePath { .. })
    ));

    fs::write(&toml_path, "native_ffmpeg_dir = \"C:/ffmpeg\"\n").unwrap();
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| None),
        Err(NativeError::InvalidRelativePath { .. })
    ));

    fs::write(&toml_path, "native_ffmpeg_dir = \"/opt/ffmpeg\"\n").unwrap();
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| None),
        Err(NativeError::InvalidRelativePath { .. })
    ));

    // Malicious env overrides must also be rejected.
    fs::write(&toml_path, "native_ffmpeg_dir = \"shared/native/ffmpeg\"\n").unwrap();
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| Some("../bad".to_string())),
        Err(NativeError::InvalidRelativePath { .. })
    ));
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| Some("D:\\bad".to_string())),
        Err(NativeError::InvalidRelativePath { .. })
    ));

    // Missing config directory fails with ConfigNotFound.
    let no_cfg = TempDir::new("no_cfg");
    let orphan = no_cfg.path().join("orphan");
    fs::create_dir_all(&orphan).unwrap();
    // Note: std::env::temp_dir() normally has no broadsword.toml above it; guard only if none exists.
    if find_config(&orphan).is_err() {
        assert!(matches!(
            resolve_from_dir(NativeLib::Base, &orphan),
            Err(NativeError::ConfigNotFound { .. })
        ));
    }

    // Syntax error checks.
    assert!(matches!(
        parse_flat_toml("missing_equals\n", Path::new("broadsword.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("native_dir = \"unterminated\n", Path::new("broadsword.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("= \"empty_key\"\n", Path::new("broadsword.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("native_dir = bareword\n", Path::new("broadsword.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
}

#[test]
fn native_discovers_workspace_broadsword_toml_from_manifest_dir() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let cfg = find_config(Path::new(manifest_dir)).unwrap();
    assert_eq!(cfg.file_name().and_then(|s| s.to_str()), Some("broadsword.toml"));
    let locator = NativeLocator::discover(Path::new(manifest_dir)).unwrap();
    assert!(locator.root().join("broadsword.toml").is_file());
    assert_eq!(locator.raw_entry("build_dir"), Some("build"));
    assert_eq!(locator.raw_entry("scratch_dir"), Some("scratch"));
}

#[test]
fn native_skips_crate_local_metadata_broadsword_toml() {
    let tmp = TempDir::new("skip_crate");
    let root_toml = tmp.path().join("broadsword.toml");
    fs::write(&root_toml, "native_dir = \"shared/native\"\nnative_occt_dir = \"shared/native/occt\"\n").unwrap();

    let nested_crate = tmp.path().join("domains").join("cad").join("brep-kernel");
    fs::create_dir_all(&nested_crate).unwrap();
    fs::write(
        nested_crate.join("broadsword.toml"),
        "[crate]\nname = \"brep-kernel\"\nrole = \"example\"\n",
    )
    .unwrap();

    let found = find_config(&nested_crate).unwrap();
    assert_eq!(found, root_toml);
    let locator = NativeLocator::discover(&nested_crate).unwrap();
    assert_eq!(
        locator.resolve_with_env(NativeLib::Occt, |_| None).unwrap(),
        tmp.path().join("shared").join("native").join("occt")
    );
}
