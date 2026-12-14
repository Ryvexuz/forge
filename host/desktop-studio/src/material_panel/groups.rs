//! The on-disk group is a regular nodegraph asset. Expand into editable nodes
//! in one transaction so assigned materials remain self-contained.
use crate::material_graph::{MAX_BYTES, MAX_NODES, parse_image};
use nodegraph::{
    document::GraphDocument,
    graph::{GraphError, NodeId},
};
use std::{
    collections::BTreeMap,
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

pub(super) fn insert(doc: &mut GraphDocument, path: &Path) -> Result<Vec<NodeId>, String> {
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
    if group.node_count() + doc.graph().node_count() > MAX_NODES {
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
