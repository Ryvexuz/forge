//! Additive Game Editor authoring surfaces (`GAP2-05`, Node 4.2) alongside
//! the existing 5 fixed Habit grid tools:
//! - `LevelBiome` switching (`Alpine`, `Forest`, `Volcanic`)
//! - `PrefabTemplate` registration, instantiation, prop propagation, and sticky overrides
//! - PIE `ScriptGraph` rules evaluated live during `HabitPie::step`
//! - Deterministic `VfxEmitter` specs and live particle preview (both editor-side and in PIE)
//! - v1+v2 `.bslevel` save/load parity without altering any v1 default or file layout

use super::{Action, DesktopStudioApp, Editor, Layout};
use crate::{
    modes_ui::{UiRect, draw_button},
    viewport::{StudioFramebuffer, rgb},
};
use game_editor::{
    HabitPie, HabitProject, PrefabTemplate, ScriptGraph, ScriptOp, ScriptRule, VfxEmitter,
    VfxEmitterSpec, is_safe_token,
};
use live_link::level::{LevelBiome, PlayableLevel};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const MINT: u32 = rgb(107, 225, 188);
const GOLD: u32 = rgb(255, 192, 85);
const CYAN: u32 = rgb(110, 212, 245);
const MAGENTA: u32 = rgb(222, 134, 240);
const DIM: u32 = rgb(155, 178, 203);

pub(crate) const BIOME_BTN: UiRect = UiRect::new(44, 532, 98, 24);
pub(crate) const PREFAB_BTN: UiRect = UiRect::new(150, 532, 98, 24);
pub(crate) const RULE_BTN: UiRect = UiRect::new(44, 562, 98, 24);
pub(crate) const VFX_BTN: UiRect = UiRect::new(150, 562, 98, 24);

/// Additive authoring actions dispatched via `habit_editor::Action::Authoring`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthoringAction {
    CycleBiome,
    PlaceDefaultPrefab,
    AddDefaultRule,
    ToggleVfxEmitter,
    StepVfxPreview,
}

/// Authored prefab instance placement stored in [`AuthoringExt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabPlacement {
    pub prefab_id: String,
    pub instance_name: String,
    pub x: i32,
    pub z: i32,
    pub props: BTreeMap<String, String>,
    pub overridden_keys: BTreeSet<String>,
}

/// Additive v2 authoring data attached to a Habit Editor session.
///
/// When equal to `AuthoringExt::default()`, the built [`HabitProject`] is 100%
/// identical to v1 (`HABIT 1`) and preserves byte-for-byte existing saves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuthoringExt {
    pub biome: LevelBiome,
    pub prefabs: BTreeMap<String, PrefabTemplate>,
    pub prefab_instances: Vec<PrefabPlacement>,
    pub script_rules: Vec<ScriptRule>,
    pub vfx_emitters: Vec<VfxEmitterSpec>,
}

/// Live editor-side particle preview state (non-serialized, stepped deterministically).
#[derive(Clone, Debug, Default)]
pub struct VfxPreviewState {
    pub emitters: Vec<(String, VfxEmitter)>,
    pub elapsed_s: f64,
}

impl VfxPreviewState {
    pub fn sync_from_specs(&mut self, specs: &[VfxEmitterSpec]) {
        self.emitters = specs
            .iter()
            .map(|spec| (spec.name.clone(), spec.to_emitter()))
            .collect();
        self.elapsed_s = 0.0;
    }

    pub fn step_many(&mut self, steps: usize, dt: f64) -> usize {
        if !dt.is_finite() || dt <= 0.0 {
            return self.total_particles();
        }
        let clamped_dt = dt.clamp(1e-4, 0.25);
        for _ in 0..steps.min(600) {
            for (_, em) in &mut self.emitters {
                em.step(clamped_dt);
            }
            self.elapsed_s += clamped_dt;
        }
        self.total_particles()
    }

    #[must_use]
    pub fn total_particles(&self) -> usize {
        self.emitters.iter().map(|(_, e)| e.particles.len()).sum()
    }
}

