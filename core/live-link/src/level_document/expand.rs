//! Unfolds prefab instances into plain entities.

use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::Vec3;

use super::{
    ComponentKind, Components, Content, LevelDocument, MAX_RESOLVED_ENTITIES, Override, Prefab,
    PrefabInstance, Script, Value,
};
use crate::level::LevelError;

/// Marks ids of prefab children, clear of every id a level file can hold.
const PREFAB_CHILD_FLAG: u64 = 1 << 48;

/// Id of the entity that node `node` of the prefab placed as entity `instance` becomes. It stays
/// the same as long as both ids do, so saves and replays can rely on it. The root node takes the
/// instance's own id instead.
pub const fn prefab_child_id(instance: u64, node: u32) -> u64 {
    PREFAB_CHILD_FLAG | (instance << 16) | node as u64
}

/// The entity in the file that an entity of the running level comes from: for a prefab child the
/// copy it belongs to, otherwise itself. `None` for what came into being while the level ran.
pub const fn entity_in_file(id: u64) -> Option<u64> {
    if id >= super::FIRST_RUNTIME_ENTITY_ID {
        None
    } else if id & PREFAB_CHILD_FLAG != 0 {
        Some((id & !PREFAB_CHILD_FLAG) >> 16)
    } else {
        Some(id)
    }
}

/// An entity with its prefab, if any, already applied.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedEntity {
    pub id: u64,
    pub name: String,
    pub parent: Option<u64>,
    /// Relative to the parent.
    pub transform: Transform,
    /// The same as in the level where it stands by itself.
    pub components: Arc<Components>,
    /// The prefab it came from.
    pub prefab: Option<String>,
}

impl LevelDocument {
    /// Every entity of the level in ascending id order, with prefabs unfolded.
    pub fn resolve(&self) -> Result<Vec<ResolvedEntity>, LevelError> {
        self.validate()?;
        let mut out = Vec::with_capacity(self.entities.len());
        for &id in self.entities.keys() {
            out.extend(self.resolve_one(id)?);
            if out.len() > MAX_RESOLVED_ENTITIES {
                return Err(LevelError::LimitExceeded(format!(
                    "more than {MAX_RESOLVED_ENTITIES} entities once prefabs are unfolded"
                )));
            }
        }
        out.sort_unstable_by_key(|entity| entity.id);
        Ok(out)
    }

    /// What one entity of the file becomes: itself, or its copy of a prefab with the root first.
    /// The document must be valid.
    pub fn resolve_one(&self, id: u64) -> Result<Vec<ResolvedEntity>, LevelError> {
        let entity = self.entities.get(&id);
        let entity =
            entity.ok_or_else(|| LevelError::Malformed(format!("there is no entity {id}")))?;
        let instance = match &entity.content {
            Content::Own(components) => {
                return Ok(vec![ResolvedEntity {
                    id,
                    name: entity.name.clone(),
                    parent: entity.parent,
                    transform: entity.transform,
                    components: components.clone(),
                    prefab: None,
                }]);
            }
            Content::Instance(instance) => instance,
        };
        let child_id = &mut |node| prefab_child_id(id, node);
        let mut placed = self.instantiate(instance, id, child_id, entity.transform)?;
        if let Some(root) = placed.first_mut() {
            root.name.clone_from(&entity.name);
            root.parent = entity.parent;
        }
        Ok(placed)
    }

