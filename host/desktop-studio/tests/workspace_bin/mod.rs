//! The standalone players that Studio packages, built from this source tree.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

/// Build binary `bin` of workspace `package` beside `broadsword-studio` and
/// return its path.
///
/// `cargo test -p desktop-studio` does not build other packages' binaries, so
/// one that is already there can be from older source. Always ask Cargo, which
/// does nothing when the binary is current.
pub fn build(package: &str, bin: &str) -> &'static Path {
    static BUILT: Mutex<BTreeMap<String, &'static Path>> = Mutex::new(BTreeMap::new());
    // Holding the lock keeps parallel tests from replacing a binary in use.
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = built.get(bin) {
        return path;
    }
    let studio = Path::new(env!("CARGO_BIN_EXE_broadsword-studio"));
    let path = studio.with_file_name(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    let profile = studio.parent().expect("profile folder");
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "--offline",
            "-p",
            package,
            "--bin",
            bin,
        ])
        .env("CARGO_TARGET_DIR", profile.parent().expect("target folder"));
    if profile.ends_with("release") {
        cargo.arg("--release");
    }
    let output = cargo.output().expect("run cargo build");
    assert!(
        output.status.success() && path.is_file(),
        "cargo build -p {package} --bin {bin}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // One small path per player, kept for the whole test run.
    let path: &'static Path = Box::leak(path.into_boxed_path());
    built.insert(bin.to_owned(), path);
    path
}
