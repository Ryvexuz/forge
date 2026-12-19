//! Lossless, line-based scene document (`BSSCENE 1`) plus subtree duplication and grid snapping.
//!
//! Unlike [`SceneEditor::export_playable_level`], which flattens the scene into a runtime
//! level, the scene document keeps every authored field: hierarchy, full TRS, mass,
//! restitution, asset bindings, prefab templates and instance overrides, script rules,
//! VFX emitters, biome and sculpt stamps.
//!
//! # Format
//!
//! One record per line, tokens separated by a single space, every line ending in `\n`:
//!
//! ```text
//! BSSCENE 1
//! biome <alpine|forest|volcanic>
//! stamp <cx> <cy> <cz> <radius> <delta_y>
//! prefab <id> <default_mass_kg>
//! prefab_prop <prefab_id> <key> <value>
//! node <id> <parent|-> <name> <px> <py> <pz> <rx> <ry> <rz> <sx> <sy> <sz> <mass_kg> <restitution> <asset|-> <prefab|->
//! prop <node_id> <key> <value>
//! override <node_id> <key>
//! rule <name> <output> <op>...
//! vfx <name> <ox> <oy> <oz> <emit_rate_hz> <particle_life_s> <vx> <vy> <vz>
//! end
//! ```
//!
//! Floats use Rust's shortest round-trip `{:?}` form. String tokens are percent-escaped:
//! bytes outside printable ASCII, `%` and space become `%XX`, the empty string is `%`
//! and the literal string `-` is `%2D` (a bare `-` means "none"). Script ops are
//! `c:<f64>`, `p:<param>`, `a:<i>:<j>`, `m:<i>:<j>` and `k:<src>:<min>:<max>`.
//! Records are emitted in `BTreeMap` order (rules and emitters keep their list order),
//! so saving is deterministic and save → load → save is byte-identical.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use asset_db::AssetId;
use live_link::level::{LevelBiome, SculptStamp};

use crate::{
    PrefabTemplate, SceneEditor, SceneNode, ScriptGraph, ScriptOp, ScriptRule, VfxEmitterSpec,
    is_safe_token,
};

/// Largest scene document [`SceneEditor::load_scene_text`] accepts (4 MiB).
pub const SCENE_DOC_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Largest node count [`SceneEditor::load_scene_text`] accepts.
const SCENE_DOC_MAX_NODES: usize = 100_000;

const HEADER_MAGIC: &str = "BSSCENE";
const HEADER_VERSION: &str = "1";

/// Why a scene document was rejected. A rejected load never changes the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneDocError {
    /// The document is larger than [`SCENE_DOC_MAX_BYTES`].
    TooLarge { bytes: usize, max: usize },
    /// The document declares more nodes than the loader accepts.
    TooManyNodes { max: usize },
    /// The first line is not a `BSSCENE <version>` header.
    BadHeader(String),
    /// The header names a version this build cannot read.
    UnsupportedVersion(String),
    /// A record is malformed (1-based line number).
    Parse { line: usize, msg: String },
    /// The records parse but describe an invalid scene.
    Invalid(String),
}

impl fmt::Display for SceneDocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, max } => {
                write!(f, "scene document is {bytes} bytes, limit is {max}")
            }
            Self::TooManyNodes { max } => write!(f, "scene document exceeds {max} nodes"),
            Self::BadHeader(h) => write!(f, "bad scene document header '{h}'"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported scene document version '{v}'"),
            Self::Parse { line, msg } => write!(f, "scene document line {line}: {msg}"),
            Self::Invalid(msg) => write!(f, "invalid scene document: {msg}"),
        }
    }
}

impl std::error::Error for SceneDocError {}

/// Summary of a successful [`SceneEditor::load_scene_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneLoadReport {
    pub nodes: usize,
    pub prefabs: usize,
    pub script_rules: usize,
    pub vfx_emitters: usize,
    pub sculpt_stamps: usize,
    /// Id the next created node will receive (`max node id + 1`).
    pub next_id: u64,
}

