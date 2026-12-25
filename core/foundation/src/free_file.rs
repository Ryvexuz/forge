//! Puts files beside others without replacing any.

use std::io::ErrorKind;
use std::path::Path;

/// Writes a file to `folder` and returns its name there. If another file has the name already it
/// gets a number, such as `smoke_2.png`. One with the same content is used again.
pub fn write_beside(folder: &Path, name: &str, bytes: &[u8]) -> Result<String, String> {
    let (stem, ending) = match name.rsplit_once('.') {
        Some((stem, ending)) => (stem, format!(".{ending}")),
        None => (name, String::new()),
    };
    let mut free = name.to_owned();
    let mut number = 1;
    loop {
        let file = folder.join(&free);
        let said = |error| format!("{}: {error}", file.display());
        match std::fs::read(&file) {
            Ok(there) if there == bytes => return Ok(free),
            Ok(_) => {
                number += 1;
                free = format!("{stem}_{number}{ending}");
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                std::fs::write(&file, bytes).map_err(said)?;
                return Ok(free);
            }
            Err(error) => return Err(said(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_get_numbers_and_replace_none() {
        let folder = std::env::temp_dir().join(format!("free-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let put = |name, bytes: &[u8]| write_beside(&folder, name, bytes).unwrap();
        assert_eq!(put("a.b.png", b"one"), "a.b.png");
        assert_eq!(put("a.b.png", b"two"), "a.b_2.png");
        assert_eq!(put("a.b.png", b"three"), "a.b_3.png");
        assert_eq!(put("a.b.png", b"two"), "a.b_2.png");
        assert_eq!(put("a.b.png", b"one"), "a.b.png");
        assert_eq!((put("a", b"1"), put("a", b"2")), ("a".into(), "a_2".into()));
        assert_eq!(std::fs::read(folder.join("a.b.png")).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
        assert!(write_beside(&folder.join("none"), "a", b"").is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
