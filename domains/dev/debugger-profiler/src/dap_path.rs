/// Use the same spelling for local files and LLDB source paths. On Unix even
/// a leading Windows verbatim prefix can be part of a literal filename.
pub(crate) fn dap_path(path: &str) -> &str {
    if cfg!(windows) {
        windows_path(path)
    } else {
        path
    }
}

fn windows_path(path: &str) -> &str {
    let plain = foundation::path::plain_windows(path);
    // LLDB opens source paths without the long-path escape. MAX_PATH includes
    // the terminating NUL and counts UTF-16 code units.
    if plain.encode_utf16().count() >= 260 {
        path
    } else {
        plain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_drive_paths_match_lldb_spelling() {
        let plain = r"D:\a\forge\forge\scratch\rust dap multi flow 4364\main.rs";
        let verbatim = format!(r"\\?\{plain}");
        assert_eq!(windows_path(&verbatim), plain);
        assert_eq!(windows_path(plain), plain);
        assert_eq!(
            dap_path(&verbatim),
            if cfg!(windows) { plain } else { &verbatim }
        );
        assert_eq!(windows_path(r"\\?\c:\src\λ.rs"), r"c:\src\λ.rs");
    }

    #[test]
    fn preserve_paths_with_different_win32_semantics() {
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
            assert_eq!(windows_path(path), path);
        }
    }

    #[test]
    fn win32_length_counts_utf16_and_terminator() {
        let plain = format!(r"C:\{}\main.rs", "🦀".repeat(124));
        assert_eq!(plain.encode_utf16().count(), 259);
        assert_eq!(windows_path(&format!(r"\\?\{plain}")), plain);
        let long = format!(r"\\?\{plain}x");
        assert_eq!(windows_path(&long), long);
    }
}
