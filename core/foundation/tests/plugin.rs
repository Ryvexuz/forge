use foundation::plugin::{HotPlugin, PluginError, PLUGIN_ABI_VERSION};
use std::path::{Path, PathBuf};
use std::process::Command;

fn compile_cdylib(src: &Path, out_dll: &Path) {
    compile_fixture(src, out_dll, &[]);
}

fn compile_fixture(src: &Path, out_dll: &Path, flags: &[&str]) {
    let status = Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg("--crate-type")
        .arg("cdylib")
        .args(flags)
        .arg(src)
        .arg("-o")
        .arg(out_dll)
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
    let live = tmp.0.join("plugin_v1.dll");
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

    // 1. Allow-list rejects arbitrary filenames.
    let rogue = tmp.0.join("evil_plugin.dll");
    assert_eq!(
        HotPlugin::load(&rogue).err(),
        Some(PluginError::NotAllowed("evil_plugin.dll".to_string()))
    );

    let plugins_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
    let v1_src = plugins_src.join("plugin_v1.rs");
    let v2_src = plugins_src.join("plugin_v2.rs");
    let bad_src = plugins_src.join("plugin_bad_abi.rs");

    let bad_dll = tmp.0.join("plugin_bad_abi.dll");
    compile_cdylib(&bad_src, &bad_dll);
    assert_eq!(
        HotPlugin::load(&bad_dll).err(),
        Some(PluginError::AbiMismatch {
            expected: PLUGIN_ABI_VERSION,
            found: 99,
        })
    );

    // 2. Load v1, mutate state, overwrite original DLL on disk with v2, and hot-reload.
    let live_dll = tmp.0.join("plugin_v1.dll");
    compile_cdylib(&v1_src, &live_dll);

    let mut host = HotPlugin::load(&live_dll).unwrap();
    // Initial state is 10; invoke(5) => 15.
    assert_eq!(host.invoke(5), 15);
    assert!(!host.reload_if_changed().unwrap());

    // Overwrite live_dll while host is still loaded (works because host loads a shadow copy).
    std::thread::sleep(std::time::Duration::from_millis(25));
    compile_cdylib(&v2_src, &live_dll);

    // force_reload or reload_if_changed picks up v2 and transfers state=15!
    host.force_reload().unwrap();
    // v2 multiplies arg by 10: 15 + 3*10 = 45.
    assert_eq!(host.invoke(3), 45);

    // 3. Failed reload (bad ABI overwritten onto live_dll) preserves running v2 instance!
    compile_cdylib(&bad_src, &live_dll);
    assert_eq!(
        host.force_reload().err(),
        Some(PluginError::AbiMismatch {
            expected: PLUGIN_ABI_VERSION,
            found: 99,
        })
    );
    // Old v2 plugin still live: 45 + 1*10 = 55.
    assert_eq!(host.invoke(1), 55);

    compile_fixture(&v1_src, &live_dll, &["--cfg", "reject_init"]);
    assert_eq!(host.force_reload(), Err(PluginError::InitFailed));
    assert_eq!(host.invoke(2), 75);
    compile_cdylib(&v1_src, &live_dll);
    host.force_reload().unwrap();
    assert_eq!(host.invoke(2), 77);
}
