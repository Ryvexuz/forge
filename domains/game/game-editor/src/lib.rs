//! Game level editor: undo/redo hierarchy, isolated PIE, visual scripting, prefabs, VFX, streaming (Node 4.2).

use std::collections::{BTreeMap, BTreeSet};

use asset_db::{AssetId, fnv1a_64};
use game_runtime::{GameRuntime, NavGrid};
use live_link::LiveDocument;
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};

mod habit;
pub use habit::{HabitPie, HabitProject};

pub mod commands;
pub mod heights;
pub mod level_edit;
pub mod session;

mod scene_doc;
pub use scene_doc::{SCENE_DOC_MAX_BYTES, SceneDocError, SceneLoadReport};

#[derive(Debug, Clone, PartialEq)]
pub struct SceneNode {
    pub id: u64,
    pub name: String,
    pub parent: Option<u64>,
    pub pos: [f64; 3],
    pub rot_euler: [f64; 3],
    pub scale: [f64; 3],
    pub mass_kg: f64,
    pub restitution: f64,
    pub asset_id: Option<AssetId>,
    pub prefab_id: Option<String>,
    pub props: BTreeMap<String, String>,
    pub overridden_keys: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrefabTemplate {
    pub id: String,
    pub default_mass_kg: f64,
    pub props: BTreeMap<String, String>,
}

pub struct SceneEditor {
    pub nodes: BTreeMap<u64, SceneNode>,
    pub prefabs: BTreeMap<String, PrefabTemplate>,
    pub brush_radius: f32,
    pub brush_strength: f32,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub biome: LevelBiome,
    pub script_rules: Vec<ScriptRule>,
    pub vfx_emitters: Vec<VfxEmitterSpec>,
    next_id: u64,
    undo_stack: Vec<BTreeMap<u64, SceneNode>>,
    redo_stack: Vec<BTreeMap<u64, SceneNode>>,
    sculpt_undo_stack: Vec<Vec<SculptStamp>>,
    sculpt_redo_stack: Vec<Vec<SculptStamp>>,
    /// Parallel to `undo_stack`/`redo_stack`: whole-document steps (scene loads) also
    /// snapshot the non-node state so one undo restores the entire previous scene.
    undo_aux: Vec<Option<scene_doc::SceneAux>>,
    redo_aux: Vec<Option<scene_doc::SceneAux>>,
}

impl Default for SceneEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneEditor {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            prefabs: BTreeMap::new(),
            brush_radius: 6.0,
            brush_strength: 1.8,
            sculpt_stamps: Vec::new(),
            biome: LevelBiome::Alpine,
            script_rules: Vec::new(),
            vfx_emitters: Vec::new(),
            next_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            sculpt_undo_stack: Vec::new(),
            sculpt_redo_stack: Vec::new(),
            undo_aux: Vec::new(),
            redo_aux: Vec::new(),
        }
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

    pub fn add_script_rule(&mut self, rule: ScriptRule) -> Result<usize, String> {
        if !is_safe_token(&rule.name) {
            return Err("invalid script rule name".into());
        }
        if self.script_rules.len() >= 32 {
            return Err("scene exceeds 32 script rules".into());
        }
        if self.script_rules.iter().any(|r| r.name == rule.name) {
            return Err(format!("duplicate script rule '{}'", rule.name));
        }
        if rule.graph.ops.is_empty() || rule.output >= rule.graph.ops.len() {
            return Err(format!(
                "script rule '{}' has invalid output node",
                rule.name
            ));
        }
        for op in &rule.graph.ops {
            if let ScriptOp::Param(param_name) = op
                && !is_safe_token(param_name)
            {
                return Err(format!(
                    "script rule '{}' has invalid param name '{}'",
                    rule.name, param_name
                ));
            }
        }
        let idx = self.script_rules.len();
        self.script_rules.push(rule);
        Ok(idx)
    }

