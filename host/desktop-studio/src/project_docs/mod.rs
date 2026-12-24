//! Unified project-document persistence for Studio workspaces inside
//! `StudioSessionData::studio_docs` (`BSSESSION 6`).
//!
//! Each studio document module implements a two-phase atomic contract:
//! - `capture`: serializes live studio state into a deterministic UTF-8 payload
//!   (returning `Ok(None)` when the studio is untouched at fresh default state).
//! - `prepare`: purely parses and fail-closed validates a payload without
//!   mutating [`DesktopStudioApp`].
//! - `install` / `reset`: infallibly installs validated state (or resets to
//!   defaults when the document key is absent from the loaded project).
//!
//! The tenth document, `artifact_index`, follows the same contract but lists
//! the project's files instead of holding a studio's state.

pub mod artifact_index;
pub mod audio_daw;
pub mod cad_part;
pub mod dcc_stage;
pub mod dev_workspace;
pub mod eda_board;
pub mod geo_scene;
pub mod image_doc;
pub mod media_ws;
pub(crate) mod portable;
pub mod sim_analysis;

use crate::{DesktopStudioApp, agent_studio_tools::access::FilePolicy, session::StudioSessionData};
use std::path::Path;

/// Canonical `StudioSessionData::studio_docs` keys owned by the managed studio
/// document modules (IW1-B plus the IW5 Audio and Geo documents).
pub const MANAGED_DOC_KEYS: &[&str] = &[
    image_doc::DOC_KEY,
    cad_part::DOC_KEY,
    dcc_stage::DOC_KEY,
    media_ws::DOC_KEY,
    sim_analysis::DOC_KEY,
    dev_workspace::DOC_KEY,
    eda_board::DOC_KEY,
    audio_daw::DOC_KEY,
    geo_scene::DOC_KEY,
];

/// Every document this module saves in a project: the studio documents in
/// [`MANAGED_DOC_KEYS`] plus the project-wide artifact index.
pub const PROJECT_DOC_KEYS: &[&str] = &[
    image_doc::DOC_KEY,
    cad_part::DOC_KEY,
    dcc_stage::DOC_KEY,
    media_ws::DOC_KEY,
    sim_analysis::DOC_KEY,
    dev_workspace::DOC_KEY,
    eda_board::DOC_KEY,
    audio_daw::DOC_KEY,
    geo_scene::DOC_KEY,
    artifact_index::DOC_KEY,
];

/// Fully validated studio documents ready for infallible installation into
/// [`DesktopStudioApp`] after all session checks succeed.
pub struct PreparedProjectDocs {
    pub image_doc: Option<image_doc::PreparedImageDoc>,
    pub cad_part: Option<cad_part::PreparedCadPart>,
    pub dcc_stage: Option<dcc_stage::PreparedDccStage>,
    pub media_ws: Option<media_ws::PreparedMediaWs>,
    pub sim_analysis: Option<sim_analysis::PreparedSimAnalysis>,
    pub dev_workspace: Option<dev_workspace::PreparedDevWorkspace>,
    pub eda_board: Option<eda_board::PreparedEdaBoard>,
    pub audio_daw: Option<audio_daw::PreparedAudioDaw>,
    pub geo_scene: Option<geo_scene::PreparedGeoScene>,
    pub artifact_index: Option<artifact_index::PreparedArtifactIndex>,
}

impl PreparedProjectDocs {
    /// Returns `true` when at least one project document is present.
    #[must_use]
    pub fn any_present(&self) -> bool {
        self.image_doc.is_some()
            || self.cad_part.is_some()
            || self.dcc_stage.is_some()
            || self.media_ws.is_some()
            || self.sim_analysis.is_some()
            || self.dev_workspace.is_some()
            || self.eda_board.is_some()
            || self.audio_daw.is_some()
            || self.geo_scene.is_some()
            || self.artifact_index.is_some()
    }
}

/// Captures all 9 managed studio documents and the artifact index from `app`
/// into `data.studio_docs`,
/// preserving any unmanaged entries (e.g. `daw`, `study`, `motor`) and enforcing
/// `StudioSessionData::set_studio_doc` count and byte limits.
///
/// If a managed studio is at its unedited default state (`Ok(None)`), any stale
/// entry under its key is removed so previously saved docs do not resurrect
/// after being cleared/disabled.
pub fn capture_all(app: &DesktopStudioApp, data: &mut StudioSessionData) -> Result<(), String> {
    capture_all_to(app, data, None)
}

