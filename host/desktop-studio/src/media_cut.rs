//! Offline edit of a trusted local Glass Orchard directory. The regular EDL
//! timeline, transport and undo history remain a separate document.
use foundation::path::Canonical as _;
use crate::{
    DesktopStudioApp,
    audio_mix::local,
    modes_ui::{ModeUiAction as A, UiRect, draw_button},
    orchard::{
        self,
        project::{Cut, FONT},
    },
    studio_shell::{StudioId, StudioMode},
    viewport::{StudioFramebuffer, rgb},
};
use daw::project::Project;
use motion_graphics::title::Title;
use nle::{NleTimeline, ResolutionTier};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn destination(path: &Path) -> Result<PathBuf, String> {
    local(path)?;
    let path = std::path::absolute(path).map_err(err)?;
    let parent = path
        .parent()
        .ok_or("Missing output directory")?
        .canonical()
        .map_err(err)?;
    local(&parent)?;
    if path.try_exists().map_err(err)? {
        return Err("Choose a new destination".into());
    }
    Ok(path)
}

fn load(dir: &Path) -> Result<(Cut, String), String> {
    local(dir)?;
    local(&dir.canonical().map_err(err)?)?;
    // Only the ten fixed regular files are inputs, never paths from the manifest.
    for file in ["cut.txt", "opening.title", "score.daw"]
        .map(String::from)
        .into_iter()
        .chain((1..=7).map(|i| format!("{i:02}.mp4")))
    {
        let info = fs::symlink_metadata(dir.join(&file)).map_err(|e| format!("{file} {e}"))?;
        if !info.is_file() {
            return Err(format!("Expected a local file for {file}"));
        }
    }
    Cut::open_manifest(dir).map_err(err)
}

pub(super) struct CutEditor {
    dir: PathBuf,
    manifest: String,
    saved: [u32; 7],
    history: Vec<[u32; 7]>,
    cursor: usize,
    selected: usize,
    timeline: NleTimeline,
}

impl CutEditor {
    fn current(&self) -> [u32; 7] {
        self.history[self.cursor]
    }
    pub(super) fn dirty(&self) -> bool {
        self.current() != self.saved
    }

    // Check both source hashes and the starting edit, including a replacement
    // project with internally consistent hashes.
    fn reload(&self) -> Result<Cut, String> {
        let (cut, manifest) = load(&self.dir)?;
        if manifest != self.manifest {
            return Err("Project changed on disk".into());
        }
        Ok(cut)
    }

    fn adjust(&mut self, delta: i8) -> Result<(), String> {
        if self.selected == 0 {
            return Err("The first shot has no incoming cut".into());
        }
        let mut next = self.current();
        next[self.selected] = next[self.selected]
            .checked_add_signed(delta.into())
            .filter(|&n| n <= 8)
            .ok_or("Dissolve range is 0 to 8 frames")?;
        if next == self.current() {
            return Ok(());
        }
        self.timeline = orchard::timeline(next).map_err(err)?;
        self.history.truncate(self.cursor + 1);
        if self.history.len() == 128 {
            self.history.remove(0);
        }
        self.history.push(next);
        self.cursor = self.history.len() - 1;
        Ok(())
    }

    fn step(&mut self, delta: isize) -> Result<(), String> {
        let i = self
            .cursor
            .checked_add_signed(delta)
            .filter(|&i| i < self.history.len())
            .ok_or("No further cut edits")?;
        self.timeline = orchard::timeline(self.history[i]).map_err(err)?;
        self.cursor = i;
        Ok(())
    }
}

impl DesktopStudioApp {
    fn require_media(&self) -> Result<(), String> {
        if self.active_studio != StudioId::Media
            || !matches!(
                self.workspace.active_mode,
                StudioMode::Media | StudioMode::Edit
            )
            || self.playtest.is_some()
        {
            return Err("Switch to Media first".into());
        }
        Ok(())
    }
    pub(super) fn showing_cut(&self) -> bool {
        self.cut_editor.is_some() && self.require_media().is_ok()
    }