    pub fn remove_script_rule(&mut self, name: &str) -> bool {
        if let Some(pos) = self.script_rules.iter().position(|r| r.name == name) {
            self.script_rules.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn add_vfx_emitter(&mut self, spec: VfxEmitterSpec) -> Result<usize, String> {
        spec.validate()?;
        if self.vfx_emitters.len() >= 32 {
            return Err("scene exceeds 32 VFX emitters".into());
        }
        if self.vfx_emitters.iter().any(|e| e.name == spec.name) {
            return Err(format!("duplicate VFX emitter '{}'", spec.name));
        }
        let idx = self.vfx_emitters.len();
        self.vfx_emitters.push(spec);
        Ok(idx)
    }

    pub fn remove_vfx_emitter(&mut self, name: &str) -> bool {
        if let Some(pos) = self.vfx_emitters.iter().position(|e| e.name == name) {
            self.vfx_emitters.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn set_brush(&mut self, radius: f32, strength: f32) {
        if radius.is_finite() {
            self.brush_radius = radius.clamp(1.5, 20.0);
        }
        if strength.is_finite() {
            self.brush_strength = strength.clamp(0.25, 6.0);
        }
    }

    pub fn add_sculpt_stamp(&mut self, stamp: SculptStamp) {
        if !stamp.center.iter().all(|v| v.is_finite())
            || !stamp.radius.is_finite()
            || stamp.radius <= 0.0
            || !stamp.delta_y.is_finite()
        {
            return;
        }
        self.sculpt_undo_stack.push(self.sculpt_stamps.clone());
        self.sculpt_redo_stack.clear();
        self.sculpt_stamps.push(stamp);
    }

    pub fn undo_sculpt(&mut self) -> bool {
        let Some(prev) = self.sculpt_undo_stack.pop() else {
            return false;
        };
        self.sculpt_redo_stack.push(self.sculpt_stamps.clone());
        self.sculpt_stamps = prev;
        true
    }

    pub fn redo_sculpt(&mut self) -> bool {
        let Some(next) = self.sculpt_redo_stack.pop() else {
            return false;
        };
        self.sculpt_undo_stack.push(self.sculpt_stamps.clone());
        self.sculpt_stamps = next;
        true
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(self.nodes.clone());
        self.undo_aux.push(None);
        self.redo_stack.clear();
        self.redo_aux.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let aux = self.undo_aux.pop().flatten().map(|aux| self.swap_aux(aux));
        self.redo_stack.push(self.nodes.clone());
        self.redo_aux.push(aux);
        self.nodes = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let aux = self.redo_aux.pop().flatten().map(|aux| self.swap_aux(aux));
        self.undo_stack.push(self.nodes.clone());
        self.undo_aux.push(aux);
        self.nodes = next;
        true
    }

    pub fn create_node(
        &mut self,
        name: impl Into<String>,
        parent: Option<u64>,
        pos: [f64; 3],
        mass_kg: f64,
    ) -> u64 {
        self.push_undo();
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            SceneNode {
                id,
                name: name.into(),
                parent,
                pos,
                rot_euler: [0.0; 3],
                scale: [1.0; 3],
                mass_kg: mass_kg.max(0.01),
                restitution: 0.25,
                asset_id: None,
                prefab_id: None,
                props: BTreeMap::new(),
                overridden_keys: BTreeSet::new(),
            },
        );
        id
    }

    /// Bind an existing asset through the same history as placement edits.
    pub fn bind_asset(
        &mut self,
        id: u64,
        doc: &LiveDocument,
        asset: AssetId,
    ) -> Result<(), String> {
        if doc.db.get(asset).is_none() {
            return Err(format!("missing asset {}", asset.0));
        }
        if !self.nodes.contains_key(&id) {
            return Err(format!("node {id} not found"));
        }
        self.push_undo();
        self.nodes.get_mut(&id).expect("validated node").asset_id = Some(asset);
        Ok(())
    }

    pub fn move_node(&mut self, id: u64, new_pos: [f64; 3]) -> Result<(), String> {
        if !self.nodes.contains_key(&id) {
            return Err(format!("node {id} not found"));
        }
        self.push_undo();
        if let Some(n) = self.nodes.get_mut(&id) {
            n.pos = new_pos;
        }
        Ok(())
    }

    pub fn reparent_node(&mut self, id: u64, new_parent: Option<u64>) -> Result<(), String> {
        if !self.nodes.contains_key(&id) {
            return Err(format!("node {id} not found"));
        }
        if new_parent == Some(id) {
            return Err("cannot parent node to itself".into());
        }
        if let Some(p) = new_parent {
            if !self.nodes.contains_key(&p) {
                return Err(format!("parent node {p} not found"));
            }
            let mut visited = BTreeSet::new();
            let mut cur = Some(p);
            while let Some(anc) = cur {
                if anc == id {
                    return Err(format!(
                        "reparenting node {id} under {p} would create a cycle"
                    ));
                }
                if !visited.insert(anc) {
                    return Err(format!("hierarchy cycle detected at node {anc}"));
                }
                let Some(node) = self.nodes.get(&anc) else {
                    return Err(format!("dangling parent reference to missing node {anc}"));
                };
                cur = node.parent;
            }
        }
        self.push_undo();
        if let Some(n) = self.nodes.get_mut(&id) {
            n.parent = new_parent;
        }
        Ok(())
    }

    pub fn children_of(&self, id: u64) -> Vec<u64> {
        self.nodes
            .values()
            .filter(|n| n.parent == Some(id))
            .map(|n| n.id)
            .collect()
    }

    pub fn ancestors_of(&self, id: u64) -> Result<Vec<u64>, String> {
        let mut node = self
            .nodes
            .get(&id)
            .ok_or_else(|| format!("node {id} not found"))?;
        let mut visited = BTreeSet::new();
        visited.insert(id);
        let mut ancestors = Vec::new();
        while let Some(parent_id) = node.parent {
            if !visited.insert(parent_id) {
                return Err(format!("hierarchy cycle detected at node {parent_id}"));
            }
            let parent = self
                .nodes
                .get(&parent_id)
                .ok_or_else(|| format!("node {} has dangling parent {parent_id}", node.id))?;
            ancestors.push(parent_id);
            node = parent;
        }
        Ok(ancestors)
    }

    fn collect_subtree(&self, id: u64) -> Vec<u64> {
        let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for node in self.nodes.values() {
            if let Some(parent_id) = node.parent {
                children.entry(parent_id).or_default().push(node.id);
            }
        }
        let mut visited = BTreeSet::new();
        let mut order = Vec::new();
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            order.push(cur);
            if let Some(kids) = children.get(&cur) {
                for &kid in kids.iter().rev() {
                    if !visited.contains(&kid) {
                        stack.push(kid);
                    }
                }
            }
        }
        order
    }

    pub fn subtree_of(&self, id: u64) -> Result<Vec<u64>, String> {
        if !self.nodes.contains_key(&id) {
            return Err(format!("node {id} not found"));
        }
        Ok(self.collect_subtree(id))
    }

    pub fn validate_hierarchy(&self) -> Result<(), String> {
        let mut verified = BTreeSet::new();
        for &id in self.nodes.keys() {
            if verified.contains(&id) {
                continue;
            }
            let mut chain = Vec::new();
            let mut visiting = BTreeSet::new();
            let mut cur = Some(id);
            while let Some(node_id) = cur {
                if verified.contains(&node_id) {
                    break;
                }
                if !visiting.insert(node_id) {
                    return Err(format!("hierarchy cycle detected at node {node_id}"));
                }
                let Some(node) = self.nodes.get(&node_id) else {
                    let child_id = chain.last().copied().unwrap_or(id);
                    return Err(format!("node {child_id} has dangling parent {node_id}"));
                };
                chain.push(node_id);
                cur = node.parent;
            }
            verified.extend(chain);
        }
        Ok(())
    }

    pub fn world_position(&self, id: u64) -> Result<[f64; 3], String> {
        let node = self
            .nodes
            .get(&id)
            .ok_or_else(|| format!("node {id} not found"))?;
        check_finite_vec3(node.pos, "pos", id)?;
        check_finite_vec3(node.rot_euler, "rot_euler", id)?;
        check_finite_vec3(node.scale, "scale", id)?;

        let ancestors = self.ancestors_of(id)?;
        let mut world = node.pos;
        for anc_id in ancestors {
            let anc = &self.nodes[&anc_id];
            check_finite_vec3(anc.pos, "pos", anc_id)?;
            check_finite_vec3(anc.rot_euler, "rot_euler", anc_id)?;
            check_finite_vec3(anc.scale, "scale", anc_id)?;
            world = apply_trs(world, anc.pos, anc.rot_euler, anc.scale);
            check_finite_vec3(world, "world position", id)?;
        }
        Ok(world)
    }

    pub fn delete_node(&mut self, id: u64) -> bool {
        if !self.nodes.contains_key(&id) {
            return false;
        }
        self.push_undo();
        self.nodes.remove(&id);
        true
    }

    pub fn delete_subtree(&mut self, id: u64) -> Vec<u64> {
        if !self.nodes.contains_key(&id) {
            return Vec::new();
        }
        let removed = self.collect_subtree(id);
        self.push_undo();
        for node_id in &removed {
            self.nodes.remove(node_id);
        }
        removed
    }

    pub fn register_prefab(&mut self, prefab: PrefabTemplate) {
        self.prefabs.insert(prefab.id.clone(), prefab);
    }

    pub fn instantiate_prefab(
        &mut self,
        prefab_id: &str,
        instance_name: impl Into<String>,
        pos: [f64; 3],
    ) -> Result<u64, String> {
        let tpl = self
            .prefabs
            .get(prefab_id)
            .ok_or_else(|| format!("unknown prefab '{prefab_id}'"))?
            .clone();
        self.push_undo();
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            SceneNode {
                id,
                name: instance_name.into(),
                parent: None,
                pos,
                rot_euler: [0.0; 3],
                scale: [1.0; 3],
                mass_kg: tpl.default_mass_kg,
                restitution: 0.25,
                asset_id: None,
                prefab_id: Some(tpl.id),
                props: tpl.props,
                overridden_keys: BTreeSet::new(),
            },
        );
        Ok(id)
    }

    pub fn set_instance_override(&mut self, id: u64, key: &str, val: &str) -> Result<(), String> {
        if !self.nodes.contains_key(&id) {
            return Err(format!("node {id} not found"));
        }
        self.push_undo();
        if let Some(n) = self.nodes.get_mut(&id) {
            n.props.insert(key.to_string(), val.to_string());
            n.overridden_keys.insert(key.to_string());
        }
        Ok(())
    }

    pub fn clear_instance_override(&mut self, id: u64, key: &str) -> Result<(), String> {
        let prefab_id = self
            .nodes
            .get(&id)
            .ok_or_else(|| format!("node {id} not found"))?
            .prefab_id
            .clone();
        self.push_undo();
        let tpl_val = prefab_id
            .as_deref()
            .and_then(|pid| self.prefabs.get(pid))
            .and_then(|tpl| tpl.props.get(key))
            .cloned();
        if let Some(n) = self.nodes.get_mut(&id) {
            n.overridden_keys.remove(key);
            if let Some(val) = tpl_val {
                n.props.insert(key.to_string(), val);
            }
        }
        Ok(())
    }

    pub fn update_prefab_prop(
        &mut self,
        prefab_id: &str,
        key: &str,
        val: &str,
    ) -> Result<usize, String> {
        let tpl = self
            .prefabs
            .get_mut(prefab_id)
            .ok_or_else(|| format!("unknown prefab '{prefab_id}'"))?;
        tpl.props.insert(key.to_string(), val.to_string());
        let mut propagated = 0;
        for node in self.nodes.values_mut() {
            if node.prefab_id.as_deref() == Some(prefab_id) && !node.overridden_keys.contains(key) {
                node.props.insert(key.to_string(), val.to_string());
                propagated += 1;
            }
        }
        Ok(propagated)
    }

    pub fn spawn_live_part_node(
        &mut self,
        doc: &LiveDocument,
        part_id: &str,
        pos: [f64; 3],
    ) -> Result<u64, String> {
        let body = doc.spawn_game_body(part_id).map_err(|e| e.to_string())?;
        self.push_undo();
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            SceneNode {
                id,
                name: part_id.to_string(),
                parent: None,
                pos,
                rot_euler: [0.0; 3],
                scale: [1.0; 3],
                mass_kg: body.mass_kg,
                restitution: body.restitution_coeff,
                asset_id: Some(body.source_asset),
                prefab_id: None,
                props: BTreeMap::new(),
                overridden_keys: BTreeSet::new(),
            },
        );
        Ok(id)
    }

