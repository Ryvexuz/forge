//! The SDL3 library a Linux game needs on a PC without our SDK.

/// Package name, inventory role and content of each file.
type RuntimeFile = (&'static str, &'static str, Vec<u8>);

/// SDL3 and its licence, or nothing on platforms that do not use SDL3. The
/// error explains why a Linux package has to go without it.
#[cfg(target_os = "linux")]
pub(super) fn runtime_files() -> Result<Vec<RuntimeFile>, String> {
    use crate::session::{PACKAGED_SDL3, PACKAGED_SDL3_LICENSE};

    let library = window_input::sdl3_library_file()?;
    // The SDK keeps libraries in lib/ and licences in share/licenses/.
    let license = library
        .parent()
        .and_then(|lib| lib.parent())
        .map(|sdk| sdk.join("share/licenses/SDL3/LICENSE.txt"))
        .ok_or("the SDL3 folder has no licence file")?;
    let read = |path: &std::path::Path| {
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    Ok(vec![
        (PACKAGED_SDL3, "library", read(&library)?),
        (PACKAGED_SDL3_LICENSE, "license", read(&license)?),
    ])
}

#[cfg(not(target_os = "linux"))]
pub(super) fn runtime_files() -> Result<Vec<RuntimeFile>, String> {
    Ok(Vec::new())
}
