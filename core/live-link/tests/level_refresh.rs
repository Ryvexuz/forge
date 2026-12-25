//! Levels written by hand, whose files change.

use std::fs;
use std::path::PathBuf;

use live_link::level_document::LevelDocument;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("level-refresh-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const LEVEL: &str = "BSLEVEL 2
# By hand.
level \"Yard\"

asset walk script \"walk.luau\"   # how everybody walks
asset run script \"run.luau\"

entity 1 \"Somebody\"
  script walk
  param sha256 number 3
";

#[test]
fn sizes_and_hashes_are_written_and_the_rest_stays() {
    let folder = Folder::new("written");
    fs::write(folder.0.join("walk.luau"), "print(1)").unwrap();
    fs::write(folder.0.join("run.luau"), "print(2)").unwrap();
    let new = LevelDocument::refresh(LEVEL, &folder.0).unwrap();
    assert_eq!(new.changed, ["walk.luau", "run.luau"]);
    let document = LevelDocument::from_text(&new.text).unwrap();
    assert_eq!(document.read_asset(&folder.0, "walk").unwrap(), b"print(1)");
    let without = |text: &str| -> Vec<String> {
        let lines = text
            .lines()
            .filter(|line| !line.starts_with("  sha256") && !line.starts_with("  bytes"));
        lines.map(str::to_owned).collect()
    };
    assert_eq!(without(&new.text), without(LEVEL));

    // Nothing to do, and then one file of the same size.
    let again = LevelDocument::refresh(&new.text, &folder.0).unwrap();
    assert_eq!((again.changed.len(), &again.text), (0, &new.text));
    fs::write(folder.0.join("run.luau"), "print(3)").unwrap();
    let again = LevelDocument::refresh(&new.text, &folder.0).unwrap();
    assert_eq!(again.changed, ["run.luau"]);
    let document = LevelDocument::from_text(&again.text).unwrap();
    assert_eq!(document.read_asset(&folder.0, "run").unwrap(), b"print(3)");
}

#[test]
fn everything_that_is_wrong_is_named_with_its_line() {
    let folder = Folder::new("wrong");
    let error = LevelDocument::refresh(LEVEL, &folder.0)
        .unwrap_err()
        .to_string();
    for part in ["line 5: ", "walk.luau", "line 6: ", "run.luau"] {
        assert!(error.contains(part), "{error}");
    }
    fs::write(folder.0.join("walk.luau"), "").unwrap();
    for (line, part) in [
        ("asset \"run\" script \"run.luau\"", "without quotes"),
        ("asset run script \"../run.luau\"", "run.luau"),
        ("asset run speech \"run.luau\"", "no asset kind"),
    ] {
        let level = LEVEL.replace("asset run script \"run.luau\"", line);
        let error = LevelDocument::refresh(&level, &folder.0).unwrap_err();
        let error = error.to_string();
        assert!(
            error.contains("line 6: ") && error.contains(part),
            "{error}"
        );
    }
}