/// Read-only snapshot of live PIE `ScriptGraph` rule values and `VfxEmitter` particles.
#[derive(Clone, Debug, PartialEq)]
pub struct HabitPieAuthoringSnapshot {
    pub biome: LevelBiome,
    pub score: usize,
    pub sprint_enabled: bool,
    pub tick: u64,
    pub rule_values: BTreeMap<String, f64>,
    pub emitter_particle_counts: BTreeMap<String, usize>,
    pub total_particles: usize,
}

fn validate_token(raw: &str, label: &str) -> Result<(), String> {
    if !is_safe_token(raw) {
        return Err(format!("invalid {label} '{raw}'"));
    }
    Ok(())
}

impl AuthoringExt {
    #[must_use]
    pub fn is_default_v1(&self) -> bool {
        self.biome == LevelBiome::Alpine
            && self.prefabs.is_empty()
            && self.prefab_instances.is_empty()
            && self.script_rules.is_empty()
            && self.vfx_emitters.is_empty()
    }

    pub fn set_biome(&mut self, biome: LevelBiome) {
        self.biome = biome;
    }

    pub fn cycle_biome(&mut self) -> LevelBiome {
        self.biome = match self.biome {
            LevelBiome::Alpine => LevelBiome::Forest,
            LevelBiome::Forest => LevelBiome::Volcanic,
            LevelBiome::Volcanic => LevelBiome::Alpine,
        };
        self.biome
    }

    pub fn register_prefab(&mut self, mut tpl: PrefabTemplate) -> Result<(), String> {
        validate_token(&tpl.id, "prefab id")?;
        if !tpl.default_mass_kg.is_finite() || tpl.default_mass_kg <= 0.0 {
            return Err(format!("invalid prefab mass on '{}'", tpl.id));
        }
        tpl.props
            .entry("kind".to_string())
            .or_insert_with(|| "prop".to_string());
        if tpl.props.len() > 32 {
            return Err("prefab exceeds 32 properties".into());
        }
        for (k, v) in &tpl.props {
            validate_token(k, "prefab prop key")?;
            validate_token(v, "prefab prop value")?;
        }
        if !self.prefabs.contains_key(&tpl.id) && self.prefabs.len() >= 64 {
            return Err("Habit exceeds 64 prefab templates".into());
        }
        self.prefabs.insert(tpl.id.clone(), tpl);
        Ok(())
    }

    pub fn instantiate_prefab(
        &mut self,
        prefab_id: &str,
        instance_name: impl Into<String>,
        x: i32,
        z: i32,
    ) -> Result<usize, String> {
        if !(-44..=44).contains(&x) || !(-44..=44).contains(&z) || x % 2 != 0 || z % 2 != 0 {
            return Err("Choose a 2 m grid point".into());
        }
        let instance_name = instance_name.into();
        validate_token(&instance_name, "instance name")?;
        let tpl = self
            .prefabs
            .get(prefab_id)
            .ok_or_else(|| format!("unknown prefab '{prefab_id}'"))?
            .clone();
        if self
            .prefab_instances
            .iter()
            .any(|p| p.instance_name == instance_name)
        {
            return Err(format!("duplicate prefab instance '{instance_name}'"));
        }
        if self.prefab_instances.iter().any(|p| p.x == x && p.z == z) {
            return Err("Prefab cell already occupied".into());
        }
        if self.prefab_instances.len() >= 64 {
            return Err("Prefab instance limit (64) reached".into());
        }
        let idx = self.prefab_instances.len();
        self.prefab_instances.push(PrefabPlacement {
            prefab_id: tpl.id,
            instance_name,
            x,
            z,
            props: tpl.props,
            overridden_keys: BTreeSet::new(),
        });
        Ok(idx)
    }

