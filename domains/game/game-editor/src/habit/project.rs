//! Text snapshot for editable Habit levels. BSLEVEL alone cannot carry script
//! connections, overrides or the hero binding, and rounds scene positions.
use super::HabitProject;
use crate::{SceneEditor, SceneNode, ScriptGraph, ScriptOp};
use asset_db::AssetId;
use live_link::level::{LevelBiome, SculptStamp};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::{Read, Write},
    path::Path,
    str::FromStr,
};

const MAX_BYTES: usize = 1024 * 1024;
const HEADER: &str = "HABIT 1";

impl HabitProject {
    pub fn to_text(&self) -> Result<String, String> {
        let (level, _) = self.level()?;
        self.permissions(&level)?;
        let s = &self.scene;
        let mut out = format!(
            "{HEADER}\nscene,{},{},{},{},{},{}\n",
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
        if lines.next() != Some(HEADER) {
            return Err("expected HABIT 1 header".into());
        }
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
        Ok(project)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = self.to_text()?;
        let name = path.file_name().ok_or("missing Habit file name")?;
        let tmp = path.with_file_name(format!(
            ".{}.{}.tmp",
            name.to_string_lossy(),
            std::process::id()
        ));
        let mut stage =
            fs::File::create_new(&tmp).map_err(|e| format!("stage {}: {e}", tmp.display()))?;
        let result = stage
            .write_all(text.as_bytes())
            .and_then(|_| stage.sync_all());
        drop(stage);
        if let Err(e) = result.and_then(|_| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("save {}: {e}", path.display()));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|e| format!("load {}: {e}", path.display()))?;
        Self::from_text(&text)
    }
}

fn number<T: FromStr>(value: &str, line: usize) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("invalid Habit value on line {line}"))
}