    /// Open a trusted, self-contained Glass Orchard project without running a codec.
    pub fn open_cut(&mut self, dir: &Path) -> Result<(), String> {
        self.require_media()?;
        if self.cut_editor.as_ref().is_some_and(CutEditor::dirty) {
            return Err("Save unsaved cut changes first".into());
        }
        if self.workspace.interactive.media.playing {
            return Err("Stop the timeline before opening a cut".into());
        }
        local(dir)?;
        let dir = std::path::absolute(dir).map_err(err)?;
        let (cut, manifest) = load(&dir)?;
        Title::load(&cut.title, FONT)?;
        let score = Project::load(&cut.song)?;
        if score.has_insert() || score.duration().0 != 28 * timeline::time::TICKS_PER_SECOND {
            return Err("Expected a 28 second score with no external inserts".into());
        }
        let timeline = orchard::timeline(cut.dissolve).map_err(err)?;
        self.last_cut_dir = Some(dir.clone());
        self.cut_editor = Some(CutEditor {
            dir,
            manifest,
            saved: cut.dissolve,
            history: vec![cut.dissolve],
            cursor: 0,
            selected: 0,
            timeline,
        });
        self.mode_status = "Cut opened".into();
        Ok(())
    }

    /// Save a new self-contained project. Failed writes leave the current edit live.
    pub fn save_cut(&mut self, dir: &Path) -> Result<(), String> {
        self.require_media()?;
        let editor = self.cut_editor.as_mut().ok_or("No cut open")?;
        let dir = destination(dir)?;
        let mut cut = editor.reload()?;
        cut.dissolve = editor.current();
        let manifest = cut.save_manifest(&dir).map_err(|e| {
            format!(
                "Save failed. Check {} for partial files. {e}",
                dir.display()
            )
        })?;
        editor.saved = cut.dissolve;
        editor.manifest = manifest;
        editor.dir = dir.clone();
        self.last_cut_dir = Some(dir.clone());
        self.mode_status = format!("Saved {}", dir.display());
        Ok(())
    }

    /// Export only the saved version, using the same decode and verification as orchard_film.
    pub fn render_cut(&mut self, file: &Path) -> Result<(), String> {
        self.require_media()?;
        let editor = self.cut_editor.as_ref().ok_or("No cut open")?;
        if editor.dirty() {
            return Err("Save unsaved cut changes before export".into());
        }
        let file = destination(file)?;
        let cut = editor.reload()?;
        let report = orchard::deliver(&cut, &editor.dir, &file).map_err(err)?;
        self.mode_status = format!("Exported {} frames to {}", report.frames, file.display());
        Ok(())
    }

    pub(super) fn cut_action(&mut self, action: A) -> Result<(), String> {
        self.require_media()?;
        if action == A::MediaOpenCut {
            let dir = self
                .last_cut_dir
                .clone()
                .ok_or("Start with --cut DIRECTORY")?;
            return self.open_cut(&dir);
        }
        let editor = self.cut_editor.as_mut().ok_or("No cut open")?;
        match action {
            A::MediaCloseCut => {
                if editor.dirty() {
                    return Err("Save unsaved cut changes before closing".into());
                }
                self.cut_editor = None;
                self.mode_status = "Returned to timeline".into();
                return Ok(());
            }
            A::MediaSaveCut | A::MediaRenderCut => {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(err)?
                    .as_nanos();
                if action == A::MediaSaveCut {
                    let dir = editor.dir.with_file_name(format!("cut-{stamp}"));
                    return self.save_cut(&dir);
                }
                let file = editor.dir.with_file_name(format!("film-{stamp}.mov"));
                return self.render_cut(&file);
            }
            A::MediaSelectShot(i) if i < 7 => editor.selected = i,
            A::MediaSelectShot(_) => return Err("Shot outside cut".into()),
            A::MediaAdjustDissolve(delta) => editor.adjust(delta)?,
            A::MediaCutUndo => editor.step(-1)?,
            A::MediaCutRedo => editor.step(1)?,
            _ => return Err("Choose a cut control".into()),
        }
        self.mode_status.clear();
        Ok(())
    }
}

const CONTROLS: [(UiRect, &str, A); 7] = [
    (
        UiRect::new(52, 310, 58, 30),
        "-1",
        A::MediaAdjustDissolve(-1),
    ),
    (
        UiRect::new(118, 310, 58, 30),
        "+1",
        A::MediaAdjustDissolve(1),
    ),
    (UiRect::new(52, 354, 90, 26), "UNDO", A::MediaCutUndo),
    (UiRect::new(150, 354, 90, 26), "REDO", A::MediaCutRedo),
    (UiRect::new(52, 480, 130, 32), "SAVE COPY", A::MediaSaveCut),
    (
        UiRect::new(194, 480, 130, 32),
        "EXPORT MOV",
        A::MediaRenderCut,
    ),
    (UiRect::new(52, 526, 130, 28), "TIMELINE", A::MediaCloseCut),
];