    pub fn start_pie(&self, nav: NavGrid) -> PieSession {
        let mut runtime = GameRuntime::new(nav);
        for node in self.nodes.values() {
            runtime.spawn_entity(
                node.name.clone(),
                node.pos,
                [0.0; 3],
                node.mass_kg,
                node.restitution,
                node.asset_id,
            );
        }
        PieSession { runtime }
    }

    pub fn authored_digest(&self) -> u64 {
        let mut s = String::new();
        for n in self.nodes.values() {
            s.push_str(&format!(
                "{}:{}:{:.6},{:.6},{:.6}:{:.6};",
                n.id, n.name, n.pos[0], n.pos[1], n.pos[2], n.mass_kg
            ));
        }
        fnv1a_64(s.as_bytes())
    }

    pub fn export_playable_level(&self, name: impl Into<String>) -> PlayableLevel {
        let mut lvl = PlayableLevel::new(name);
        lvl.biome = self.biome;
        lvl.sculpt_stamps = self.sculpt_stamps.clone();
        for n in self.nodes.values() {
            let kind = match n.props.get("kind").map(String::as_str) {
                Some("spawn") => LevelEntityKind::PlayerSpawn,
                Some("crystal") => LevelEntityKind::Crystal,
                Some("drone") => LevelEntityKind::PatrolDrone,
                Some("prop") => LevelEntityKind::Prop,
                _ => {
                    let lower = n.name.to_ascii_lowercase();
                    if lower.contains("spawn") || lower.contains("player") {
                        LevelEntityKind::PlayerSpawn
                    } else if lower.contains("crystal") {
                        LevelEntityKind::Crystal
                    } else if lower.contains("drone") || lower.contains("enemy") {
                        LevelEntityKind::PatrolDrone
                    } else {
                        LevelEntityKind::Prop
                    }
                }
            };
            let pos = [n.pos[0] as f32, n.pos[1] as f32, n.pos[2] as f32];
            if kind == LevelEntityKind::PlayerSpawn {
                lvl.player_spawn = pos;
            }
            let speed = n
                .props
                .get("speed")
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(if kind == LevelEntityKind::PatrolDrone {
                    4.2
                } else {
                    0.0
                });
            lvl.entities.push(LevelEntity {
                id: n.id,
                name: n.name.clone(),
                kind,
                pos,
                yaw: n.rot_euler[1] as f32,
                speed,
            });
        }
        lvl
    }