    pub fn set_instance_override(
        &mut self,
        instance_name: &str,
        key: &str,
        val: &str,
    ) -> Result<(), String> {
        validate_token(key, "override key")?;
        validate_token(val, "override value")?;
        let inst = self
            .prefab_instances
            .iter_mut()
            .find(|p| p.instance_name == instance_name)
            .ok_or_else(|| format!("unknown prefab instance '{instance_name}'"))?;
        if !inst.props.contains_key(key) && inst.props.len() >= 32 {
            return Err("instance exceeds 32 properties".into());
        }
        inst.props.insert(key.to_string(), val.to_string());
        inst.overridden_keys.insert(key.to_string());
        Ok(())
    }

    pub fn clear_instance_override(
        &mut self,
        instance_name: &str,
        key: &str,
    ) -> Result<(), String> {
        let inst = self
            .prefab_instances
            .iter_mut()
            .find(|p| p.instance_name == instance_name)
            .ok_or_else(|| format!("unknown prefab instance '{instance_name}'"))?;
        let tpl_val = self
            .prefabs
            .get(&inst.prefab_id)
            .and_then(|t| t.props.get(key))
            .cloned();
        if tpl_val.is_some() && !inst.props.contains_key(key) && inst.props.len() >= 32 {
            return Err("instance exceeds 32 properties".into());
        }
        inst.overridden_keys.remove(key);
        if let Some(val) = tpl_val {
            inst.props.insert(key.to_string(), val);
        }
        Ok(())
    }

    pub fn update_prefab_prop(
        &mut self,
        prefab_id: &str,
        key: &str,
        val: &str,
    ) -> Result<usize, String> {
        validate_token(key, "prefab prop key")?;
        validate_token(val, "prefab prop value")?;
        let tpl = self
            .prefabs
            .get_mut(prefab_id)
            .ok_or_else(|| format!("unknown prefab '{prefab_id}'"))?;
        if !tpl.props.contains_key(key) && tpl.props.len() >= 32 {
            return Err("prefab exceeds 32 properties".into());
        }
        if self.prefab_instances.iter().any(|inst| {
            inst.prefab_id == prefab_id
                && !inst.overridden_keys.contains(key)
                && !inst.props.contains_key(key)
                && inst.props.len() >= 32
        }) {
            return Err("instance exceeds 32 properties".into());
        }
        tpl.props.insert(key.to_string(), val.to_string());
        let mut propagated = 0;
        for inst in &mut self.prefab_instances {
            if inst.prefab_id == prefab_id && !inst.overridden_keys.contains(key) {
                inst.props.insert(key.to_string(), val.to_string());
                propagated += 1;
            }
        }
        Ok(propagated)
    }

    pub fn add_script_rule(&mut self, rule: ScriptRule) -> Result<usize, String> {
        validate_token(&rule.name, "script rule name")?;
        if self.script_rules.len() >= 32 {
            return Err("Habit exceeds 32 script rules".into());
        }
        if self.script_rules.iter().any(|r| r.name == rule.name) {
            return Err(format!("duplicate script rule '{}'", rule.name));
        }
        if rule.graph.ops.is_empty() || rule.output >= rule.graph.ops.len() {
            return Err(format!("invalid output index in rule '{}'", rule.name));
        }
        for op in &rule.graph.ops {
            if let ScriptOp::Param(param_name) = op {
                validate_token(param_name, "script rule param")?;
            }
        }
        let idx = self.script_rules.len();
        self.script_rules.push(rule);
        Ok(idx)
    }

    pub fn add_vfx_emitter(&mut self, spec: VfxEmitterSpec) -> Result<usize, String> {
        spec.validate()?;
        if self.vfx_emitters.len() >= 32 {
            return Err("Habit exceeds 32 VFX emitters".into());
        }
        if self.vfx_emitters.iter().any(|e| e.name == spec.name) {
            return Err(format!("duplicate VFX emitter '{}'", spec.name));
        }
        let idx = self.vfx_emitters.len();
        self.vfx_emitters.push(spec);
        Ok(idx)
    }

