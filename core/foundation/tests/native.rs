#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use foundation::native::BROADSWORD_SDK_PREFIX_ENV;
use foundation::native::{
    BRIDGES_SUBDIR, CONFIG_FILE, FORGE_ALLOW_HARNESS_CONFIG_ENV, FORGE_NATIVE_ROOT_ENV,
    FORGE_SCRATCH_DIR_ENV, HARNESS_CONFIG_FILE, NativeError, NativeLib, NativeLocator, find_config,
    find_config_with_env, parse_flat_toml, resolve_bridge_dir_with_env,
    resolve_from_manifest_or_cwd, resolve_scratch_dir_with_env, resolve_under_root,
    resolve_with_env, validate_relative_path,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Held from copying this program until the copy has run. A process that another test starts
/// meanwhile has the half-written copy open for a moment, and Linux refuses to run a file that
/// is open for writing.
static COPIES: Mutex<()> = Mutex::new(());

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
fn relocated_executable_owns_its_native_configuration() {
    const CHILD: &str = "FOUNDATION_NATIVE_RELOCATION_CASE";
    if let Ok(case) = std::env::var(CHILD) {
        let app = std::env::current_exe().unwrap();
        let root = app.parent().unwrap().parent().unwrap();
        let manifest = root.join("source");
        let result = resolve_from_manifest_or_cwd(NativeLib::Base, manifest.to_str());
        match case.as_str() {
            "moved" => assert_eq!(result.unwrap(), root.join("packaged")),
            "override" => assert_eq!(result.unwrap(), root.join("override")),
            "missing" => assert!(matches!(result, Err(NativeError::MissingKey { .. }))),
            "invalid" => assert!(matches!(
                result,
                Err(NativeError::InvalidRelativePath { .. })
            )),
            _ => panic!("unexpected case {case}"),
        }
        println!("relocation checked {case}");
        return;
    }

    let tmp = TempDir::new("relocation");
    let root = tmp.path();
    for name in ["bin", "source", "cwd", "packaged", "override"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    for name in ["source", "cwd"] {
        fs::write(root.join(name).join(CONFIG_FILE), "native_dir = \"other\"").unwrap();
    }
    let exe = std::env::current_exe().unwrap();
    let copy = root.join("bin").join(exe.file_name().unwrap());
    let _alone = COPIES.lock().unwrap_or_else(PoisonError::into_inner);
    fs::copy(exe, &copy).unwrap();
    for (case, config) in [
        ("moved", "native_dir = \"packaged\""),
        ("override", "native_dir = \"packaged\""),
        ("missing", "scratch_dir = \"scratch\""),
        ("invalid", "native_dir = \"../other\""),
    ] {
        fs::write(root.join(CONFIG_FILE), config).unwrap();
        let mut cmd = std::process::Command::new(&copy);
        cmd.current_dir(root.join("cwd"))
            .env(CHILD, case)
            .env_remove(NativeLib::Base.env_var())
            .env_remove(NativeLib::Base.compat_env_var())
            .env_remove(FORGE_NATIVE_ROOT_ENV)
            .args([
                "--exact",
                "relocated_executable_owns_its_native_configuration",
                "--nocapture",
            ]);
        if case == "override" {
            cmd.env(FORGE_NATIVE_ROOT_ENV, root.join("override"));
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{case}: {output:?}");
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains(&format!("relocation checked {case}"))
        );
    }
}

#[test]
fn opted_in_harness_is_a_fallback_for_relocated_executables() {
    const CHILD: &str = "FOUNDATION_NATIVE_HARNESS_CASE";
    if let Ok(case) = std::env::var(CHILD) {
        let exe = std::env::current_exe().unwrap();
        let app = exe.parent().unwrap().parent().unwrap();
        let root = app.parent().unwrap();
        let manifest = root.join("source");
        let (source, expected) = match case.as_str() {
            "manifest" => (
                Some(manifest.to_str().unwrap()),
                manifest.join("source-sdk"),
            ),
            "cwd" => (None, root.join("cwd/work-sdk")),
            "harness" => (None, app.join("harness-sdk")),
            "packaged" => (Some(manifest.to_str().unwrap()), app.join("packaged-sdk")),
            _ => panic!("unexpected harness scenario"),
        };
        let resolved = resolve_from_manifest_or_cwd(NativeLib::Base, source).unwrap();
        assert_eq!(resolved, expected);
        println!("selected {case}");
        return;
    }

    let tmp = TempDir::new("relocated_harness");
    let app = tmp.path().join("app");
    let bin = app.join("bin");
    let cwd = tmp.path().join("cwd");
    let source = tmp.path().join("source");
    for dir in [&bin, &cwd, &source] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        app.join(HARNESS_CONFIG_FILE),
        r#"native_dir = "harness-sdk""#,
    )
    .unwrap();
    fs::write(bin.join(CONFIG_FILE), "[crate]\nname = \"demo\"").unwrap();
    // A local file without the key prevents inheriting the outer workspace harness.
    fs::write(cwd.join(CONFIG_FILE), r#"scratch_dir = "scratch""#).unwrap();
    fs::write(source.join(CONFIG_FILE), r#"native_dir = "source-sdk""#).unwrap();
    let exe = std::env::current_exe().unwrap();
    let copy = bin.join(exe.file_name().unwrap());
    let _alone = COPIES.lock().unwrap_or_else(PoisonError::into_inner);
    fs::copy(&exe, &copy).unwrap();
    let mut failures = Vec::new();
    for case in ["harness", "manifest", "cwd", "packaged"] {
        if case == "manifest" {
            fs::write(cwd.join(CONFIG_FILE), r#"native_dir = "work-sdk""#).unwrap();
        }
        if case == "packaged" {
            fs::write(app.join(CONFIG_FILE), r#"native_dir = "packaged-sdk""#).unwrap();
        }
        let output = std::process::Command::new(&copy)
            .current_dir(&cwd)
            .env(CHILD, case)
            .env(FORGE_ALLOW_HARNESS_CONFIG_ENV, "1")
            .env_remove(NativeLib::Base.env_var())
            .env_remove(NativeLib::Base.compat_env_var())
            .env_remove(FORGE_NATIVE_ROOT_ENV)
            .args([
                "--exact",
                "opted_in_harness_is_a_fallback_for_relocated_executables",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        if !output.status.success() || !stdout.contains(&format!("selected {case}")) {
            failures.push(format!(
                "{case}: {stdout} {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn native_lib_metadata_and_walk_up_resolution() {
    assert_eq!(CONFIG_FILE, "forge.toml");
    assert_eq!(NativeLib::Base.env_var(), "FORGE_NATIVE_DIR");
    assert_eq!(NativeLib::Ffmpeg.env_var(), "FORGE_FFMPEG_DIR");
    assert_eq!(NativeLib::Ocio.env_var(), "FORGE_OCIO_DIR");
    assert_eq!(NativeLib::Clap.env_var(), "FORGE_CLAP_DIR");
    assert_eq!(NativeLib::LldbDap.env_var(), "FORGE_LLDB_DAP_DIR");
    assert_eq!(NativeLib::Occt.env_var(), "FORGE_OCCT_DIR");
    assert_eq!(NativeLib::ProjGdal.env_var(), "FORGE_PROJ_GDAL_DIR");
    assert_eq!(NativeLib::UsdFixtures.env_var(), "FORGE_USD_FIXTURES_DIR");
    assert_eq!(NativeLib::OpenUsd.env_var(), "FORGE_OPENUSD_DIR");
    assert_eq!(NativeLib::Oidn.env_var(), "FORGE_OIDN_DIR");
    assert_eq!(NativeLib::Embree.env_var(), "FORGE_EMBREE_DIR");

    assert_eq!(NativeLib::Base.compat_env_var(), "BROADSWORD_NATIVE_DIR");
    assert_eq!(NativeLib::Ffmpeg.compat_env_var(), "BROADSWORD_FFMPEG_DIR");

    assert_eq!(NativeLib::Base.config_key(), "native_dir");
    assert_eq!(NativeLib::Ffmpeg.config_key(), "native_ffmpeg_dir");
    assert_eq!(NativeLib::Ocio.config_key(), "native_ocio_dir");
    assert_eq!(NativeLib::Clap.config_key(), "native_clap_dir");
    assert_eq!(NativeLib::LldbDap.config_key(), "native_lldb_dap_dir");
    assert_eq!(NativeLib::Occt.config_key(), "native_occt_dir");
    assert_eq!(NativeLib::ProjGdal.config_key(), "native_proj_gdal_dir");
    assert_eq!(
        NativeLib::UsdFixtures.config_key(),
        "native_usd_fixtures_dir"
    );
    assert_eq!(NativeLib::OpenUsd.config_key(), "native_openusd_dir");
    assert_eq!(NativeLib::Oidn.config_key(), "native_oidn_dir");
    assert_eq!(NativeLib::Embree.config_key(), "native_embree_dir");
    assert_eq!(NativeLib::ALL.len(), 11);

    let tmp = TempDir::new("walkup");
    let toml_path = tmp.path().join("forge.toml");
    fs::write(
        &toml_path,
        r#"# header comment
native_dir = "shared/native"
native_ffmpeg_dir = "shared/native/ffmpeg-lgpl-9.1" # inline comment
native_ocio_dir = "shared/native/opencolorio-2.6.0"
native_clap_dir = "shared/native/clap-1.2.11"
native_lldb_dap_dir = "shared/native/lldb-dap-23.1.7"
native_occt_dir = "shared/native/occt-8.0.2"
native_proj_gdal_dir = "shared/native/proj-gdal-3.13.3"
native_usd_fixtures_dir = "shared/native/openusd-fixtures"
native_openusd_dir = "shared/native/openusd-26.08"
native_oidn_dir = "shared/native/oidn-2.5.1"
native_embree_dir = "shared/native/embree-4.5.0"
"#,
    )
    .unwrap();

    let nested = tmp.path().join("core").join("foundation");
    fs::create_dir_all(&nested).unwrap();

    let found = find_config(&nested).unwrap();
    assert_eq!(found, toml_path);

    let locator = NativeLocator::discover(&nested).unwrap();
    assert_eq!(locator.root(), tmp.path());
    assert_eq!(
        resolve_with_env(NativeLib::Base, &nested, |_| None).unwrap(),
        tmp.path().join("shared").join("native")
    );
    let found =
        resolve_from_manifest_or_cwd(NativeLib::Base, Some(env!("CARGO_MANIFEST_DIR"))).unwrap();
    // A configured root wins over the workspace's own folder.
    match std::env::var_os("FORGE_NATIVE_ROOT") {
        Some(root) => assert_eq!(found, std::path::Path::new(&root)),
        None => assert!(found.ends_with("native")),
    }

    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Ffmpeg, |_| None)
            .unwrap(),
        tmp.path()
            .join("shared")
            .join("native")
            .join("ffmpeg-lgpl-9.1")
    );
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Clap, |_| Some(String::new()))
            .unwrap(),
        tmp.path().join("shared").join("native").join("clap-1.2.11")
    );
    // FORGE_<LIB>_DIR takes precedence over BROADSWORD_<LIB>_DIR and forge.toml.
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Ocio, |k| match k {
                "FORGE_OCIO_DIR" => Some("shared/native/ocio-forge".to_string()),
                "BROADSWORD_OCIO_DIR" => Some("shared/native/ocio-compat".to_string()),
                _ => None,
            })
            .unwrap(),
        tmp.path().join("shared").join("native").join("ocio-forge")
    );
    // Compat BROADSWORD_<LIB>_DIR fallback works when FORGE_<LIB>_DIR is unset.
    assert_eq!(
        locator
            .resolve_with_env(NativeLib::Occt, |k| {
                (k == "BROADSWORD_OCCT_DIR").then(|| "shared/native/occt-override".to_string())
            })
            .unwrap(),
        tmp.path()
            .join("shared")
            .join("native")
            .join("occt-override")
    );

    // Non-empty env override succeeds even when no forge.toml exists.
    let minimal = TempDir::new("env_only");
    assert_eq!(
        resolve_with_env(NativeLib::Ffmpeg, minimal.path(), |k| {
            (k == "FORGE_FFMPEG_DIR").then(|| "shared/native/ffmpeg-env".to_string())
        })
        .unwrap(),
        minimal
            .path()
            .join("shared")
            .join("native")
            .join("ffmpeg-env")
    );
    fs::write(
        minimal.path().join("forge.toml"),
        "native_dir = \"shared/native\"\n",
    )
    .unwrap();
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, minimal.path(), |_| None),
        Err(NativeError::MissingKey { key, .. }) if key == "native_ffmpeg_dir"
    ));
}

#[test]
fn forge_native_root_and_harness_opt_in_resolution_order() {
    // 1. FORGE_NATIVE_ROOT works with direct <root>/<pkg> without any forge.toml or broadsword.toml.
    let no_cfg = TempDir::new("native_root_direct");
    let direct_root = no_cfg.path().join("native_root");
    fs::create_dir_all(direct_root.join("ffmpeg-lgpl-9.1")).unwrap();
    fs::create_dir_all(direct_root.join("embree-4.5.0")).unwrap();
    let orphan = no_cfg.path().join("isolated").join("crate");
    fs::create_dir_all(&orphan).unwrap();

    let resolved_ffmpeg = resolve_with_env(NativeLib::Ffmpeg, &orphan, |k| {
        (k == FORGE_NATIVE_ROOT_ENV).then(|| direct_root.to_string_lossy().into_owned())
    })
    .unwrap();
    assert_eq!(resolved_ffmpeg, direct_root.join("ffmpeg-lgpl-9.1"));

    // 2. FORGE_NATIVE_ROOT also accepts <root>/shared/native/<pkg>.
    let repo_root = no_cfg.path().join("repo_root");
    fs::create_dir_all(repo_root.join("shared").join("native").join("occt-8.0.2")).unwrap();
    let resolved_occt = resolve_with_env(NativeLib::Occt, &orphan, |k| {
        (k == FORGE_NATIVE_ROOT_ENV).then(|| repo_root.to_string_lossy().into_owned())
    })
    .unwrap();
    assert_eq!(
        resolved_occt,
        repo_root.join("shared").join("native").join("occt-8.0.2")
    );
    let resolved_base = resolve_with_env(NativeLib::Base, &orphan, |k| {
        (k == FORGE_NATIVE_ROOT_ENV).then(|| repo_root.to_string_lossy().into_owned())
    })
    .unwrap();
    assert_eq!(resolved_base, repo_root.join("shared").join("native"));

    // 3. broadsword.toml is NEVER consulted unless FORGE_ALLOW_HARNESS_CONFIG=1.
    let harness_only = TempDir::new("harness_opt_in");
    fs::write(
        harness_only.path().join(HARNESS_CONFIG_FILE),
        "native_dir = \"shared/native\"\nnative_oidn_dir = \"shared/native/oidn-2.5.1\"\n",
    )
    .unwrap();
    let sub = harness_only
        .path()
        .join("projects")
        .join("forge")
        .join("platform");
    fs::create_dir_all(&sub).unwrap();

    assert!(matches!(
        find_config_with_env(&sub, |_| None),
        Err(NativeError::ConfigNotFound { .. })
    ));
    assert!(matches!(
        resolve_with_env(NativeLib::Oidn, &sub, |_| None),
        Err(NativeError::ConfigNotFound { .. })
    ));

    // Only when FORGE_ALLOW_HARNESS_CONFIG=1 is broadsword.toml allowed as fallback.
    let found = find_config_with_env(&sub, |k| {
        (k == FORGE_ALLOW_HARNESS_CONFIG_ENV).then(|| "1".to_string())
    })
    .unwrap();
    assert_eq!(found, harness_only.path().join(HARNESS_CONFIG_FILE));
    let oidn = resolve_with_env(NativeLib::Oidn, &sub, |k| {
        (k == FORGE_ALLOW_HARNESS_CONFIG_ENV).then(|| "1".to_string())
    })
    .unwrap();
    assert_eq!(
        oidn,
        harness_only
            .path()
            .join("shared")
            .join("native")
            .join("oidn-2.5.1")
    );
}

#[test]
fn native_rejects_traversal_drive_prefixes_duplicates_and_supports_escapes() {
    let tmp = TempDir::new("reject");
    let toml_path = tmp.path().join("forge.toml");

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
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| Some(
            "../bad".to_string()
        )),
        Err(NativeError::InvalidRelativePath { .. })
    ));
    assert!(matches!(
        resolve_with_env(NativeLib::Ffmpeg, tmp.path(), |_| Some(
            "D:\\bad".to_string()
        )),
        Err(NativeError::InvalidRelativePath { .. })
    ));

    // Missing config directory fails with ConfigNotFound.
    let no_cfg = TempDir::new("no_cfg");
    let orphan = no_cfg.path().join("orphan");
    fs::create_dir_all(&orphan).unwrap();
    if find_config_with_env(&orphan, |_| None).is_err() {
        assert!(matches!(
            resolve_with_env(NativeLib::Base, &orphan, |_| None),
            Err(NativeError::ConfigNotFound { .. })
        ));
    }

    // Syntax error checks, duplicate key rejection, and TOML escapes.
    assert!(matches!(
        parse_flat_toml("missing_equals\n", Path::new("forge.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("native_dir = \"unterminated\n", Path::new("forge.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("= \"empty_key\"\n", Path::new("forge.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml("native_dir = bareword\n", Path::new("forge.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 1, .. })
    ));
    assert!(matches!(
        parse_flat_toml(
            "native_dir = \"a\"\nnative_dir = \"b\"\n",
            Path::new("forge.toml")
        ),
        Err(NativeError::InvalidConfigSyntax { line: 2, .. })
    ));
    assert!(matches!(
        parse_flat_toml("count = 1\ncount = 2\n", Path::new("forge.toml")),
        Err(NativeError::InvalidConfigSyntax { line: 2, .. })
    ));

    let escaped = parse_flat_toml(
        "note = \"a \\\"quoted\\\" # not_comment \\\\ tail\" # real comment\n",
        Path::new("forge.toml"),
    )
    .unwrap();
    assert_eq!(
        escaped.get("note").unwrap(),
        "a \"quoted\" # not_comment \\ tail"
    );
}

#[test]
fn native_discovers_workspace_forge_toml_from_manifest_dir() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let cfg = find_config(Path::new(manifest_dir)).unwrap();
    assert_eq!(cfg.file_name().and_then(|s| s.to_str()), Some("forge.toml"));
    let locator = NativeLocator::discover(Path::new(manifest_dir)).unwrap();
    assert!(locator.root().join("forge.toml").is_file());
    assert_eq!(locator.raw_entry("native_dir"), Some("shared/native"));
    assert_eq!(
        locator.raw_entry("native_manifest"),
        Some("native/manifest.toml")
    );
}