    pub fn import_playable_level(&mut self, level: &PlayableLevel) {
        self.push_undo();
        self.sculpt_undo_stack.push(self.sculpt_stamps.clone());
        self.sculpt_redo_stack.clear();
        self.biome = level.biome;
        self.sculpt_stamps = level.sculpt_stamps.clone();
        self.nodes.clear();
        let mut max_id = 0_u64;
        for e in &level.entities {
            let id = e.id.max(1);
            max_id = max_id.max(id);
            let mut props = BTreeMap::new();
            props.insert("kind".to_string(), e.kind.as_str().to_string());
            if e.speed > 0.0 {
                props.insert("speed".to_string(), format!("{:.3}", e.speed));
            }
            self.nodes.insert(
                id,
                SceneNode {
                    id,
                    name: e.name.clone(),
                    parent: None,
                    pos: [e.pos[0] as f64, e.pos[1] as f64, e.pos[2] as f64],
                    rot_euler: [0.0, e.yaw as f64, 0.0],
                    scale: [1.0; 3],
                    mass_kg: 10.0,
                    restitution: 0.25,
                    asset_id: None,
                    prefab_id: None,
                    props,
                    overridden_keys: BTreeSet::new(),
                },
            );
        }
        self.next_id = max_id + 1;
    }
}

