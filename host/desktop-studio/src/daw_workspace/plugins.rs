//! Runtime CLAP catalog and insert loading for direct and threaded renders.

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use audio_dsp::plugin::{
    ClapPluginInstance, ParamInfo, PluginIdentity, discover_clap_plugins, discover_clap_plugins_in,
};
use daw::project::{Bounce, Event, Project};

use super::{DawEditStep, DawInsertRecord, DawWorkspace};

#[cfg(target_os = "linux")]
const MAX_DISCOVERY_DEPTH: usize = 8;

/// Discovered and probed CLAP plugin entry cached in the workspace catalog.
///
/// Binary paths are kept only in runtime workspace memory and never persisted
/// inside `.daw` project files (preserving `daw::Project`'s security boundary).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredClapPlugin {
    pub path: PathBuf,
    pub identity: PluginIdentity,
    pub params: Vec<ParamInfo>,
}

/// One snapshot of the catalog entries in project insert order. Only this
/// module interprets it. Native instances are created on the rendering thread.
pub(crate) struct RenderInserts {
    paths: Vec<PathBuf>,
}

impl DawWorkspace {
    #[must_use]
    pub fn catalog(&self) -> &BTreeMap<String, DiscoveredClapPlugin> {
        &self.catalog
    }

    /// Duplicate CLAP plugin IDs skipped during discovery instead of silently
    /// overwriting an already-cataloged plugin binary.
    #[must_use]
    pub fn duplicate_plugin_ids(&self) -> &[(String, PathBuf)] {
        &self.duplicate_plugin_ids
    }

    #[must_use]
    pub fn insert_list(&self) -> Vec<(String, String)> {
        self.project
            .inserts()
            .map(|(t, id)| (t.to_string(), id.to_string()))
            .collect()
    }

    /// Discovers `.clap` plugins from standard OS CLAP paths (`CLAP_PATH`, `~/.clap`, `/usr/lib/clap`).
    pub fn discover_standard_plugins(&mut self) -> Vec<DiscoveredClapPlugin> {
        let candidates = discover_clap_plugins();
        self.probe_and_register_candidates(&candidates)
    }

    /// Discovers `.clap` bundles (via `discover_clap_plugins_in`) and on Linux also probes
    /// non-symlink `.so` CLAP plugin shared objects inside explicit, **trusted** `search_dirs`.
    ///
    /// # Security
    /// Probing a shared object calls `dlopen`, which executes its native library constructors.
    /// Callers MUST only pass explicit, trusted plugin directories.
    ///
    /// When multiple binaries expose the same CLAP plugin ID, the first cataloged entry is kept
    /// and subsequent conflicting binaries are recorded in [`Self::duplicate_plugin_ids`] rather
    /// than silently overwriting the catalog entry.
    pub fn discover_plugins_in_dirs(
        &mut self,
        search_dirs: &[PathBuf],
    ) -> Vec<DiscoveredClapPlugin> {
        let candidates = discover_clap_plugins_in(search_dirs);
        #[cfg(target_os = "linux")]
        let candidates = {
            let mut candidates = candidates;
            let mut seen_canon: HashSet<PathBuf> = candidates
                .iter()
                .filter_map(|p| foundation::path::canonicalize(p).ok())
                .collect();
            let mut visited_dirs = HashSet::new();
            for dir in search_dirs {
                collect_linux_so_plugins(
                    dir,
                    0,
                    &mut visited_dirs,
                    &mut seen_canon,
                    &mut candidates,
                );
            }
            candidates.sort();
            candidates
        };
        self.probe_and_register_candidates(&candidates)
    }

    /// Explicitly probes and registers a trusted `.clap` or `.so` plugin file in the catalog.
    ///
    /// Returns an error if a different binary path is already registered under the same CLAP
    /// plugin ID (preventing silent overwrite).
    pub fn register_plugin_path(&mut self, path: &Path) -> Result<DiscoveredClapPlugin, String> {
        let instance = ClapPluginInstance::load(path).map_err(|e| e.to_string())?;
        let id = instance.identity().id.clone();
        if let Some(existing) = self.catalog.get(&id) {
            let existing_canon =
                foundation::path::canonicalize(&existing.path).unwrap_or_else(|_| existing.path.clone());
            let new_canon = foundation::path::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if existing_canon == new_canon {
                return Ok(existing.clone());
            }
            return Err(format!(
                "duplicate CLAP plugin id '{id}' (already registered from {}, refusing {})",
                existing.path.display(),
                path.display()
            ));
        }
        let entry = DiscoveredClapPlugin {
            path: path.to_path_buf(),
            identity: instance.identity().clone(),
            params: instance.params().to_vec(),
        };
        self.catalog.insert(id, entry.clone());
        Ok(entry)
    }