/// Non-node editor state captured by whole-document undo steps.
pub(crate) struct SceneAux {
    prefabs: BTreeMap<String, PrefabTemplate>,
    script_rules: Vec<ScriptRule>,
    vfx_emitters: Vec<VfxEmitterSpec>,
    biome: LevelBiome,
    sculpt_stamps: Vec<SculptStamp>,
    next_id: u64,
}

impl SceneEditor {
    /// Installs `aux` as the current non-node state and returns the state it replaced.
    pub(crate) fn swap_aux(&mut self, aux: SceneAux) -> SceneAux {
        SceneAux {
            prefabs: std::mem::replace(&mut self.prefabs, aux.prefabs),
            script_rules: std::mem::replace(&mut self.script_rules, aux.script_rules),
            vfx_emitters: std::mem::replace(&mut self.vfx_emitters, aux.vfx_emitters),
            biome: std::mem::replace(&mut self.biome, aux.biome),
            sculpt_stamps: std::mem::replace(&mut self.sculpt_stamps, aux.sculpt_stamps),
            next_id: std::mem::replace(&mut self.next_id, aux.next_id),
        }
    }

    /// Serializes the whole authored scene to a deterministic `BSSCENE 1` document.
    pub fn save_scene_text(&self) -> String {
        let mut out = String::new();
        out.push_str(HEADER_MAGIC);
        out.push(' ');
        out.push_str(HEADER_VERSION);
        out.push('\n');
        out.push_str(&format!("biome {}\n", self.biome.as_str()));
        for st in &self.sculpt_stamps {
            out.push_str(&format!(
                "stamp {:?} {:?} {:?} {:?} {:?}\n",
                st.center[0], st.center[1], st.center[2], st.radius, st.delta_y
            ));
        }
        for (id, tpl) in &self.prefabs {
            out.push_str(&format!(
                "prefab {} {:?}\n",
                escape(id),
                tpl.default_mass_kg
            ));
            for (k, v) in &tpl.props {
                out.push_str(&format!(
                    "prefab_prop {} {} {}\n",
                    escape(id),
                    escape(k),
                    escape(v)
                ));
            }
        }
        for n in self.nodes.values() {
            out.push_str(&format!(
                "node {} {} {} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {} {}\n",
                n.id,
                n.parent.map_or_else(|| "-".to_string(), |p| p.to_string()),
                escape(&n.name),
                n.pos[0],
                n.pos[1],
                n.pos[2],
                n.rot_euler[0],
                n.rot_euler[1],
                n.rot_euler[2],
                n.scale[0],
                n.scale[1],
                n.scale[2],
                n.mass_kg,
                n.restitution,
                n.asset_id
                    .map_or_else(|| "-".to_string(), |a| a.0.to_string()),
                n.prefab_id
                    .as_deref()
                    .map_or_else(|| "-".to_string(), escape),
            ));
            for (k, v) in &n.props {
                out.push_str(&format!("prop {} {} {}\n", n.id, escape(k), escape(v)));
            }
            for k in &n.overridden_keys {
                out.push_str(&format!("override {} {}\n", n.id, escape(k)));
            }
        }
        for rule in &self.script_rules {
            out.push_str(&format!("rule {} {}", escape(&rule.name), rule.output));
            for op in &rule.graph.ops {
                out.push(' ');
                out.push_str(&encode_op(op));
            }
            out.push('\n');
        }
        for e in &self.vfx_emitters {
            out.push_str(&format!(
                "vfx {} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}\n",
                escape(&e.name),
                e.origin[0],
                e.origin[1],
                e.origin[2],
                e.emit_rate_hz,
                e.particle_life_s,
                e.initial_vel[0],
                e.initial_vel[1],
                e.initial_vel[2],
            ));
        }
        out.push_str("end\n");
        out
    }

