//! Turning objects into prefabs and back.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::transform::Transform;
use live_link::level_document::{
    Components, Content, Entity, MAX_AUTHORED_ENTITY_ID, MAX_PREFAB_NODE_ID, Override, Prefab,
    PrefabInstance, PrefabNode, Value, prefab_child_id,
};

use super::structure::with_children;
use super::{EditError, LevelEditor, moving, refused};

/// Links that leave the prefab, by name.
type Links = BTreeMap<String, Value>;

/// Point links inside the prefab at its nodes, and hand back the others. A
/// prefab knows nothing of the level around it.
fn detach(values: &mut Links, nodes: &BTreeMap<u64, u32>) -> Links {
    let mut outside = Links::new();
    values.retain(|key, value| {
        let Value::Entity(id) = value else {
            return true;
        };
        match nodes.get(id) {
            Some(&node) => *id = node.into(),
            None => {
                outside.insert(key.clone(), value.clone());
                return false;
            }
        }
        true
    });
    outside
}

impl LevelEditor {
    /// Make a prefab called `name` of `id` and everything below it, and leave
    /// a copy of the prefab in its place.
    pub fn make_prefab(&mut self, id: u64, name: &str) -> Result<(), EditError> {
        if self.level().prefabs.contains_key(name) {
            return refused(format!("there is already a prefab called {name}"));
        }
        if id > MAX_AUTHORED_ENTITY_ID {
            return refused("this is already part of a prefab copy");
        }
        let inside = with_children(self.level(), [id]);
        let last = inside.len();
        if last > MAX_PREFAB_NODE_ID as usize {
            return refused(format!(
                "a prefab holds at most {MAX_PREFAB_NODE_ID} objects"
            ));
        }
        // The root is node 1. The others follow in the order of their ids.
        let others = inside.iter().copied().filter(|&other| other != id);
        let nodes: BTreeMap<u64, u32> = std::iter::once(id).chain(others).zip(1..).collect();
        self.edit("Make prefab", |tx| {
            let mut prefab = Prefab::default();
            let mut instance = PrefabInstance {
                prefab: name.to_owned(),
                overrides: BTreeMap::new(),
            };
            for (&at, &node) in &nodes {
                let entity = tx.entity(at)?.clone();
                let Content::Own(components) = entity.content else {
                    return refused(format!(
                        "{} is a prefab copy, and prefabs cannot hold other prefabs yet",
                        entity.name
                    ));
                };
                let mut components = Arc::unwrap_or_clone(components);
                let mut change = Override::default();
                change.set.properties = detach(&mut components.properties, &nodes);
                if let Some(script) = &mut components.script {
                    change.params = detach(&mut script.params, &nodes);
                }
                change.set.joint = moving::detach(&mut components.joint, &nodes);
                change.set.rides = moving::detach_ride(&mut components.rides, &nodes);
                change.set.sequence = moving::detach_roles(&mut components.sequence, &nodes);
                let root = at == id;
                if root {
                    // What it hangs on is not in the prefab.
                    change.set.parent_joint = components.parent_joint.take();
                }
                if change != Override::default() {
                    instance.overrides.insert(node, change);
                }
                prefab.nodes.insert(
                    node,
                    PrefabNode {
                        name: entity.name,
                        parent: if root {
                            None
                        } else {
                            entity.parent.and_then(|above| nodes.get(&above).copied())
                        },
                        transform: if root {
                            Transform::IDENTITY
                        } else {
                            entity.transform
                        },
                        components: Arc::new(components),
                    },
                );
                if !root {
                    tx.put_entity(at, None);
                }
            }
            tx.put_prefab(name, Some(prefab));
            tx.entity(id)?.content = Content::Instance(instance);
            // Links from outside to an inner object now point at the copy's.
            tx.retarget(&|target| {
                Some(match nodes.get(&target) {
                    Some(&node) if target != id => prefab_child_id(id, node),
                    _ => target,
                })
            });
            tx.select([id]);
            Ok(())
        })
    }

    /// Place a copy of a prefab and select it. Returns its id.
    pub fn place_prefab(&mut self, name: &str, at: Transform) -> Result<u64, EditError> {
        self.add(Entity {
            transform: at,
            content: Content::Instance(PrefabInstance {
                prefab: name.to_owned(),
                overrides: BTreeMap::new(),
            }),
            ..Entity::new(name, Components::default())
        })
    }

    /// Replace a prefab copy with plain objects that no longer follow the
    /// prefab.
    pub fn unpack_prefab(&mut self, id: u64) -> Result<(), EditError> {
        self.edit("Unpack prefab", |tx| {
            let entity = tx.entity(id)?.clone();
            let Content::Instance(instance) = &entity.content else {
                return refused(format!("{} is not a prefab copy", entity.name));
            };
            let ids = |node| prefab_child_id(id, node);
            let parts =
                tx.level()
                    .instantiate(instance, id, &mut |node| ids(node), entity.transform)?;
            let mut new_ids = BTreeMap::from([(id, id)]);
            for part in &parts {
                if part.id != id {
                    // Claim the id, so that the next one differs.
                    let new = tx.new_id()?;
                    tx.put_entity(new, Some(Entity::new("", Components::default())));
                    new_ids.insert(part.id, new);
                }
            }
            for part in parts {
                let root = part.id == id;
                let new = Entity {
                    name: if root { entity.name.clone() } else { part.name },
                    parent: if root {
                        entity.parent
                    } else {
                        part.parent.and_then(|above| new_ids.get(&above).copied())
                    },
                    transform: part.transform,
                    always: root && entity.always,
                    layer: entity.layer.clone().filter(|_| root),
                    content: Content::Own(part.components),
                };
                tx.put_entity(new_ids[&part.id], Some(new));
            }
            tx.retarget(&|target| Some(*new_ids.get(&target).unwrap_or(&target)));
            tx.select([id]);
            Ok(())
        })
    }

    /// Go back to the prefab's own version of a part, or of the whole copy.
    pub fn reset_to_prefab(&mut self, id: u64) -> Result<(), EditError> {
        let part = self.part(id).map(|(owner, node, ..)| (owner, node));
        self.edit("Reset to prefab", |tx| {
            let Content::Instance(instance) =
                &mut tx.entity(part.map_or(id, |(owner, _)| owner))?.content
            else {
                return refused("this is not a prefab copy");
            };
            match part {
                Some((_, node)) => {
                    instance.overrides.remove(&node);
                }
                None => instance.overrides.clear(),
            }
            Ok(())
        })
    }
}