    /// Applies these authoring extensions onto a base [`HabitProject`] built from `Layout`.
    pub fn apply_to_project(&self, project: &mut HabitProject) -> Result<(), String> {
        project.scene.biome = self.biome;
        if self.prefabs.is_empty()
            && self.prefab_instances.is_empty()
            && self.script_rules.is_empty()
            && self.vfx_emitters.is_empty()
        {
            return Ok(());
        }
        for tpl in self.prefabs.values() {
            project.scene.register_prefab(tpl.clone());
        }
        for inst in &self.prefab_instances {
            let id = project.scene.instantiate_prefab(
                &inst.prefab_id,
                &inst.instance_name,
                [inst.x as f64, 0.0, inst.z as f64],
            )?;
            if let Some(node) = project.scene.nodes.get_mut(&id) {
                node.props = inst.props.clone();
                node.overridden_keys = inst.overridden_keys.clone();
            }
        }
        for rule in &self.script_rules {
            project.scene.add_script_rule(rule.clone())?;
        }
        for spec in &self.vfx_emitters {
            project.scene.add_vfx_emitter(spec.clone())?;
        }
        Ok(())
    }

    /// Extracts [`AuthoringExt`] from a parsed [`HabitProject`] for canonical round-trip storage.
    pub fn extract_from_project(project: &HabitProject) -> Result<Self, String> {
        let mut prefab_instances = Vec::new();
        for node in project.scene.nodes.values() {
            if let Some(pid) = &node.prefab_id {
                prefab_instances.push(PrefabPlacement {
                    prefab_id: pid.clone(),
                    instance_name: node.name.clone(),
                    x: node.pos[0].round() as i32,
                    z: node.pos[2].round() as i32,
                    props: node.props.clone(),
                    overridden_keys: node.overridden_keys.clone(),
                });
            }
        }
        Ok(Self {
            biome: project.scene.biome,
            prefabs: project.scene.prefabs.clone(),
            prefab_instances,
            script_rules: project.scene.script_rules.clone(),
            vfx_emitters: project.scene.vfx_emitters.clone(),
        })
    }
}

pub(super) fn hit_ext(playing: bool, x: i32, y: i32) -> Option<Action> {
    if playing {
        return None;
    }
    for (rect, action) in [
        (BIOME_BTN, AuthoringAction::CycleBiome),
        (PREFAB_BTN, AuthoringAction::PlaceDefaultPrefab),
        (RULE_BTN, AuthoringAction::AddDefaultRule),
        (VFX_BTN, AuthoringAction::ToggleVfxEmitter),
    ] {
        if rect.contains(x, y) {
            return Some(Action::Authoring(action));
        }
    }
    None
}

pub(super) fn draw_ext_controls(
    fb: &mut StudioFramebuffer,
    ext: &AuthoringExt,
    vfx_preview: &VfxPreviewState,
    pie: Option<&HabitPie>,
) {
    if let Some(pie) = pie {
        let summary = format!(
            "R:{} VFX:{} P:{}",
            pie.rule_values().len(),
            pie.emitters().len(),
            pie.total_particles()
        );
        fb.draw_text(44, 602, 1, &summary, CYAN);
        return;
    }

    let biome_lbl = match ext.biome {
        LevelBiome::Alpine => "BIO:ALPINE",
        LevelBiome::Forest => "BIO:FOREST",
        LevelBiome::Volcanic => "BIO:VOLCAN",
    };
    draw_button(
        fb,
        BIOME_BTN,
        biome_lbl,
        MINT,
        ext.biome != LevelBiome::Alpine,
    );
    draw_button(
        fb,
        PREFAB_BTN,
        &format!("PREFAB:{}", ext.prefab_instances.len()),
        MAGENTA,
        !ext.prefab_instances.is_empty(),
    );
    draw_button(
        fb,
        RULE_BTN,
        &format!("RULES:{}", ext.script_rules.len()),
        GOLD,
        !ext.script_rules.is_empty(),
    );
    draw_button(
        fb,
        VFX_BTN,
        &format!("VFX:{}", ext.vfx_emitters.len()),
        CYAN,
        !ext.vfx_emitters.is_empty(),
    );

    if !ext.is_default_v1() {
        fb.draw_text(
            44,
            596,
            1,
            &format!(
                "v2 {} | P:{} R:{} FX:{}({})",
                ext.biome.as_str(),
                ext.prefab_instances.len(),
                ext.script_rules.len(),
                ext.vfx_emitters.len(),
                vfx_preview.total_particles()
            ),
            DIM,
        );
    }

    // Draw prefab instances and live VFX preview particles onto the 2D grid map
    // strictly when v2 features exist (leaving the v1 map canvas unchanged).
    for inst in &ext.prefab_instances {
        let (mx, my) = (660 + inst.x * 6, 366 + inst.z * 6);
        fb.fill_rect(mx - 4, my - 4, 9, 9, MAGENTA);
        if !inst.overridden_keys.is_empty() {
            fb.stroke_rounded_rect(mx - 6, my - 6, 13, 13, 2, GOLD);
        }
    }
    for (_, emitter) in &vfx_preview.emitters {
        let ox = 660 + (emitter.origin[0].round() as i32) * 6;
        let oz = 366 + (emitter.origin[2].round() as i32) * 6;
        fb.stroke_rounded_rect(ox - 5, oz - 5, 11, 11, 5, CYAN);
        for p in &emitter.particles {
            let px = 660 + (p.pos[0] * 6.0).round() as i32;
            let pz = 366 + (p.pos[2] * 6.0).round() as i32;
            if (392..928).contains(&px) && (98..634).contains(&pz) {
                fb.fill_rect(px - 1, pz - 1, 3, 3, CYAN);
            }
        }
    }
}

