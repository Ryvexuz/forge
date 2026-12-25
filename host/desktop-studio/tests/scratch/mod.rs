pub mod id;

use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn create_dir(parent: impl AsRef<Path>, prefix: &str) -> PathBuf {
    let parent = parent.as_ref();
    fs::create_dir_all(parent).unwrap();
    let dir = parent.join(format!("{prefix}-{}", id::unique_id()));
    fs::create_dir(&dir).unwrap();
    dir
}
