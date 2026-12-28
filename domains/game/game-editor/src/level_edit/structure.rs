//! Adding, removing, copying and nesting entities.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::{DTransform, Transform};
use foundation::vec::DVec3;
use live_link::level_document::{
    Components, Entity, LevelDocument, MAX_AUTHORED_ENTITY_ID, prefab_child_id,
};

use super::hanging::let_go;
use super::{EditError, LevelEditor, Tx, narrow, refused, unplace};

/// `roots` and every entity below them.
pub(super) fn with_children(
    level: &LevelDocument,
    roots: impl IntoIterator<Item = u64>,
) -> BTreeSet<u64> {
    let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for (&id, entity) in &level.entities {
        if let Some(parent) = entity.parent {
            children.entry(parent).or_default().push(id);
        }
    }
    let mut found = BTreeSet::new();
    let mut next: Vec<u64> = roots
        .into_iter()
        .filter(|id| level.entities.contains_key(id))
        .collect();
    while let Some(id) = next.pop() {
        if found.insert(id) {
            next.extend(children.get(&id).into_iter().flatten());
        }
    }
    found
}

/// The entity of the level that `id` belongs to, itself or a prefab copy.
pub(super) fn owner(id: u64) -> u64 {
    if id <= MAX_AUTHORED_ENTITY_ID {
        id
    } else {
        id >> 16 & MAX_AUTHORED_ENTITY_ID
    }
}

/// `name` with a number no other entity has: "Door" becomes "Door 2".
fn numbered(taken: &BTreeSet<String>, name: &str) -> String {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let stem = if stem.ends_with(' ') {
        stem.trim_end()
    } else {
        name
    };
    let free = (2..)
        .map(|n| format!("{stem} {n}"))
        .find(|name| !taken.contains(name));
    free.unwrap_or_else(|| name.to_owned())
}

impl LevelEditor {
    /// Add an entity and select it. Returns its id.
    pub fn add(&mut self, entity: Entity) -> Result<u64, EditError> {
        self.add_as(None, entity)
    }

    /// As [`Self::add`], with an id that is still free, or any.
    pub fn add_as(&mut self, id: Option<u64>, entity: Entity) -> Result<u64, EditError> {
        self.edit("Add", |tx| {
            let id = match id {
                None => tx.new_id()?,
                Some(id) if !(1..=MAX_AUTHORED_ENTITY_ID).contains(&id) => {
                    return refused(format!("{id} is no number that an object can have"));
                }
                Some(id) if tx.level().entities.contains_key(&id) => {
                    return refused(format!("there is an object {id} already"));
                }
                Some(id) => id,
            };
            tx.put_entity(id, Some(entity));
            tx.select([id]);
            Ok(id)
        })
    }

    /// Delete the selection with everything below it. Values elsewhere that
    /// pointed at a deleted object are removed. Returns how many.
    pub fn delete_selected(&mut self) -> Result<usize, EditError> {
        let parts = self
            .selection()
            .iter()
            .filter(|&&id| id > MAX_AUTHORED_ENTITY_ID)
            .count();
        if parts > 0 {
            return refused(
                "a part of a prefab copy cannot be deleted on its own; unpack the copy first",
            );
        }
        let guests = &self.act().guests;
        if self.selection().iter().any(|id| guests.contains_key(id)) {
            return refused("a cutscene made this for itself; it is nothing of the level");
        }
        let gone = with_children(self.level(), self.selection().iter().copied());
        self.edit("Delete", |tx| {
            for &id in &gone {
                tx.put_entity(id, None);
            }
            tx.select([]);
            Ok(tx.retarget(&|id| (!gone.contains(&owner(id))).then_some(id)))
        })
    }

    /// Copy the selection with everything below it, and select the copies.
    /// Links between copied objects point at the copies.
    pub fn duplicate_selected(&mut self) -> Result<Vec<u64>, EditError> {
        let roots: BTreeSet<u64> = self.selected_roots().into_iter().map(owner).collect();
        let copied = with_children(self.level(), roots.iter().copied());
        self.edit("Duplicate", |tx| {
            let mut names: BTreeSet<String> = tx
                .level()
                .entities
                .values()
                .map(|e| e.name.clone())
                .collect();
            let mut new_ids = BTreeMap::new();
            for &id in &copied {
                let new = tx.new_id()?;
                let mut entity = tx.level().entities[&id].clone();
                if roots.contains(&id) {
                    entity.name = numbered(&names, &entity.name);
                    names.insert(entity.name.clone());
                }
                tx.put_entity(new, Some(entity));
                new_ids.insert(id, new);
            }
            for &new in new_ids.values() {
                let entity = tx.entity(new)?;
                entity.parent = entity
                    .parent
                    .map(|above| *new_ids.get(&above).unwrap_or(&above));
                let joints = super::moving::joints_mut(entity).into_iter().flatten();
                for id in joints.flat_map(|joint| joint.links_mut()) {
                    *id = moved(*id, &new_ids);
                }
                for rides in super::moving::rides_mut(entity).into_iter().flatten() {
                    rides.path = moved(rides.path, &new_ids);
                }
                let scenes = super::moving::sequences_mut(entity).into_iter();
                for id in scenes.flat_map(|scene| scene.roles.values_mut()) {
                    *id = moved(*id, &new_ids);
                }
                for map in Tx::values_mut(entity) {
                    for value in map.values_mut() {
                        if let live_link::level_document::Value::Entity(id) = value {
                            *id = moved(*id, &new_ids);
                        }
                    }
                }
            }
            let copies: Vec<u64> = roots
                .iter()
                .filter_map(|id| new_ids.get(id).copied())
                .collect();
            tx.select(copies.iter().copied());
            Ok(copies)
        })
    }