pub(super) fn apply_authoring_action(
    editor: &mut Editor,
    action: AuthoringAction,
) -> Result<String, String> {
    match action {
        AuthoringAction::CycleBiome => {
            let biome = editor.edit(|next| Ok(next.extensions_mut().cycle_biome()))?;
            Ok(format!("Biome  /  {}", biome.as_str()))
        }
        AuthoringAction::PlaceDefaultPrefab => editor.edit(|next| {
            const PID: &str = "beacon_pillar";
            if !next.ext.prefabs.contains_key(PID) {
                let mut props = BTreeMap::new();
                props.insert("kind".to_string(), "prop".to_string());
                props.insert("material".to_string(), "basalt".to_string());
                props.insert("glow".to_string(), "amber".to_string());
                next.extensions_mut().register_prefab(PrefabTemplate {
                    id: PID.to_string(),
                    default_mass_kg: 18.0,
                    props,
                })?;
            }
            let mut chosen = None;
            let start = next.ext.prefab_instances.len();
            for offset in 0..64 {
                let slot = start + offset;
                let cx = -12 + ((slot as i32) % 7) * 4;
                let cz = -12 + ((slot as i32) / 7) * 4;
                if !(-44..=44).contains(&cx) || !(-44..=44).contains(&cz) {
                    continue;
                }
                let occupied_grid = next
                    .layout
                    .0
                    .iter()
                    .any(|&(_, gx, gz)| gx == cx && gz == cz);
                let occupied_prefab = next
                    .ext
                    .prefab_instances
                    .iter()
                    .any(|p| p.x == cx && p.z == cz);
                if !occupied_grid && !occupied_prefab {
                    chosen = Some((cx, cz));
                    break;
                }
            }
            let (candidate_x, candidate_z) = chosen.ok_or("No free cell for default prefab")?;
            let mut suffix = next.ext.prefab_instances.len() + 1;
            let name = loop {
                let candidate = format!("beacon_{suffix}");
                if !next
                    .ext
                    .prefab_instances
                    .iter()
                    .any(|p| p.instance_name == candidate)
                {
                    break candidate;
                }
                suffix += 1;
            };
            next.extensions_mut()
                .instantiate_prefab(PID, &name, candidate_x, candidate_z)?;
            Ok(format!(
                "Prefab  /  {name} ({candidate_x} m, {candidate_z} m)"
            ))
        }),
        AuthoringAction::AddDefaultRule => {
            if !editor
                .extensions()
                .script_rules
                .iter()
                .any(|r| r.name == "score_bonus")
            {
                let mut graph = ScriptGraph::default();
                let c = graph.add_node(ScriptOp::Param("collected".into()));
                let mult = graph.add_node(ScriptOp::Const(100.0));
                let scaled = graph.add_node(ScriptOp::Mul(c, mult));
                let base = graph.add_node(ScriptOp::Const(50.0));
                let out = graph.add_node(ScriptOp::Add(scaled, base));
                editor.edit(|next| {
                    next.extensions_mut().add_script_rule(ScriptRule {
                        name: "score_bonus".into(),
                        graph,
                        output: out,
                    })
                })?;
                Ok("Rule  /  added score_bonus".into())
            } else {
                Ok(format!(
                    "Rules active  /  {}",
                    editor.extensions().script_rules.len()
                ))
            }
        }
        AuthoringAction::ToggleVfxEmitter => {
            if editor.extensions().vfx_emitters.is_empty() {
                editor.edit(|next| {
                    next.extensions_mut().add_vfx_emitter(VfxEmitterSpec {
                        name: "spark_fountain".into(),
                        origin: [0.0, 1.5, 0.0],
                        emit_rate_hz: 24.0,
                        particle_life_s: 1.2,
                        initial_vel: [1.2, 4.5, -0.8],
                    })
                })?;
                let count = editor.vfx_preview.step_many(15, 1.0 / 60.0);
                Ok(format!("VFX  /  spark_fountain ({count} particles)"))
            } else {
                let count = editor.vfx_preview.step_many(15, 1.0 / 60.0);
                Ok(format!("VFX preview  /  {count} particles"))
            }
        }
        AuthoringAction::StepVfxPreview => {
            let count = editor.vfx_preview.step_many(10, 1.0 / 60.0);
            Ok(format!("VFX stepped  /  {count} particles"))
        }
    }
}

