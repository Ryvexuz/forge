//! Text-brief Habit authoring (Node 5.3). `agent_api::level_brief::plan` turns a bounded
//! brief into explicit editor actions; this module applies them through the public
//! `SceneEditor` API, proves the route completes in PIE before anything is written, and
//! stores a playable `.bslevel` beside the exact `level.habit` project.
//!
//! The Studio editor uses [`DesktopStudioApp::habit_load_brief`]; the `--agent --mcp`
//! server uses [`build_from_brief`], [`save_level`] and [`reload_and_playtest`].
use super::*;
use agent_api::{
    PermissionScope, PolicyBudget,
    level_brief::{self, Edit, LevelPlan, Object},
};
use asset_db::AssetKind;
use game_runtime::play::PlayableGame;
use live_link::level::PlayableLevel;
use std::collections::BTreeMap;

const HERO_URI: &str = "textures://hero/painted_albedo.png";
const HERO_SIDE: usize = 16;
/// Files written for one brief level, in manifest order.
pub const LEVEL_FILES: [&str; 4] = ["level.bslevel", "level.habit", "hero.rgba", "run.txt"];
pub const MANIFEST: &str = "hashes.txt";

/// A planned, built and play-verified level held in memory. Nothing is on disk yet.
pub struct BriefLevel {
    pub plan: LevelPlan,
    pub project: HabitProject,
    pub doc: LiveDocument,
    /// Tick (1-based) at which each crystal was collected.
    pub pickups: Vec<usize>,
    /// Commands the brief consumed from the caller's budget.
    pub commands: usize,
}

/// Outcome of reopening a saved brief level and replaying its stored run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaytestReport {
    pub title: String,
    pub crystals: usize,
    pub pickups: Vec<usize>,
    pub ticks: usize,
    pub scene_sha256: String,
    pub bslevel_sha256: String,
}

fn hero_doc(rgb: [u8; 3]) -> LiveDocument {
    let [r, g, b] = rgb;
    let mut doc = LiveDocument::new();
    doc.db.upsert(
        HERO_URI,
        AssetKind::Texture,
        [r, g, b, 255].repeat(HERO_SIDE * HERO_SIDE),
        hero_metadata(),
    );
    doc
}

fn hero_metadata() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("width".into(), HERO_SIDE.to_string()),
        ("height".into(), HERO_SIDE.to_string()),
        ("format".into(), "rgba8".into()),
    ])
}

/// Apply a plan through the public scene editor API.
pub fn project_from_plan(plan: &LevelPlan, doc: &mut LiveDocument) -> Result<HabitProject, String> {
    let hero = doc
        .db
        .get_by_uri(HERO_URI)
        .ok_or("missing hero texture")?
        .id;
    let mut scene = SceneEditor::new();
    let mut ids = BTreeMap::new();
    for edit in &plan.edits {
        match edit {
            Edit::Place(kind, name, [x, z]) => {
                let id = scene.create_node(name, None, [*x, 0., *z], 10.);
                let role = match kind {
                    Object::Spawn => "spawn",
                    Object::Crystal => "crystal",
                    Object::Prop => "prop",
                };
                scene.set_instance_override(id, "kind", role)?;
                if *kind == Object::Spawn {
                    scene.bind_asset(id, doc, hero)?;
                }
                ids.insert(name.clone(), id);
            }
            Edit::Move(name, [x, z]) => {
                let id = ids.get(name).ok_or("unknown object")?;
                scene.move_node(*id, [*x, 0., *z])?;
            }
            Edit::Hill([x, z], radius, height) => scene.add_sculpt_stamp(SculptStamp {
                center: [*x as f32, 0., *z as f32],
                radius: *radius,
                delta_y: *height,
            }),
        }
    }
    let mut sprint = ScriptGraph::default();
    let score = sprint.add_node(ScriptOp::Param("collected".into()));
    let offset = sprint.add_node(ScriptOp::Const(1. - plan.sprint_after as f64));
    let output = sprint.add_node(ScriptOp::Add(score, offset));
    Ok(HabitProject {
        scene,
        name: plan.title.clone(),
        sprint,
        output,
    })
}