fn shot(i: usize) -> UiRect {
    UiRect::new(32 + i as i32 * 174, 138, 166, 40)
}

pub(super) fn hit(x: i32, y: i32) -> Option<A> {
    CONTROLS
        .iter()
        .find(|(r, ..)| r.contains(x, y))
        .map(|c| c.2)
        .or_else(|| {
            (0..7)
                .find(|&i| shot(i).contains(x, y))
                .map(A::MediaSelectShot)
        })
}

impl CutEditor {
    pub(super) fn present(&self, fb: &mut StudioFramebuffer, status: &str) {
        let bg = rgb(16, 22, 33);
        let panel = rgb(27, 36, 52);
        let mint = rgb(106, 226, 183);
        let gold = rgb(249, 190, 97);
        let ink = rgb(235, 240, 247);
        let quiet = rgb(161, 182, 205);
        fb.fill_rect(0, 52, 1280, 668, bg);
        fb.draw_text(32, 82, 2, "GLASS ORCHARD", ink);
        fb.draw_text(
            32,
            110,
            1,
            "768 X 432     24 FPS     28 S     48 KHZ STEREO",
            quiet,
        );
        fb.draw_text(
            480,
            88,
            1,
            &self
                .dir
                .to_string_lossy()
                .chars()
                .take(122)
                .collect::<String>(),
            quiet,
        );
        for (i, n) in self.current().into_iter().enumerate() {
            let label = format!("0{}    {:02} S    {n} F", i + 1, i * 4);
            draw_button(fb, shot(i), &label, mint, self.selected == i);
        }
        fb.fill_rounded_rect(32, 204, 320, 370, 8, panel);
        fb.draw_text(
            52,
            228,
            1,
            &format!("SHOT {}     INCOMING DISSOLVE", self.selected + 1),
            quiet,
        );
        fb.draw_text(
            52,
            263,
            2,
            &format!("{} FRAMES", self.current()[self.selected]),
            mint,
        );
        fb.draw_text(
            52,
            410,
            1,
            if self.dirty() {
                "Unsaved changes"
            } else {
                "Saved cut"
            },
            if self.dirty() { gold } else { mint },
        );
        fb.draw_text(52, 434, 1, "Save changes before exporting.", quiet);
        for (rect, label, action) in CONTROLS {
            draw_button(fb, rect, label, mint, action == A::MediaSaveCut);
        }
        fb.fill_rounded_rect(372, 204, 870, 370, 8, panel);
        fb.draw_text(398, 228, 2, "TRANSITION", ink);
        fb.draw_text(730, 236, 1, "OUTGOING", gold);
        fb.draw_text(870, 236, 1, "INCOMING", mint);
        fb.draw_text(398, 266, 1, "FRAME    SOURCE WEIGHTS", quiet);
        let size = (768, 432);
        for j in 0..9 {
            let frame = (self.selected * 96 + j) as u64;
            let mix = self
                .timeline
                .resolve_mix_at_tick(frame * 2500, ResolutionTier::Full4K, size, size)
                .expect("validated seven-shot timeline");
            let y = 292 + 29 * j as i32;
            let pixels = (mix.incoming_weight * 612.).round() as i32;
            fb.draw_text(398, y + 4, 1, &format!("{frame:03}"), ink);
            fb.fill_rect(458, y, 612 - pixels, 16, gold);
            fb.fill_rect(1070 - pixels, y, pixels, 16, mint);
            fb.draw_text(
                1090,
                y + 4,
                1,
                &format!("{:5.1}% IN", 100. * mix.incoming_weight),
                mint,
            );
        }
        for (i, line) in status
            .chars()
            .collect::<Vec<_>>()
            .chunks(180)
            .take(3)
            .enumerate()
        {
            fb.draw_text(
                32,
                596 + 16 * i as i32,
                1,
                &line.iter().collect::<String>(),
                if status.starts_with("Cut error") {
                    gold
                } else {
                    ink
                },
            );
        }
        fb.draw_text(32,658,1,"CTRL+S saves a new folder beside the cut. Export writes a MOV beside it. Rendering blocks Studio until verification finishes.",quiet);
        fb.draw_text(32,685,1,"Timeline returns to the sequencer. Reopen Cut loads the last save. Save before exiting Studio or pressing Esc.",quiet);
    }
}
