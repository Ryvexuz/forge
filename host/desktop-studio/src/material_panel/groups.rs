//! The on-disk legacy slot group is a regular nodegraph asset expanded into
//! editable nodes in one transaction. Named library groups (`.bsg`), linked
//! numbered slots (`material-XX.bsg`), unlink ("make unique"), and named
//! graphs (`.bsgraph`) delegate to `material_graph`'s fail-closed library API.
use crate::material_graph::{
    GroupVersions, MAX_BYTES, MAX_NODES, expanded_node_count, insert_linked_group,
    list_named_graphs, list_named_groups, load_named_graph_as_draft, load_named_group_as_draft,
    open_graph_in_dir, parse_image, save_named_graph as save_library_graph, save_named_group,
    validate_library_name,
};
use nodegraph::{
    document::GraphDocument,
    graph::{Graph, GraphError, NodeId, PortDir, Position},
    kinds::image,
    subgraph::{ASSET_PREFIX, AssetSource, SubgraphError},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

pub(super) fn save(doc: &GraphDocument, selection: &[NodeId], path: &Path) -> Result<(), String> {
    if selection.is_empty() {
        return Err("Mark the nodes for this group with + first".into());
    }
    let text = doc.group_asset(selection).map_err(|e| e.to_string())?;
    if text.len() > MAX_BYTES {
        return Err("Group exceeds 16 KiB".into());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = File::create_new(&temp).map_err(|e| e.to_string())?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::hard_link(&temp, path));
    let _ = fs::remove_file(temp);
    result.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "Group slot in use. Choose another slot".into(),
        _ => format!("Could not save group: {e}"),
    })
}

pub(super) fn insert(
    doc: &mut GraphDocument,
    path: &Path,
    library_dir: &Path,
) -> Result<Vec<NodeId>, String> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("Choose a slot containing a regular group file".into());
    }
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
        .map_err(|e| e.to_string())?;
    if text.len() > MAX_BYTES || !text.starts_with("schema=1\nkind=subgraph\nnodes\n") {
        return Err("Expected a bounded image group".into());
    }
    let group = parse_image(&text)?;
    if nodegraph::subgraph::save_asset(&group).map_err(|e| e.to_string())? != text {
        return Err("Expected a canonical nodegraph asset".into());
    }
    let current_expanded = expanded_node_count(doc.graph(), library_dir)?;
    if group.node_count() + doc.graph().node_count() > MAX_NODES
        || group.node_count().saturating_add(current_expanded) > MAX_NODES
    {
        return Err("Group would exceed the 64 node limit".into());
    }
    let mut positions = super::free_positions(doc.graph())
        .take(group.node_count())
        .collect::<Vec<_>>()
        .into_iter();
    doc.edit(|edit| {
        let mut remap = BTreeMap::new();
        for (id, node) in group.nodes() {
            let params = node.params.iter().map(|(_, v)| v.clone()).collect();
            let position = positions.next().ok_or(GraphError::IdsExhausted)?;
            let new = edit.add_node(&node.type_name, params, position)?;
            if new.0 >= MAX_NODES as u64 {
                return Err(GraphError::IdsExhausted.into());
            }
            remap.insert(id, new);
        }
        for wire in group.edges() {
            edit.connect(
                remap[&wire.from],
                &wire.from_port,
                remap[&wire.to],
                &wire.to_port,
            )?;
        }
        Ok(remap.into_values().collect())
    })
    .map_err(|e| e.to_string())
}

pub(super) fn list_groups(dir: &Path) -> Result<Vec<String>, String> {
    list_named_groups(dir)
}

pub(super) fn list_graphs(dir: &Path) -> Result<Vec<String>, String> {
    list_named_graphs(dir)
}

pub(super) fn save_named(
    doc: &GraphDocument,
    selection: &[NodeId],
    name: &str,
    dir: &Path,
) -> Result<(), String> {
    save_named_group(doc, selection, name, dir)
}

pub(super) fn insert_linked(
    doc: &mut GraphDocument,
    name: &str,
    dir: &Path,
    position: Position,
    versions: &mut GroupVersions,
) -> Result<NodeId, String> {
    insert_linked_group(doc, name, dir, position, versions)
}

pub(super) fn load_named_group(
    name: &str,
    dir: &Path,
) -> Result<(GraphDocument, GroupVersions), String> {
    load_named_group_as_draft(name, dir)
}

pub(super) fn save_named_graph(doc: &GraphDocument, name: &str, dir: &Path) -> Result<(), String> {
    save_library_graph(doc, name, dir)
}

pub(super) fn load_named_graph(
    name: &str,
    dir: &Path,
) -> Result<(GraphDocument, GroupVersions), String> {
    load_named_graph_as_draft(name, dir)
}

pub(super) fn slot_group_name(slot: u8) -> Result<String, String> {
    if !(1..=99).contains(&slot) {
        return Err(format!("group slot {slot} out of range (expected 1..=99)"));
    }
    Ok(format!("material-{slot:02}"))
}