fn check_finite_vec3(v: [f64; 3], field: &str, id: u64) -> Result<(), String> {
    if v.iter().all(|c| c.is_finite()) {
        Ok(())
    } else {
        Err(format!("non-finite {field} on node {id}"))
    }
}

/// Applies local TRS (`T * Rz * Ry * Rx * S`, radians) to a point in local space.
/// Matches `foundation::DQuat::from_euler_xyz` and `DTransform::transform_point`.
fn apply_trs(point: [f64; 3], pos: [f64; 3], rot_euler: [f64; 3], scale: [f64; 3]) -> [f64; 3] {
    let sx_p = point[0] * scale[0];
    let sy_p = point[1] * scale[1];
    let sz_p = point[2] * scale[2];

    let (sx, cx) = rot_euler[0].sin_cos();
    let (sy, cy) = rot_euler[1].sin_cos();
    let (sz, cz) = rot_euler[2].sin_cos();

    // Rx
    let x1 = sx_p;
    let y1 = cx * sy_p - sx * sz_p;
    let z1 = sx * sy_p + cx * sz_p;

    // Ry
    let x2 = cy * x1 + sy * z1;
    let y2 = y1;
    let z2 = -sy * x1 + cy * z1;

    // Rz
    let x3 = cz * x2 - sz * y2;
    let y3 = sz * x2 + cz * y2;
    let z3 = z2;

    [x3 + pos[0], y3 + pos[1], z3 + pos[2]]
}