#[test]
fn native_skips_crate_local_metadata_forge_toml() {
    let tmp = TempDir::new("skip_crate");
    let root_toml = tmp.path().join("forge.toml");
    fs::write(
        &root_toml,
        "native_dir = \"shared/native\"\nnative_occt_dir = \"shared/native/occt\"\n",
    )
    .unwrap();

    let nested_crate = tmp.path().join("domains").join("cad").join("brep-kernel");
    fs::create_dir_all(&nested_crate).unwrap();
    fs::write(
        nested_crate.join("forge.toml"),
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

#[test]
fn scratch_dir_resolves_without_broadsword_toml() {
    let tmp = TempDir::new("scratch_fallback");
    let custom = tmp.path().join("custom_scratch");
    assert_eq!(
        resolve_scratch_dir_with_env(Some(tmp.path()), |k| {
            (k == FORGE_SCRATCH_DIR_ENV).then(|| custom.to_string_lossy().into_owned())
        }),
        custom
    );
    let cargo_tmp = tmp.path().join("cargo_tmp");
    assert_eq!(
        resolve_scratch_dir_with_env(Some(tmp.path()), |k| {
            (k == "CARGO_TARGET_TMPDIR").then(|| cargo_tmp.to_string_lossy().into_owned())
        }),
        cargo_tmp
    );
    assert_eq!(
        resolve_scratch_dir_with_env(Some(tmp.path()), |_| None),
        std::env::temp_dir().join("forge-scratch")
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_sdk_prefix_probing_and_staged_precedence() {
    assert!(NativeLib::Base.target_sdk_subdirs().is_empty());
    assert!(NativeLib::UsdFixtures.target_sdk_subdirs().is_empty());
    assert_eq!(
        NativeLib::ProjGdal.target_sdk_subdirs(),
        &[
            "proj-gdal-9.9.0-3.13.3-linux-x86_64",
            "proj-gdal-3.13.3-linux-x86_64",
        ]
    );
    assert_eq!(
        NativeLib::OpenUsd.target_sdk_subdirs(),
        &[
            "openusd-native-26.08-linux-x86_64",
            "openusd-26.08-linux-x86_64",
        ]
    );
    assert_eq!(
        NativeLib::Occt.target_sdk_subdirs(),
        &["occt-8.0.2-linux-x86_64"]
    );

    let tmp = TempDir::new("linux_sdk_probe");
    let orphan = tmp.path().join("orphan");
    fs::create_dir_all(&orphan).unwrap();

    // 1. FORGE_NATIVE_ROOT probes `<pkg>-linux-x86_64` when direct `<pkg>` is absent,
    //    and prefers staged `<pkg>` / `shared/native/<pkg>` first when present.
    let native_root = tmp.path().join("native_root");
    let proj_sdk = native_root.join("proj-gdal-9.9.0-3.13.3-linux-x86_64");
    let usd_sdk = native_root.join("openusd-native-26.08-linux-x86_64");
    let occt_sdk = native_root.join("occt-8.0.2-linux-x86_64");
    for dir in [&proj_sdk, &usd_sdk, &occt_sdk] {
        fs::create_dir_all(dir).unwrap();
    }

    let native_root_str = native_root.to_string_lossy().into_owned();
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| native_root_str.clone())
        })
        .unwrap(),
        proj_sdk
    );
    assert_eq!(
        resolve_with_env(NativeLib::OpenUsd, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| native_root_str.clone())
        })
        .unwrap(),
        usd_sdk
    );
    assert_eq!(
        resolve_with_env(NativeLib::Occt, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| native_root_str.clone())
        })
        .unwrap(),
        occt_sdk
    );

    // Direct staged `<pkg>` inside FORGE_NATIVE_ROOT takes precedence over `<pkg>-linux-x86_64`.
    let occt_staged = native_root.join("occt-8.0.2");
    fs::create_dir_all(&occt_staged).unwrap();
    assert_eq!(
        resolve_with_env(NativeLib::Occt, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| native_root_str.clone())
        })
        .unwrap(),
        occt_staged
    );

    // Repo-staged `shared/native/<pkg>` inside FORGE_NATIVE_ROOT also wins over `<pkg>-linux-x86_64`.
    let proj_repo_staged = native_root.join("shared/native/proj-gdal-3.13.3");
    fs::create_dir_all(&proj_repo_staged).unwrap();
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| native_root_str.clone())
        })
        .unwrap(),
        proj_repo_staged
    );

    // Nested `shared/native/<pkg>-linux-x86_64` under FORGE_NATIVE_ROOT works when `<pkg>` is absent.
    let nested_root = tmp.path().join("nested_native_root");
    let nested_oidn = nested_root.join("shared/native/oidn-2.5.1-linux-x86_64");
    fs::create_dir_all(&nested_oidn).unwrap();
    let nested_root_str = nested_root.to_string_lossy().into_owned();
    assert_eq!(
        resolve_with_env(NativeLib::Oidn, &orphan, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| nested_root_str.clone())
        })
        .unwrap(),
        nested_oidn
    );

    // 2. forge.toml + BROADSWORD_SDK_PREFIX + `$HOME/.local/share/broadsword-sdk` precedence.
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join(CONFIG_FILE),
        r#"native_dir = "shared/native"
