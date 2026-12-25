//! Files that somebody changed without the level editor.

use std::collections::BTreeMap;
use std::path::Path;

use live_link::level_document::{LevelDocument, write_level};

use super::project::{Project, is_level};

/// Compares the version 2 levels in the folder of `level` with their files, and gives for each
/// level what it does not list as it is. `write` corrects the levels, but only if all of them can
/// be.
pub fn refresh(level: &Path, write: bool) -> Result<BTreeMap<String, Vec<String>>, String> {
    let shown = |path: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let level = level.canonicalize().map_err(|e| shown(level, &e))?;
    let root = Project::root_of(&level);
    let folder = level.parent().unwrap_or(Path::new("/"));
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(folder).map_err(|e| shown(folder, &e))? {
        let path = entry.map_err(|e| shown(folder, &e))?.path();
        let named = path.extension().is_some_and(|ending| ending == "bslevel");
        if !named || !is_level(&path) {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| shown(&path, &e))?;
        let new = LevelDocument::refresh(&text, root).map_err(|e| shown(&path, &e))?;
        if !new.changed.is_empty() {
            found.insert(path, new);
        }
    }
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let mut out = BTreeMap::new();
    for (path, new) in found {
        if write {
            write_level(&path, &new.text).map_err(|e| e.to_string())?;
        }
        out.insert(name(&path).unwrap_or_default(), new.changed);
    }
    Ok(out)
}
