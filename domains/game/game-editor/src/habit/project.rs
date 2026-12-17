//! Text snapshot for editable Habit levels. BSLEVEL alone cannot carry script
//! connections, overrides or the hero binding, and rounds scene positions.
use super::HabitProject;
use crate::{
    PrefabTemplate, SceneEditor, SceneNode, ScriptGraph, ScriptOp, ScriptRule, VfxEmitterSpec,
};
use asset_db::AssetId;
use live_link::level::{LevelBiome, SculptStamp};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_BYTES: usize = 1024 * 1024;
const HEADER: &str = "HABIT 1";
const HEADER_V2: &str = "HABIT 2";
static SAFE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

impl HabitProject {
    pub fn to_text(&self) -> Result<String, String> {
        let (level, _) = self.level()?;
        self.permissions(&level)?;
        self.validate_rules(&level)?;
        let s = &self.scene;
        let is_v2 = self.has_v2_features();
        let header = if is_v2 { HEADER_V2 } else { HEADER };
        let mut out = format!(
            "{header}\nscene,{},{},{},{},{},{}\n",
            self.name,
            s.biome.as_str(),
            s.brush_radius,
            s.brush_strength,
            s.next_id,
            self.output
        );
        for node in s.nodes.values() {
            let asset = node
                .asset_id
                .map(|a| a.0.to_string())
                .unwrap_or_else(|| "-".into());
            writeln!(
                out,
                "node,{},{},{},{},{},{},{},{},{},{}",
                node.id,
                node.name,
                node.props["kind"],
                node.pos[0],
                node.pos[2],
                node.rot_euler[1],
                node.mass_kg,
                node.restitution,
                asset,
                node.overridden_keys.contains("kind")
            )
            .unwrap();
        }
        for st in &s.sculpt_stamps {
            writeln!(
                out,
                "stamp,{},{},{},{},{}",
                st.center[0], st.center[1], st.center[2], st.radius, st.delta_y
            )
            .unwrap();
        }
        use ScriptOp::*;
        for op in &self.sprint.ops {
            match op {
                Const(x) => writeln!(out, "const,{x}"),
                Param(name) => writeln!(out, "param,{name}"),
                Add(a, b) => writeln!(out, "add,{a},{b}"),
                Mul(a, b) => writeln!(out, "mul,{a},{b}"),
                Clamp { src, min, max } => writeln!(out, "clamp,{src},{min},{max}"),
            }
            .unwrap();
        }
        if is_v2 {
            for (pid, tpl) in &s.prefabs {
                writeln!(out, "prefab,{pid},{}", tpl.default_mass_kg).unwrap();
                for (k, v) in &tpl.props {
                    writeln!(out, "prefab_prop,{pid},{k},{v}").unwrap();
                }
            }
            for node in s.nodes.values() {
                if let Some(pid) = &node.prefab_id {
                    writeln!(out, "node_prefab,{},{pid}", node.id).unwrap();
                    for (k, v) in &node.props {
                        if k == "kind" {
                            continue;
                        }
                        writeln!(
                            out,
                            "node_prop,{},{k},{v},{}",
                            node.id,
                            node.overridden_keys.contains(k)
                        )
                        .unwrap();
                    }
                }
            }
            for (idx, rule) in s.script_rules.iter().enumerate() {
                writeln!(out, "rule,{idx},{},{}", rule.name, rule.output).unwrap();
                for op in &rule.graph.ops {
                    match op {
                        Const(x) => writeln!(out, "rule_op,{idx},const,{x}"),
                        Param(name) => writeln!(out, "rule_op,{idx},param,{name}"),
                        Add(a, b) => writeln!(out, "rule_op,{idx},add,{a},{b}"),
                        Mul(a, b) => writeln!(out, "rule_op,{idx},mul,{a},{b}"),
                        Clamp { src, min, max } => {
                            writeln!(out, "rule_op,{idx},clamp,{src},{min},{max}")
                        }
                    }
                    .unwrap();
                }
            }
            for em in &s.vfx_emitters {
                writeln!(
                    out,
                    "vfx,{},{},{},{},{},{},{},{},{}",
                    em.name,
                    em.origin[0],
                    em.origin[1],
                    em.origin[2],
                    em.emit_rate_hz,
                    em.particle_life_s,
                    em.initial_vel[0],
                    em.initial_vel[1],
                    em.initial_vel[2]
                )
                .unwrap();
            }
        }
        if out.len() > MAX_BYTES {
            return Err("Habit project exceeds 1 MiB".into());
        }
        Ok(out)
    }