    /// Replaces the scene with a `BSSCENE 1` document.
    ///
    /// The document is parsed into a staging editor and fully validated first; on any
    /// error the editor is left untouched. On success the swap is a single undo step
    /// (undo restores nodes, prefabs, rules, emitters, biome and stamps) and the next
    /// node id becomes `max node id + 1`.
    pub fn load_scene_text(&mut self, text: &str) -> Result<SceneLoadReport, SceneDocError> {
        let staged = parse_document(text)?;
        let max_id = staged.nodes.keys().next_back().copied().unwrap_or(0);
        let next_id = max_id
            .checked_add(1)
            .ok_or_else(|| SceneDocError::Invalid("node id space exhausted".into()))?;
        let report = SceneLoadReport {
            nodes: staged.nodes.len(),
            prefabs: staged.prefabs.len(),
            script_rules: staged.script_rules.len(),
            vfx_emitters: staged.vfx_emitters.len(),
            sculpt_stamps: staged.sculpt_stamps.len(),
            next_id,
        };
        let SceneEditor {
            nodes,
            prefabs,
            script_rules,
            vfx_emitters,
            biome,
            sculpt_stamps,
            ..
        } = staged;
        self.push_undo();
        let prev = self.swap_aux(SceneAux {
            prefabs,
            script_rules,
            vfx_emitters,
            biome,
            sculpt_stamps,
            next_id,
        });
        if let Some(slot) = self.undo_aux.last_mut() {
            *slot = Some(prev);
        }
        self.nodes = nodes;
        Ok(report)
    }

    /// Deep-copies the subtree rooted at `root` with fresh ids, parenting the copy under
    /// the original root's parent and offsetting only the copied root's local position.
    /// Returns the old → new id map. One undo step.
    pub fn duplicate_subtree(
        &mut self,
        root: u64,
        offset: [f64; 3],
    ) -> Result<BTreeMap<u64, u64>, String> {
        let root_node = self
            .nodes
            .get(&root)
            .ok_or_else(|| format!("node {root} not found"))?;
        if !offset.iter().all(|c| c.is_finite()) {
            return Err("duplicate offset must be finite".into());
        }
        let new_root_pos = [
            root_node.pos[0] + offset[0],
            root_node.pos[1] + offset[1],
            root_node.pos[2] + offset[2],
        ];
        if !new_root_pos.iter().all(|c| c.is_finite()) {
            return Err(format!("duplicated position of node {root} is not finite"));
        }
        let root_parent = root_node.parent;
        let order = self.collect_subtree(root);
        let count = u64::try_from(order.len()).map_err(|_| "subtree too large".to_string())?;
        self.next_id
            .checked_add(count)
            .ok_or_else(|| "node id space exhausted".to_string())?;

        let mut map = BTreeMap::new();
        for (i, &old) in order.iter().enumerate() {
            map.insert(old, self.next_id + i as u64);
        }
        let mut copies = Vec::with_capacity(order.len());
        for &old in &order {
            let mut copy = self.nodes[&old].clone();
            copy.id = map[&old];
            if old == root {
                copy.parent = root_parent;
                copy.pos = new_root_pos;
            } else {
                copy.parent = copy.parent.map(|p| map.get(&p).copied().unwrap_or(p));
            }
            copies.push(copy);
        }

        self.push_undo();
        self.next_id += count;
        for copy in copies {
            self.nodes.insert(copy.id, copy);
        }
        Ok(map)
    }

