//! The SDL3 library a game needs on a PC without our SDK.

/// Package name, inventory role and content of each file.
type RuntimeFile = (&'static str, &'static str, Vec<u8>);

/// SDL3 and its licence, or nothing on platforms that do not use SDL3. The
/// error explains why a package has to go without it.
#[cfg(any(target_os = "linux", windows))]
pub(super) fn runtime_files() -> Result<Vec<RuntimeFile>, String> {
    use crate::session::{PACKAGED_SDL3, PACKAGED_SDL3_LICENSE};

    let [library, license] = audio_device::backend::sdl3_files()?;
    let read = |path: &std::path::Path| {
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    Ok(vec![
        (PACKAGED_SDL3, "library", read(&library)?),
        (PACKAGED_SDL3_LICENSE, "license", read(&license)?),
    ])
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn runtime_files() -> Result<Vec<RuntimeFile>, String> {
    Ok(Vec::new())
}