    /// Put the selection below a new, empty object in the middle of it, and
    /// select that. Nothing moves in the world.
    pub fn group_selected(&mut self, name: &str) -> Result<u64, EditError> {
        self.as_authored(|editor| editor.group_here(name))
    }

    fn group_here(&mut self, name: &str) -> Result<u64, EditError> {
        let ids = self.selected_roots();
        if ids.is_empty() {
            return refused("nothing is selected");
        }
        if ids.iter().any(|&id| id > MAX_AUTHORED_ENTITY_ID) {
            return refused("a part of a prefab copy cannot be grouped; unpack the copy first");
        }
        // Siblings stay below their parent. A mix goes to the top.
        let parent = self.parent(ids[0]);
        let parent = parent.filter(|_| ids.iter().all(|&id| self.parent(id) == parent));
        let above = parent.map_or(DTransform::IDENTITY, |above| self.world(above));
        let places = ids.iter().map(|&id| self.world(id));
        let sum = places.fold(DVec3::ZERO, |sum, at| sum + at.translation);
        let middle = DTransform {
            translation: sum * (1.0 / ids.len() as f64),
            ..DTransform::IDENTITY
        };
        let size = || EditError::Refused("the parent has no size".to_owned());
        let own = unplace(above, middle).ok_or_else(size)?;
        let below = |id: u64| unplace(middle, self.world(id)).map(|to| (id, short(to)));
        let placed: Vec<_> = (ids.iter().map(|&id| below(id)))
            .collect::<Option<_>>()
            .ok_or_else(size)?;
        self.edit("Group", |tx| {
            let group = tx.new_id()?;
            let mut entity = Entity::new(name, Components::default());
            entity.parent = parent;
            entity.transform = short(own);
            tx.put_entity(group, Some(entity));
            for (id, to) in placed {
                let entity = tx.entity(id)?;
                entity.parent = Some(group);
                let_go(entity);
                entity.transform = to;
            }
            tx.select([group]);
            Ok(group)
        })
    }

    /// Put the selection below `parent`, or at the top with `None`. Nothing
    /// moves in the world.
    pub fn reparent_selected(&mut self, parent: Option<u64>) -> Result<(), EditError> {
        self.as_authored(|editor| editor.reparent_here(parent))
    }

    fn reparent_here(&mut self, parent: Option<u64>) -> Result<(), EditError> {
        let ids = self.selected_roots();
        if parent
            .into_iter()
            .chain(ids.iter().copied())
            .any(|id| id > MAX_AUTHORED_ENTITY_ID)
        {
            return refused(
                "objects cannot be nested in or out of a prefab copy; unpack the copy first",
            );
        }
        let above = parent.map_or(DTransform::IDENTITY, |above| self.world(above));
        let mut placed = Vec::new();
        for id in ids {
            let Some(to) = unplace(above, self.world(id)) else {
                return refused("the new parent has no size");
            };
            placed.push((id, short(to)));
        }
        self.edit("Change parent", |tx| {
            for (id, to) in placed {
                let entity = tx.entity(id)?;
                entity.parent = parent;
                let_go(entity);
                entity.transform = to;
            }
            Ok(())
        })
    }
}

/// In the numbers that a level stores.
pub(super) fn short(at: DTransform) -> Transform {
    Transform::new(at.translation.into(), narrow(at.rotation), at.scale.into())
}

/// Where a link to `id` points once the entities in `new_ids` were renamed.
pub(super) fn moved(id: u64, new_ids: &BTreeMap<u64, u64>) -> u64 {
    match new_ids.get(&owner(id)) {
        Some(&new) if id <= MAX_AUTHORED_ENTITY_ID => new,
        Some(&new) => prefab_child_id(new, (id & 0xffff) as u32),
        None => id,
    }
}
