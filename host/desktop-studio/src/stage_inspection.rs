//! Inspection of an existing USD stage or the tracked default fixture.

use crate::{DesktopStudioApp, dcc_stage, modes_ui::resolve_forge_and_repo_roots};
use std::path::Path;

impl DesktopStudioApp {
    /// Inspects the named stage. Only an unnamed stage uses the tracked sample.
    pub fn dcc_stage_inspect_default_usd(
        &mut self,
    ) -> Result<dcc_stage::UsdStageInspection, String> {
        let session = self.dcc_stage_session()?;
        if let Some(path) = session.state.usd_stage_path.clone() {
            session.confirm_named_usd().map_err(|e| e.to_string())?;
            let backend = session.state.usd_backend_preference;
            let time = session.state.usd_time_code;
            return self.dcc_stage_inspect_usd(Path::new(&path), backend, time);
        }
        let usd_path = {
            let forge_root = resolve_forge_and_repo_roots()
                .map(|(forge, _)| forge)
                .ok_or_else(|| "unable to locate forge root for USD fixture".to_owned())?;
            let primary = forge_root.join("core/scene/tests/fixtures/usd/transforms.usda");
            if primary.is_file() {
                primary
            } else {
                let alt = forge_root.join("core/scene/tests/fixtures/usd/hierarchy.usda");
                if alt.is_file() {
                    alt
                } else {
                    return Err(
                        "no tracked USD fixture found in core/scene/tests/fixtures/usd".to_owned(),
                    );
                }
            }
        };
        self.dcc_stage_inspect_usd(&usd_path, None, None)
    }
}
