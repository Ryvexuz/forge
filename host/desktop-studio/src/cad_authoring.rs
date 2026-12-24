//! Creating and editing the CAD part open in Studio.
//!
//! A part comes from an [`OcctBrepPreset`] sized by the CAD panel. Its named dimensions can then
//! be edited, undone and redone until it is closed. Every action works on the one open
//! [`CadWorkspace`], so exports, FEM and the saved project all see the edited part.
//!
//! An action that fails returns an error and changes nothing. All of them except closing need the
//! native OCCT library and say so when it is missing.

use crate::DesktopStudioApp;
use crate::cad_workspace::{ActiveCadPart, CadDimension, CadWorkspace, OcctBrepPreset};
use crate::project_lifecycle::StudioDoc;
use crate::studio_shell::StudioMode;

/// The open part itself is `DesktopStudioApp::cad_part`, and its undo history is part of it.
#[derive(Debug, Default)]
pub(crate) struct State {}

const NO_PART: &str = "no CAD part is open";

/// Status line for a finished CAD FEM run, marked as approximate.
///
/// The solver uses a voxel mesh. That is good enough to compare designs and for displacement, but
/// not to judge peak surface stress. The mark comes first because panels cut long status lines.
pub fn approximate_fem_status(status: &str) -> String {
    if status.contains("approximate") {
        return status.to_owned();
    }
    let detail = status.strip_prefix("Live CAD FEM ").unwrap_or(status);
    format!("approximate FEM {detail}")
}