    /// Snaps the local position of each listed node to the nearest multiple of `cell`.
    /// Returns how many nodes moved. One undo step (none if nothing moved).
    pub fn snap_to_grid(&mut self, ids: &[u64], cell: f64) -> Result<usize, String> {
        if !cell.is_finite() || cell <= 0.0 {
            return Err(format!("grid cell must be finite and > 0, got {cell}"));
        }
        let unique: BTreeSet<u64> = ids.iter().copied().collect();
        let mut updates = Vec::new();
        for &id in &unique {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| format!("node {id} not found"))?;
            let mut snapped = [0.0; 3];
            for axis in 0..3 {
                snapped[axis] = (node.pos[axis] / cell).round() * cell;
            }
            if !snapped.iter().all(|c| c.is_finite()) {
                return Err(format!("snapped position of node {id} is not finite"));
            }
            if snapped != node.pos {
                updates.push((id, snapped));
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        self.push_undo();
        for &(id, pos) in &updates {
            if let Some(n) = self.nodes.get_mut(&id) {
                n.pos = pos;
            }
        }
        Ok(updates.len())
    }
}

fn parse_document(text: &str) -> Result<SceneEditor, SceneDocError> {
    if text.len() > SCENE_DOC_MAX_BYTES {
        return Err(SceneDocError::TooLarge {
            bytes: text.len(),
            max: SCENE_DOC_MAX_BYTES,
        });
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let header = lines.first().copied().unwrap_or("");
    match header.split(' ').collect::<Vec<_>>().as_slice() {
        [HEADER_MAGIC, HEADER_VERSION] => {}
        [HEADER_MAGIC, version] => {
            return Err(SceneDocError::UnsupportedVersion((*version).into()));
        }
        _ => return Err(SceneDocError::BadHeader(header.chars().take(64).collect())),
    }

    let mut ed = SceneEditor::new();
    let mut saw_biome = false;
    let mut ended = false;
    for (idx, line) in lines.iter().enumerate().skip(1) {
        let line_no = idx + 1;
        let err = |msg: String| SceneDocError::Parse { line: line_no, msg };
        if ended {
            return Err(err("record after 'end'".into()));
        }
        let toks: Vec<&str> = line.split(' ').collect();
        if toks.iter().any(|t| t.is_empty()) {
            return Err(err("empty token".into()));
        }
        let want = |n: usize| -> Result<(), SceneDocError> {
            if toks.len() == n {
                Ok(())
            } else {
                Err(err(format!(
                    "'{}' record needs {} fields, found {}",
                    toks[0],
                    n - 1,
                    toks.len() - 1
                )))
            }
        };
        match toks[0] {
            "end" => {
                want(1)?;
                ended = true;
            }
            "biome" => {
                want(2)?;
                if saw_biome {
                    return Err(err("duplicate biome record".into()));
                }
                saw_biome = true;
                ed.biome = LevelBiome::parse(toks[1]).map_err(|e| err(format!("{e:?}")))?;
            }
            "stamp" => {
                want(6)?;
                let mut v = [0.0_f32; 5];
                for (slot, tok) in v.iter_mut().zip(&toks[1..]) {
                    *slot = tok
                        .parse::<f32>()
                        .map_err(|_| err(format!("bad number '{tok}'")))?;
                }
                if !v.iter().all(|c| c.is_finite()) || v[3] <= 0.0 {
                    return Err(err("sculpt stamp must be finite with radius > 0".into()));
                }
                ed.sculpt_stamps.push(SculptStamp {
                    center: [v[0], v[1], v[2]],
                    radius: v[3],
                    delta_y: v[4],
                });
            }
            "prefab" => {
                want(3)?;
                let id = unescape(toks[1]).map_err(&err)?;
                if !is_safe_token(&id) {
                    return Err(err(format!("unsafe prefab id '{id}'")));
                }
                let mass = parse_f64(toks[2]).map_err(&err)?;
                if !mass.is_finite() || mass <= 0.0 {
                    return Err(err(format!("prefab '{id}' mass must be finite and > 0")));
                }
                if ed.prefabs.contains_key(&id) {
                    return Err(err(format!("duplicate prefab '{id}'")));
                }
                ed.prefabs.insert(
                    id.clone(),
                    PrefabTemplate {
                        id,
                        default_mass_kg: mass,
                        props: BTreeMap::new(),
                    },
                );
            }
            "prefab_prop" => {
                want(4)?;
                let id = unescape(toks[1]).map_err(&err)?;
                let key = unescape(toks[2]).map_err(&err)?;
                let val = unescape(toks[3]).map_err(&err)?;
                let tpl = ed
                    .prefabs
                    .get_mut(&id)
                    .ok_or_else(|| err(format!("prop for undeclared prefab '{id}'")))?;
                if tpl.props.insert(key.clone(), val).is_some() {
                    return Err(err(format!("duplicate prefab prop '{key}'")));
                }
            }
            "node" => {
                want(17)?;
                if ed.nodes.len() >= SCENE_DOC_MAX_NODES {
                    return Err(SceneDocError::TooManyNodes {
                        max: SCENE_DOC_MAX_NODES,
                    });
                }
                let id = parse_u64(toks[1]).map_err(&err)?;
                if id == 0 {
                    return Err(err("node id 0 is reserved".into()));
                }
                if ed.nodes.contains_key(&id) {
                    return Err(err(format!("duplicate node id {id}")));
                }
                let parent = match toks[2] {
                    "-" => None,
                    t => Some(parse_u64(t).map_err(&err)?),
                };
                let name = unescape(toks[3]).map_err(&err)?;
                if !is_safe_token(&name) {
                    return Err(err(format!("unsafe node name '{name}'")));
                }
                let mut f = [0.0_f64; 11];
                for (slot, tok) in f.iter_mut().zip(&toks[4..15]) {
                    *slot = parse_f64(tok).map_err(&err)?;
                }
                if !f.iter().all(|c| c.is_finite()) {
                    return Err(err(format!("non-finite value on node {id}")));
                }
                if f[9] <= 0.0 {
                    return Err(err(format!("node {id} mass must be > 0")));
                }
                let asset_id = match toks[15] {
                    "-" => None,
                    t => Some(AssetId(parse_u64(t).map_err(&err)?)),
                };
                let prefab_id = match toks[16] {
                    "-" => None,
                    t => {
                        let pid = unescape(t).map_err(&err)?;
                        if !is_safe_token(&pid) {
                            return Err(err(format!("unsafe prefab id '{pid}'")));
                        }
                        Some(pid)
                    }
                };
                ed.nodes.insert(
                    id,
                    SceneNode {
                        id,
                        name,
                        parent,
                        pos: [f[0], f[1], f[2]],
                        rot_euler: [f[3], f[4], f[5]],
                        scale: [f[6], f[7], f[8]],
                        mass_kg: f[9],
                        restitution: f[10],
                        asset_id,
                        prefab_id,
                        props: BTreeMap::new(),
                        overridden_keys: BTreeSet::new(),
                    },
                );
            }
            "prop" => {
                want(4)?;
                let id = parse_u64(toks[1]).map_err(&err)?;
                let key = unescape(toks[2]).map_err(&err)?;
                let val = unescape(toks[3]).map_err(&err)?;
                let node = ed
                    .nodes
                    .get_mut(&id)
                    .ok_or_else(|| err(format!("prop for undeclared node {id}")))?;
                if node.props.insert(key.clone(), val).is_some() {
                    return Err(err(format!("duplicate prop '{key}' on node {id}")));
                }
            }
            "override" => {
                want(3)?;
                let id = parse_u64(toks[1]).map_err(&err)?;
                let key = unescape(toks[2]).map_err(&err)?;
                let node = ed
                    .nodes
                    .get_mut(&id)
                    .ok_or_else(|| err(format!("override for undeclared node {id}")))?;
                if !node.overridden_keys.insert(key.clone()) {
                    return Err(err(format!("duplicate override '{key}' on node {id}")));
                }
            }
            "rule" => {
                if toks.len() < 4 {
                    return Err(err("'rule' record needs a name, an output and ops".into()));
                }
                let name = unescape(toks[1]).map_err(&err)?;
                let output = toks[2]
                    .parse::<usize>()
                    .map_err(|_| err(format!("bad index '{}'", toks[2])))?;
                if toks.len() - 3 > ScriptGraph::MAX_NODES {
                    return Err(err(format!(
                        "script rule exceeds {} nodes",
                        ScriptGraph::MAX_NODES
                    )));
                }
                let mut graph = ScriptGraph::default();
                for tok in &toks[3..] {
                    graph.add_node(decode_op(tok).map_err(&err)?);
                }
                validate_script_graph(&graph).map_err(&err)?;
                ed.add_script_rule(ScriptRule {
                    name,
                    graph,
                    output,
                })
                .map_err(err)?;
            }
            "vfx" => {
                want(10)?;
                let name = unescape(toks[1]).map_err(&err)?;
                let mut f = [0.0_f64; 8];
                for (slot, tok) in f.iter_mut().zip(&toks[2..]) {
                    *slot = parse_f64(tok).map_err(&err)?;
                }
                ed.add_vfx_emitter(VfxEmitterSpec {
                    name,
                    origin: [f[0], f[1], f[2]],
                    emit_rate_hz: f[3],
                    particle_life_s: f[4],
                    initial_vel: [f[5], f[6], f[7]],
                })
                .map_err(err)?;
            }
            other => {
                return Err(err(format!(
                    "unknown record '{}'",
                    other.chars().take(32).collect::<String>()
                )));
            }
        }
    }
    if !ended || !text.ends_with('\n') {
        return Err(SceneDocError::Invalid(
            "document is truncated (missing 'end' record)".into(),
        ));
    }

    ed.validate_hierarchy().map_err(SceneDocError::Invalid)?;
    for node in ed.nodes.values() {
        if let Some(pid) = node.prefab_id.as_deref()
            && !ed.prefabs.contains_key(pid)
        {
            return Err(SceneDocError::Invalid(format!(
                "node {} references unregistered prefab '{pid}'",
                node.id
            )));
        }
        if node.overridden_keys.is_empty() {
            continue;
        }
        let Some(pid) = node.prefab_id.as_deref() else {
            return Err(SceneDocError::Invalid(format!(
                "node {} has overrides but no prefab",
                node.id
            )));
        };
        if !ed.prefabs.contains_key(pid) {
            return Err(SceneDocError::Invalid(format!(
                "node {} overrides unregistered prefab '{pid}'",
                node.id
            )));
        }
        if let Some(key) = node
            .overridden_keys
            .iter()
            .find(|k| !node.props.contains_key(*k))
        {
            return Err(SceneDocError::Invalid(format!(
                "node {} overrides missing prop '{key}'",
                node.id
            )));
        }
    }
    Ok(ed)
}

/// Structural checks a loaded script graph must pass before it is installed:
/// node budget, finite constants, finite and ordered clamp bounds, in-bounds
/// operand indices and no cycles (checked over every node, not only those
/// reachable from the output, so a disconnected cycle cannot hide).
fn validate_script_graph(graph: &ScriptGraph) -> Result<(), String> {
    let n = graph.ops.len();
    if n > ScriptGraph::MAX_NODES {
        return Err(format!(
            "script rule exceeds {} nodes",
            ScriptGraph::MAX_NODES
        ));
    }
    let check = |i: usize, j: usize| {
        if j < n {
            Ok(j)
        } else {
            Err(format!("script node {i} references out-of-range node {j}"))
        }
    };
    let mut deps: Vec<Vec<usize>> = Vec::with_capacity(n);
    for (i, op) in graph.ops.iter().enumerate() {
        deps.push(match op {
            ScriptOp::Const(v) => {
                if !v.is_finite() {
                    return Err(format!("non-finite constant at script node {i}"));
                }
                Vec::new()
            }
            ScriptOp::Param(_) => Vec::new(),
            ScriptOp::Add(a, b) | ScriptOp::Mul(a, b) => vec![check(i, *a)?, check(i, *b)?],
            ScriptOp::Clamp { src, min, max } => {
                if !min.is_finite() || !max.is_finite() || min > max {
                    return Err(format!("invalid clamp bounds at script node {i}"));
                }
                vec![check(i, *src)?]
            }
        });
    }
    // Iterative three-colour DFS: 0 = unvisited, 1 = on stack, 2 = done.
    let mut state = vec![0_u8; n];
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        let mut stack = vec![(root, 0_usize)];
        state[root] = 1;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if let Some(&dep) = deps[node].get(*next) {
                *next += 1;
                match state[dep] {
                    0 => {
                        state[dep] = 1;
                        stack.push((dep, 0));
                    }
                    1 => return Err(format!("script cycle at node {dep}")),
                    _ => {}
                }
            } else {
                state[node] = 2;
                stack.pop();
            }
        }
    }
    Ok(())
}