pub(super) fn save_linked_slot(
    doc: &GraphDocument,
    selection: &[NodeId],
    slot: u8,
    dir: &Path,
) -> Result<String, String> {
    let name = slot_group_name(slot)?;
    save_named_group(doc, selection, &name, dir)?;
    Ok(name)
}

pub(super) fn insert_linked_slot(
    doc: &mut GraphDocument,
    slot: u8,
    dir: &Path,
    position: Position,
    versions: &mut GroupVersions,
) -> Result<NodeId, String> {
    let name = slot_group_name(slot)?;
    match insert_linked_group(doc, &name, dir, position, versions) {
        Ok(id) => Ok(id),
        Err(err) => {
            let bsg = dir.join(format!("{name}.bsg"));
            let legacy = dir.join(format!("{name}.bsgraph"));
            if !bsg.exists() && legacy.exists() {
                return Err(format!(
                    "linked slot '{name}.bsg' not found (only legacy expanding '{name}.bsgraph' exists); save as a linked slot first"
                ));
            }
            Err(err)
        }
    }
}

struct DirGroupSource<'a> {
    dir: &'a Path,
}

impl AssetSource for DirGroupSource<'_> {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        let stem = path
            .strip_suffix(".bsg")
            .ok_or_else(|| SubgraphError::BadPath { path: path.into() })?;
        if validate_library_name(stem).is_err() {
            return Err(SubgraphError::BadPath { path: path.into() });
        }
        let file_path = self.dir.join(path);
        match file_path.symlink_metadata() {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return Err(SubgraphError::Io {
                    path: path.into(),
                    message: "linked group must be a regular file".into(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SubgraphError::MissingAsset { path: path.into() });
            }
            Err(error) => {
                return Err(SubgraphError::Io {
                    path: path.into(),
                    message: error.to_string(),
                });
            }
        }
        let mut text = String::new();
        File::open(&file_path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|error| SubgraphError::Io {
                path: path.into(),
                message: error.to_string(),
            })?;
        if text.len() > MAX_BYTES {
            return Err(SubgraphError::Io {
                path: path.into(),
                message: "linked group exceeds 16 KiB limit".into(),
            });
        }
        if !text.starts_with("schema=1\nkind=subgraph\nnodes\n") {
            return Err(SubgraphError::NotAsset { path: path.into() });
        }
        Ok(text)
    }
}

fn free_positions_excluding(graph: &Graph, excluded: NodeId) -> Vec<Position> {
    (0..MAX_NODES)
        .map(|i| Position {
            x: ((i % 4) * 212) as f32,
            y: ((i / 4) * 112) as f32,
        })
        .filter(|&pos| {
            !graph
                .nodes()
                .any(|(id, node)| id != excluded && node.position == pos)
        })
        .collect()
}

fn collect_nested_asset_paths(sub: &Graph) -> Result<Vec<String>, String> {
    let mut paths = BTreeSet::new();
    for (_, node) in sub.nodes() {
        if let Some(rel_path) = node.type_name.strip_prefix(ASSET_PREFIX) {
            let stem = rel_path
                .strip_suffix(".bsg")
                .ok_or_else(|| format!("invalid nested group reference {}", node.type_name))?;
            validate_library_name(stem)?;
            paths.insert(rel_path.to_owned());
        }
    }
    Ok(paths.into_iter().collect())
}

struct UnlinkPlan<'a> {
    instance_id: NodeId,
    sub: &'a Graph,
    incoming: &'a [(NodeId, String, String)],
    outgoing: &'a [(String, NodeId, String)],
    nested_paths: &'a [String],
    positions: &'a [Position],
    source: &'a DirGroupSource<'a>,
}

fn apply_unlink(doc: &mut GraphDocument, plan: &UnlinkPlan<'_>) -> Result<Vec<NodeId>, String> {
    for rel_path in plan.nested_paths {
        match doc.register_asset(rel_path, plan.source, &image::register) {
            Ok(()) => {}
            Err(SubgraphError::Kind(nodegraph::kind::NodeError::DuplicateType(_))) => {}
            Err(e) => return Err(format!("cannot register nested group '{rel_path}': {e}")),
        }
    }
    let mut pos_iter = plan.positions.iter().copied();
    doc.edit(|edit| {
        edit.remove_node(plan.instance_id)?;
        let mut remap = BTreeMap::new();
        for (id, node) in plan.sub.nodes() {
            let position = pos_iter.next().ok_or(GraphError::IdsExhausted)?;
            let new_id = if let Some(rel_path) = node.type_name.strip_prefix(ASSET_PREFIX) {
                edit.add_instance(rel_path, position)?
            } else {
                let params = node.params.iter().map(|(_, v)| v.clone()).collect();
                edit.add_node(&node.type_name, params, position)?
            };
            if new_id.0 >= MAX_NODES as u64 {
                return Err(GraphError::IdsExhausted.into());
            }
            remap.insert(id, new_id);
        }
        for wire in plan.sub.edges() {
            edit.connect(
                remap[&wire.from],
                &wire.from_port,
                remap[&wire.to],
                &wire.to_port,
            )?;
        }
        for (from, from_port, to_export_name) in plan.incoming {
            let export = plan.sub.exports().get(to_export_name).ok_or_else(|| {
                GraphError::UnknownPort {
                    node: plan.instance_id,
                    port: to_export_name.clone(),
                    dir: PortDir::Input,
                }
            })?;
            edit.connect(*from, from_port, remap[&export.node], &export.port)?;
        }
        for (from_export_name, to, to_port) in plan.outgoing {
            let export = plan.sub.exports().get(from_export_name).ok_or_else(|| {
                GraphError::UnknownPort {
                    node: plan.instance_id,
                    port: from_export_name.clone(),
                    dir: PortDir::Output,
                }
            })?;
            edit.connect(remap[&export.node], &export.port, *to, to_port)?;
        }
        Ok(remap.into_values().collect())
    })
    .map_err(|e| e.to_string())
}

