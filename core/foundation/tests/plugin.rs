use foundation::plugin::{HotPlugin, PluginError, PLUGIN_ABI_VERSION};
use std::path::{Path, PathBuf};
use std::process::Command;

fn plugin_filename(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else {
        format!("lib{stem}.so")
    }
}

fn compile_cdylib(src: &Path, out_lib: &Path) {
    compile_fixture(src, out_lib, &[]);
}

fn compile_fixture(src: &Path, out_lib: &Path, flags: &[&str]) {
    let status = Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg("--crate-type")
        .arg("cdylib")
        .args(flags)
        .arg(src)
        .arg("-o")
        .arg(out_lib)
        .status()
        .expect("failed to invoke rustc");
    assert!(status.success(), "rustc failed for {}", src.display());
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_saved_bytes_do_not_reset_the_live_instance() {
    let tmp = TempDir(std::env::temp_dir().join(format!("foundation_state_test_{}", std::process::id())));
    std::fs::create_dir_all(&tmp.0).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
    let live = tmp.0.join(plugin_filename("plugin_v1"));
    compile_fixture(&fixtures.join("plugin_v1.rs"), &live, &["--cfg", "missing_state"]);
    let mut host = HotPlugin::load(&live).unwrap();
    assert_eq!(host.invoke(7), 17);
    compile_cdylib(&fixtures.join("plugin_v2.rs"), &live);
    let result = host.force_reload();
    let after = host.invoke(2);
    assert_eq!(result, Err(PluginError::MissingState { expected_bytes: 4 }));
    assert_eq!(after, 19);
}

#[test]
fn plugin_allowlist_abi_mismatch_and_hot_reload() {
    let tmp = TempDir(std::env::temp_dir().join(format!("foundation_plugin_test_{}", std::process::id())));
    std::fs::create_dir_all(&tmp.0).unwrap();

    // 1. Allow-list rejects arbitrary filenames and wrong-platform extensions.
    let rogue_name = plugin_filename("evil_plugin");
    let rogue = tmp.0.join(&rogue_name);
    assert_eq!(
        HotPlugin::load(&rogue).err(),
        Some(PluginError::NotAllowed(rogue_name))
    );
    #[cfg(unix)]
    assert_eq!(
        HotPlugin::load(tmp.0.join("plugin_v1.dll")).err(),
        Some(PluginError::NotAllowed("plugin_v1.dll".to_string()))
    );

    let plugins_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
    let v1_src = plugins_src.join("plugin_v1.rs");
    let v2_src = plugins_src.join("plugin_v2.rs");
    let bad_src = plugins_src.join("plugin_bad_abi.rs");

    let bad_lib = tmp.0.join(plugin_filename("plugin_bad_abi"));
    compile_cdylib(&bad_src, &bad_lib);
    assert_eq!(
        HotPlugin::load(&bad_lib).err(),
        Some(PluginError::AbiMismatch {
            expected: PLUGIN_ABI_VERSION,
            found: 99,
        })
    );

    // 2. Load v1, mutate state, overwrite original shared library on disk with v2, and hot-reload.
    let live_lib = tmp.0.join(plugin_filename("plugin_v1"));
    compile_cdylib(&v1_src, &live_lib);

    let mut host = HotPlugin::load(&live_lib).unwrap();
    // Initial state is 10; invoke(5) => 15.
    assert_eq!(host.invoke(5), 15);
    assert!(!host.reload_if_changed().unwrap());

    // Overwrite live_lib while host is still loaded (works because host loads a shadow copy).
    std::thread::sleep(std::time::Duration::from_millis(25));
    compile_cdylib(&v2_src, &live_lib);

    // reload_if_changed picks up v2 and transfers state=15!
    assert!(host.reload_if_changed().unwrap());
    assert!(!host.reload_if_changed().unwrap());
    // v2 multiplies arg by 10: 15 + 3*10 = 45.
    assert_eq!(host.invoke(3), 45);

    // 3. Failed reload (bad ABI overwritten onto live_lib) preserves running v2 instance!
    compile_cdylib(&bad_src, &live_lib);
    assert_eq!(
        host.force_reload().err(),
        Some(PluginError::AbiMismatch {
            expected: PLUGIN_ABI_VERSION,
            found: 99,
        })
    );
    // Old v2 plugin still live: 45 + 1*10 = 55.
    assert_eq!(host.invoke(1), 55);

    // 4. Corrupt library file and init failure also preserve running v2 instance.
    std::fs::write(&live_lib, b"not a valid shared library").unwrap();
    assert!(matches!(
        host.force_reload(),
        Err(PluginError::LoadFailed(_))
    ));
    assert_eq!(host.invoke(1), 65);

    compile_fixture(&v1_src, &live_lib, &["--cfg", "reject_init"]);
    assert_eq!(host.force_reload(), Err(PluginError::InitFailed));
    assert_eq!(host.invoke(1), 75);

    compile_cdylib(&v1_src, &live_lib);
    host.force_reload().unwrap();
    assert_eq!(host.invoke(2), 77);
}
