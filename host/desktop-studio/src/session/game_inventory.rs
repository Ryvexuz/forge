//! Verify Studio's self-contained, relocatable game packages. The standalone
//! player owns v1 inventory membership and checksums. Studio also checks what
//! its launcher starts and the execute bits that must survive relocation.

use std::path::Path;

pub use game_runtime::manifest::{
    EXPORT_MANIFEST_SCHEMA_VERSION, GAME_EXE_PACKAGE_NAME, GAME_PKG_HEADER, LAUNCHER_SCRIPT_NAME,
    PACKAGED_SDL3, PACKAGED_SDL3_LICENSE,
};

#[cfg(windows)]
pub const STUDIO_EXE_NAME: &str = "broadsword-studio.exe";
#[cfg(not(windows))]
pub const STUDIO_EXE_NAME: &str = "broadsword-studio";

/// Verifies a self-contained portable game package created by `export_portable_game_package`
/// (`PACKAGE_MANIFEST.txt` header `BSGAMEPKG 1`, exact byte lengths, `fnv1a64` hashes, relative paths,
/// relocatable launcher script, and `export_manifest.json` SHA-256 inventory).
pub fn verify_portable_game_package(pkg_dir: &Path) -> Result<usize, String> {
    let (verified_count, launcher) = game_runtime::manifest::verify_portable_inventory(pkg_dir)?;

    #[cfg(windows)]
    {
        let bat = launcher;
        if !bat.contains("%~dp0") {
            return Err("launch_playtest.bat must use relocatable %~dp0 paths".to_string());
        }
        if !bat.contains(GAME_EXE_PACKAGE_NAME) || bat.contains(STUDIO_EXE_NAME) {
            return Err(
                "launch_playtest.bat must launch broadsword-game.exe (not broadsword-studio.exe)"
                    .to_string(),
            );
        }
        let has_drive_path = bat
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':');
        if has_drive_path {
            return Err("launch_playtest.bat must not contain hardcoded drive letters".to_string());
        }
    }
    #[cfg(not(windows))]
    {
        let sh = launcher;
        if !sh.starts_with("#!/bin/sh\n") || !sh.contains("dirname") {
            return Err(
                "launch_playtest.sh must be a POSIX shell script using relocatable dirname paths"
                    .to_string(),
            );
        }
        if !sh.contains(GAME_EXE_PACKAGE_NAME) || sh.contains("broadsword-studio") {
            return Err(
                "launch_playtest.sh must launch broadsword-game (not broadsword-studio)"
                    .to_string(),
            );
        }
        if sh.contains("/home/")
            || sh.contains("/tmp/")
            || sh
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':')
        {
            return Err("launch_playtest.sh must not contain hardcoded host paths".to_string());
        }
    }
    if pkg_dir.join("broadsword-studio.exe").exists() || pkg_dir.join("broadsword-studio").exists()
    {
        return Err(format!(
            "portable game package must not bundle {STUDIO_EXE_NAME}"
        ));
    }
    #[cfg(unix)]
    for (name, label) in [
        (LAUNCHER_SCRIPT_NAME, "launcher script"),
        (GAME_EXE_PACKAGE_NAME, "packaged executable"),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let path = pkg_dir.join(name);
        let meta = path
            .symlink_metadata()
            .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return Err(format!(
                "{label} {} must have execute permission",
                path.display()
            ));
        }
    }
    Ok(verified_count)
}