native_proj_gdal_dir = "shared/native/proj-gdal-3.13.3"
native_occt_dir = "shared/native/occt-8.0.2"
native_openusd_dir = "shared/native/openusd-26.08"
"#,
    )
    .unwrap();

    let fake_home = tmp.path().join("home");
    let home_proj =
        fake_home.join(".local/share/broadsword-sdk/proj-gdal-9.9.0-3.13.3-linux-x86_64");
    fs::create_dir_all(&home_proj).unwrap();

    let custom_sdk = tmp.path().join("custom_sdk");
    let custom_proj = custom_sdk.join("proj-gdal-9.9.0-3.13.3-linux-x86_64");
    let custom_usd = custom_sdk.join("openusd-native-26.08-linux-x86_64");
    fs::create_dir_all(&custom_proj).unwrap();
    fs::create_dir_all(&custom_usd).unwrap();

    let fake_home_str = fake_home.to_string_lossy().into_owned();
    let custom_sdk_str = custom_sdk.to_string_lossy().into_owned();

    // Without staged dir or BROADSWORD_SDK_PREFIX, falls back to `$HOME/.local/share/broadsword-sdk`.
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| {
            (k == "HOME").then(|| fake_home_str.clone())
        })
        .unwrap(),
        home_proj
    );

    // Explicit BROADSWORD_SDK_PREFIX takes precedence over `$HOME/.local/share/broadsword-sdk`.
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| match k {
            BROADSWORD_SDK_PREFIX_ENV => Some(custom_sdk_str.clone()),
            "HOME" => Some(fake_home_str.clone()),
            _ => None,
        })
        .unwrap(),
        custom_proj
    );

    // Explicit BROADSWORD_SDK_PREFIX without the package does NOT silently fall through to HOME.
    let empty_sdk = tmp.path().join("empty_sdk");
    fs::create_dir_all(&empty_sdk).unwrap();
    let empty_sdk_str = empty_sdk.to_string_lossy().into_owned();
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| match k {
            BROADSWORD_SDK_PREFIX_ENV => Some(empty_sdk_str.clone()),
            "HOME" => Some(fake_home_str.clone()),
            _ => None,
        })
        .unwrap(),
        ws.join("shared/native/proj-gdal-3.13.3")
    );

    // BROADSWORD_SDK_PREFIX also works without any forge.toml.
    assert_eq!(
        resolve_with_env(NativeLib::OpenUsd, &orphan, |k| {
            (k == BROADSWORD_SDK_PREFIX_ENV).then(|| custom_sdk_str.clone())
        })
        .unwrap(),
        custom_usd
    );

    // NativeLib::Base never falls back to BROADSWORD_SDK_PREFIX or HOME.
    assert_eq!(
        resolve_with_env(NativeLib::Base, &ws, |k| match k {
            BROADSWORD_SDK_PREFIX_ENV => Some(custom_sdk_str.clone()),
            "HOME" => Some(fake_home_str.clone()),
            _ => None,
        })
        .unwrap(),
        ws.join("shared/native")
    );

    // Missing config key in forge.toml still errors loudly instead of masking with SDK prefix.
    assert!(matches!(
        resolve_with_env(NativeLib::Embree, &ws, |k| {
            (k == BROADSWORD_SDK_PREFIX_ENV).then(|| custom_sdk_str.clone())
        }),
        Err(NativeError::MissingKey { key, .. }) if key == "native_embree_dir"
    ));

    // Once staged `shared/native/proj-gdal-3.13.3` exists, it wins over SDK prefixes.
    let staged_proj = ws.join("shared/native/proj-gdal-3.13.3");
    fs::create_dir_all(&staged_proj).unwrap();
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| match k {
            BROADSWORD_SDK_PREFIX_ENV => Some(custom_sdk_str.clone()),
            "HOME" => Some(fake_home_str.clone()),
            _ => None,
        })
        .unwrap(),
        staged_proj
    );

    // Explicit per-lib FORGE_PROJ_GDAL_DIR still wins over staged `shared/native` and SDK prefixes.
    assert_eq!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| match k {
            "FORGE_PROJ_GDAL_DIR" => Some("shared/native/custom-proj".to_string()),
            BROADSWORD_SDK_PREFIX_ENV => Some(custom_sdk_str.clone()),
            "HOME" => Some(fake_home_str.clone()),
            _ => None,
        })
        .unwrap(),
        ws.join("shared/native/custom-proj")
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_sdk_prefix_rejects_traversal_and_symlink_escapes() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("linux_sdk_security");
    let ws = tmp.path().join("workspace");
    let outside = tmp.path().join("outside_secret");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        ws.join(CONFIG_FILE),
        "native_dir = \"shared/native\"\nnative_proj_gdal_dir = \"shared/native/proj-gdal-3.13.3\"\nnative_occt_dir = \"shared/native/occt-8.0.2\"\nnative_ocio_dir = \"shared/native/opencolorio-2.6.0\"\n",
    )
    .unwrap();

    // 1. Relative, `..`-containing, or NUL-containing BROADSWORD_SDK_PREFIX fails closed.
    for bad in ["relative/sdk", "/tmp/sdk/../escape", "/tmp/sdk\0bad"] {
        assert!(
            matches!(
                resolve_with_env(NativeLib::ProjGdal, &ws, |k| {
                    (k == BROADSWORD_SDK_PREFIX_ENV).then(|| bad.to_string())
                }),
                Err(NativeError::InvalidRelativePath { .. })
            ),
            "expected InvalidRelativePath for BROADSWORD_SDK_PREFIX={bad:?}"
        );
    }

    // 2. Escaping symlink inside BROADSWORD_SDK_PREFIX fails closed (never falls back to another dir).
    let escape_sdk = tmp.path().join("escape_sdk");
    fs::create_dir_all(escape_sdk.join("proj-gdal-3.13.3")).unwrap();
    symlink(
        &outside,
        escape_sdk.join("proj-gdal-9.9.0-3.13.3-linux-x86_64"),
    )
    .unwrap();
    let escape_sdk_str = escape_sdk.to_string_lossy().into_owned();
    assert!(matches!(
        resolve_with_env(NativeLib::ProjGdal, &ws, |k| {
            (k == BROADSWORD_SDK_PREFIX_ENV).then(|| escape_sdk_str.clone())
        }),
        Err(NativeError::PathEscapesRoot { .. })
    ));

    // 3. Escaping symlink inside FORGE_NATIVE_ROOT fails closed.
    let escape_native = tmp.path().join("escape_native_root");
    fs::create_dir_all(&escape_native).unwrap();
    symlink(&outside, escape_native.join("occt-8.0.2-linux-x86_64")).unwrap();
    let escape_native_str = escape_native.to_string_lossy().into_owned();
    assert!(matches!(
        resolve_with_env(NativeLib::Occt, &ws, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| escape_native_str.clone())
        }),
        Err(NativeError::PathEscapesRoot { .. })
    ));

    // 4. Escaping symlink inside `$HOME/.local/share/broadsword-sdk` fails closed.
    let escape_home = tmp.path().join("escape_home");
    let escape_home_sdk = escape_home.join(".local/share/broadsword-sdk");
    fs::create_dir_all(&escape_home_sdk).unwrap();
    symlink(&outside, escape_home_sdk.join("occt-8.0.2-linux-x86_64")).unwrap();
    let escape_home_str = escape_home.to_string_lossy().into_owned();
    assert!(matches!(
        resolve_with_env(NativeLib::Occt, &ws, |k| {
            (k == "HOME").then(|| escape_home_str.clone())
        }),
        Err(NativeError::PathEscapesRoot { .. })
    ));

    // 5. Dangling symlink inside BROADSWORD_SDK_PREFIX fails closed rather than being skipped.
    let dangling_sdk = tmp.path().join("dangling_sdk");
    fs::create_dir_all(&dangling_sdk).unwrap();
    symlink(
        tmp.path().join("does_not_exist_outside"),
        dangling_sdk.join("occt-8.0.2-linux-x86_64"),
    )
    .unwrap();
    let dangling_sdk_str = dangling_sdk.to_string_lossy().into_owned();
    assert!(matches!(
        resolve_with_env(NativeLib::Occt, &ws, |k| {
            (k == BROADSWORD_SDK_PREFIX_ENV).then(|| dangling_sdk_str.clone())
        }),
        Err(NativeError::Io { .. } | NativeError::PathEscapesRoot { .. })
    ));

    // 6. In-prefix symlink (e.g. `opencolorio-2.6.0 -> opencolorio-2.6.0-linux-x86_64`) is allowed.
    let in_root_sdk = tmp.path().join("in_root_sdk");
    let ocio_real = in_root_sdk.join("opencolorio-2.6.0-linux-x86_64");
    fs::create_dir_all(&ocio_real).unwrap();
    symlink(&ocio_real, in_root_sdk.join("opencolorio-2.6.0")).unwrap();
    let in_root_sdk_str = in_root_sdk.to_string_lossy().into_owned();
    assert_eq!(
        resolve_with_env(NativeLib::Ocio, &ws, |k| {
            (k == FORGE_NATIVE_ROOT_ENV).then(|| in_root_sdk_str.clone())
        })
        .unwrap(),
        in_root_sdk.join("opencolorio-2.6.0")
    );
}

