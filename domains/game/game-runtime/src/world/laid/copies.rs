//! Paths in prefabs, for the copies that scripts make while a game runs.
//!
//! Every prefab with such a path gets a second version that has the road, and what stands along it,
//! as parts of its own. They hang on the path and go wherever that goes. Nobody knows on which
//! ground a copy will stand, so all of it is where the path is.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::transform::Transform;
use live_link::curve::Way;
use live_link::level_document::{
    Content, LevelDocument, Lies, MAX_PREFAB_NODES, Path, Prefab, PrefabNode,
};
use live_link::relief::Relief;

use super::{Laid, Lane, Laying, Room};

/// Nothing else can have a name like this.
fn with_roads(prefab: &str) -> String {
    format!("({prefab})")
}

/// The prefab that a script gets when it asks for this one.
pub fn spawned_as<'a>(document: &LevelDocument, prefab: &'a str) -> Cow<'a, str> {
    let other = with_roads(prefab);
    match document.prefabs.contains_key(&other) {
        true => Cow::Owned(other),
        false => Cow::Borrowed(prefab),
    }
}

/// Whether some prefab has a path with anything on it.
pub fn copies_have_paths(document: &LevelDocument) -> bool {
    let mut nodes = document.prefabs.values().flat_map(|p| p.nodes.values());
    nodes.any(|node| node.components.path.as_ref().is_some_and(Path::lays))
}

/// A path that leaves the ground alone, and does not ask where it is.
fn loose(path: &Path) -> Path {
    let mut path = path.clone();
    if let Some(road) = &mut path.road {
        road.lies = Lies::Free;
        road.paint = None;
    }
    for row in &mut path.rows {
        row.ground = false;
    }
    path
}

/// Adds the second versions.
pub(super) fn lay(document: &mut LevelDocument, laid: &mut Laid) -> Result<(), String> {
    let mut made = BTreeMap::new();
    for (name, prefab) in &document.prefabs {
        let paths = prefab.nodes.iter().filter_map(|(id, node)| {
            let path = node.components.path.as_ref()?;
            path.lays().then_some((*id, node, path))
        });
        let mut lanes = Vec::new();
        for (id, node, path) in paths {
            if path.is_grounded() {
                laid.floating.insert(name.clone());
            }
            let path = loose(path);
            lanes.push(Arc::new(Lane {
                owner: u64::from(id),
                name: node.name.clone(),
                models: format!("prefab {name} {id}"),
                way: Way::new(&path, Transform::IDENTITY),
                path,
                relief: Arc::new(Relief::new(None)),
            }));
        }
        if !lanes.is_empty() {
            made.insert(name.clone(), (prefab.nodes.clone(), lanes));
        }
    }
    for (name, (nodes, lanes)) in made {
        let mut out = Laying {
            document: std::mem::replace(document, LevelDocument::new("")),
            laid: std::mem::take(laid),
            room: Room::Copy { nodes },
        };
        let done = lanes.iter().try_for_each(|lane| {
            let wrong =
                |error| format!("the path of \"{}\" in prefab `{name}`: {error}", lane.name);
            out.lane(lane).map_err(wrong)
        });
        (*document, *laid) = (out.document, out.laid);
        done?;
        if let Room::Copy { nodes } = out.room {
            document.prefabs.insert(with_roads(&name), Prefab { nodes });
        }
    }
    Ok(())
}

/// Hangs something on the path of a prefab.
pub(super) fn add(
    document: &LevelDocument,
    nodes: &mut BTreeMap<u32, PrefabNode>,
    lane: &Lane,
    name: String,
    transform: Transform,
    content: Content,
) -> Result<(), String> {
    let path = u32::try_from(lane.owner).ok();
    let first = nodes.last_key_value().map_or(1, |(last, _)| last + 1);
    match content {
        Content::Own(components) => {
            let node = PrefabNode {
                name,
                parent: path,
                transform,
                components: *components,
            };
            nodes.insert(first, node);
        }
        Content::Instance(instance) => {
            let mut last = u64::from(first);
            let mut next = |_| {
                last += 1;
                last
            };
            let parts = document.instantiate(&instance, first.into(), &mut next, transform);
            for part in parts.map_err(|e| e.to_string())? {
                let [id, parent] = [Some(part.id), part.parent].map(|id| u32::try_from(id?).ok());
                let node = PrefabNode {
                    name: if parent.is_none() {
                        name.clone()
                    } else {
                        part.name
                    },
                    parent: parent.or(path),
                    transform: part.transform,
                    components: part.components,
                };
                nodes.insert(id.unwrap_or(first), node);
            }
        }
    }
    if nodes.len() > MAX_PREFAB_NODES {
        return Err(format!(
            "with what stands along it, the prefab has more than {MAX_PREFAB_NODES} parts"
        ));
    }
    Ok(())
}
