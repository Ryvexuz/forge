//! A bounded Habit authoring surface in Engine. A saved level pins its own
//! runner artwork so opening a level never replaces the active paint canvas.
use foundation::path::Canonical as _;
use crate::{
    DesktopStudioApp,
    modes_ui::{ModeUiAction, UiRect, resolve_scratch_file},
    session::StudioSessionData,
    studio_shell::StudioMode,
    win32_host::HostEvent,
};
use asset_db::{AssetId, sha256_hex};
use game_editor::{HabitProject, SceneEditor, ScriptGraph, ScriptOp};
use game_runtime::win32_game::InputState;
use live_link::{LiveDocument, level::SculptStamp};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub mod authoring_ext;
pub mod brief;
mod export;
pub(crate) mod live;
#[cfg(test)]
mod live_tests;
mod panel;
mod storage;
pub use authoring_ext::{
    AuthoringAction, AuthoringExt, HabitPieAuthoringSnapshot, PrefabPlacement,
};
pub(super) use panel::{ENTRY, hit};
use storage::Kit;
const MAX_ITEMS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Spawn,
    Crystal,
    Prop,
    Rise,
    Erase,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Enter,
    Preview,
    Select(Tool),
    Place(i32, i32),
    Undo,
    Redo,
    Save,
    Export,
    Open,
    Play,
    StepForward,
    Move(i8, i8),
    Reset,
    Authoring(AuthoringAction),
}
use Action as A;
#[derive(Clone, Default, PartialEq)]
struct Layout(Vec<(Tool, i32, i32)>);

impl Layout {
    fn drop_at(&mut self, t: Tool, x: i32, z: i32) -> Result<(), String> {
        if !(-44..=44).contains(&x) || !(-44..=44).contains(&z) || x % 2 != 0 || z % 2 != 0 {
            return Err("Choose a 2 m grid point".into());
        }
        let pos = self.0.iter().position(|&(_, u, v)| u == x && v == z);
        if t == Tool::Erase {
            self.0.remove(pos.ok_or("Nothing to erase here")?);
            return Ok(());
        }
        if pos.is_some() {
            return Err("Cell occupied".into());
        }
        if t == Tool::Spawn {
            self.0.retain(|(k, ..)| *k != Tool::Spawn);
        }
        if self.0.len() >= MAX_ITEMS {
            return Err("Level full (64 marks)".into());
        }
        self.0.push((t, x, z));
        Ok(())
    }
    fn build(&self, hero: AssetId) -> Result<HabitProject, String> {
        let mut scene = SceneEditor::new();
        scene.set_brush(6., 0.5);
        for &(kind, x, z) in &self.0 {
            let point = [x as f64, 0., z as f64];
            let name = match kind {
                Tool::Spawn => "spawn",
                Tool::Crystal => "crystal",
                Tool::Prop => "prop",
                Tool::Rise => {
                    scene.add_sculpt_stamp(SculptStamp {
                        center: point.map(|a| a as f32),
                        radius: scene.brush_radius,
                        delta_y: scene.brush_strength,
                    });
                    continue;
                }
                Tool::Erase => return Err("Invalid layout".into()),
            };
            let id = scene.create_node(format!("{name}_{}_{}", x, z), None, point, 10.);
            scene.set_instance_override(id, "kind", name)?;
            if kind == Tool::Spawn {
                scene.nodes.get_mut(&id).unwrap().asset_id = Some(hero);
            }
        }
        let mut sprint = ScriptGraph::default();
        let output = sprint.add_node(ScriptOp::Param("collected".into()));
        Ok(HabitProject {
            scene,
            name: "Studio Trail".to_string(),
            sprint,
            output,
        })
    }
}

/// One authored revision. Playback, tool selection, pinned artwork and the
/// particle simulation are independent of the undoable level content.
#[derive(Clone, Default, PartialEq)]
struct Revision {
    layout: Layout,
    // Grid-only edits share the rule graphs, emitters and prefab data.
    ext: Arc<AuthoringExt>,
}

impl Revision {
    fn extensions_mut(&mut self) -> &mut AuthoringExt {
        Arc::make_mut(&mut self.ext)
    }
}