    pub fn from_text(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES {
            return Err("Habit project exceeds 1 MiB".into());
        }
        let mut lines = text.lines();
        let is_v2 = match lines.next() {
            Some(HEADER) => false,
            Some(HEADER_V2) => true,
            _ => return Err("expected HABIT 1 or HABIT 2 header".into()),
        };
        let fields: Vec<_> = lines
            .next()
            .ok_or("missing Habit scene")?
            .splitn(8, ',')
            .collect();
        let ["scene", name, biome, radius, strength, next, output] = fields.as_slice() else {
            return Err("invalid Habit scene line".into());
        };
        let mut scene = SceneEditor::new();
        scene.biome = LevelBiome::parse(biome).map_err(|e| e.to_string())?;
        scene.brush_radius = number(radius, 2)?;
        scene.brush_strength = number(strength, 2)?;
        scene.next_id = number(next, 2)?;
        if scene.next_id == 0 || scene.next_id > u64::MAX / 2 {
            return Err("invalid Habit next ID".into());
        }
        let mut sprint = ScriptGraph::default();
        for (i, row) in lines.enumerate() {
            let line = i + 3;
            let fields: Vec<_> = row.splitn(12, ',').collect();
            use ScriptOp::*;
            let op = match fields.as_slice() {
                [
                    "node",
                    id,
                    label,
                    kind,
                    x,
                    z,
                    yaw,
                    mass,
                    restitution,
                    asset,
                    overridden,
                ] => {
                    let id = number(id, line)?;
                    let mut overridden_keys = BTreeSet::new();
                    if number::<bool>(overridden, line)? {
                        overridden_keys.insert("kind".into());
                    }
                    let node = SceneNode {
                        id,
                        name: label.to_string(),
                        parent: None,
                        pos: [number(x, line)?, 0., number(z, line)?],
                        rot_euler: [0., number(yaw, line)?, 0.],
                        scale: [1.; 3],
                        mass_kg: number(mass, line)?,
                        restitution: number(restitution, line)?,
                        asset_id: if *asset == "-" {
                            None
                        } else {
                            Some(AssetId(number(asset, line)?))
                        },
                        prefab_id: None,
                        props: BTreeMap::from([("kind".into(), kind.to_string())]),
                        overridden_keys,
                    };
                    if scene.nodes.insert(id, node).is_some() {
                        return Err(format!("duplicate Habit node {id} on line {line}"));
                    }
                    if scene.nodes.len() > 256 {
                        return Err("Habit exceeds 256 placements".into());
                    }
                    continue;
                }
                ["stamp", x, y, z, r, dy] => {
                    if scene.sculpt_stamps.len() >= 256 {
                        return Err("Habit exceeds 256 stamps".into());
                    }
                    scene.sculpt_stamps.push(SculptStamp {
                        center: [number(x, line)?, number(y, line)?, number(z, line)?],
                        radius: number(r, line)?,
                        delta_y: number(dy, line)?,
                    });
                    continue;
                }
                ["const", x] => Const(number(x, line)?),
                ["param", k] => Param(k.to_string()),
                ["add", a, b] => Add(number(a, line)?, number(b, line)?),
                ["mul", a, b] => Mul(number(a, line)?, number(b, line)?),
                ["clamp", src, min, max] => Clamp {
                    src: number(src, line)?,
                    min: number(min, line)?,
                    max: number(max, line)?,
                },
                ["prefab", pid, mass] if is_v2 => {
                    if scene.prefabs.len() >= 64 {
                        return Err("Habit exceeds 64 prefab templates".into());
                    }
                    let tpl = PrefabTemplate {
                        id: (*pid).to_string(),
                        default_mass_kg: number(mass, line)?,
                        props: BTreeMap::new(),
                    };
                    if scene.prefabs.insert((*pid).to_string(), tpl).is_some() {
                        return Err(format!("duplicate Habit prefab '{pid}' on line {line}"));
                    }
                    continue;
                }
                ["prefab_prop", pid, key, val] if is_v2 => {
                    let tpl = scene
                        .prefabs
                        .get_mut(*pid)
                        .ok_or_else(|| format!("unknown Habit prefab '{pid}' on line {line}"))?;
                    if tpl.props.len() >= 32 {
                        return Err(format!("Habit prefab '{pid}' exceeds 32 properties"));
                    }
                    if tpl
                        .props
                        .insert((*key).to_string(), (*val).to_string())
                        .is_some()
                    {
                        return Err(format!(
                            "duplicate prefab_prop '{key}' on '{pid}' at line {line}"
                        ));
                    }
                    continue;
                }
                ["node_prefab", id, pid] if is_v2 => {
                    let id = number::<u64>(id, line)?;
                    let node = scene
                        .nodes
                        .get_mut(&id)
                        .ok_or_else(|| format!("unknown Habit node {id} on line {line}"))?;
                    if node.prefab_id.is_some() {
                        return Err(format!(
                            "duplicate node_prefab for node {id} on line {line}"
                        ));
                    }
                    node.prefab_id = Some((*pid).to_string());
                    continue;
                }
                ["node_prop", id, key, val, overridden] if is_v2 => {
                    if *key == "kind" {
                        return Err(format!("node_prop cannot redefine 'kind' on line {line}"));
                    }
                    let id = number::<u64>(id, line)?;
                    let is_overridden = number::<bool>(overridden, line)?;
                    let node = scene
                        .nodes
                        .get_mut(&id)
                        .ok_or_else(|| format!("unknown Habit node {id} on line {line}"))?;
                    if node.props.len() >= 32 {
                        return Err(format!("Habit node {id} exceeds 32 properties"));
                    }
                    if node
                        .props
                        .insert((*key).to_string(), (*val).to_string())
                        .is_some()
                    {
                        return Err(format!(
                            "duplicate node_prop '{key}' on node {id} at line {line}"
                        ));
                    }
                    if is_overridden {
                        node.overridden_keys.insert((*key).to_string());
                    }
                    continue;
                }
                ["rule", idx, rule_name, rule_output] if is_v2 => {
                    let idx = number::<usize>(idx, line)?;
                    if idx != scene.script_rules.len() || scene.script_rules.len() >= 32 {
                        return Err(format!("invalid Habit rule index {idx} on line {line}"));
                    }
                    scene.script_rules.push(ScriptRule {
                        name: (*rule_name).to_string(),
                        graph: ScriptGraph::default(),
                        output: number(rule_output, line)?,
                    });
                    continue;
                }
                ["rule_op", idx, op_kind, rest @ ..] if is_v2 => {
                    let idx = number::<usize>(idx, line)?;
                    let rule = scene
                        .script_rules
                        .get_mut(idx)
                        .ok_or_else(|| format!("unknown Habit rule {idx} on line {line}"))?;
                    let rule_op = match (*op_kind, rest) {
                        ("const", [x]) => Const(number(x, line)?),
                        ("param", [k]) => Param((*k).to_string()),
                        ("add", [a, b]) => Add(number(a, line)?, number(b, line)?),
                        ("mul", [a, b]) => Mul(number(a, line)?, number(b, line)?),
                        ("clamp", [src, min, max]) => Clamp {
                            src: number(src, line)?,
                            min: number(min, line)?,
                            max: number(max, line)?,
                        },
                        _ => {
                            return Err(format!("invalid Habit rule_op record on line {line}"));
                        }
                    };
                    if rule.graph.ops.len() >= ScriptGraph::MAX_NODES {
                        return Err("Habit rule exceeds 1024 nodes".into());
                    }
                    rule.graph.add_node(rule_op);
                    continue;
                }
                ["vfx", vfx_name, ox, oy, oz, rate, life, vx, vy, vz] if is_v2 => {
                    if scene.vfx_emitters.len() >= 32 {
                        return Err("Habit exceeds 32 VFX emitters".into());
                    }
                    scene.vfx_emitters.push(VfxEmitterSpec {
                        name: (*vfx_name).to_string(),
                        origin: [number(ox, line)?, number(oy, line)?, number(oz, line)?],
                        emit_rate_hz: number(rate, line)?,
                        particle_life_s: number(life, line)?,
                        initial_vel: [number(vx, line)?, number(vy, line)?, number(vz, line)?],
                    });
                    continue;
                }
                _ => return Err(format!("invalid Habit record on line {line}")),
            };
            if sprint.ops.len() >= ScriptGraph::MAX_NODES {
                return Err("Habit script exceeds 1024 nodes".into());
            }
            sprint.add_node(op);
        }
        let project = Self {
            scene,
            name: name.to_string(),
            sprint,
            output: number(output, 2)?,
        };
        let (level, _) = project.level()?;
        project.permissions(&level)?;
        project.validate_rules(&level)?;
        Ok(project)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = self.to_text()?;
        write_bytes_atomic_safe(path, text.as_bytes(), false, "Habit")
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|e| format!("load {}: {e}", path.display()))?;
        Self::from_text(&text)
    }
}

