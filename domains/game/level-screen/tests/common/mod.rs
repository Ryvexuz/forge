//! What the tests of the screen share.

use std::fs;
use std::path::{Path, PathBuf};

/// A copy of the example game that is gone when the test is over.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let id = std::process::id();
        let to = std::env::temp_dir().join(format!("forge-level-screen-{name}-{id}"));
        let _ = fs::remove_dir_all(&to);
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../platform/game-script/examples/key_and_door");
        copy(&from, &to);
        Self(to.canonicalize().unwrap())
    }

    pub fn level(&self) -> PathBuf {
        self.0.join("levels/gate.bslevel")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}