pub(crate) fn capture_all_to(
    app: &DesktopStudioApp,
    data: &mut StudioSessionData,
    destination: Option<&Path>,
) -> Result<(), String> {
    // Capture everything before editing the caller's snapshot. A replacement
    // can free a slot or space needed by a different document captured earlier.
    let separate = destination.is_some_and(crate::session::archive::selected);
    let changes = [
        (
            image_doc::DOC_KEY,
            if separate {
                image_doc::capture_archive(app)?
            } else {
                image_doc::capture(app)?
            },
        ),
        (cad_part::DOC_KEY, cad_part::capture(app)?),
        (dcc_stage::DOC_KEY, dcc_stage::capture_to(app, destination)?),
        (media_ws::DOC_KEY, media_ws::capture_to(app, destination)?),
        (sim_analysis::DOC_KEY, sim_analysis::capture(app)?),
        (dev_workspace::DOC_KEY, dev_workspace::capture(app)?),
        (eda_board::DOC_KEY, eda_board::capture(app)?),
        (
            audio_daw::DOC_KEY,
            if separate {
                audio_daw::capture_archive(app)?
            } else {
                audio_daw::capture(app)?
            },
        ),
        (geo_scene::DOC_KEY, geo_scene::capture(app)?),
        (artifact_index::DOC_KEY, artifact_index::capture(app)?),
    ];
    let kept = data
        .studio_docs()
        .filter(|(key, _)| !PROJECT_DOC_KEYS.contains(key))
        .map(|(name, text)| (name, text.len()));
    let incoming = changes
        .iter()
        .filter_map(|(name, value)| value.as_ref().map(|v| (*name, v.len())));
    let mut count = 0;
    let mut bytes = 0;
    for (name, size) in kept.chain(incoming) {
        count += 1;
        if separate {
            crate::session::archive::check_document(name, size)?;
        } else {
            bytes += size;
        }
    }
    crate::session::check_studio_doc_budget(count, bytes)?;
    data.separate_members = separate;
    for (key, value) in changes {
        if let Some(text) = value {
            data.studio_docs.insert(key.to_owned(), text);
        } else {
            data.remove_studio_doc(key);
        }
    }
    Ok(())
}

/// Check the embedded documents of a prospective recovery copy. Validate the
/// three documents with external dependencies separately so merely listing
/// recovery options never opens a linked file or starts the native CAD kernel.
pub(crate) fn validate_embedded(mut data: StudioSessionData) -> Result<(), String> {
    if let Some(payload) = data.remove_studio_doc(cad_part::DOC_KEY) {
        cad_part::prepare_with_occt(&payload, false)?;
    }
    if let Some(payload) = data.remove_studio_doc(dcc_stage::DOC_KEY) {
        dcc_stage::parse_state(&payload)?;
    }
    if let Some(payload) = data.remove_studio_doc(media_ws::DOC_KEY) {
        media_ws::parse_document(&payload)?;
    }
    prepare_all(&data).map(drop)
}

/// Pure, fail-closed parse and validation of every managed studio document
/// present in `data`. Performs zero mutation of [`DesktopStudioApp`].
pub fn prepare_all(data: &StudioSessionData) -> Result<PreparedProjectDocs, String> {
    prepare_all_in(data, Path::new("."), None)
}

pub(crate) fn prepare_all_in(
    data: &StudioSessionData,
    project_dir: &Path,
    policy: Option<&FilePolicy>,
) -> Result<PreparedProjectDocs, String> {
    let artifact_index = data
        .studio_doc(artifact_index::DOC_KEY)
        .map(artifact_index::prepare)
        .transpose()
        .map_err(|e| {
            format!(
                "project document '{}' invalid: {e}",
                artifact_index::DOC_KEY
            )
        })?;
    if let (Some(index), Some(policy)) = (&artifact_index, policy) {
        index.index().check_paths(project_dir, policy)?;
    }
    let image_doc = data
        .studio_doc(image_doc::DOC_KEY)
        .map(if data.separate_members {
            image_doc::prepare_archive
        } else {
            image_doc::prepare
        })
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", image_doc::DOC_KEY))?;
    let cad_part = data
        .studio_doc(cad_part::DOC_KEY)
        .map(cad_part::prepare)
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", cad_part::DOC_KEY))?;
    let dcc_stage = data
        .studio_doc(dcc_stage::DOC_KEY)
        .map(|payload| {
            dcc_stage::prepare_in(
                payload,
                project_dir,
                policy,
                artifact_index.as_ref().map(|prepared| prepared.index()),
            )
        })
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", dcc_stage::DOC_KEY))?;
    let media_ws = data
        .studio_doc(media_ws::DOC_KEY)
        .map(|payload| match policy.cloned() {
            Some(policy) => {
                media_ws::prepare_with_check(payload, project_dir, move |path| policy.check(path))
            }
            None => media_ws::prepare_in(payload, project_dir),
        })
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", media_ws::DOC_KEY))?;
    let sim_analysis = data
        .studio_doc(sim_analysis::DOC_KEY)
        .map(sim_analysis::prepare)
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", sim_analysis::DOC_KEY))?;
    let dev_workspace = data
        .studio_doc(dev_workspace::DOC_KEY)
        .map(dev_workspace::prepare)
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", dev_workspace::DOC_KEY))?;
    let eda_board = data
        .studio_doc(eda_board::DOC_KEY)
        .map(eda_board::prepare)
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", eda_board::DOC_KEY))?;
    let audio_daw = data
        .studio_doc(audio_daw::DOC_KEY)
        .map(if data.separate_members {
            audio_daw::prepare_archive
        } else {
            audio_daw::prepare
        })
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", audio_daw::DOC_KEY))?;
    let geo_scene = data
        .studio_doc(geo_scene::DOC_KEY)
        .map(geo_scene::prepare)
        .transpose()
        .map_err(|e| format!("project document '{}' invalid: {e}", geo_scene::DOC_KEY))?;
    Ok(PreparedProjectDocs {
        image_doc,
        cad_part,
        dcc_stage,
        media_ws,
        sim_analysis,
        dev_workspace,
        eda_board,
        audio_daw,
        geo_scene,
        artifact_index,
    })
}

