//! Changing what objects are: their names, places and parts. The same calls
//! work for objects of the level and for parts of a prefab copy, where only
//! that copy changes.

use std::borrow::Cow;
use std::sync::Arc;

use foundation::transform::Transform;
use live_link::level_document::{
    Components, Content, MAX_AUTHORED_ENTITY_ID, Override, PrefabInstance, ResolvedEntity,
    prefab_child_id,
};

use super::structure::owner;
use super::{EditError, LevelEditor, refused};

impl LevelEditor {
    pub fn name(&self, id: u64) -> Option<&str> {
        if let Some(entity) = self.entity(id) {
            return Some(&entity.name);
        }
        self.part(id).map(|(_, _, part, _)| part.name.as_str())
    }

    pub fn rename(&mut self, id: u64, name: &str) -> Result<(), EditError> {
        if id > MAX_AUTHORED_ENTITY_ID {
            return refused("the name of this part belongs to its prefab");
        }
        self.edit("Rename", |tx| {
            name.clone_into(&mut tx.entity(id)?.name);
            Ok(())
        })
    }

    /// The prefab that `id` is a copy of.
    pub fn prefab_of(&self, id: u64) -> Option<&str> {
        match &self.entity(id)?.content {
            Content::Instance(instance) => Some(&instance.prefab),
            Content::Own(_) => None,
        }
    }

    /// Everything that `id` consists of, with the changes of its copy.
    pub fn components(&self, id: u64) -> Option<Cow<'_, Components>> {
        match self.entity(id).map(|entity| &entity.content) {
            Some(Content::Own(components)) => Some(Cow::Borrowed(components)),
            _ => self.unfold(id, true).map(Cow::Owned),
        }
    }

    /// What one object of a prefab copy consists of in the prefab.
    pub fn original_components(&self, id: u64) -> Option<Cow<'_, Components>> {
        self.unfold(id, false).map(Cow::Owned)
    }

    /// One object of a prefab copy, with or without the changes of the copy.
    fn unfold(&self, id: u64, changed: bool) -> Option<Components> {
        let copy = owner(id);
        let Content::Instance(instance) = &self.entity(copy)?.content else {
            return None;
        };
        let plain = PrefabInstance {
            prefab: instance.prefab.clone(),
            ..PrefabInstance::default()
        };
        let instance = if changed { instance } else { &plain };
        let mut ids = |node| prefab_child_id(copy, node);
        let all = (self.level).instantiate(instance, copy, &mut ids, Transform::IDENTITY);
        let part: ResolvedEntity = all.ok()?.into_iter().find(|part| part.id == id)?;
        Some(Arc::unwrap_or_clone(part.components))
    }

    /// Change the parts of several objects as one step. Steps with the same
    /// `token` are one, as in [`Self::edit_live`]. Nothing happens if one of
    /// them cannot be changed.
    pub fn change_components(
        &mut self,
        label: &str,
        token: Option<u64>,
        ids: &[u64],
        mut change: impl FnMut(u64, &mut Components),
    ) -> Result<(), EditError> {
        self.cancel_live();
        if ids
            .iter()
            .any(|id| self.act.guests.contains_key(&owner(*id)))
        {
            return refused("this is only there for the cutscene, so change its prefab instead");
        }
        let mut changes = Vec::new();
        for &id in ids {
            let Some(mut wanted) = self.components(id).map(Cow::into_owned) else {
                return refused(format!("there is no object {id}"));
            };
            change(id, &mut wanted);
            // The node of a prefab, and the components it has there.
            let node = match self.part(id) {
                Some((_, node, ..)) => Some(node),
                None => (self.prefab_of(id)).and_then(|name| self.level.prefabs.get(name)?.root()),
            };
            let original = node.zip(self.unfold(id, false));
            changes.push((id, original, wanted));
        }
        self.edit_as(label, token, |tx| {
            for (id, original, wanted) in changes {
                match (&mut tx.entity(owner(id))?.content, original) {
                    (Content::Instance(instance), Some((node, original))) => {
                        let change = instance.overrides.entry(node).or_default();
                        change.turn_into(&original, &wanted);
                        if *change == Override::default() {
                            instance.overrides.remove(&node);
                        }
                    }
                    (Content::Own(components), _) => *components = Arc::new(wanted),
                    _ => return refused(format!("object {id} cannot be changed")),
                }
            }
            Ok(())
        })
    }

    /// Change where several objects are relative to their parents, as one
    /// step, like [`Self::change_components`]. The level does not change for those that a cutscene
    /// leads.
    pub fn change_places(
        &mut self,
        label: &str,
        token: Option<u64>,
        ids: &[u64],
        mut change: impl FnMut(u64, &mut Transform),
    ) -> Result<(), EditError> {
        self.cancel_live();
        let mut changes = Vec::new();
        let mut led = Vec::new();
        for &id in ids {
            let Some(mut at) = self.local(id) else {
                return refused(format!("there is no object {id}"));
            };
            change(id, &mut at);
            match self.is_led(id) {
                true => led.push((id, at)),
                false => changes.push((id, self.original(id), at)),
            }
        }
        if !led.is_empty() {
            let gesture = token.unwrap_or_else(|| self.hands.gesture());
            for (id, at) in led {
                self.put_by_hand(id, at, gesture);
            }
            if changes.is_empty() {
                return Ok(());
            }
        }
        self.edit_as(label, token, |tx| {
            for (id, original, to) in changes {
                tx.keep_entity(owner(id));
                Self::write_local(tx.level, id, original, to);
            }
            Ok(())
        })
    }
}
