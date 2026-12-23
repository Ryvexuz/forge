//! Locate the standalone game player for a portable export.

use std::path::{Path, PathBuf};

use crate::session;

pub fn resolve_broadsword_game_exe(exe_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = exe_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "explicit game executable not found at {}",
            p.display()
        ));
    }
    let names = [session::GAME_EXE_PACKAGE_NAME];
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let cur_exe = std::env::current_exe().ok();
    let is_release = cur_exe
        .as_ref()
        .map(|p| {
            p.components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("release"))
        })
        .unwrap_or(false);
    let (primary_profile, secondary_profile) = if is_release {
        ("release", "debug")
    } else {
        ("debug", "release")
    };
    if let Some(cur) = cur_exe {
        // Cargo 1.100 places test binaries at `<target>/<profile>/build/<pkg>/<hash>/out/<exe>`.
        for anc in cur.ancestors().skip(1).take(6) {
            search_dirs.push(anc.to_path_buf());
            search_dirs.push(anc.join(primary_profile));
            search_dirs.push(anc.join(secondary_profile));
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        let td = PathBuf::from(target_dir);
        search_dirs.push(td.join(primary_profile));
        search_dirs.push(td.join(secondary_profile));
    }
    for base in [
        std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
        std::env::current_dir().ok(),
    ]
    .into_iter()
    .flatten()
    {
        for anc in base.ancestors().take(4) {
            let build_root = anc.join("build");
            search_dirs.push(build_root.join(primary_profile));
            search_dirs.push(build_root.join(secondary_profile));
        }
    }
    for dir in &search_dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err(format!(
        "standalone {} not found (refusing to package {} or ship executable.present=false)",
        session::GAME_EXE_PACKAGE_NAME,
        session::STUDIO_EXE_NAME
    ))
}
