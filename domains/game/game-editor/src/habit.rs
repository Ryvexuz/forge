//! An author's flat, sculptable Habit field and its isolated play session.
use super::{
    SceneEditor, ScriptGraph, ScriptOp, ScriptRule, VfxEmitter, VfxEmitterSpec, is_safe_token,
};
use asset_db::AssetId;
use game_runtime::{
    play::{FIXED_DT, PlayableGame},
    win32_game::InputState,
};
use live_link::{
    LiveDocument,
    level::{LevelEntityKind, PlayableLevel},
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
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
    /// Returns `true` if this project uses additive v2 Habit authoring features
    /// (prefab templates/instances, custom `ScriptGraph` rules, or `VfxEmitter` specs).
    ///
    /// Projects without v2 features serialize identically as `HABIT 1`.
    #[must_use]
    pub fn has_v2_features(&self) -> bool {
        !self.scene.prefabs.is_empty()
            || self.scene.nodes.values().any(|n| n.prefab_id.is_some())
            || !self.scene.script_rules.is_empty()
            || !self.scene.vfx_emitters.is_empty()
    }

    /// Document format version (`1` for pure v1 projects, `2` when v2 authoring features are used).
    #[must_use]
    pub fn format_version(&self) -> u32 {
        if self.has_v2_features() { 2 } else { 1 }
    }

    /// Validates this project and exports a playable `BSLEVEL 1` representation.
    pub fn export_bslevel(&self) -> Result<PlayableLevel, String> {
        let (level, _) = self.level()?;
        self.permissions(&level)?;
        self.validate_rules(&level)?;
        Ok(level)
    }

    /// Validates, exports, and atomically writes a `.bslevel` file (refusing
    /// symlinked targets and symlinked parent directories).
    pub fn save_bslevel(&self, path: &Path) -> Result<PlayableLevel, String> {
        let level = self.export_bslevel()?;
        let text = level
            .to_text()
            .map_err(|e| format!("serialize .bslevel {}: {e}", path.display()))?;
        project::write_bytes_atomic_safe(path, text.as_bytes(), true, ".bslevel")?;
        Ok(level)
    }

    // Project files keep the exact authoring values. The game uses a checked
    // f32 projection, ground placement and an explicit kind for every node.
    fn level(&self) -> Result<(PlayableLevel, AssetId), String> {
        let scene = &self.scene;
        if !(1.5..=20.).contains(&scene.brush_radius)
            || !(0.25..=6.).contains(&scene.brush_strength)
        {
            return Err("invalid Habit brush settings".into());
        }
        if scene.prefabs.len() > 64 {
            return Err("Habit exceeds 64 prefab templates".into());
        }
        for (pid, tpl) in &scene.prefabs {
            if pid != &tpl.id || !is_safe_token(pid) {
                return Err(format!("invalid Habit prefab template id '{pid}'"));
            }
            if !tpl.default_mass_kg.is_finite() || tpl.default_mass_kg <= 0.0 {
                return Err(format!("invalid Habit prefab mass on '{pid}'"));
            }
            if tpl.props.len() > 32 {
                return Err(format!("Habit prefab '{pid}' exceeds 32 properties"));
            }
            for (k, v) in &tpl.props {
                if !is_safe_token(k) || !is_safe_token(v) {
                    return Err(format!("invalid Habit prefab property '{k}' on '{pid}'"));
                }
            }
        }
        let mut hero = None;
        for (&id, n) in &scene.nodes {
            let kind = n
                .props
                .get("kind")
                .ok_or_else(|| format!("node {id} needs an explicit kind"))?;
            let kind = LevelEntityKind::parse(kind).map_err(|e| format!("node {id}: {e}"))?;
            let invalid_props = if let Some(pid) = n.prefab_id.as_deref() {
                !scene.prefabs.contains_key(pid)
                    || n.props.len() > 32
                    || n.props
                        .iter()
                        .any(|(k, v)| !is_safe_token(k) || !is_safe_token(v))
                    || n.overridden_keys.iter().any(|k| !n.props.contains_key(k))
            } else {
                n.props.len() != 1 || n.overridden_keys.iter().any(|key| key != "kind")
            };
            if id != n.id
                || id >= scene.next_id
                || n.parent.is_some()
                || invalid_props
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
        for op in &self.sprint.ops {
            if let ScriptOp::Param(name) = op
                && !is_safe_token(name)
            {
                return Err(format!("invalid Habit sprint param '{name}'"));
            }
        }
        if scene.script_rules.len() > 32 {
            return Err("Habit exceeds 32 script rules".into());
        }
        let mut rule_names = BTreeSet::new();
        for rule in &scene.script_rules {
            if !is_safe_token(&rule.name) {
                return Err(format!("invalid Habit script rule name '{}'", rule.name));
            }
            if !rule_names.insert(rule.name.as_str()) {
                return Err(format!("duplicate Habit script rule '{}'", rule.name));
            }
            if rule.graph.ops.is_empty() || rule.output >= rule.graph.ops.len() {
                return Err(format!(
                    "invalid output index in script rule '{}'",
                    rule.name
                ));
            }
            for op in &rule.graph.ops {
                if let ScriptOp::Param(name) = op
                    && !is_safe_token(name)
                {
                    return Err(format!(
                        "invalid Habit script rule param '{name}' in '{}'",
                        rule.name
                    ));
                }
            }
        }
        if scene.vfx_emitters.len() > 32 {
            return Err("Habit exceeds 32 VFX emitters".into());
        }
        let mut vfx_names = BTreeSet::new();
        for spec in &scene.vfx_emitters {
            spec.validate()?;
            if !vfx_names.insert(spec.name.as_str()) {
                return Err(format!("duplicate Habit VFX emitter '{}'", spec.name));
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

    fn validate_rules(&self, level: &PlayableLevel) -> Result<BTreeMap<String, f64>, String> {
        let total = level
            .entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::Crystal)
            .count();
        let mut initial = BTreeMap::new();
        for rule in &self.scene.script_rules {
            for score in 0..=total {
                let params = pie_rule_params(score, total, 0);
                let value = rule
                    .graph
                    .evaluate(rule.output, &params, true)
                    .map_err(|err| format!("rule '{}' at score {score}: {err}", rule.name))?;
                if score == 0 {
                    initial.insert(rule.name.clone(), value);
                }
            }
        }
        Ok(initial)
    }

    pub fn start_pie(&self, doc: &mut LiveDocument) -> Result<HabitPie, String> {
        let (level, hero) = self.level()?;
        let permissions = self.permissions(&level)?;
        let rule_values = self.validate_rules(&level)?;
        check_hero(doc, hero)?;
        let mut game = PlayableGame::from_habit(&level)?;
        game.prepare_runner_material(doc, 1)
            .map_err(|err| format!("{HERO}: {err}"))?;
        game.asset_ids.insert(HERO.to_string(), hero);
        game.asset_count = game.asset_ids.len();
        let emitter_specs = self.scene.vfx_emitters.clone();
        let mut emitters: Vec<(String, VfxEmitter)> = emitter_specs
            .iter()
            .map(|spec| (spec.name.clone(), spec.to_emitter()))
            .collect();
        apply_vfx_rate_rules(&rule_values, &mut emitters);
        Ok(HabitPie {
            game,
            hero,
            permissions,
            rule_specs: self.scene.script_rules.clone(),
            rule_values,
            emitter_specs,
            emitters,
            tick: 0,
        })
    }
}

fn pie_rule_params(score: usize, total: usize, tick: u64) -> BTreeMap<String, f64> {
    BTreeMap::from([
        ("collected".to_string(), score as f64),
        ("total".to_string(), total as f64),
        ("remaining".to_string(), total.saturating_sub(score) as f64),
        ("tick".to_string(), tick as f64),
    ])
}

fn apply_vfx_rate_rules(
    rule_values: &BTreeMap<String, f64>,
    emitters: &mut [(String, VfxEmitter)],
) {
    for (name, emitter) in emitters {
        let key = format!("vfx_rate:{name}");
        if let Some(&rate) = rule_values.get(&key)
            && rate.is_finite()
        {
            emitter.emit_rate_hz = rate.clamp(0.0, 200.0);
        }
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
    rule_specs: Vec<ScriptRule>,
    rule_values: BTreeMap<String, f64>,
    emitter_specs: Vec<VfxEmitterSpec>,
    emitters: Vec<(String, VfxEmitter)>,
    tick: u64,
}

impl HabitPie {
    pub fn game(&self) -> &PlayableGame {
        &self.game
    }
    pub fn sprint_enabled(&self) -> bool {
        self.permissions[self.game.score()]
    }
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }
    #[must_use]
    pub fn rule_values(&self) -> &BTreeMap<String, f64> {
        &self.rule_values
    }
    #[must_use]
    pub fn rule_value(&self, name: &str) -> Option<f64> {
        self.rule_values.get(name).copied()
    }
    #[must_use]
    pub fn emitters(&self) -> &[(String, VfxEmitter)] {
        &self.emitters
    }
    #[must_use]
    pub fn total_particles(&self) -> usize {
        self.emitters.iter().map(|(_, e)| e.particles.len()).sum()
    }
    pub fn step(&mut self, input: &InputState) {
        let mut controls = *input;
        controls.sprint &= self.sprint_enabled();
        self.game.step(&controls, FIXED_DT);
        if input.reset_pressed {
            self.tick = 0;
            self.emitters = self
                .emitter_specs
                .iter()
                .map(|spec| (spec.name.clone(), spec.to_emitter()))
                .collect();
        } else {
            self.tick = self.tick.saturating_add(1);
        }
        if !self.rule_specs.is_empty() {
            let params = pie_rule_params(self.game.score(), self.game.crystals.len(), self.tick);
            for rule in &self.rule_specs {
                if let Ok(val) = rule.graph.eval(rule.output, &params) {
                    self.rule_values.insert(rule.name.clone(), val);
                }
            }
            apply_vfx_rate_rules(&self.rule_values, &mut self.emitters);
        }
        if !input.reset_pressed {
            for (_, emitter) in &mut self.emitters {
                emitter.step(f64::from(FIXED_DT));
            }
        }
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