impl DesktopStudioApp {
    /// Opens a new part built from `preset` with the CAD panel's dimensions and fillet radius.
    ///
    /// Refuses while another part is open, so unsaved edits are never replaced silently.
    pub fn create_cad_part(&mut self, preset: OcctBrepPreset) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        if let Some(open) = self.active_cad_part() {
            return Err(format!(
                "CAD part `{}` is already open; close it first",
                open.part_id()
            ));
        }
        let part = CadWorkspace::from_occt_brep_preset(preset, &self.workspace.interactive.cad)?;
        let volume_mm3 = part.mass_properties()?.volume_mm3;
        self.set_cad_workspace(part);
        self.note_cad_part_change(None);
        self.workspace.switch_mode(StudioMode::Cad);
        self.mode_status = format!("CAD new {}: {volume_mm3:.0} mm3", preset.name());
        Ok(())
    }

    /// The named dimensions of the open part. Works without OCCT.
    pub fn cad_part_dimensions(&self) -> Result<Vec<CadDimension>, String> {
        self.active_cad_part()
            .map(ActiveCadPart::named_dimensions)
            .ok_or_else(|| NO_PART.to_owned())
    }

    /// Sets the dimension `key` (see [`CadDimension::key`]) of the open part.
    pub fn edit_cad_part_dimension(&mut self, key: &str, value_mm: f64) -> Result<(), String> {
        let before = self
            .change_cad_part(true, |part| part.edit_named_dimension(key, value_mm))?
            .value_mm;
        self.mode_status = format!("CAD {key}: {before:.3} -> {value_mm:.3} mm");
        Ok(())
    }

    /// Reverts the latest edit of the open part.
    pub fn undo_cad_part(&mut self) -> Result<(), String> {
        self.change_cad_part(false, CadWorkspace::undo)?;
        self.mode_status = "CAD undo".to_owned();
        Ok(())
    }

    /// Applies the latest undone edit of the open part again.
    pub fn redo_cad_part(&mut self) -> Result<(), String> {
        self.change_cad_part(false, CadWorkspace::redo)?;
        self.mode_status = "CAD redo".to_owned();
        Ok(())
    }

    /// Closes the open part. The saved project keeps its copy until the next save.
    pub fn close_cad_part(&mut self) -> Result<(), String> {
        let part_id = self.active_cad_part().ok_or(NO_PART)?.part_id().to_owned();
        let unsaved = self.dirty_documents().contains(&StudioDoc::Cad);
        self.set_active_cad_part(None);
        self.note_cad_part_change(None);
        let note = if unsaved { " (unsaved)" } else { "" };
        self.mode_status = format!("CAD closed {part_id}{note}");
        Ok(())
    }

    /// Runs `cad_live_fem` on the open part and marks the status line as approximate.
    ///
    /// `args` are the verb's own: `fix=side`, `side=fx:fy:fz` in newtons and `cells=n`.
    pub fn run_cad_part_fem(
        &mut self,
        name: &str,
        material: &str,
        args: &[&str],
    ) -> Result<String, String> {
        let mut tokens = vec!["cad_live_fem", name, material];
        tokens.extend(args);
        let reply = self.live_command(&tokens)?;
        self.mode_status = approximate_fem_status(&self.mode_status);
        Ok(reply)
    }

    /// Evaluate a deferred document on this thread, but keep it deferred if
    /// producing or publishing the file fails. A live part is only borrowed,
    /// so exporting cannot reset its undo stack or invalidate its viewport.
    pub(crate) fn with_cad_part_for_export<T>(
        &mut self,
        export: impl FnOnce(&CadWorkspace) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        match self.active_cad_part().ok_or(NO_PART)? {
            ActiveCadPart::Live(part) => export(part),
            ActiveCadPart::Deferred(part) => {
                let live = part.upgrade_to_live()?;
                let published = export(&live)?;
                self.set_cad_workspace(live);
                Ok(published)
            }
        }
    }

    /// Use one commit point for API, command and window edits. Failed or
    /// unchanged operations keep deferred parts deferred and retain the mesh.
    fn change_cad_part<T>(
        &mut self,
        branches: bool,
        apply: impl FnOnce(&mut CadWorkspace) -> Result<T, String>,
    ) -> Result<T, String> {
        let part = self.cad_part.as_mut().ok_or(NO_PART)?;
        let cursor = part.history().cursor();
        let revision = part.revision();
        let result = match part {
            ActiveCadPart::Live(workspace) => apply(workspace)?,
            ActiveCadPart::Deferred(deferred) => {
                let mut candidate = deferred.upgrade_to_live()?;
                let result = apply(&mut candidate)?;
                if candidate.revision() != revision {
                    *part = ActiveCadPart::live(candidate);
                }
                result
            }
        };
        if part.revision() != revision {
            self.note_cad_part_change(branches.then_some(cursor));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;
    use crate::cad_workspace::{DeferredCadPart, is_occt_available};
    use brep_kernel::occt_native::OcctShape;
    use std::{fs, path::PathBuf};

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            Self(crate::scratch::create_dir(std::env::temp_dir(), "cad-step"))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn deferred(text: &str) -> ActiveCadPart {
        let part = DeferredCadPart::from_pcad_str("restored", None, text, 0.1, 0.3).unwrap();
        ActiveCadPart::deferred(part)
    }

    #[test]
    fn rejected_edit_and_exact_noop_keep_the_preview_allocation() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        let preset = OcctBrepPreset::ChamferedBlock;
        app.create_cad_part(preset).unwrap();
        app.load_occt_brep_cad_to_visbuffer(preset).unwrap();
        let allocation = |app: &DesktopStudioApp| {
            let cache = app.cached_occt_cad_vis_mesh.as_ref().unwrap();
            assert!(!cache.mesh.positions.is_empty());
            cache.mesh.positions.as_ptr()
        };
        let before = allocation(&app);
        let h = app
            .cad_part_dimensions()
            .unwrap()
            .into_iter()
            .find(|d| d.key == "h")
            .unwrap()
            .value_mm;
        assert!(app.edit_cad_part_dimension("h", -1.).is_err());
        assert_eq!(allocation(&app), before);
        app.edit_cad_part_dimension("h", h).unwrap();
        assert_eq!(allocation(&app), before);
        app.edit_cad_part_dimension("h", h + 5.).unwrap();
        assert!(app.cached_occt_cad_vis_mesh.is_none());
    }

    #[test]
    fn rejected_create_only_export_preserves_deferred_part_and_retry() {
        let dir = Folder::new();
        let original = dir.0.join("original.step");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
        app.export_cad_part_step_to_path(&original, false, false)
            .unwrap();
        let old = fs::read(&original).unwrap();
        app.edit_cad_part_dimension("h", 67.0).unwrap();
        let part = app.cad_workspace().unwrap();
        let volume = part.mass_properties().unwrap().volume_mm3;
        let text = part.save_pcad_string().unwrap();
        app.set_active_cad_part(Some(deferred(&text)));
        let digest = app.active_cad_part().unwrap().state_digest().unwrap();
        let status = app.mode_status.clone();
        for target in [
            original.clone(),
            dir.0.join("missing").join("part.step"),
            dir.0.join(format!("{}.step", "x".repeat(300))),
        ] {
            let err = app
                .export_cad_part_step_to_path(&target, false, false)
                .unwrap_err();
            assert!(
                err.contains(&target.parent().unwrap().display().to_string()),
                "{err}"
            );
            let unchanged = app.active_cad_part().unwrap();
            assert!(unchanged.as_deferred().is_some(), "{err}");
            assert_eq!(unchanged.state_digest().unwrap(), digest);
            assert_eq!(app.mode_status, status);
            assert_eq!(app.last_step_export_path.as_ref(), Some(&original));
            assert_eq!(fs::read(&original).unwrap(), old);
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
        // The DXF control evaluates the same deferred part. Its failed
        // write must also leave the document available for a later retry.
        let occupied = dir.0.join("drawing.dxf");
        fs::write(&occupied, b"other drawing").unwrap();
        let error = app
            .export_cad_part_dxf_to_path(&occupied, false, false)
            .unwrap_err();
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert_eq!(fs::read(occupied).unwrap(), b"other drawing");
        assert!(app.active_cad_part().unwrap().as_deferred().is_some());
        assert_eq!(app.mode_status, status);
        assert_eq!(app.last_step_export_path.as_ref(), Some(&original));
        let retry = dir.0.join("changed part.stp");
        app.export_cad_part_step_to_path(&retry, false, false)
            .unwrap();
        let solid = OcctShape::from_step_file(&retry, true).unwrap();
        let actual = solid.shape.mass_properties().unwrap().volume_mm3;
        assert!((actual - volume).abs() <= 1e-6 * volume);
        assert_eq!(app.last_step_export_path, Some(retry));
        assert!(app.mode_status.starts_with("STEP restored "));
        assert_eq!(app.cad_workspace().unwrap().state_digest().unwrap(), digest);
        app.undo_cad_part().unwrap();
        assert_ne!(
            app.cad_workspace()
                .unwrap()
                .mass_properties()
                .unwrap()
                .volume_mm3,
            volume
        );
        assert_eq!(fs::read(original).unwrap(), old);
    }

    #[cfg(unix)]
    #[test]
    fn create_only_export_leaves_a_dangling_link_alone() {
        let dir = Folder::new();
        let path = dir.0.join("linked.step");
        let outside = dir.0.join("nonexistent");
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
        let status = app.mode_status.clone();
        let err = app
            .export_cad_part_step_to_path(&path, false, false)
            .unwrap_err();
        assert!(err.contains("refusing to overwrite"), "{err}");
        assert_eq!(app.mode_status, status);
        assert!(app.last_step_export_path.is_none());
        assert_eq!(path.read_link().unwrap(), outside);
        assert!(!outside.exists());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn absent_or_hidden_part_never_falls_back_to_a_preset() {
        let dir = Folder::new();
        let target = dir.0.join("hidden.step");
        let mut app = DesktopStudioApp::new_cpu_preview();
        assert_eq!(
            app.export_cad_part_step_to_path(&target, false, false)
                .unwrap_err(),
            NO_PART
        );
        app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
        let digest = app.cad_workspace().unwrap().state_digest().unwrap();
        app.run_script_text("switch_mode cad\nstudy_new").unwrap();
        assert!(app.showing_study());
        let status = app.mode_status.clone();
        let err = app
            .export_cad_part_step_to_path(&target, false, false)
            .unwrap_err();
        assert!(err.contains("Study CAM"), "{err}");
        assert_eq!(app.cad_workspace().unwrap().state_digest().unwrap(), digest);
        assert_eq!(app.mode_status, status);
        assert!(app.last_step_export_path.is_none());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn deferred_export_requires_occt_in_the_export_process() {
        const PCAD: &str = "FORGE_TEST_DEFERRED_STEP_PCAD";
        if let Some(input) = std::env::var_os(PCAD) {
            assert!(!is_occt_available());
            let part = deferred(&fs::read_to_string(&input).unwrap());
            let digest = part.state_digest().unwrap();
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.set_active_cad_part(Some(part));
            let target = PathBuf::from(input).with_extension("step");
            let status = app.mode_status.clone();
            let err = app
                .export_cad_part_step_to_path(&target, false, false)
                .unwrap_err();
            assert!(err.contains("requires the native OCCT library"), "{err}");
            assert!(app.last_step_export_path.is_none());
            assert_eq!(app.mode_status, status);
            let part = app.active_cad_part().unwrap();
            assert!(part.as_deferred().is_some());
            assert_eq!(part.state_digest().unwrap(), digest);
            assert!(!target.exists());
            println!("DEFERRED_STEP_REFUSED");
            return;
        }
        // The native bridge loader caches its first lookup in a process.
        let dir = Folder::new();
        let input = dir.0.join("part.pcad");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.create_cad_part(OcctBrepPreset::FilletedLBracket)
            .unwrap();
        fs::write(
            &input,
            app.cad_workspace().unwrap().save_pcad_string().unwrap(),
        )
        .unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!(
                    "{}::deferred_export_requires_occt_in_the_export_process",
                    module_path!().split_once("::").unwrap().1
                ),
                "--nocapture",
            ])
            .env(PCAD, &input)
            .env("FORGE_OCCT_DIR", dir.0.join("missing_sdk"))
            .env("FORGE_OCCT_BRIDGE_DIR", dir.0.join("missing_bridge"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("DEFERRED_STEP_REFUSED"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}