/// Replaces a linked subgraph instance node (`asset/<name>.bsg`) with an
/// independent inline copy in a single undoable transaction, preserving all
/// node parameters, internal edges, and external incoming/outgoing wires.
pub(super) fn graph_group_unlink(
    doc: &mut GraphDocument,
    instance_id: NodeId,
    dir: &Path,
) -> Result<Vec<NodeId>, String> {
    let instance_node = doc
        .graph()
        .node(instance_id)
        .ok_or_else(|| format!("unknown graph node {}", instance_id.0))?;
    let rel_path = instance_node
        .type_name
        .strip_prefix(ASSET_PREFIX)
        .ok_or_else(|| format!("node #{} is not a linked group instance", instance_id.0))?
        .to_owned();
    let stem = rel_path
        .strip_suffix(".bsg")
        .ok_or_else(|| format!("invalid linked group reference {}", instance_node.type_name))?;
    validate_library_name(stem)?;

    let source = DirGroupSource { dir };
    let text = source
        .read(&rel_path)
        .map_err(|e| format!("linked group {rel_path}: {e}"))?;
    let loaded = nodegraph::subgraph::load_graph(&text, &source, &image::register)
        .map_err(|e| format!("linked group {rel_path}: {e}"))?;
    if nodegraph::subgraph::save_asset(&loaded.graph)
        .map_err(|e| format!("linked group {rel_path}: {e}"))?
        != text
    {
        return Err(format!(
            "linked group {rel_path}: expected a canonical nodegraph asset"
        ));
    }
    let sub = &loaded.graph;
    if sub.node_count() == 0 {
        return Err(format!("linked group {rel_path}: group is empty"));
    }
    let final_local = doc
        .graph()
        .node_count()
        .saturating_sub(1)
        .saturating_add(sub.node_count());
    if final_local > MAX_NODES {
        return Err(format!(
            "unlinking group '{stem}' would exceed the {MAX_NODES}-node limit"
        ));
    }

    let incoming: Vec<(NodeId, String, String)> = doc
        .graph()
        .edges()
        .filter(|e| e.to == instance_id)
        .map(|e| (e.from, e.from_port.clone(), e.to_port.clone()))
        .collect();
    let outgoing: Vec<(String, NodeId, String)> = doc
        .graph()
        .edges()
        .filter(|e| e.from == instance_id)
        .map(|e| (e.from_port.clone(), e.to, e.to_port.clone()))
        .collect();

    for (_, _, to_port) in &incoming {
        let valid = sub
            .exports()
            .get(to_port)
            .is_some_and(|exp| exp.dir == PortDir::Input);
        if !valid {
            return Err(format!(
                "linked group '{stem}' no longer exposes input port '{to_port}'"
            ));
        }
    }
    for (from_port, _, _) in &outgoing {
        let valid = sub
            .exports()
            .get(from_port)
            .is_some_and(|exp| exp.dir == PortDir::Output);
        if !valid {
            return Err(format!(
                "linked group '{stem}' no longer exposes output port '{from_port}'"
            ));
        }
    }

    let nested_paths = collect_nested_asset_paths(sub)?;
    let positions = free_positions_excluding(doc.graph(), instance_id);
    if positions.len() < sub.node_count() {
        return Err(format!(
            "unlinking group '{stem}' would exceed the {MAX_NODES}-node limit"
        ));
    }

    let plan = UnlinkPlan {
        instance_id,
        sub,
        incoming: &incoming,
        outgoing: &outgoing,
        nested_paths: &nested_paths,
        positions: &positions,
        source: &source,
    };

    // Stage on a throwaway document so any byte-cap, ID-exhaustion, or validation
    // error fails closed without mutating `doc` or polluting its undo/redo history.
    let current_text = doc.write().map_err(|e| e.to_string())?;
    let mut stage = open_graph_in_dir(&current_text, dir)?;
    apply_unlink(&mut stage, &plan)?;
    let staged_text = stage.write().map_err(|e| e.to_string())?;
    if staged_text.len() > MAX_BYTES {
        return Err("unlinking group would exceed the 16 KiB limit".into());
    }
    let expanded = expanded_node_count(stage.graph(), dir)?;
    if expanded > MAX_NODES {
        return Err(format!(
            "unlinking group '{stem}' would exceed the {MAX_NODES}-node limit"
        ));
    }

    apply_unlink(doc, &plan)
}
