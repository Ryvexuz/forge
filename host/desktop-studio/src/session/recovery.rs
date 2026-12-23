//! Interrupted interactive sessions leave a numbered project next to the
//! original. Starting another session never adopts an old recovery slot.
use super::{StudioSessionData, storage};
use crate::DesktopStudioApp;
use foundation::sha256::sha256;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub struct Recovery {
    project: PathBuf,
    copy: Option<(PathBuf, [u8; 32])>,
    next: Option<Instant>,
    pending: bool,
    /// The last mesh reported as too large for the recovery copy.
    omitted_mesh: Option<String>,
}

impl DesktopStudioApp {
    pub(crate) fn run_startup_preset(&mut self) -> Result<(), String> {
        // The Image preset adds a brush dab to a zero-stroke canvas.
        if self.cli_session_input.is_none() && !self.model_visible && self.graph_draft.is_none() {
            self.run_active_preset()?;
        }
        Ok(())
    }
}

impl Recovery {
    pub fn new(project: &Path) -> Self {
        Self {
            project: project.to_owned(),
            copy: None,
            next: None,
            pending: false,
            omitted_mesh: None,
        }
    }

    /// The project this recovery copy protects.
    pub fn project(&self) -> &Path {
        &self.project
    }

    pub fn path(&self) -> Option<&Path> {
        self.copy.as_ref().map(|(path, _)| path.as_path())
    }

    fn slot(&self, index: u16) -> PathBuf {
        let mut name = self.project.as_os_str().to_owned();
        name.push(format!(".recovery-{index:03}.bssession"));
        PathBuf::from(name)
    }

    pub(crate) fn previous(&self) -> Option<PathBuf> {
        let parent = self
            .project
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let prefix = format!("{}.recovery-", self.project.file_name()?.to_str()?);
        let mut latest = None;
        for entry in fs::read_dir(parent).ok()? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(index) = name
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .and_then(|s| s.strip_suffix(".bssession"))
            else {
                continue;
            };
            if index.len() != 3 || !index.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_file()
                && let Ok(modified) = meta.modified()
            {
                latest = latest.max(Some((modified, entry.path())));
            }
        }
        latest.map(|(_, p)| p)
    }

    /// Input marks work pending. Coalesce a burst of edits but also flush
    /// the last edit once the user stops generating events.
    pub fn update(
        &mut self,
        app: &DesktopStudioApp,
        now: Instant,
        input: bool,
    ) -> Result<(), String> {
        self.pending |= input;
        if !self.pending
            || self.next.is_some_and(|next| now < next)
            || app.confirming_close()
            || app.workspace.interactive.paint.has_pending_commit()
        {
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(2));
        self.checkpoint(app)?;
        self.pending = false;
        Ok(())
    }

    /// This is deliberately separate from Save. A recovery point must not
    /// mark the original, a model or a working graph as saved or assigned.
    pub fn checkpoint(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        crate::audio_mix::local(&self.project)?;
        let data = snapshot(app)?;
        // The rest of the project is still worth a recovery copy.
        let omitted = app.omitted_mesh_notice(&data);
        if omitted != self.omitted_mesh {
            if let Some(notice) = &omitted {
                eprintln!("broadsword_studio: recovery copy: {notice}");
            }
            self.omitted_mesh = omitted;
        }
        let digest = sha256(data.to_text().as_bytes());
        let (path, target) = if let Some((file, previous)) = &self.copy {
            if *previous == digest
                && file.symlink_metadata().is_ok_and(|m| m.is_file())
                && storage::read(file).is_ok_and(|text| sha256(text.as_bytes()) == digest)
            {
                return Ok(());
            }
            (file.clone(), storage::Target::Matching(*previous))
        } else {
            let file = (1..=999)
                .map(|n| self.slot(n))
                .find(|path| {
                    path.symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                })
                .ok_or("No available recovery slot")?;
            (file, storage::Target::Create)
        };
        storage::prepare(&path)?;
        storage::publish(&path, &data, target)?;
        self.copy = Some((path, digest));
        Ok(())
    }

    /// A close conflict leaves a complete copy, including any edits that
    /// arrived after the last periodic checkpoint.
    pub fn finish(&mut self, app: &DesktopStudioApp) -> Result<(), String> {
        if let Err(save) = app.save_session_to_path(&self.project) {
            if let Err(copy) = self.checkpoint(app) {
                return Err(format!("{save}. Recovery also failed: {copy}"));
            }
            if let Some(file) = self.path() {
                return Err(format!(
                    "{save}. Open the recovery copy with --session \"{}\"",
                    file.display()
                ));
            }
            return Err(save);
        }
        self.retire()
    }

    pub fn retire(&mut self) -> Result<(), String> {
        // Only retire our own unchanged temporary copy on a successful save
        // or an explicit discard. Keep every pre-existing recovery project.
        if let Some((file, digest)) = self.copy.take()
            && file.symlink_metadata().is_ok_and(|m| m.is_file())
            && storage::read(&file).is_ok_and(|s| sha256(s.as_bytes()) == digest)
        {
            fs::remove_file(file).map_err(|e| format!("Could not retire recovery copy: {e}"))?;
        }
        Ok(())
    }
}

fn snapshot(app: &DesktopStudioApp) -> Result<StudioSessionData, String> {
    let Some(draft) = &app.graph_draft else {
        return app.capture_project();
    };
    let mut data = app.capture_session();
    data.attach_material(
        &app.proc_graph,
        &app.workspace.interactive.paint,
        &app.workspace.context.doc.db,
        &app.material_library_dir(),
    )?;
    data.model = app
        .model
        .as_ref()
        .map(|m| (app.model_visible, m.serialize()));
    data.graph_draft = Some(
        draft
            .write()
            .map_err(|e| format!("Recovery graph draft: {e}"))?,
    );
    // `capture_session` already carries the project's other studio documents.
    app.attach_imported_mesh(&mut data);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio_shell::StudioId;

    #[test]
    fn opening_an_untouched_paint_project_never_inserts_the_demo_stroke() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "recovery-paint",
        );
        let file = dir.join("empty.bssession");
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        let workspace = &mut app.workspace;
        workspace
            .interactive
            .paint
            .commit_to_asset_db(&mut workspace.context.doc.db)
            .unwrap();
        assert_eq!(workspace.interactive.paint.stroke_count, 0);
        let pixels = workspace.interactive.paint.pixels.clone();
        let mut r = Recovery::new(&file);
        r.checkpoint(&app).unwrap();
        assert_eq!(r.previous().as_deref(), r.path());
        let mut reopened = DesktopStudioApp::new_cpu_preview();
        reopened.load_session_from_path(r.path().unwrap()).unwrap();
        assert_eq!(reopened.active_studio, StudioId::ImageTexture);
        reopened.run_startup_preset().unwrap();
        assert_eq!(
            reopened.workspace.interactive.paint.stroke_count, 0,
            "demo altered the recovered canvas"
        );
        assert_eq!(reopened.workspace.interactive.paint.pixels, pixels);
        app.run_startup_preset().unwrap();
        assert_eq!(app.workspace.interactive.paint.stroke_count, 1);
        assert_ne!(app.workspace.interactive.paint.pixels, pixels);
    }
}
