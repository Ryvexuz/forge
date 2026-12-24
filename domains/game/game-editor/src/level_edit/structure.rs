//! Adding, removing, copying and nesting entities.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use live_link::level_document::{Entity, LevelDocument, MAX_AUTHORED_ENTITY_ID, prefab_child_id};

use super::{EditError, LevelEditor, Tx, refused};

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
        self.edit("Add", |tx| {
            let id = tx.new_id()?;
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

    /// Put the selection below `parent`, or at the top with `None`. Nothing
    /// moves in the world.
    pub fn reparent_selected(&mut self, parent: Option<u64>) -> Result<(), EditError> {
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
        let into = match parent {
            Some(above) => self.world_matrix(above).inverse(),
            None => Some(foundation::mat::DMat4::IDENTITY),
        };
        let Some(into) = into else {
            return refused("the new parent has no size");
        };
        let mut placed = Vec::new();
        for id in ids {
            let to = into * self.world_matrix(id);
            // A stretched and turned parent would skew the object.
            let Ok(to) = foundation::transform::DTransform::from_mat4(loosened(to)) else {
                return refused(
                    "the new parent is stretched, so the object cannot keep its shape there",
                );
            };
            let to = Transform::new(
                to.translation.into(),
                super::narrow(to.rotation),
                to.scale.into(),
            );
            placed.push((id, to));
        }
        self.edit("Change parent", |tx| {
            for (id, to) in placed {
                let entity = tx.entity(id)?;
                entity.parent = parent;
                entity.transform = to;
            }
            Ok(())
        })
    }
}

/// Clear skew that is only rounding in the level's single precision numbers,
/// so that the exact check does not trip over it.
fn loosened(m: foundation::mat::DMat4) -> foundation::mat::DMat4 {
    let [x, y, z] = [0, 1, 2].map(|i| m.cols[i].truncate());
    let skew =
        |a: foundation::vec::DVec3, b: foundation::vec::DVec3| a.dot(b) / (a.length() * b.length());
    if [skew(x, y), skew(y, z), skew(z, x)]
        .iter()
        .any(|s| s.abs() > 1e-5)
    {
        return m;
    }
    let y = y - x * (x.dot(y) / x.length_sq());
    let z = z - x * (x.dot(z) / x.length_sq());
    let z = z - y * (y.dot(z) / y.length_sq());
    foundation::mat::DMat4::from_mat3_translation(
        foundation::mat::DMat3::from_cols(x, y, z),
        m.cols[3].truncate(),
    )
}

/// Where a link to `id` points once the entities in `new_ids` were renamed.
pub(super) fn moved(id: u64, new_ids: &BTreeMap<u64, u64>) -> u64 {
    match new_ids.get(&owner(id)) {
        Some(&new) if id <= MAX_AUTHORED_ENTITY_ID => new,
        Some(&new) => prefab_child_id(new, (id & 0xffff) as u32),
        None => id,
    }
}