fn ensure_safe_parent_dir(parent: &Path, create_missing: bool, label: &str) -> Result<(), String> {
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut cur = PathBuf::new();
    for comp in parent.components() {
        cur.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked {label} parent directory {}",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!(
                    "{label} parent path {} is not a directory",
                    cur.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if !create_missing {
                    return Err(format!(
                        "missing {label} parent directory {}",
                        cur.display()
                    ));
                }
                match fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(ce) if ce.kind() == ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&cur).map_err(|me| {
                            format!("failed to inspect {label} dir {}: {me}", cur.display())
                        })?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(format!(
                                "refusing unsafe {label} parent directory {}",
                                cur.display()
                            ));
                        }
                    }
                    Err(ce) => {
                        return Err(format!(
                            "failed to create {label} dir {}: {ce}",
                            cur.display()
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!(
                    "failed to inspect {label} dir {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn write_bytes_atomic_safe(
    path: &Path,
    bytes: &[u8],
    create_missing_parents: bool,
    label: &str,
) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("missing {label} file name"))?;
    if let Some(parent) = path.parent() {
        ensure_safe_parent_dir(parent, create_missing_parents, label)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || meta.is_dir())
    {
        return Err(format!("refusing unsafe {label} target {}", path.display()));
    }
    let seq = SAFE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{seq}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut stage =
        fs::File::create_new(&tmp).map_err(|e| format!("stage {}: {e}", tmp.display()))?;
    let result = stage.write_all(bytes).and_then(|_| stage.sync_all());
    drop(stage);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("save {}: {e}", path.display()));
    }
    Ok(())
}

fn number<T: FromStr>(value: &str, line: usize) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("invalid Habit value on line {line}"))
}
