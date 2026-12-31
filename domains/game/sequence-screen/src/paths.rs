//! Files as a sequence names them: from the folder that it is in.

/// The path in the project that `written` means in a sequence in `folder`.
/// `None` if it leaves the project.
pub fn place(folder: &str, written: &str) -> Option<String> {
    let mut path = String::with_capacity(folder.len() + 1 + written.len());
    let add = |path: &mut String, name: &str| {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(name);
    };
    for part in folder.split('/').filter(|part| !part.is_empty()) {
        add(&mut path, part);
    }
    for part in written.split('/') {
        match part {
            "" | "." => {}
            ".." if path.is_empty() => return None,
            ".." => path.truncate(path.rfind('/').unwrap_or(0)),
            name => add(&mut path, name),
        }
    }
    Some(path)
}

/// The opposite of [`place`].
pub fn write(folder: &str, path: &str) -> String {
    let folder: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    let parts: Vec<&str> = path.split('/').collect();
    let (_, above) = parts.split_last().unwrap_or((&"", &[]));
    let same = folder.iter().zip(above).take_while(|(a, b)| a == b);
    let shared = same.count();
    let up = std::iter::repeat_n("..", folder.len() - shared);
    let way: Vec<&str> = up.chain(parts[shared..].iter().copied()).collect();
    way.join("/")
}

/// The folder of a file.
pub fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_lead_back() {
        for (folder, path, written) in [
            ("scenes", "scenes/two.bsseq", "two.bsseq"),
            ("scenes", "sounds/a b.wav", "../sounds/a b.wav"),
            ("a/b/c", "a/d/e.wav", "../../d/e.wav"),
            ("", "e.wav", "e.wav"),
        ] {
            assert_eq!(write(folder, path), written);
            assert_eq!(place(folder, written).as_deref(), Some(path));
        }
        assert_eq!(place("a", "../../b"), None);
        assert_eq!((folder("a/b.c"), folder("b.c")), ("a", ""));
    }
}