/// Replay `controls` in PIE. Succeeds only when every crystal is collected.
pub fn playtest(
    project: &HabitProject,
    doc: &mut LiveDocument,
    controls: &str,
) -> Result<(Vec<usize>, usize), String> {
    let mut pie = project.start_pie(doc)?;
    let mut pickups = Vec::new();
    let inputs = HabitProject::replay_inputs(controls)?;
    for (i, input) in inputs.iter().enumerate() {
        pie.step(input);
        let game = pie.game();
        pickups.resize(game.score(), i + 1);
        if game.score() == game.crystals.len() && game.dist_moved > 0. {
            return Ok((pickups, i + 1));
        }
    }
    Err(format!(
        "incomplete route: collected {}/{} crystals",
        pickups.len(),
        pie.game().crystals.len()
    ))
}

/// Plan, build and playtest a brief entirely in memory.
pub fn build_from_brief(
    brief: &str,
    scope: PermissionScope,
    budget: &PolicyBudget,
) -> Result<BriefLevel, String> {
    let (plan, commands) = level_brief::plan_with_cost(brief, scope, budget)?;
    let mut doc = hero_doc(plan.hero);
    let project = project_from_plan(&plan, &mut doc)?;
    let (pickups, _) = playtest(&project, &mut doc, &plan.controls)?;
    Ok(BriefLevel {
        plan,
        project,
        doc,
        pickups,
        commands,
    })
}

fn playable(project: &HabitProject) -> Result<PlayableLevel, String> {
    let level = project.scene.export_playable_level(&project.name);
    PlayableGame::validate_habit(&level)?;
    Ok(level)
}

fn manifest(files: &[(&str, Vec<u8>)]) -> String {
    files
        .iter()
        .map(|(name, bytes)| format!("{}  {name}\n", sha256_hex(bytes)))
        .collect()
}

/// Write a verified level into `dir`, which must not exist. Files are staged in a
/// sibling directory and renamed into place, so a failure publishes nothing.
pub fn save_level(level: &BriefLevel, dir: &Path) -> Result<(), String> {
    if fs::symlink_metadata(dir).is_ok() {
        return Err(format!("{} already exists", dir.display()));
    }
    let parent = dir.parent().ok_or("level directory needs a parent")?;
    let name = dir.file_name().ok_or("level directory needs a name")?;
    let bslevel = playable(&level.project)?
        .to_text()
        .map_err(|e| e.to_string())?;
    let hero = level
        .doc
        .db
        .get_by_uri(HERO_URI)
        .ok_or("missing hero texture")?;
    let files = [
        ("level.bslevel", bslevel.into_bytes()),
        ("level.habit", level.project.to_text()?.into_bytes()),
        ("hero.rgba", hero.payload.to_vec()),
        ("run.txt", level.plan.controls.clone().into_bytes()),
    ];
    let stage = parent.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let write = || -> Result<(), String> {
        fs::create_dir(&stage).map_err(|e| format!("stage {}: {e}", stage.display()))?;
        for (file, bytes) in files
            .iter()
            .map(|(n, b)| (*n, b.as_slice()))
            .chain([(MANIFEST, manifest(&files).as_bytes())])
        {
            let mut f = fs::File::create_new(stage.join(file)).map_err(|e| e.to_string())?;
            f.write_all(bytes)
                .and_then(|_| f.sync_all())
                .map_err(|e| e.to_string())?;
        }
        foundation::path::rename_folder(&stage, dir)
            .map_err(|e| format!("publish {}: {e}", dir.display()))
    };
    write().inspect_err(|_| {
        let _ = fs::remove_dir_all(&stage);
    })
}

fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    if !fs::symlink_metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .is_file()
    {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > max {
        return Err(format!("{} is too large", path.display()));
    }
    Ok(bytes)
}