/// Infallibly installs all prepared studio documents into `app`, resetting any
/// managed studio whose key was absent from the loaded project.
pub fn install_all(app: &mut DesktopStudioApp, prepared: PreparedProjectDocs) {
    match prepared.image_doc {
        Some(doc) => image_doc::install(app, doc),
        None => image_doc::reset(app),
    }
    match prepared.cad_part {
        Some(part) => cad_part::install(app, part),
        None => cad_part::reset(app),
    }
    match prepared.dcc_stage {
        Some(stage) => dcc_stage::install(app, stage),
        None => dcc_stage::reset(app),
    }
    match prepared.media_ws {
        Some(ws) => media_ws::install(app, ws),
        None => media_ws::reset(app),
    }
    match prepared.sim_analysis {
        Some(sim) => sim_analysis::install(app, sim),
        None => sim_analysis::reset(app),
    }
    match prepared.dev_workspace {
        Some(dev) => dev_workspace::install(app, dev),
        None => dev_workspace::reset(app),
    }
    match prepared.eda_board {
        Some(board) => eda_board::install(app, board),
        None => eda_board::reset(app),
    }
    match prepared.audio_daw {
        Some(audio) => audio_daw::install(app, audio),
        None => reset_audio_keeping_session_fields(app),
    }
    match prepared.geo_scene {
        Some(geo) => geo_scene::install(app, geo),
        None => reset_geo_keeping_session_fields(app),
    }
    match prepared.artifact_index {
        // This can only fail when the previous project's documents leave no
        // room. A load replaces that whole table with the new project's right
        // after this, index included, so the failure has no effect.
        Some(index) => drop(artifact_index::install(app, index)),
        None => artifact_index::reset(app),
    }
}

/// Without an `audio_daw` document the step pattern fields already applied
/// from the `BSSESSION` header (tempo, stereo flag, steps, mutes, gains and
/// master FX) are the project's pattern, so only the rest of the Audio
/// Studio state (selected track, playback, DAW v2 workspace) is reset.
fn reset_audio_keeping_session_fields(app: &mut DesktopStudioApp) {
    let session = &app.workspace.interactive.audio;
    let (bpm, stereo_export, steps, track_muted, track_gain, master_fx) = (
        session.bpm,
        session.stereo_export,
        session.steps,
        session.track_muted,
        session.track_gain,
        session.master_fx,
    );
    audio_daw::reset(app);
    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = bpm;
    audio.stereo_export = stereo_export;
    audio.steps = steps;
    audio.track_muted = track_muted;
    audio.track_gain = track_gain;
    audio.master_fx = master_fx;
}

/// Without a `geo_scene` document the preset and elevation scale applied from
/// the `BSSESSION` header are kept; the seed, last-import telemetry and layer
/// metadata return to their defaults.
fn reset_geo_keeping_session_fields(app: &mut DesktopStudioApp) {
    let session = &app.workspace.interactive.geo;
    let (preset_idx, elevation_scale, loaded_dem_name) = (
        session.preset_idx,
        session.elevation_scale,
        session.loaded_dem_name.clone(),
    );
    geo_scene::reset(app);
    let geo = &mut app.workspace.interactive.geo;
    geo.preset_idx = preset_idx;
    geo.elevation_scale = elevation_scale;
    geo.loaded_dem_name = loaded_dem_name;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopStudioApp;

    #[test]
    fn default_app_captures_no_managed_docs() {
        let app = DesktopStudioApp::new_cpu_preview();
        let data = app.capture_project().expect("capture default project");
        for key in PROJECT_DOC_KEYS {
            assert_eq!(
                data.studio_doc(key),
                None,
                "default app should not emit managed doc '{key}'"
            );
        }
    }

    #[test]
    fn project_docs_are_the_managed_docs_plus_the_artifact_index() {
        let (last, studios) = PROJECT_DOC_KEYS.split_last().unwrap();
        assert_eq!(studios, MANAGED_DOC_KEYS);
        assert_eq!(*last, artifact_index::DOC_KEY);
        assert!(
            PROJECT_DOC_KEYS
                .iter()
                .all(|key| crate::session::valid_doc_name(key))
        );
        let unique: std::collections::BTreeSet<_> = PROJECT_DOC_KEYS.iter().collect();
        assert_eq!(unique.len(), PROJECT_DOC_KEYS.len());
    }

    #[test]
    fn unmanaged_docs_are_preserved_across_capture_all() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.set_project_doc("daw", "tracks=4".into()).unwrap();
        let data = app.capture_project().expect("capture project");
        assert_eq!(data.studio_doc("daw"), Some("tracks=4"));
        for key in PROJECT_DOC_KEYS {
            assert_eq!(data.studio_doc(key), None);
        }
    }
}