    /// Copies one prefab, root first. The root becomes entity `root`, and `child_id` is asked once
    /// for the id of every other node, in ascending node order. This is also how a running game
    /// spawns a prefab. The document must be valid.
    pub fn instantiate(
        &self,
        instance: &PrefabInstance,
        root: u64,
        child_id: &mut dyn FnMut(u32) -> u64,
        transform: Transform,
    ) -> Result<Vec<ResolvedEntity>, LevelError> {
        let name = &instance.prefab;
        let prefab = self
            .prefabs
            .get(name)
            .ok_or_else(|| LevelError::Malformed(format!("there is no prefab `{name}`")))?;
        let root_node = prefab.root().ok_or_else(|| {
            LevelError::Malformed(format!("prefab `{name}` has no single root node"))
        })?;
        let ids: std::collections::BTreeMap<u32, u64> = prefab
            .nodes
            .keys()
            .map(|&node| {
                (
                    node,
                    if node == root_node {
                        root
                    } else {
                        child_id(node)
                    },
                )
            })
            .collect();
        let real_id = |node: u32| {
            ids.get(&node)
                .copied()
                .ok_or_else(|| LevelError::Malformed(format!("prefab `{name}` has no node {node}")))
        };

        let mut out = Vec::with_capacity(prefab.nodes.len());
        for (&node_id, node) in &prefab.nodes {
            let mut components = node.components.clone();
            let params = components.script.iter().flat_map(|s| s.params.values());
            let mut values = components.properties.values().chain(params);
            let names_others = values.any(|value| matches!(value, Value::Entity(_)))
                || components.links().next().is_some();
            if names_others {
                let components = Arc::make_mut(&mut components);
                let own = components.properties.values_mut();
                let params = components
                    .script
                    .iter_mut()
                    .flat_map(|s| s.params.values_mut());
                for value in own.chain(params) {
                    if let Value::Entity(target) = value {
                        // Validation keeps node references within u32.
                        *target = real_id(u32::try_from(*target).unwrap_or(u32::MAX))?;
                    }
                }
                for target in components.links_mut() {
                    *target = real_id(u32::try_from(*target).unwrap_or(u32::MAX))?;
                }
            }
            let mut placed = node.transform;
            if let Some(change) = instance.overrides.get(&node_id) {
                change.apply(&mut placed, Arc::make_mut(&mut components));
            }
            let is_root = node_id == root_node;
            let part = ResolvedEntity {
                id: real_id(node_id)?,
                name: node.name.clone(),
                parent: node.parent.map(real_id).transpose()?,
                transform: if is_root { transform } else { placed },
                components,
                prefab: Some(name.clone()),
            };
            out.insert(if is_root { 0 } else { out.len() }, part);
        }
        Ok(out)
    }
}

impl Prefab {
    /// The one node without a parent, or `None` if there is not exactly one.
    pub fn root(&self) -> Option<u32> {
        let mut roots = self.nodes.iter().filter(|(_, node)| node.parent.is_none());
        let (&id, _) = roots.next()?;
        roots.next().is_none().then_some(id)
    }
}

impl Override {
    /// Changes what this does to the components so that `original`, the ones of the prefab with
    /// their links already on this copy, become `wanted`. The placement stays as it is.
    pub fn turn_into(&mut self, original: &Components, wanted: &Components) {
        type Map = std::collections::BTreeMap<String, Value>;
        /// What to add to `old` to get `new`, or nothing if something has to go.
        fn added(old: &Map, new: &Map) -> Option<Map> {
            let more = new
                .iter()
                .filter(|(key, value)| old.get(*key) != Some(value));
            old.keys()
                .all(|key| new.contains_key(key))
                .then(|| more.map(|(k, v)| (k.clone(), v.clone())).collect())
        }
        let mut remove = std::collections::BTreeSet::new();
        let mut set = Components::default();
        macro_rules! whole {
            ($($field:ident $kind:ident),*) => { $(
                if original.$field != wanted.$field {
                    set.$field.clone_from(&wanted.$field);
                    if wanted.$field.is_none() {
                        remove.insert(ComponentKind::$kind);
                    }
                }
            )* };
        }
        // Named one by one, so that a new kind of part cannot be forgotten here.
        let Components {
            model: _,
            collider: _,
            falling: _,
            breakable: _,
            light: _,
            effect: _,
            decal: _,
            sound: _,
            reverb: _,
            camera: _,
            finish: _,
            walker: _,
            nav_link: _,
            nav_volume: _,
            joint: _,
            vehicle: _,
            wheel: _,
            ragdoll: _,
            parent_joint: _,
            grips: _,
            path: _,
            rides: _,
            water: _,
            sequence: _,
            spawn: _,
            mind: _,
            senses: _,
            script: _,
            hidden: _,
            tags: _,
            properties: _,
        } = wanted;
        whole!(
            model Model,
            collider Collider,
            falling Falling,
            breakable Breakable,
            light Light,
            effect Effect,
            decal Decal,
            sound Sound,
            reverb Reverb,
            camera Camera,
            finish Finish,
            walker Walker,
            nav_link NavLink,
            nav_volume NavVolume,
            joint Joint,
            vehicle Vehicle,
            wheel Wheel,
            ragdoll Ragdoll,
            parent_joint ParentJoint,
            grips Grips,
            path Path,
            rides Rides,
            water Water,
            sequence Sequence,
            spawn Spawn,
            mind Mind,
            senses Senses
        );

        self.params.clear();
        if let Some(new) = &wanted.script {
            let old = original.script.as_ref();
            let same = old.filter(|old| old.asset == new.asset);
            if let Some(more) = same.and_then(|old| added(&old.params, &new.params)) {
                self.params = more;
            } else {
                set.script = Some(Script {
                    asset: new.asset.clone(),
                    params: Map::new(),
                });
                self.params.clone_from(&new.params);
            }
        } else if original.script.is_some() {
            remove.insert(ComponentKind::Script);
        }
        if original.hidden != wanted.hidden {
            set.hidden = wanted.hidden;
            if !wanted.hidden {
                remove.insert(ComponentKind::Hidden);
            }
        }
        if original.tags.is_subset(&wanted.tags) {
            set.tags = wanted.tags.difference(&original.tags).cloned().collect();
        } else {
            remove.insert(ComponentKind::Tags);
            set.tags.clone_from(&wanted.tags);
        }
        if let Some(more) = added(&original.properties, &wanted.properties) {
            set.properties = more;
        } else {
            remove.insert(ComponentKind::Properties);
            set.properties.clone_from(&wanted.properties);
        }
        self.remove = remove;
        self.set = set;
    }