#[test]
fn resolve_bridge_dir_precedence_and_confinement() {
    assert_eq!(BRIDGES_SUBDIR, "bridges");

    let tmp = TempDir::new("bridge_dir");
    let ws = tmp.path().join("workspace");
    let ws_native = ws.join("shared/native");
    let ws_occt_sdk = ws_native.join("occt-8.0.2");
    let ws_occt_bridge = ws_native.join("bridges/occt");
    fs::create_dir_all(&ws_occt_sdk).unwrap();
    fs::create_dir_all(&ws_occt_bridge).unwrap();
    fs::write(
        ws.join(CONFIG_FILE),
        "native_dir = \"shared/native\"\nnative_occt_dir = \"shared/native/occt-8.0.2\"\n",
    )
    .unwrap();

    let ws_str = ws.to_string_lossy().into_owned();

    // 1. Staged SDK finds `<sdk_root>/../bridges/<bridge_id>`.
    assert_eq!(
        resolve_bridge_dir_with_env(
            &ws_occt_sdk,
            "occt",
            Some("FORGE_OCCT_BRIDGE_DIR"),
            Some(&ws_str),
            |_| None,
        )
        .unwrap(),
        ws_occt_bridge
    );

    // 2. External read-only SDK prefix without `bridges/` falls back to workspace `native_dir/bridges/<id>`.
    let ext_sdk = tmp.path().join("readonly_sdk/occt-8.0.2-linux-x86_64");
    fs::create_dir_all(&ext_sdk).unwrap();
    assert_eq!(
        resolve_bridge_dir_with_env(
            &ext_sdk,
            "occt",
            Some("FORGE_OCCT_BRIDGE_DIR"),
            Some(&ws_str),
            |_| None,
        )
        .unwrap(),
        ws_occt_bridge
    );

    // 3. Explicit override env resolves relative to `forge.toml` root and wins over sidecar default.
    let custom_bridge = ws.join("shared/native/custom-bridges/occt");
    fs::create_dir_all(&custom_bridge).unwrap();
    assert_eq!(
        resolve_bridge_dir_with_env(
            &ws_occt_sdk,
            "occt",
            Some("FORGE_OCCT_BRIDGE_DIR"),
            Some(&ws_str),
            |k| (k == "FORGE_OCCT_BRIDGE_DIR")
                .then(|| "shared/native/custom-bridges/occt".to_string()),
        )
        .unwrap(),
        custom_bridge
    );

    // 4. Reject bad bridge IDs and traversal/absolute overrides.
    for bad_id in ["", " ", ".", "..", "a/b", "a\\b", "a\0b"] {
        assert!(matches!(
            resolve_bridge_dir_with_env(&ws_occt_sdk, bad_id, None, Some(&ws_str), |_| None),
            Err(NativeError::InvalidRelativePath { .. })
        ));
    }
    for bad_override in ["../outside", "/tmp/evil", "C:/evil"] {
        assert!(matches!(
            resolve_bridge_dir_with_env(
                &ws_occt_sdk,
                "occt",
                Some("FORGE_OCCT_BRIDGE_DIR"),
                Some(&ws_str),
                |k| (k == "FORGE_OCCT_BRIDGE_DIR").then(|| bad_override.to_string()),
            ),
            Err(NativeError::InvalidRelativePath { .. })
        ));
    }

    // 5. Symlink escape in `<sdk_root>/../bridges/<id>` is rejected fail-closed on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("outside_bridge");
        fs::create_dir_all(&outside).unwrap();
        let bad_native = tmp.path().join("bad_native");
        let bad_sdk = bad_native.join("occt-8.0.2");
        fs::create_dir_all(&bad_sdk).unwrap();
        fs::create_dir_all(bad_native.join("bridges")).unwrap();
        symlink(&outside, bad_native.join("bridges/occt")).unwrap();
        assert!(matches!(
            resolve_bridge_dir_with_env(&bad_sdk, "occt", None, Some(&ws_str), |_| None),
            Err(NativeError::PathEscapesRoot { .. })
        ));
    }
}