fn parse_f64(tok: &str) -> Result<f64, String> {
    tok.parse::<f64>()
        .map_err(|_| format!("bad number '{tok}'"))
}

fn parse_u64(tok: &str) -> Result<u64, String> {
    tok.parse::<u64>().map_err(|_| format!("bad id '{tok}'"))
}

fn encode_op(op: &ScriptOp) -> String {
    match op {
        ScriptOp::Const(v) => format!("c:{v:?}"),
        ScriptOp::Param(p) => format!("p:{}", escape(p)),
        ScriptOp::Add(a, b) => format!("a:{a}:{b}"),
        ScriptOp::Mul(a, b) => format!("m:{a}:{b}"),
        ScriptOp::Clamp { src, min, max } => format!("k:{src}:{min:?}:{max:?}"),
    }
}

fn decode_op(tok: &str) -> Result<ScriptOp, String> {
    let bad = || format!("bad script op '{tok}'");
    let (kind, rest) = tok.split_once(':').ok_or_else(bad)?;
    let idx = |s: &str| s.parse::<usize>().map_err(|_| bad());
    let parts: Vec<&str> = rest.split(':').collect();
    match (kind, parts.as_slice()) {
        ("c", [v]) => Ok(ScriptOp::Const(parse_f64(v)?)),
        ("p", _) => Ok(ScriptOp::Param(unescape(rest)?)),
        ("a", [a, b]) => Ok(ScriptOp::Add(idx(a)?, idx(b)?)),
        ("m", [a, b]) => Ok(ScriptOp::Mul(idx(a)?, idx(b)?)),
        ("k", [src, min, max]) => Ok(ScriptOp::Clamp {
            src: idx(src)?,
            min: parse_f64(min)?,
            max: parse_f64(max)?,
        }),
        _ => Err(bad()),
    }
}

/// Percent-escapes a string into a single non-empty token without spaces.
fn escape(s: &str) -> String {
    if s.is_empty() {
        return "%".into();
    }
    if s == "-" {
        return "%2D".into();
    }
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if (0x21..=0x7E).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn unescape(tok: &str) -> Result<String, String> {
    if tok == "%" {
        return Ok(String::new());
    }
    let bytes = tok.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .filter(|h| {
                    h.bytes()
                        .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
                })
                .ok_or_else(|| format!("bad escape in token '{tok}'"))?;
            out.push(
                u8::from_str_radix(hex, 16).map_err(|_| format!("bad escape in token '{tok}'"))?,
            );
            i += 3;
        } else if (0x21..=0x7E).contains(&b) {
            out.push(b);
            i += 1;
        } else {
            return Err(format!("raw byte 0x{b:02X} in token"));
        }
    }
    String::from_utf8(out).map_err(|_| format!("token '{tok}' is not UTF-8"))
}
