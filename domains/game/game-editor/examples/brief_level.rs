//! Build and play a Habit level from a bounded text brief through public APIs.
//! See brief_level/README.md for the grammar and example invocations.

use agent_api::{
    PermissionScope, PolicyBudget,
    level_brief::{self, Edit, LevelPlan, Object},
};
use asset_db::{AssetKind, sha256_hex};
use game_editor::{HabitProject, SceneEditor, ScriptGraph, ScriptOp};
use live_link::{LiveDocument, level::SculptStamp};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

fn build(plan: &LevelPlan, doc: &mut LiveDocument) -> Result<HabitProject, String> {
    let [r, g, b] = plan.hero;
    let hero = doc.db.upsert(
        "textures://hero/painted_albedo.png",
        AssetKind::Texture,
        [r, g, b, 255].repeat(16 * 16),
        BTreeMap::from([
            ("width".into(), "16".into()),
            ("height".into(), "16".into()),
            ("format".into(), "rgba8".into()),
        ]),
    );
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
                ids.insert(name, id);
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

fn play(
    project: &HabitProject,
    doc: &mut LiveDocument,
    controls: &str,
) -> Result<Vec<usize>, String> {
    let mut pie = project.start_pie(doc)?;
    let mut pickups = Vec::new();
    for (i, input) in HabitProject::replay_inputs(controls)?.iter().enumerate() {
        pie.step(input);
        let game = pie.game();
        pickups.resize(game.score(), i + 1);
        if game.score() == game.crystals.len() && game.dist_moved > 0. {
            return Ok(pickups);
        }
    }
    Err(format!(
        "incomplete route: collected {}/{}",
        pickups.len(),
        pie.game().crystals.len()
    ))
}

fn main() -> Result<(), String> {
    let [source, dest]: [std::ffi::OsString; 2] = std::env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected BRIEF NEW_DIRECTORY")?;
    let mut text = String::new();
    File::open(source)
        .map_err(|e| e.to_string())?
        .take(level_brief::MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    let plan = level_brief::plan(
        &text,
        PermissionScope::SceneMutate,
        &PolicyBudget::default(),
    )?;
    let mut doc = LiveDocument::new();
    let project = build(&plan, &mut doc)?;
    let snapshot = project.to_text()?;
    let pickups = play(&project, &mut doc, &plan.controls)?;
    let dest = Path::new(&dest);
    // Supply a silent backing track. The runtime still produces pickup and completion sounds.
    project.write_portable_source(&doc, &[[0, 0]], &plan.controls, dest)?;
    let reopened = HabitProject::load(&dest.join("level.habit"))?;
    if reopened.to_text()? != snapshot || play(&reopened, &mut doc, &plan.controls)? != pickups {
        return Err("saved scene or pickup timing changed on reload".into());
    }
    println!(
        "{} edits={} pickups={pickups:?} scene_sha256={}",
        plan.title,
        plan.edits.len(),
        sha256_hex(snapshot.as_bytes())
    );
    Ok(())
}
