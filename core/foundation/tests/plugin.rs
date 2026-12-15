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
    {
        assert_eq!(
            HotPlugin::load(tmp.0.join("plugin_v1.dll")).err(),
            Some(PluginError::NotAllowed("plugin_v1.dll".to_string()))
        );
        let upper_name = plugin_filename("plugin_v1").to_ascii_uppercase();
        assert_eq!(
            HotPlugin::load(tmp.0.join(&upper_name)).err(),
            Some(PluginError::NotAllowed(upper_name))
        );
        let unprefixed = if cfg!(target_os = "macos") {
            "plugin_v1.dylib"
        } else {
            "plugin_v1.so"
        };
        assert_eq!(
            HotPlugin::load(tmp.0.join(unprefixed)).err(),
            Some(PluginError::NotAllowed(unprefixed.to_string()))
        );
    }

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

#[cfg(unix)]
#[test]
fn unix_reload_if_changed_detects_inode_replacement_with_same_len_and_mtime() {
    use std::os::unix::fs::MetadataExt;

    let tmp = TempDir(
        std::env::temp_dir().join(format!("foundation_inode_test_{}", std::process::id())),
    );
    std::fs::create_dir_all(&tmp.0).unwrap();

    let plugins_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
    let live_lib = tmp.0.join(plugin_filename("plugin_v1"));
    compile_cdylib(&plugins_src.join("plugin_v1.rs"), &live_lib);

    let mut host = HotPlugin::load(&live_lib).unwrap();
    assert_eq!(host.invoke(5), 15);
    assert!(!host.reload_if_changed().unwrap());

    let orig_meta = std::fs::metadata(&live_lib).unwrap();
    let orig_len = orig_meta.len();
    let orig_mtime = orig_meta.modified().unwrap();
    let orig_ino = orig_meta.ino();

    let staged = tmp.0.join("staged_same_len_mtime.so");
    std::fs::copy(&live_lib, &staged).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    std::fs::rename(&staged, &live_lib).unwrap();

    let new_meta = std::fs::metadata(&live_lib).unwrap();
    assert_eq!(new_meta.len(), orig_len);
    assert_eq!(new_meta.modified().unwrap(), orig_mtime);
    assert_ne!(new_meta.ino(), orig_ino);

    assert!(host.reload_if_changed().unwrap());
    assert!(!host.reload_if_changed().unwrap());
    assert_eq!(host.invoke(2), 17);
}