    pub(super) fn apply(&self, transform: &mut Transform, components: &mut Components) {
        if let Some(position) = self.position {
            transform.translation = Vec3::from_array(position);
        }
        if let Some(rotation) = self.rotation {
            transform.rotation = rotation;
        }
        if let Some(scale) = self.scale {
            transform.scale = Vec3::from_array(scale);
        }
        for kind in &self.remove {
            components.remove(*kind);
        }
        fn replace<T: Clone>(old: &mut Option<T>, new: &Option<T>) {
            if new.is_some() {
                old.clone_from(new);
            }
        }
        let set = &self.set;
        replace(&mut components.model, &set.model);
        replace(&mut components.collider, &set.collider);
        replace(&mut components.falling, &set.falling);
        replace(&mut components.breakable, &set.breakable);
        replace(&mut components.light, &set.light);
        replace(&mut components.effect, &set.effect);
        replace(&mut components.decal, &set.decal);
        replace(&mut components.sound, &set.sound);
        replace(&mut components.reverb, &set.reverb);
        replace(&mut components.camera, &set.camera);
        replace(&mut components.finish, &set.finish);
        replace(&mut components.walker, &set.walker);
        replace(&mut components.nav_link, &set.nav_link);
        replace(&mut components.nav_volume, &set.nav_volume);
        replace(&mut components.joint, &set.joint);
        replace(&mut components.vehicle, &set.vehicle);
        replace(&mut components.wheel, &set.wheel);
        replace(&mut components.ragdoll, &set.ragdoll);
        replace(&mut components.parent_joint, &set.parent_joint);
        replace(&mut components.grips, &set.grips);
        replace(&mut components.path, &set.path);
        replace(&mut components.rides, &set.rides);
        replace(&mut components.water, &set.water);
        replace(&mut components.sequence, &set.sequence);
        replace(&mut components.spawn, &set.spawn);
        replace(&mut components.mind, &set.mind);
        replace(&mut components.senses, &set.senses);
        replace(&mut components.script, &set.script);
        components.hidden |= set.hidden;
        components.tags.extend(set.tags.iter().cloned());
        components.properties.extend(set.properties.clone());
        if let Some(Script { params, .. }) = &mut components.script {
            params.extend(self.params.clone());
        }
    }
}

impl Components {
    pub fn remove(&mut self, kind: ComponentKind) {
        match kind {
            ComponentKind::Model => self.model = None,
            ComponentKind::Collider => self.collider = None,
            ComponentKind::Falling => self.falling = None,
            ComponentKind::Breakable => self.breakable = None,
            ComponentKind::Light => self.light = None,
            ComponentKind::Effect => self.effect = None,
            ComponentKind::Decal => self.decal = None,
            ComponentKind::Sound => self.sound = None,
            ComponentKind::Reverb => self.reverb = None,
            ComponentKind::Camera => self.camera = None,
            ComponentKind::Finish => self.finish = None,
            ComponentKind::Walker => self.walker = None,
            ComponentKind::NavLink => self.nav_link = None,
            ComponentKind::NavVolume => self.nav_volume = None,
            ComponentKind::Joint => self.joint = None,
            ComponentKind::Vehicle => self.vehicle = None,
            ComponentKind::Wheel => self.wheel = None,
            ComponentKind::Ragdoll => self.ragdoll = None,
            ComponentKind::ParentJoint => self.parent_joint = None,
            ComponentKind::Grips => self.grips = None,
            ComponentKind::Path => self.path = None,
            ComponentKind::Rides => self.rides = None,
            ComponentKind::Water => self.water = None,
            ComponentKind::Sequence => self.sequence = None,
            ComponentKind::Spawn => self.spawn = None,
            ComponentKind::Mind => self.mind = None,
            ComponentKind::Senses => self.senses = None,
            ComponentKind::Script => self.script = None,
            ComponentKind::Hidden => self.hidden = false,
            ComponentKind::Tags => self.tags.clear(),
            ComponentKind::Properties => self.properties.clear(),
        }
    }
}