/// Reopen a saved level from disk only, verify its checksums and that the `.bslevel`
/// matches the project, then replay the stored run to completion in PIE.
pub fn reload_and_playtest(dir: &Path) -> Result<PlaytestReport, String> {
    let mut files = Vec::new();
    for name in LEVEL_FILES {
        files.push((name, read_capped(&dir.join(name), 1 << 20)?));
    }
    let stored = read_capped(&dir.join(MANIFEST), 4096)?;
    if stored != manifest(&files).into_bytes() {
        return Err("level checksum mismatch".into());
    }
    let text = |i: usize| String::from_utf8(files[i].1.clone()).map_err(|e| e.to_string());
    let (bslevel_text, habit_text, run) = (text(0)?, text(1)?, text(3)?);
    let hero = &files[2].1;
    if hero.len() != HERO_SIDE * HERO_SIDE * 4 {
        return Err("unexpected hero texture size".into());
    }
    let mut doc = LiveDocument::new();
    doc.db
        .upsert(HERO_URI, AssetKind::Texture, hero.clone(), hero_metadata());
    let project = HabitProject::from_text(&habit_text)?;
    let bslevel = PlayableLevel::from_text(&bslevel_text).map_err(|e| e.to_string())?;
    if bslevel.to_text().map_err(|e| e.to_string())?
        != playable(&project)?.to_text().map_err(|e| e.to_string())?
    {
        return Err("level.bslevel does not match level.habit".into());
    }
    let crystals = PlayableGame::from_habit(&bslevel)?.crystals.len();
    let (pickups, ticks) = playtest(&project, &mut doc, &run)?;
    Ok(PlaytestReport {
        title: project.name.clone(),
        crystals,
        pickups,
        ticks,
        scene_sha256: sha256_hex(habit_text.as_bytes()),
        bslevel_sha256: sha256_hex(bslevel_text.as_bytes()),
    })
}

/// Map a plan onto the Studio grid editor, or explain why it does not fit.
fn layout_from_plan(plan: &LevelPlan) -> Result<Layout, String> {
    let grid = |v: f64| -> Result<i32, String> {
        let i = v as i32;
        if f64::from(i) == v && i % 2 == 0 && (-44..=44).contains(&i) {
            Ok(i)
        } else {
            Err(format!("{v} m is off the Studio 2 m grid"))
        }
    };
    let mut placed: Vec<(String, Tool, [f64; 2])> = Vec::new();
    let mut hills = Vec::new();
    for edit in &plan.edits {
        match edit {
            Edit::Place(kind, name, pos) => {
                let tool = match kind {
                    Object::Spawn => Tool::Spawn,
                    Object::Crystal => Tool::Crystal,
                    Object::Prop => Tool::Prop,
                };
                placed.push((name.clone(), tool, *pos));
            }
            Edit::Move(name, pos) => {
                let entry = placed
                    .iter_mut()
                    .find(|(n, ..)| n == name)
                    .ok_or("move names an unknown object")?;
                entry.2 = *pos;
            }
            Edit::Hill(pos, radius, height) => {
                if *radius != 6. || *height != 0.5 {
                    return Err("the Studio grid raises hills of radius 6 and height 0.5".into());
                }
                hills.push(*pos);
            }
        }
    }
    let mut layout = Layout::default();
    for (_, tool, [x, z]) in placed {
        layout.drop_at(tool, grid(x)?, grid(z)?)?;
    }
    for [x, z] in hills {
        layout.drop_at(Tool::Rise, grid(x)?, grid(z)?)?;
    }
    Ok(layout)
}

impl DesktopStudioApp {
    /// Apply a text brief to the open Habit editor as one undoable layout edit.
    /// The plan must fit the Studio's 2 m grid; play the level to record a run.
    pub fn habit_load_brief(&mut self, brief: &str) -> Result<(), String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let plan = level_brief::plan(
            brief,
            PermissionScope::SceneMutate,
            &PolicyBudget::default(),
        )?;
        let layout = layout_from_plan(&plan)?;
        let e = self.habit.as_mut().ok_or("Open Level Editor first")?;
        if e.playing.is_some() {
            return Err("Stop Play before editing".into());
        }
        let marks = layout.0.len();
        e.edit(|next| {
            if layout.0.iter().any(|&(_, x, z)| {
                next.ext
                    .prefab_instances
                    .iter()
                    .any(|p| p.x == x && p.z == z)
            }) {
                return Err("Cell occupied".into());
            }
            next.layout = layout;
            Ok(())
        })?;
        self.mode_status = format!("Brief  /  {}  ({marks} marks)", plan.title);
        Ok(())
    }
}
