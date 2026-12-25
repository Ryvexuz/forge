//! How file paths are spelled.
//!
//! `std::fs::canonicalize` on Windows answers with a `\\?\` prefix. People
//! should not see it, and such a path does not compare equal to the same path
//! written normally.

use std::io;
use std::path::{Path, PathBuf};

/// [`std::fs::canonicalize`], spelled without `\\?\` where that means the same.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    std::fs::canonicalize(path).map(plain)
}

/// [`canonicalize`] as a method, in place of [`Path::canonicalize`].
pub trait Canonical {
    fn canonical(&self) -> io::Result<PathBuf>;
}

impl Canonical for Path {
    fn canonical(&self) -> io::Result<PathBuf> {
        canonicalize(self)
    }
}

/// `path` without a `\\?\` prefix, on Windows and where the ordinary spelling
/// names the same file. A path too long to be written without it keeps it.
/// Elsewhere such a prefix is part of a file name and stays.
pub fn plain(path: impl Into<PathBuf>) -> PathBuf {
    let path = path.into();
    if cfg!(windows)
        && let Some(text) = path.to_str()
    {
        let short = plain_windows(text);
        if short.len() != text.len() && short.encode_utf16().count() < LONG {
            return PathBuf::from(short);
        }
    }
    path
}

/// From this many UTF-16 units Windows calls need the `\\?\` spelling.
const LONG: usize = 248;

/// Rename a folder into place. It never replaces a file or a folder with
/// content. Windows refuses any existing target, Unix lets an empty folder be
/// replaced. [`std::fs::rename`] on Windows also replaces a file.
#[cfg(not(windows))]
pub fn rename_folder(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

/// Rename a folder into place. It never replaces anything.
/// [`std::fs::rename`] would let a folder replace a file.
#[cfg(windows)]
pub fn rename_folder(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        // Long paths are spelled as the standard library spells them.
        let mut units: Vec<u16> = std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect();
        if units.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let slash = u16::from(b'\\');
        if units.len() >= LONG {
            if units.get(1) == Some(&u16::from(b':')) {
                units.splice(0..0, r"\\?\".encode_utf16());
            } else if units.starts_with(&[slash, slash])
                && !matches!(units.get(2), Some(&c) if c == u16::from(b'?') || c == u16::from(b'.'))
            {
                units.splice(0..2, r"\\?\UNC\".encode_utf16());
            }
        }
        units.push(0);
        Ok(units)
    }

    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both strings are NUL-terminated and live through the call.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The [`plain`] rule for a Windows path held as text. Only drive paths whose
/// every part Windows reads literally lose the prefix.
pub fn plain_windows(path: &str) -> &str {
    let Some(plain) = path.strip_prefix(r"\\?\") else {
        return path;
    };
    if !matches!(
        plain.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]
    ) {
        return path;
    }
    let rest = &plain[3..];
    if rest.is_empty() || rest.split('\\').all(ordinary_component) {
        plain
    } else {
        path
    }
}

fn ordinary_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with([' ', '.'])
        || part.contains(['<', '>', ':', '"', '/', '|', '?', '*'])
        || part.chars().any(|c| c < ' ')
    {
        return false;
    }
    // Win32 interprets device names even with an extension, e.g. NUL.rs.
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !matches!(
        upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT")),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_drive_paths_lose_the_prefix() {
        let plain_form = r"D:\a\forge\forge\scratch\rust dap multi flow 4364\main.rs";
        let verbatim = format!(r"\\?\{plain_form}");
        assert_eq!(plain_windows(&verbatim), plain_form);
        assert_eq!(plain_windows(plain_form), plain_form);
        assert_eq!(plain_windows(r"\\?\c:\src\λ.rs"), r"c:\src\λ.rs");
        assert_eq!(plain_windows(r"\\?\C:\"), r"C:\");
        assert_eq!(
            plain(&verbatim),
            Path::new(if cfg!(windows) { plain_form } else { &verbatim })
        );
    }

    #[test]
    fn paths_with_another_meaning_keep_it() {
        for path in [
            r"\\?\UNC\server\share\main.rs",
            r"\\?\Volume{guid}\main.rs",
            r"\\.\C:\main.rs",
            r"\\?\C:main.rs",
            r"\\?\C:\src.\main.rs",
            r"\\?\C:\src \main.rs",
            r"\\?\C:\..\main.rs",
            r"\\?\C:\src/main.rs",
            r"\\?\C:\src\Nul.rs",
            r"\\?\C:\com1\main.rs",
            r"\\?\C:\LPT².rs",
        ] {
            assert_eq!(plain_windows(path), path);
        }
    }

    #[test]
    fn a_folder_never_replaces_a_file_or_a_folder_with_content() {
        let root = std::env::temp_dir().join(format!("forge-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Long enough that Windows needs the other spelling.
        let deep = root.join("d".repeat(120)).join("e".repeat(120));
        for base in [root.clone(), deep] {
            let (from, file, full) = (base.join("from"), base.join("file"), base.join("full"));
            std::fs::create_dir_all(&from).unwrap();
            std::fs::create_dir(&full).unwrap();
            std::fs::write(&file, "theirs").unwrap();
            std::fs::write(full.join("theirs"), "theirs").unwrap();
            assert!(rename_folder(&from, &file).is_err());
            assert!(rename_folder(&from, &full).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
            assert_eq!(std::fs::read(full.join("theirs")).unwrap(), b"theirs");
            rename_folder(&from, &base.join("to")).unwrap();
            assert!(base.join("to").is_dir() && !from.exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn canonical_paths_name_the_same_file() {
        let here = canonicalize(".").unwrap();
        assert_eq!(here, Path::new(".").canonical().unwrap());
        assert!(here.is_absolute() && here.is_dir());
        assert!(!here.to_string_lossy().starts_with(r"\\?\"));
    }
}