pub struct PieSession {
    pub runtime: GameRuntime,
}

impl PieSession {
    pub fn step_frames(&mut self, frames: usize, dt: f64) {
        for _ in 0..frames {
            self.runtime.step_fixed(dt);
        }
    }
}

/// Visual scripting DAG nodes for gameplay triggers/behaviors.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptOp {
    Const(f64),
    Param(String),
    Add(usize, usize),
    Mul(usize, usize),
    Clamp { src: usize, min: f64, max: f64 },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptGraph {
    pub ops: Vec<ScriptOp>,
}

/// Named visual scripting rule evaluated during PIE.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptRule {
    pub name: String,
    pub graph: ScriptGraph,
    pub output: usize,
}

/// Serializable specification for a deterministic [`VfxEmitter`].
#[derive(Debug, Clone, PartialEq)]
pub struct VfxEmitterSpec {
    pub name: String,
    pub origin: [f64; 3],
    pub emit_rate_hz: f64,
    pub particle_life_s: f64,
    pub initial_vel: [f64; 3],
}

impl VfxEmitterSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !is_safe_token(&self.name) {
            return Err("invalid VFX emitter name".into());
        }
        if !self.origin.iter().all(|v| v.is_finite())
            || self.origin[0].abs() > 46.0
            || self.origin[2].abs() > 46.0
            || !(-20.0..=40.0).contains(&self.origin[1])
        {
            return Err(format!("invalid VFX origin on emitter '{}'", self.name));
        }
        if !self
            .initial_vel
            .iter()
            .all(|v| v.is_finite() && v.abs() <= 50.0)
        {
            return Err(format!(
                "invalid VFX initial velocity on emitter '{}'",
                self.name
            ));
        }
        if !self.emit_rate_hz.is_finite() || !(0.0..=200.0).contains(&self.emit_rate_hz) {
            return Err(format!("invalid VFX emit rate on emitter '{}'", self.name));
        }
        if !self.particle_life_s.is_finite() || !(0.05..=30.0).contains(&self.particle_life_s) {
            return Err(format!(
                "invalid VFX particle lifetime on emitter '{}'",
                self.name
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn to_emitter(&self) -> VfxEmitter {
        VfxEmitter::new(
            self.origin,
            self.emit_rate_hz,
            self.particle_life_s,
            self.initial_vel,
        )
    }
}

pub fn is_safe_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && !raw
            .chars()
            .any(|c| c == ',' || c == '\r' || c == '\n' || c.is_control())
}

impl ScriptGraph {
    pub const MAX_NODES: usize = 1024;

    pub fn add_node(&mut self, op: ScriptOp) -> usize {
        let idx = self.ops.len();
        self.ops.push(op);
        idx
    }

    pub fn eval(&self, node_idx: usize, params: &BTreeMap<String, f64>) -> Result<f64, String> {
        self.evaluate(node_idx, params, false)
    }

    // Postorder traversal accepts forward edges and visits each operation once.
    // Project loading also checks disconnected nodes so edits cannot hide a cycle.
    fn evaluate(
        &self,
        output: usize,
        params: &BTreeMap<String, f64>,
        all: bool,
    ) -> Result<f64, String> {
        use ScriptOp::*;
        if self.ops.len() > Self::MAX_NODES {
            return Err(format!("script exceeds {} nodes", Self::MAX_NODES));
        }
        let mut stack = vec![(output, false)];
        if all {
            stack.extend((0..self.ops.len()).map(|i| (i, false)));
        }
        let mut active = vec![false; self.ops.len()];
        let mut values = vec![None::<f64>; self.ops.len()];
        while let Some((i, finish)) = stack.pop() {
            let op = self
                .ops
                .get(i)
                .ok_or_else(|| format!("invalid script node index {i}"))?;
            if values[i].is_some() {
                continue;
            }
            if !finish {
                if active[i] {
                    return Err(format!("script cycle at node {i}"));
                }
                active[i] = true;
                stack.push((i, true));
                match op {
                    Add(a, b) | Mul(a, b) => stack.extend([(*a, false), (*b, false)]),
                    Clamp { src, .. } => stack.push((*src, false)),
                    Const(_) | Param(_) => {}
                }
                continue;
            }
            let input = |j: usize| values[j].expect("input visited before parent");
            let value: f64 = match op {
                Const(v) => *v,
                Param(k) => *params
                    .get(k)
                    .ok_or_else(|| format!("missing script param '{k}' at node {i}"))?,
                Add(a, b) => input(*a) + input(*b),
                Mul(a, b) => input(*a) * input(*b),
                Clamp { src, min, max } => {
                    if !min.is_finite() || !max.is_finite() || min > max {
                        return Err(format!("invalid clamp bounds at script node {i}"));
                    }
                    input(*src).clamp(*min, *max)
                }
            };
            if !value.is_finite() {
                return Err(format!("non-finite script value at node {i}"));
            }
            values[i] = Some(value);
            active[i] = false;
        }
        Ok(values[output].expect("requested output was evaluated"))
    }
}

/// Deterministic VFX particle emitter.
#[derive(Debug, Clone)]
pub struct Particle {
    pub pos: [f64; 3],
    pub vel: [f64; 3],
    pub age_s: f64,
    pub life_s: f64,
}

#[derive(Debug, Clone)]
pub struct VfxEmitter {
    pub origin: [f64; 3],
    pub emit_rate_hz: f64,
    pub particle_life_s: f64,
    pub initial_vel: [f64; 3],
    accum: f64,
    pub particles: Vec<Particle>,
}

impl VfxEmitter {
    pub fn new(
        origin: [f64; 3],
        emit_rate_hz: f64,
        particle_life_s: f64,
        initial_vel: [f64; 3],
    ) -> Self {
        Self {
            origin,
            emit_rate_hz,
            particle_life_s,
            initial_vel,
            accum: 0.0,
            particles: Vec::new(),
        }
    }

    pub fn step(&mut self, dt: f64) {
        self.accum += dt * self.emit_rate_hz;
        while self.accum >= 1.0 {
            self.accum -= 1.0;
            self.particles.push(Particle {
                pos: self.origin,
                vel: self.initial_vel,
                age_s: 0.0,
                life_s: self.particle_life_s,
            });
        }
        for p in &mut self.particles {
            p.age_s += dt;
            p.vel[1] -= 9.81 * dt;
            for axis in 0..3 {
                p.pos[axis] += p.vel[axis] * dt;
            }
        }
        self.particles.retain(|p| p.age_s < p.life_s);
    }
}

pub type ChunkCoord = (i32, i32);

/// Grid chunk level streaming manager.
#[derive(Debug, Clone)]
pub struct StreamingWorld {
    pub chunk_size_m: f64,
    pub loaded: BTreeSet<ChunkCoord>,
}

impl StreamingWorld {
    pub fn new(chunk_size_m: f64) -> Self {
        Self {
            chunk_size_m: chunk_size_m.max(1.0),
            loaded: BTreeSet::new(),
        }
    }

    pub fn update_viewer(
        &mut self,
        pos: [f64; 3],
        radius_m: f64,
    ) -> (Vec<ChunkCoord>, Vec<ChunkCoord>) {
        let min_cx = ((pos[0] - radius_m) / self.chunk_size_m).floor() as i32;
        let max_cx = ((pos[0] + radius_m) / self.chunk_size_m).floor() as i32;
        let min_cz = ((pos[2] - radius_m) / self.chunk_size_m).floor() as i32;
        let max_cz = ((pos[2] + radius_m) / self.chunk_size_m).floor() as i32;

        let mut target = BTreeSet::new();
        for cx in min_cx..=max_cx {
            for cz in min_cz..=max_cz {
                let center_x = (f64::from(cx) + 0.5) * self.chunk_size_m;
                let center_z = (f64::from(cz) + 0.5) * self.chunk_size_m;
                let d2 = (center_x - pos[0]).powi(2) + (center_z - pos[2]).powi(2);
                if d2 <= (radius_m + 0.75 * self.chunk_size_m).powi(2) {
                    target.insert((cx, cz));
                }
            }
        }

        let loaded_now: Vec<_> = target.difference(&self.loaded).copied().collect();
        let unloaded_now: Vec<_> = self.loaded.difference(&target).copied().collect();
        self.loaded = target;
        (loaded_now, unloaded_now)
    }
}