impl Layout {
    pub(super) fn build_with_ext(
        &self,
        hero: asset_db::AssetId,
        ext: &AuthoringExt,
    ) -> Result<HabitProject, String> {
        let mut project = self.build(hero)?;
        ext.apply_to_project(&mut project)?;
        Ok(project)
    }
}

impl DesktopStudioApp {
    fn require_habit_mut(&mut self) -> Result<&mut Editor, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let editor = self.habit.as_mut().ok_or("Open Level Editor first")?;
        if editor.playing.is_some() {
            return Err("Stop Play before editing".into());
        }
        Ok(editor)
    }

    pub fn habit_authoring_ext(&self) -> Result<&AuthoringExt, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        Ok(self
            .habit
            .as_ref()
            .ok_or("Open Level Editor first")?
            .extensions())
    }

    pub fn habit_set_biome(&mut self, biome: LevelBiome) -> Result<(), String> {
        let e = self.require_habit_mut()?;
        e.edit(|next| {
            next.extensions_mut().set_biome(biome);
            Ok(())
        })?;
        self.mode_status = format!("Biome  /  {}", biome.as_str());
        Ok(())
    }

    pub fn habit_register_prefab(&mut self, tpl: PrefabTemplate) -> Result<(), String> {
        let id = tpl.id.clone();
        let e = self.require_habit_mut()?;
        e.edit(|next| next.extensions_mut().register_prefab(tpl))?;
        self.mode_status = format!("Prefab template  /  {id}");
        Ok(())
    }

    pub fn habit_instantiate_prefab(
        &mut self,
        prefab_id: &str,
        instance_name: &str,
        x: i32,
        z: i32,
    ) -> Result<(), String> {
        let e = self.require_habit_mut()?;
        if e.current().0.iter().any(|&(_, gx, gz)| gx == x && gz == z) {
            return Err("Cell occupied".into());
        }
        e.edit(|next| {
            next.extensions_mut()
                .instantiate_prefab(prefab_id, instance_name, x, z)
        })?;
        self.mode_status = format!("Prefab instance  /  {instance_name}");
        Ok(())
    }

    pub fn habit_set_prefab_instance_override(
        &mut self,
        instance_name: &str,
        key: &str,
        val: &str,
    ) -> Result<(), String> {
        let e = self.require_habit_mut()?;
        e.edit(|next| {
            next.extensions_mut()
                .set_instance_override(instance_name, key, val)
        })?;
        self.mode_status = format!("Override  /  {instance_name}.{key}={val}");
        Ok(())
    }

    pub fn habit_clear_prefab_instance_override(
        &mut self,
        instance_name: &str,
        key: &str,
    ) -> Result<(), String> {
        let e = self.require_habit_mut()?;
        e.edit(|next| {
            next.extensions_mut()
                .clear_instance_override(instance_name, key)
        })?;
        self.mode_status = format!("Cleared override  /  {instance_name}.{key}");
        Ok(())
    }

    pub fn habit_update_prefab_prop(
        &mut self,
        prefab_id: &str,
        key: &str,
        val: &str,
    ) -> Result<usize, String> {
        let e = self.require_habit_mut()?;
        let propagated = e.edit(|next| {
            next.extensions_mut()
                .update_prefab_prop(prefab_id, key, val)
        })?;
        self.mode_status = format!("Propagated {prefab_id}.{key}={val} ({propagated} instances)");
        Ok(propagated)
    }

    pub fn habit_add_script_rule(&mut self, rule: ScriptRule) -> Result<usize, String> {
        let name = rule.name.clone();
        let e = self.require_habit_mut()?;
        let idx = e.edit(|next| next.extensions_mut().add_script_rule(rule))?;
        self.mode_status = format!("Rule  /  {name}");
        Ok(idx)
    }

    pub fn habit_add_vfx_emitter(&mut self, spec: VfxEmitterSpec) -> Result<usize, String> {
        let name = spec.name.clone();
        let e = self.require_habit_mut()?;
        let idx = e.edit(|next| next.extensions_mut().add_vfx_emitter(spec))?;
        self.mode_status = format!("VFX emitter  /  {name}");
        Ok(idx)
    }

    pub fn habit_step_vfx_preview(&mut self, steps: usize, dt: f64) -> Result<usize, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let e = self.habit.as_mut().ok_or("Open Level Editor first")?;
        let count = e.vfx_preview.step_many(steps, dt);
        Ok(count)
    }

    pub fn habit_vfx_preview_particles(&self) -> Result<usize, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let e = self.habit.as_ref().ok_or("Open Level Editor first")?;
        Ok(e.vfx_preview.total_particles())
    }

    /// Snapshots live PIE state including biome, `ScriptGraph` rules, and `VfxEmitter` counts.
    pub fn habit_pie_snapshot(&self) -> Result<HabitPieAuthoringSnapshot, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let e = self.habit.as_ref().ok_or("Open Level Editor first")?;
        let pie = e.playing.as_ref().ok_or("Start Play first")?;
        let emitter_particle_counts = pie
            .emitters()
            .iter()
            .map(|(name, em)| (name.clone(), em.particles.len()))
            .collect();
        Ok(HabitPieAuthoringSnapshot {
            biome: pie.game().biome_theme.biome,
            score: pie.game().score(),
            sprint_enabled: pie.sprint_enabled(),
            tick: pie.tick(),
            rule_values: pie.rule_values().clone(),
            emitter_particle_counts,
            total_particles: pie.total_particles(),
        })
    }

    /// Exports the current Habit Editor level (v1 or v2) to a `.bslevel` file.
    pub fn habit_export_bslevel(&mut self, path: &Path) -> Result<PlayableLevel, String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        let need_art = self.habit.as_ref().is_some_and(|e| e.kit.is_none());
        let art = if need_art {
            Some(self.capture_material_project()?)
        } else {
            None
        };
        let e = self.habit.as_mut().ok_or("Open Level Editor first")?;
        let new_kit = art.map(super::storage::Kit::new).transpose()?;
        let hero = new_kit
            .as_ref()
            .or(e.kit.as_ref())
            .ok_or("Missing artwork")?
            .hero;
        let project = e.current().build_with_ext(hero, e.extensions())?;
        let level = project.save_bslevel(path)?;
        if let Some(kit) = new_kit {
            e.kit = Some(kit);
        }
        Ok(level)
    }
}
