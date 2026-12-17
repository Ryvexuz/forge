//! Helper to resolve prebuilt example plugins or compile real `cdylib` plugins via `rustc`.

use editor_shell::plugin::resolve_plugin_dll;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Path to a plugin shared library (`.dll` / `.so` / `.dylib`), removing any temporary build dir on drop.
pub struct PluginArtifact {
    path: PathBuf,
    temp_dir: Option<PathBuf>,
}

impl PluginArtifact {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PluginArtifact {
    fn drop(&mut self) {
        if let Some(dir) = self.temp_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn make_temp_dir(tag: &str) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "editor_shell_plugin_{tag}_{}_{}",
        std::process::id(),
        seq
    ));
    std::fs::create_dir_all(&dir).expect("create temp plugin dir");
    dir
}

fn compile_cdylib(src_path: &Path, lib_name: &str, out_dir: &Path) -> PathBuf {
    let filename = format!(
        "{}{lib_name}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let out_path = out_dir.join(filename);
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(&rustc)
        .arg("--crate-type")
        .arg("cdylib")
        .arg("--edition")
        .arg("2024")
        .arg("--crate-name")
        .arg(lib_name)
        .arg(src_path)
        .arg("-o")
        .arg(&out_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke rustc ({rustc:?}): {e}"));
    assert!(
        output.status.success(),
        "rustc failed compiling {}:\nstdout:\n{}\nstderr:\n{}",
        src_path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::canonicalize(&out_path).unwrap_or(out_path)
}

/// Resolve a prebuilt example plugin (`examples/plugins/<name>.rs`) if present, otherwise compile it
/// into a real shared library via `rustc --crate-type cdylib`.
pub fn ensure_example_plugin(name: &str, host_exe: Option<&Path>) -> PluginArtifact {
    if let Ok(path) = resolve_plugin_dll(name, host_exe) {
        return PluginArtifact {
            path,
            temp_dir: None,
        };
    }
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("plugins")
        .join(format!("{name}.rs"));
    let temp_dir = make_temp_dir(name);
    let path = compile_cdylib(&src_path, name, &temp_dir);
    PluginArtifact {
        path,
        temp_dir: Some(temp_dir),
    }
}

/// Compile an inline Rust source string into a real shared library (`cdylib`) for testing.
#[allow(dead_code)]
pub fn compile_inline_plugin(name: &str, source: &str) -> PluginArtifact {
    let temp_dir = make_temp_dir(name);
    let src_path = temp_dir.join(format!("{name}.rs"));
    std::fs::write(&src_path, source).expect("write inline plugin source");
    let path = compile_cdylib(&src_path, name, &temp_dir);
    PluginArtifact {
        path,
        temp_dir: Some(temp_dir),
    }
}
