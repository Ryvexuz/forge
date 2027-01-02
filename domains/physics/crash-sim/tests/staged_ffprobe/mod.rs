//! The pinned `ffprobe` from the staged LGPL FFmpeg SDK, found the way the product finds it.

use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::path::PathBuf;
use std::process::Command;

/// The FFmpeg release that `NativeLib::Ffmpeg` pins.
const PINNED: &str = "9.1";

/// Path of the staged `ffprobe`. Panics when the SDK is missing, is another version or is a
/// GPL or nonfree build. `PATH` is never searched. The checks match `mediaio::ffmpeg_cli`,
/// which this crate does not depend on.
pub fn staged_ffprobe() -> PathBuf {
    let root = resolve_from_manifest_or_cwd(NativeLib::Ffmpeg, Some(env!("CARGO_MANIFEST_DIR")))
        .unwrap_or_else(|e| panic!("cannot locate the staged FFmpeg {PINNED} SDK: {e}"));
    let exe = root
        .join("bin")
        .join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    assert!(
        exe.is_file(),
        "the staged FFmpeg {PINNED} SDK has no ffprobe at {}; stage it or set FORGE_NATIVE_ROOT",
        exe.display()
    );
    let out = Command::new(&exe)
        .arg("-version")
        .output()
        .unwrap_or_else(|e| panic!("cannot run {}: {e}", exe.display()));
    assert!(
        out.status.success(),
        "{} -version failed: {}",
        exe.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text.split_whitespace().nth(2).unwrap_or("unknown");
    // Builds report `9.1`, `n9.1` or `n9.1-<suffix>`. `9.10` is another release.
    let pinned = version
        .strip_prefix('n')
        .unwrap_or(version)
        .strip_prefix(PINNED)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()));
    assert!(
        pinned,
        "{} is version {version}, expected the pinned {PINNED}",
        exe.display()
    );
    assert!(
        !text.contains("--enable-gpl") && !text.contains("--enable-nonfree"),
        "{} is a GPL or nonfree build",
        exe.display()
    );
    exe
}
