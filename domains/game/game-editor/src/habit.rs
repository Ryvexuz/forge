//! An author's flat, sculptable Habit field and its isolated play session.
use super::{SceneEditor, ScriptGraph};
use asset_db::AssetId;
use game_runtime::{
    play::{FIXED_DT, PlayableGame},
    win32_game::InputState,
};
use live_link::{
    LiveDocument,
    level::{LevelEntityKind, PlayableLevel},
};
use std::collections::BTreeMap;
mod portable;
mod project;

const HERO: &str = "textures://hero/painted_albedo.png";

pub struct HabitProject {
    pub scene: SceneEditor,
    pub name: String,
    pub sprint: ScriptGraph,
    pub output: usize,
}

impl HabitProject {
    // Project files keep the exact authoring values. The game uses a checked
    // f32 projection, ground placement and an explicit kind for every node.
    fn level(&self) -> Result<(PlayableLevel, AssetId), String> {
        let scene = &self.scene;
        if !scene.prefabs.is_empty() {
            return Err("Habit does not support prefab templates".into());
        }
        if !(1.5..=20.).contains(&scene.brush_radius)
            || !(0.25..=6.).contains(&scene.brush_strength)
        {
            return Err("invalid Habit brush settings".into());
        }
        let mut hero = None;
        for (&id, n) in &scene.nodes {
            let kind = n
                .props
                .get("kind")
                .ok_or_else(|| format!("node {id} needs an explicit kind"))?;
            let kind = LevelEntityKind::parse(kind).map_err(|e| format!("node {id}: {e}"))?;
            if id != n.id
                || id >= scene.next_id
                || n.parent.is_some()
                || n.prefab_id.is_some()
                || n.props.len() != 1
                || n.overridden_keys.iter().any(|key| key != "kind")
                || n.scale != [1.; 3]
                || n.rot_euler[0] != 0.
                || n.rot_euler[2] != 0.
                || (kind != LevelEntityKind::Prop && n.rot_euler[1] != 0.)
                || n.pos[1] != 0.
                || n.pos[0].abs() > 46.
                || n.pos[2].abs() > 46.
                || !n.mass_kg.is_finite()
                || n.mass_kg <= 0.
                || !(0.0..=1.0).contains(&n.restitution)
            {
                return Err(format!(
                    "unsupported Habit properties on node {id} ({})",
                    n.name
                ));
            }
            if kind == LevelEntityKind::PlayerSpawn {
                hero =
                    Some(n.asset_id.ok_or_else(|| {
                        format!("missing hero texture binding {HERO} on spawn {id}")
                    })?);
            } else if n.asset_id.is_some() {
                return Err(format!(
                    "node {id} cannot bind an asset outside the hero slot"
                ));
            }
        }
        let level = scene.export_playable_level(&self.name);
        PlayableGame::validate_habit(&level)?;
        Ok((level, hero.ok_or("missing Habit spawn")?))
    }

    // Each score is a discrete graph input. Precompute all outcomes so bad
    // values (including overflows only after a pickup) fail before the first tick.
    fn permissions(&self, level: &PlayableLevel) -> Result<Vec<bool>, String> {
        let total = level
            .entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::Crystal)
            .count();
        let mut params = BTreeMap::from([("total".to_string(), total as f64)]);
        (0..=total)
            .map(|score| {
                params.insert("collected".to_string(), score as f64);
                let value = self
                    .sprint
                    .evaluate(self.output, &params, true)
                    .map_err(|err| format!("sprint at score {score}: {err}"))?;
                Ok(value >= 1.)
            })
            .collect()
    }

    pub fn start_pie(&self, doc: &mut LiveDocument) -> Result<HabitPie, String> {
        let (level, hero) = self.level()?;
        let permissions = self.permissions(&level)?;
        check_hero(doc, hero)?;
        let mut game = PlayableGame::from_habit(&level)?;
        game.prepare_runner_material(doc, 1)
            .map_err(|err| format!("{HERO}: {err}"))?;
        game.asset_ids.insert(HERO.to_string(), hero);
        game.asset_count = game.asset_ids.len();
        Ok(HabitPie {
            game,
            hero,
            permissions,
        })
    }
}

fn check_hero(doc: &LiveDocument, id: AssetId) -> Result<(), String> {
    if doc.db.get_by_uri(HERO).map(|r| r.id) != Some(id) {
        return Err(format!(
            "missing hero texture {HERO} with asset ID {}",
            id.0
        ));
    }
    Ok(())
}

pub struct HabitPie {
    game: PlayableGame,
    hero: AssetId,
    permissions: Vec<bool>,
}

impl HabitPie {
    pub fn game(&self) -> &PlayableGame {
        &self.game
    }
    pub fn sprint_enabled(&self) -> bool {
        self.permissions[self.game.score()]
    }
    pub fn step(&mut self, input: &InputState) {
        let mut controls = *input;
        controls.sprint &= self.sprint_enabled();
        self.game.step(&controls, FIXED_DT);
    }
    /// Embedded editors supply their own input bindings and status display.
    pub fn render_preview(
        &mut self,
        doc: &mut LiveDocument,
        buf: &mut [u8],
        width: usize,
        height: usize,
    ) -> Result<(), String> {
        check_hero(doc, self.hero)?;
        self.game
            .render_preview_with_document(doc, 1, buf, width, height)
            .map(|_| ())
            .map_err(|err| format!("{HERO}: {err}"))
    }
    pub fn render(
        &mut self,
        doc: &mut LiveDocument,
        buf: &mut [u8],
        width: usize,
        height: usize,
    ) -> Result<(), String> {
        check_hero(doc, self.hero)?;
        self.game
            .render_with_document(doc, 1, buf, width, height)
            .map(|_| ())
            .map_err(|err| format!("{HERO}: {err}"))
    }
}