pub(super) struct Editor {
    folder: Option<PathBuf>,
    visible: bool,
    tool: Tool,
    history: Vec<Revision>,
    cursor: usize,
    saved: Revision,
    vfx_preview: authoring_ext::VfxPreviewState,
    slot: u16,
    saved_run: Option<String>,
    completed: Option<String>,
    recording: Recording,
    live: live::Playback,
    kit: Option<Kit>,
    playing: Option<Box<game_editor::HabitPie>>,
    pixels: Vec<u8>,
}

impl Editor {
    fn blank(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            visible: true,
            tool: Tool::Spawn,
            history: vec![Revision::default()],
            cursor: 0,
            saved: Revision::default(),
            vfx_preview: authoring_ext::VfxPreviewState::default(),
            slot: 0,
            saved_run: None,
            completed: None,
            recording: Recording::default(),
            live: live::Playback::default(),
            kit: None,
            playing: None,
            pixels: Vec::new(),
        }
    }
    fn root(&self) -> PathBuf {
        self.folder
            .clone()
            .unwrap_or_else(|| resolve_scratch_file(""))
    }
    fn current(&self) -> &Layout {
        &self.history[self.cursor].layout
    }
    fn extensions(&self) -> &AuthoringExt {
        &self.history[self.cursor].ext
    }
    pub(super) fn dirty(&self) -> bool {
        self.history[self.cursor] != self.saved || self.run() != self.saved_run.as_deref()
    }
    fn run(&self) -> Option<&str> {
        self.completed.as_deref().or(self.saved_run.as_deref())
    }

    /// Prepare the whole edit before changing history. A rejected compound
    /// action or unchanged value keeps both the redo branch and the run.
    fn edit<T>(
        &mut self,
        apply: impl FnOnce(&mut Revision) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut next = self.history[self.cursor].clone();
        let result = apply(&mut next)?;
        if next != self.history[self.cursor] {
            self.history.truncate(self.cursor + 1);
            self.history.push(next);
            self.select_revision(self.history.len() - 1);
            if self.history.len() > 65 {
                self.history.remove(0);
                self.cursor -= 1;
            }
        }
        Ok(result)
    }

    fn select_revision(&mut self, index: usize) {
        let emitters = &self.history[index].ext.vfx_emitters;
        if emitters != &self.history[self.cursor].ext.vfx_emitters {
            self.vfx_preview.sync_from_specs(emitters);
        }
        self.cursor = index;
        // Undo and redo restore content only. A fresh completion or opening
        // and verifying an existing trail is needed to offer a saved run.
        self.completed = None;
        self.saved_run = None;
    }

    fn play_frame(&mut self, step: Option<InputState>, count: usize) -> Result<String, String> {
        let pie = self.playing.as_mut().ok_or("Start Play before moving")?;
        let total = pie.game().crystals.len();
        let mut finished = false;
        if count != 0 && pie.game().score() < total {
            let mut ticks = 0;
            while ticks < count && pie.game().score() < total {
                let input = step.unwrap_or_else(|| self.live.controls.tick());
                pie.step(&input);
                if step.is_none() {
                    self.recording.append(input, 1);
                    self.live.mix(pie);
                }
                ticks += 1;
            }
            if let Some(input) = step {
                self.recording.append(input, ticks);
            }
            finished = pie.game().score() == total && self.recording.ticks <= MAX_TICKS;
        }
        let kit = self.kit.as_mut().ok_or("Missing artwork")?;
        self.pixels.resize(640 * 360 * 4, 0);
        if let Err(message) = pie.render_preview(&mut kit.doc, &mut self.pixels, 640, 360) {
            self.playing = None;
            return Err(message);
        }
        if finished {
            self.completed = Some(self.recording.script.clone());
        }
        let score = pie.game().score();
        Ok(format!(
            "Crystals {score}/{total}   {}",
            if self.recording.ticks > MAX_TICKS {
                "Run exceeds 60 seconds. Retry for export."
            } else if score == total {
                "Trail complete. Stop Play and Save Copy to keep this run."
            } else if pie.sprint_enabled() {
                "Sprint unlocked"
            } else {
                "Collect one to sprint"
            }
        ))
    }
}

