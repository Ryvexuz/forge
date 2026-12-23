//! Inspection of an existing USD stage or the tracked default fixture.

use crate::{DesktopStudioApp, dcc_stage, modes_ui::resolve_forge_and_repo_roots};
use std::path::PathBuf;

impl DesktopStudioApp {
    /// Inspects the currently loaded USD stage, or the tracked Forge fixture (`transforms.usda`).
    pub fn dcc_stage_inspect_default_usd(
        &mut self,
    ) -> Result<dcc_stage::UsdStageInspection, String> {
        let existing = self
            .workspace
            .interactive
            .dcc
            .session()
            .and_then(|s| s.state.usd_stage_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let usd_path = if let Some(path) = existing {
            path
        } else {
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
