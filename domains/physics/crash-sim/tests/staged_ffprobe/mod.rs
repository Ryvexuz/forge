//! The pinned `ffprobe` from the staged LGPL FFmpeg SDK, found the way the product finds it.

use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
use std::path::PathBuf;
use std::process::Command;

/// The FFmpeg release that `NativeLib::Ffmpeg` pins.
const PINNED: &str = "9.1";

/// Path of the staged `ffprobe`. Panics when the SDK is missing, is another version or is a
/// GPL or nonfree build. `PATH` is never searched. The version and license check is
/// `foundation::native::validate_ffmpeg_version_output`, the same one `mediaio` uses.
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
    if let Err(e) = foundation::native::validate_ffmpeg_version_output(&text) {
        panic!("{}: {e}", exe.display());
    }
    exe
}