    fn probe_and_register_candidates(
        &mut self,
        candidates: &[PathBuf],
    ) -> Vec<DiscoveredClapPlugin> {
        let mut discovered = Vec::new();
        for path in candidates {
            let Ok(instance) = ClapPluginInstance::load(path) else {
                continue;
            };
            let id = instance.identity().id.clone();
            if let Some(existing) = self.catalog.get(&id) {
                let existing_canon =
                    foundation::path::canonicalize(&existing.path).unwrap_or_else(|_| existing.path.clone());
                let new_canon = foundation::path::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                if existing_canon != new_canon {
                    let dup = (id, path.clone());
                    if !self.duplicate_plugin_ids.contains(&dup) {
                        self.duplicate_plugin_ids.push(dup);
                    }
                }
                continue;
            }
            let entry = DiscoveredClapPlugin {
                path: path.clone(),
                identity: instance.identity().clone(),
                params: instance.params().to_vec(),
            };
            self.catalog.insert(id, entry.clone());
            discovered.push(entry);
        }
        discovered
    }

    /// Appends a cataloged CLAP plugin to a take or MIDI track's insert chain (v2),
    /// optionally configuring initial parameter values and sample-exact automation events.
    pub fn push_insert(
        &mut self,
        track_name: &str,
        plugin_id: &str,
        param_overrides: &[(u32, f64)],
        events: Vec<Event>,
    ) -> Result<(), String> {
        let entry = self
            .catalog
            .get(plugin_id)
            .ok_or_else(|| format!("CLAP plugin '{plugin_id}' not found in workspace catalog"))?
            .clone();
        let mut instance = ClapPluginInstance::load(&entry.path).map_err(|e| e.to_string())?;
        for &(param_id, value) in param_overrides {
            instance
                .set_param_value(param_id, value)
                .map_err(|e| e.to_string())?;
        }
        instance.flush_params().map_err(|e| e.to_string())?;
        let state = Arc::<[u8]>::from(instance.save_state().map_err(|e| e.to_string())?);
        let id = instance.identity().id.clone();
        let version = instance.identity().version.clone();
        self.project_mut()?
            .push_insert(track_name, instance, events.clone())?;
        let insert = DawInsertRecord {
            track: track_name.to_string(),
            id,
            version,
            events,
            state,
        };
        let index = self.arrangement.inserts.len();
        self.arrangement.inserts.push(insert.clone());
        self.record_edit_step(DawEditStep::PushInsert { index, insert });
        self.invalidate_render();
        Ok(())
    }

    /// Detaches all CLAP inserts from the project.
    pub fn detach_inserts(&mut self) {
        self.playback = None;
        // Snapshotting a valid in-memory project only fails past the save size
        // limit. The inserts then stay attached rather than being half removed.
        if let Ok(project) = self.project_mut() {
            project.detach();
            if !self.arrangement.inserts.is_empty() {
                let removed = std::mem::take(&mut self.arrangement.inserts);
                self.record_edit_step(DawEditStep::DetachInserts { removed });
            }
            self.invalidate_render();
        }
    }

    /// Plugin binaries for every insert, in `Project::inserts()` order.
    pub(super) fn capture_inserts(&self) -> Result<RenderInserts, String> {
        let paths = self.project
            .inserts()
            .map(|(_track, plugin_id)| {
                self.catalog
                    .get(plugin_id)
                    .map(|entry| entry.path.clone())
                    .ok_or_else(|| {
                        format!(
                            "missing discovered CLAP plugin '{plugin_id}' required to bounce this project"
                        )
                    })
            })
            .collect::<Result<_, _>>()?;
        Ok(RenderInserts { paths })
    }
}

/// Loads fresh plugin instances and renders every stem plus the master.
pub(crate) fn render_song(project: &Project, inserts: RenderInserts) -> Result<Bounce, String> {
    let instances = inserts
        .paths
        .iter()
        .map(|path| ClapPluginInstance::load(path).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    project.bounce_chain(instances)
}

#[cfg(target_os = "linux")]
fn collect_linux_so_plugins(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_canon: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DISCOVERY_DEPTH {
        return;
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return;
    }
    let Ok(canon_dir) = foundation::path::canonicalize(dir) else {
        return;
    };
    if !canon_dir.is_dir() || !visited_dirs.insert(canon_dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();
    for entry in entries {
        let Ok(meta) = fs::symlink_metadata(&entry) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if entry.extension().and_then(|e| e.to_str()) == Some("so") && meta.is_file() {
            let real = foundation::path::canonicalize(&entry).unwrap_or_else(|_| entry.clone());
            if seen_canon.insert(real) {
                out.push(entry);
            }
        } else if meta.is_dir() {
            collect_linux_so_plugins(&entry, depth + 1, visited_dirs, seen_canon, out);
        }
    }
}