impl DesktopStudioApp {
    /// Opening a folder leaves its files alone until the user chooses Open Last.
    pub fn open_trail_folder(&mut self, dir: &Path) -> Result<(), String> {
        if self.playtest.is_some() || self.habit.as_ref().is_some_and(|e| e.dirty()) {
            return Err("Stop playtesting and save the current level first".into());
        }
        crate::audio_mix::local(dir)?;
        let dir = dir.canonical().map_err(|e| e.to_string())?;
        crate::audio_mix::local(&dir)?;
        if !dir.is_dir() {
            return Err("Choose a project folder".into());
        }
        self.select_view(StudioMode::Engine);
        self.habit = Some(Box::new(Editor::blank(Some(dir))));
        self.mode_status = "Habit  /  Open Last or place a spawn and a crystal".into();
        Ok(())
    }

    pub(super) fn showing_habit(&self) -> bool {
        self.showing_game() && self.habit.as_ref().is_some_and(|h| h.visible)
    }
    pub(super) fn habit_event(&mut self, event: HostEvent) -> Result<bool, String> {
        use HostEvent as E;
        let a = match event {
            E::SelectStudio(_) | E::FunctionKey(_) | E::Click { .. } | E::Close => {
                return Ok(false);
            }
            E::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                self.click_mode_ui(x, y)?;
                return Ok(true);
            }
            E::Undo => A::Undo,
            E::Redo => A::Redo,
            E::SaveLevel => A::Save,
            E::LoadLevel => A::Open,
            E::TogglePlaytest => A::Play,
            E::PlaytestMove { forward, right } => A::Move(forward as i8, right as i8),
            E::PackagePortableGame
            | E::ExportAndPlayLevel
            | E::QuickSaveSession
            | E::QuickLoadSession => {
                self.mode_status = "Use Save Copy or Open Last for this level".into();
                return Ok(true);
            }
            _ => return Ok(true),
        };
        self.dispatch_ui_action(ModeUiAction::Habit(a))?;
        Ok(true)
    }

    pub(super) fn habit_action(&mut self, a: Action) -> Result<(), String> {
        if !self.showing_game() || self.workspace.active_mode != StudioMode::Engine {
            return Err("Switch to Engine first".into());
        }
        if a == A::Enter {
            self.habit
                .get_or_insert_with(|| Box::new(Editor::blank(None)))
                .visible = true;
            self.mode_status = "Habit  /  Place a spawn and at least one crystal".into();
            return Ok(());
        }
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        if a == A::Export {
            self.mode_status = self.export_trail_game()?;
            return Ok(());
        }
        let need_art =
            self.habit.as_ref().is_some_and(|e| e.kit.is_none()) && matches!(a, A::Save | A::Play);
        let art = need_art.then(|| Kit::capture(self));
        let e = self.habit.as_mut().ok_or("Open Level Editor first")?;
        if e.playing.is_some() && !matches!(a, A::Play | A::StepForward | A::Move(..) | A::Preview)
        {
            return Err("Stop Play before editing".into());
        }
        let a = if a == A::Move(1, 0) && e.live.monitoring() {
            A::StepForward
        } else {
            a
        };
        self.mode_status = match a {
            A::Enter | A::Export => unreachable!(),
            A::Preview => {
                e.visible = false;
                e.playing = None;
                e.live = live::Playback::default();
                "Preview".into()
            }
            A::Select(t) => {
                e.tool = t;
                format!("Tool  /  {t:?}")
            }
            A::Place(x, z) => {
                if e.tool != Tool::Erase
                    && e.extensions()
                        .prefab_instances
                        .iter()
                        .any(|p| p.x == x && p.z == z)
                {
                    return Err("Cell occupied".into());
                }
                let tool = e.tool;
                e.edit(|next| next.layout.drop_at(tool, x, z))?;
                format!("{:?}  /  X {x} m    Z {z} m", e.tool)
            }
            A::Undo => {
                let previous = e.cursor.checked_sub(1).ok_or("Nothing to undo")?;
                e.select_revision(previous);
                "Undone".into()
            }
            A::Redo => {
                if e.cursor + 1 >= e.history.len() {
                    return Err("Nothing to redo".into());
                }
                e.select_revision(e.cursor + 1);
                "Redone".into()
            }
            A::Reset => {
                if e.dirty() {
                    return Err("Save your changes first".into());
                }
                **e = Editor::blank(e.folder.take());
                "Blank field".into()
            }
            A::Authoring(sub) => authoring_ext::apply_authoring_action(e, sub)?,
            A::Open => {
                if e.dirty() {
                    return Err("Save your changes first".into());
                }
                let (layout, ext, kit, saved_run, n) =
                    Kit::open(&e.root(), self.material_panel.folder())?;
                let mut vfx_preview = authoring_ext::VfxPreviewState::default();
                vfx_preview.sync_from_specs(&ext.vfx_emitters);
                let revision = Revision {
                    layout,
                    ext: Arc::new(ext),
                };
                **e = Editor {
                    history: vec![revision.clone()],
                    saved: revision,
                    vfx_preview,
                    slot: n,
                    saved_run,
                    kit: Some(kit),
                    ..Editor::blank(e.folder.take())
                };
                if e.saved_run.is_some() {
                    format!(
                        "Opened trail-{n:03} with a verified run. Add master.wav to the project folder to export."
                    )
                } else {
                    format!("Opened trail-{n:03}")
                }
            }
            A::Play if e.playing.is_some() => {
                e.playing = None;
                e.live = live::Playback::default();
                "Play stopped".into()
            }
            A::Save | A::Play => {
                let revision = &e.history[e.cursor];
                let layout = &revision.layout;
                if !layout.0.iter().any(|v| v.0 == Tool::Spawn) {
                    return Err("Place a spawn".into());
                }
                if !layout.0.iter().any(|v| v.0 == Tool::Crystal) {
                    return Err("Place at least one crystal".into());
                }
                let root = e.root();
                let mut new = art.transpose()?;
                let result = if a == A::Save {
                    let run = e.run().map(str::to_owned);
                    let kit = new.as_mut().or(e.kit.as_mut()).ok_or("Missing artwork")?;
                    let n = kit.save(layout, &revision.ext, &root, run.as_deref())?;
                    e.saved = revision.clone();
                    e.slot = n;
                    e.saved_run = run;
                    e.completed = None;
                    format!(
                        "Saved trail-{n:03} in {}{}",
                        if e.folder.is_some() {
                            "project folder"
                        } else {
                            "temporary scratch"
                        },
                        if kit.linked_pixels {
                            ". Saved linked material as pixels. Edit the graph in the original project."
                        } else {
                            ""
                        }
                    )
                } else {
                    let kit = new.as_mut().or(e.kit.as_mut()).ok_or("Missing artwork")?;
                    e.playing = Some(Box::new(
                        layout
                            .build_with_ext(kit.hero, &revision.ext)?
                            .start_pie(&mut kit.doc)?,
                    ));
                    e.recording = Recording::default();
                    // Key presses may share the pump that delivered Play.
                    let controls = std::mem::take(&mut e.live.controls);
                    e.live = live::Playback::default();
                    e.live.controls = controls;
                    String::new()
                };
                if let Some(kit) = new {
                    e.kit = Some(kit)
                }
                if a == A::Play {
                    e.play_frame(None, 0)?
                } else {
                    result
                }
            }
            A::StepForward if e.playing.is_none() => return Err("Start Play before moving".into()),
            // The on-screen button is always clocked, even in the same
            // message batch as Play. Only offline commands step immediately.
            A::StepForward => {
                e.live.controls.forward_button();
                self.mode_status.clone()
            }
            A::Move(..) if e.live.monitoring() => {
                return Err("Use the live movement controls".into());
            }
            A::Move(f, r) => e.play_frame(
                Some(InputState {
                    forward: f > 0,
                    backward: f < 0,
                    right: r > 0,
                    left: r < 0,
                    sprint: true,
                    ..Default::default()
                }),
                10,
            )?,
        };
        Ok(())
    }
}

const MAX_TICKS: usize = 3600;

#[derive(Default)]
struct Recording {
    script: String,
    ticks: usize,
}

impl Recording {
    /// Store the requested inputs. HabitPie applies the sprint permission on
    /// every tick, including when the first pickup falls within a movement.
    fn append(&mut self, input: InputState, ticks: usize) {
        self.ticks = self.ticks.saturating_add(ticks);
        if self.ticks > MAX_TICKS {
            return;
        }
        self.script.push_str(&format!("{ticks} "));
        let start = self.script.len();
        for (down, key) in [
            (input.forward, 'W'),
            (input.backward, 'S'),
            (input.left, 'A'),
            (input.right, 'D'),
            (input.cam_left, 'Q'),
            (input.cam_right, 'E'),
            (input.jump, 'J'),
            (input.sprint, '+'),
        ] {
            if down {
                self.script.push(key);
            }
        }
        if self.script.len() == start {
            self.script.push('-');
        }
        self.script.push('\n');
    }
}