#[cfg(unix)]
#[test]
fn unix_shadow_copy_avoids_or_refuses_preplanted_symlink_and_file() {
    use std::collections::BTreeSet;
    use std::os::unix::fs::{symlink, MetadataExt};

    const CHILD_ENV: &str = "FOUNDATION_SHADOW_PREPLANT_CHILD";
    const LIB_ENV: &str = "FOUNDATION_SHADOW_PREPLANT_LIB";

    if std::env::var_os(CHILD_ENV).is_none() {
        let tmp = TempDir(
            std::env::temp_dir().join(format!("foundation_preplant_test_{}", std::process::id())),
        );
        let isolated_tmp = tmp.0.join("tmp");
        let fixtures_out = tmp.0.join("fixtures");
        std::fs::create_dir_all(&isolated_tmp).unwrap();
        std::fs::create_dir_all(&fixtures_out).unwrap();

        let plugins_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
        let live_lib = fixtures_out.join(plugin_filename("plugin_v1"));
        compile_cdylib(&plugins_src.join("plugin_v1.rs"), &live_lib);

        let output = Command::new(std::env::current_exe().expect("current_exe"))
            .arg("--exact")
            .arg("unix_shadow_copy_avoids_or_refuses_preplanted_symlink_and_file")
            .arg("--nocapture")
            .env(CHILD_ENV, "1")
            .env(LIB_ENV, &live_lib)
            .env("TMPDIR", &isolated_tmp)
            .output()
            .expect("failed to spawn child test process");
        assert!(
            output.status.success(),
            "child test failed ({}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let live_lib = PathBuf::from(std::env::var_os(LIB_ENV).expect("missing LIB_ENV"));
    let temp_abs = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let pid = std::process::id();
    let lib_name = plugin_filename("plugin_v1");

    // Pre-plant a symlink at the predictable counter=1 shadow path and a regular
    // file at counter=2 inside the isolated TMPDIR.
    let victim_target = temp_abs.join("victim_target.bin");
    std::fs::write(&victim_target, b"VICTIM_SENTINEL_BYTES").unwrap();

    let planted_symlink = temp_abs.join(format!("bs_plugin_{pid}_1_{lib_name}"));
    symlink(&victim_target, &planted_symlink).unwrap();

    let planted_file = temp_abs.join(format!("bs_plugin_{pid}_2_{lib_name}"));
    std::fs::write(&planted_file, b"PREPLANTED_FILE_SENTINEL").unwrap();
    let planted_file_ino = std::fs::symlink_metadata(&planted_file).unwrap().ino();

    let expected_entries: BTreeSet<String> = [
        "victim_target.bin".to_string(),
        format!("bs_plugin_{pid}_1_{lib_name}"),
        format!("bs_plugin_{pid}_2_{lib_name}"),
    ]
    .into_iter()
    .collect();

    let list_tmp_entries = || -> BTreeSet<String> {
        std::fs::read_dir(&temp_abs)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    };

    let first = HotPlugin::load(&live_lib);
    let victim_bytes = std::fs::read(&victim_target).unwrap();
    assert!(
        victim_bytes == b"VICTIM_SENTINEL_BYTES",
        "loader followed or overwrote the pre-planted symlink target (len={}, prefix={:?})",
        victim_bytes.len(),
        &victim_bytes[..victim_bytes.len().min(32)]
    );
    assert!(
        std::fs::symlink_metadata(&planted_symlink)
            .unwrap()
            .file_type()
            .is_symlink(),
        "pre-planted symlink was modified or removed"
    );
    assert_eq!(std::fs::read_link(&planted_symlink).unwrap(), victim_target);

    match first {
        Ok(mut host) => {
            assert_eq!(host.invoke(5), 15);
            assert_eq!(
                list_tmp_entries(),
                expected_entries,
                "shadow copy should be unlinked immediately after dlopen"
            );

            let second = host.force_reload();
            let planted_bytes = std::fs::read(&planted_file).unwrap();
            assert!(
                planted_bytes == b"PREPLANTED_FILE_SENTINEL",
                "loader overwrote the pre-planted regular file (len={}, prefix={:?})",
                planted_bytes.len(),
                &planted_bytes[..planted_bytes.len().min(32)]
            );
            assert_eq!(
                std::fs::symlink_metadata(&planted_file).unwrap().ino(),
                planted_file_ino
            );
            match second {
                Ok(()) => {
                    assert_eq!(host.invoke(2), 17);
                    assert_eq!(
                        list_tmp_entries(),
                        expected_entries,
                        "reloaded shadow copy should be unlinked immediately after dlopen"
                    );
                }
                Err(PluginError::Io(_)) => {
                    assert_eq!(host.invoke(2), 17);
                }
                Err(other) => panic!("unexpected reload error: {other:?}"),
            }
        }
        Err(PluginError::Io(_)) => {
            let second = HotPlugin::load(&live_lib);
            let planted_bytes = std::fs::read(&planted_file).unwrap();
            assert!(
                planted_bytes == b"PREPLANTED_FILE_SENTINEL",
                "loader overwrote the pre-planted regular file (len={}, prefix={:?})",
                planted_bytes.len(),
                &planted_bytes[..planted_bytes.len().min(32)]
            );
            assert_eq!(
                std::fs::symlink_metadata(&planted_file).unwrap().ino(),
                planted_file_ino
            );
            match second {
                Ok(host) => assert_eq!(host.invoke(5), 15),
                Err(PluginError::Io(_)) => {}
                Err(other) => panic!("unexpected second load error: {other:?}"),
            }
        }
        Err(other) => panic!("unexpected load error: {other:?}"),
    }
}
