//! From what a level has become back to the commands that make it so.
//!
//! [`calls_between`] is used for steps that no command made, and for a level as a whole: from an
//! empty one to a finished one, the calls are a script that builds it.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use live_link::level_document::{
    Clearing, Components, Content, Entity, GroundLayer, LevelDocument, Plant, PrefabInstance,
    Terrain, WorldSettings, prefab_child_id,
};
use reflect::command::{Call, Loose, write};
use reflect::desc::{FieldDesc, Kind, TypeDesc};

use super::fields::{Fields, compare};
use super::ground::become_of;
use super::{Paths, degrees, numbers, parts, world};
use crate::level_edit::{EditError, LevelEditor};

/// What makes one level of another.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Making {
    pub calls: Vec<Call>,
    /// What no command can do, in words for people.
    pub missing: Vec<String>,
}

type Inputs = BTreeMap<String, Loose>;

/// Numbers in one call for the points of the ground. A script stays readable for programs that show
/// it line by line.
const POINTS: usize = 4096;

struct Work<'a> {
    before: &'a LevelEditor,
    after: &'a LevelEditor,
    done: Making,
}

/// The commands that turn `before` into `after`.
pub fn calls_between(before: &LevelDocument, after: &LevelDocument) -> Result<Making, EditError> {
    if before == after {
        return Ok(Making::default());
    }
    let [before, after] = [before, after].map(|level| LevelEditor::new(level.clone()));
    let mut work = Work {
        before: &before?,
        after: &after?,
        done: Making::default(),
    };
    work.all();
    Ok(work.done)
}

/// The inputs that name what is different.
fn different<T: Clone>(
    (before, after): (&T, &T),
    level: &LevelDocument,
    kind: &Kind,
    visit: impl Fn(&mut Fields<'_>, &mut T),
) -> Inputs {
    let change = compare(before, after, &Paths(level), visit);
    match write(kind, &change) {
        Loose::Map(map) => map.into_iter().filter(|(_, v)| *v != Loose::None).collect(),
        _ => Inputs::new(),
    }
}

/// Where something is, if that is not where new things are.
fn placed(at: Transform, inputs: &mut Inputs) {
    let usual = Transform::IDENTITY;
    if at.translation != usual.translation {
        inputs.insert("at".into(), numbers(at.translation).into());
    }
    if at.rotation != usual.rotation {
        inputs.insert("turn".into(), degrees(at.rotation).into());
    }
    if at.scale != Vec3::ONE {
        inputs.insert("scale".into(), numbers(at.scale).into());
    }
}

/// Whether a value names an object of the level.
fn names_objects(kind: &Kind, unit: Option<&str>, value: &Loose) -> bool {
    match (kind, value) {
        (_, Loose::None | Loose::Bool(_)) => false,
        (Kind::Option(kind), _) => names_objects(kind, unit, value),
        (Kind::List(kind) | Kind::Array(kind, _), Loose::List(items)) => {
            items.iter().any(|item| names_objects(kind, unit, item))
        }
        (Kind::Struct(desc), Loose::Map(map)) => any_object(desc, map),
        _ => unit == Some("object"),
    }
}

fn any_object(desc: &TypeDesc, map: &Inputs) -> bool {
    let named = |field: &FieldDesc| {
        let value = map.get(&field.name).unwrap_or(&Loose::None);
        names_objects(&field.kind, field.unit.as_deref(), value)
    };
    desc.fields().iter().any(named)
}

/// Splits off the parts that name other objects, which have to be there first.
fn with_links(kind: &Kind, inputs: &mut Inputs) -> Inputs {
    let Kind::Struct(desc) = kind else {
        return Inputs::new();
    };
    let mut links = Inputs::new();
    for field in desc.fields() {
        let unit = field.unit.as_deref();
        if let Some(value) = inputs.get(&field.name)
            && names_objects(&field.kind, unit, value)
        {
            links.extend(inputs.remove_entry(&field.name));
        }
    }
    links
}

fn id_of(id: u64) -> Loose {
    Loose::Number(id as f64)
}

impl Work<'_> {
    fn call(&mut self, name: &str, inputs: impl Into<Loose>) {
        self.done.calls.push(Call::new(name, inputs));
    }

    fn cannot(&mut self, what: impl Into<String>) {
        self.done.missing.push(what.into());
    }

    fn all(&mut self) {
        let (before, after) = (self.before.level(), self.after.level());
        if before.name != after.name {
            self.call("level.rename", [("name", after.name.as_str().into())]);
        }
        self.new_files();
        let kind = world::kind();
        let change =
            different::<WorldSettings>((&before.world, &after.world), after, &kind, world::world);
        if !change.is_empty() {
            self.call("world.change", Loose::Map(change));
        }
        self.ground();
        self.objects();
        for name in before.prefabs.keys() {
            if !after.prefabs.contains_key(name) {
                self.call("prefab.remove", [("name", name.as_str().into())]);
            }
        }
        for name in before.assets.keys() {
            if !after.assets.contains_key(name) {
                self.call("file.remove", [("name", name.as_str().into())]);
            }
        }
    }

    fn new_files(&mut self) {
        for (name, asset) in &self.after.level().assets {
            match self.before.level().assets.get(name) {
                Some(old) if old.path == asset.path => {}
                Some(_) => self.cannot(format!("`{name}` is another file now")),
                None => {
                    let path = asset.path.as_str().into();
                    self.call("file.add", [("name", name.as_str().into()), ("path", path)]);
                }
            }
        }
    }

    // --- Ground ------------------------------------------------------------

    fn ground(&mut self) {
        let (old, new) = (&self.before.level().terrain, &self.after.level().terrain);
        let (old, new) = match (old, new) {
            (old, new) if old == new => return,
            (_, None) => return self.call("ground.remove", Loose::Map(Inputs::new())),
            (None, Some(new)) => {
                if new.file.is_some() {
                    return self.cannot("large ground has a file of its own");
                }
                self.call("ground.create", [("size", f64::from(new.size).into())]);
                (Terrain::flat(new.size), new)
            }
            (Some(old), Some(new)) => (old.clone(), new),
        };
        if old.file != new.file || old.land != new.land || new.file.is_some() {
            self.cannot("large ground has a file of its own");
        }
        if old.size != new.size || old.height_scale != new.height_scale {
            self.cannot("the ground has another size");
        }
        if old.stamps != new.stamps {
            self.cannot("places where the ground was pressed");
        }
        if old.surface != new.surface {
            let surface = new.surface.as_str().into();
            self.call("ground.set_surface", [("surface", surface)]);
        }
        self.layers(&old, new);
        self.points(&old, new);
        self.plants(&old, new);
    }

    fn layers(&mut self, old: &Terrain, new: &Terrain) {
        let level = self.after.level();
        let kind = world::layer_kind();
        for layer in &old.layers {
            if !new.layers.iter().any(|other| other.name == layer.name) {
                let name = layer.name.as_str().into();
                self.call("ground.remove_layer", [("name", name)]);
            }
        }
        for layer in &new.layers {
            let before = old.layers.iter().find(|other| other.name == layer.name);
            let usual = GroundLayer::new(layer.name.clone());
            let pair = (before.unwrap_or(&usual), layer);
            let mut change = different(pair, level, &kind, world::layer);
            let name = layer.name.as_str().into();
            if before.is_none() {
                change.insert("name".into(), name);
                self.call("ground.add_layer", Loose::Map(change));
            } else if !change.is_empty() {
                change.insert("layer".into(), name);
                self.call("ground.change_layer", Loose::Map(change));
            }
        }
        let kept = |layer: &&GroundLayer| new.layers.iter().any(|other| other.name == layer.name);
        let known = old.layers.iter().filter(kept);
        let fresh = new.layers.iter();
        let fresh = fresh.filter(|layer| !old.layers.iter().any(|other| other.name == layer.name));
        let order = known.chain(fresh).map(|layer| &layer.name);
        if !order.eq(new.layers.iter().map(|layer| &layer.name)) {
            self.cannot("the layers of the ground are in another order");
        }
    }

    /// Rows of points, some at a time.
    fn rows(&mut self, name: &str, what: &str, each: usize, values: Vec<f64>) {
        let rows = (POINTS / each).max(1);
        for (i, part) in values.chunks(rows * each).enumerate() {
            let part = part.iter().copied().map(Loose::Number).collect();
            let mut inputs = Inputs::from([(what.to_owned(), Loose::List(part))]);
            if i > 0 {
                let first = [1.0, (i * rows + 1) as f64];
                inputs.insert("first".into(), first.into());
            }
            self.call(name, Loose::Map(inputs));
        }
    }

    fn points(&mut self, old: &Terrain, new: &Terrain) {
        if let Some(field) = &new.heightfield
            && old.heightfield != new.heightfield
        {
            let side = field.ncols;
            if side != field.nrows {
                return self.cannot("the ground has more points along one side");
            }
            if old.heightfield.as_ref().map(|field| field.ncols) != Some(side) {
                self.call("ground.resample", [("points", (side as f64).into())]);
            }
            let heights = field.heights.iter().map(|&height| super::tidy(height));
            self.rows("ground.set_heights", "heights", side, heights.collect());
        }
        if let Some(mix) = &new.mix
            && old.mix != new.mix
        {
            let side = mix.ncols;
            if side != mix.nrows {
                return self.cannot("the layers have more points along one side");
            }
            if old.mix.as_ref().map(|mix| mix.ncols) != Some(side) {
                self.call("ground.resample", [("paint_points", (side as f64).into())]);
            }
            let shares = mix.shares.iter().map(|&share| f64::from(share)).collect();
            self.rows(
                "ground.set_shares",
                "shares",
                side * new.layers.len(),
                shares,
            );
        }
    }

    fn plants(&mut self, old: &Terrain, new: &Terrain) {
        let level = self.after.level();
        let kind = world::plant_kind();
        for plant in &old.plants {
            if !new.plants.iter().any(|other| other.name == plant.name) {
                let name = plant.name.as_str().into();
                self.call("plant.remove", [("name", name)]);
            }
        }
        for plant in &new.plants {
            let before = old.plants.iter().find(|other| other.name == plant.name);
            let usual = Plant::blades(plant.name.clone());
            let from = before.unwrap_or(&usual);
            let mut change = different((from, plant), level, &kind, world::plant);
            if from.model.is_some() != plant.model.is_some() {
                // With a model, or without one now, it begins with other values.
                let model = change.remove("model");
                let from = become_of(from, plant.model.clone());
                change = different((&from, plant), level, &kind, world::plant);
                change.extend(model.map(|model| ("model".to_owned(), model)));
            }
            let name = plant.name.as_str().into();
            if before.is_none() {
                change.insert("name".into(), name);
                self.call("plant.add", Loose::Map(change));
            } else if !change.is_empty() {
                change.insert("plant".into(), name);
                self.call("plant.change", Loose::Map(change));
            }
        }
        if old.clearings == new.clearings {
            return;
        }
        let place = |clearing: &Clearing| {
            let numbers = clearing.at.map(|value| f64::from(value).into());
            let mut place = BTreeMap::from([
                ("at".to_owned(), Loose::List(numbers.to_vec())),
                ("radius".to_owned(), f64::from(clearing.radius).into()),
            ]);
            if let Some(plant) = &clearing.of {
                place.insert("plant".to_owned(), plant.as_str().into());
            }
            Loose::Map(place)
        };
        let places = Loose::List(new.clearings.iter().map(place).collect());
        self.call(
            "plant.clear",
            [("places", places), ("replace", true.into())],
        );
    }

    // --- Objects -----------------------------------------------------------

    fn objects(&mut self) {
        let (before, after) = (self.before.level(), self.after.level());
        let kind = parts::kind();
        // One whose parent is gone as well goes with it.
        let gone = |id: &u64| !after.entities.contains_key(id);
        let roots = before
            .entities
            .iter()
            .filter(|(id, entity)| gone(id) && !entity.parent.is_some_and(|parent| gone(&parent)));
        let roots: Vec<Loose> = roots.map(|(&id, _)| id_of(id)).collect();
        // What stays may be below something that goes, so that is moved first.
        let new: Vec<u64> = self.parents_first(|id| !before.entities.contains_key(&id));
        self.prefabs(&kind);
        let mut links = Vec::new();
        for id in new {
            self.new_object(id, &kind, &mut links);
        }
        for (id, entity) in &after.entities {
            if let Some(old) = before.entities.get(id) {
                self.old_object(*id, old, entity, &kind, &mut links);
            }
        }
        for (id, mut inputs) in links {
            inputs.insert("ids".into(), Loose::List(vec![id_of(id)]));
            self.call("object.change", Loose::Map(inputs));
        }
        if !roots.is_empty() {
            self.call("object.remove", [("ids", Loose::List(roots))]);
        }
    }

    /// Objects of the new level, each after the one that it goes with.
    fn parents_first(&self, which: impl Fn(u64) -> bool) -> Vec<u64> {
        let all = &self.after.level().entities;
        let mut done = BTreeSet::new();
        let mut order = Vec::new();
        for &id in all.keys().filter(|&&id| which(id)) {
            let mut above = vec![id];
            while let Some(parent) = above.last().and_then(|id| all[id].parent)
                && which(parent)
                && !done.contains(&parent)
                && all.contains_key(&parent)
            {
                above.push(parent);
            }
            for id in above.into_iter().rev() {
                if done.insert(id) {
                    order.push(id);
                }
            }
        }
        order
    }

    fn prefabs(&mut self, kind: &Kind) {
        let after = self.after.level();
        for (name, prefab) in &after.prefabs {
            if self.before.level().prefabs.get(name) == Some(prefab) {
                continue;
            }
            let nodes = prefab.nodes.iter().map(|(&node, part)| {
                let pair = (&Components::default(), &*part.components);
                let mut inputs = different(pair, after, kind, parts::parts);
                placed(part.transform, &mut inputs);
                inputs.insert("node".into(), id_of(node.into()));
                inputs.insert("name".into(), part.name.as_str().into());
                if let Some(parent) = part.parent {
                    inputs.insert("parent".into(), id_of(parent.into()));
                }
                Loose::Map(inputs)
            });
            let objects = Loose::List(nodes.collect());
            self.call(
                "prefab.write",
                [("name", name.as_str().into()), ("objects", objects)],
            );
        }
    }

    fn new_object(&mut self, id: u64, kind: &Kind, links: &mut Vec<(u64, Inputs)>) {
        let level = self.after.level();
        let entity = &level.entities[&id];
        let mut inputs = Inputs::from([("id".to_owned(), id_of(id))]);
        if let Some(parent) = entity.parent {
            inputs.insert("parent".into(), id_of(parent));
        }
        if let Some(layer) = &entity.layer {
            inputs.insert("layer".into(), layer.as_str().into());
        }
        if entity.always {
            inputs.insert("always".into(), true.into());
        }
        // Without a place it would be where somebody looks.
        inputs.insert("at".into(), [0.0; 3].into());
        placed(entity.transform, &mut inputs);
        match &entity.content {
            Content::Own(own) => {
                inputs.insert("name".into(), entity.name.as_str().into());
                let pair = (&Components::default(), &**own);
                let mut own = different(pair, level, kind, parts::parts);
                let later = with_links(kind, &mut own);
                if !later.is_empty() {
                    links.push((id, later));
                }
                inputs.extend(own);
                self.call("object.create", Loose::Map(inputs));
            }
            Content::Instance(copy) => {
                inputs.insert("name".into(), copy.prefab.as_str().into());
                if entity.name != copy.prefab {
                    inputs.insert("object_name".into(), entity.name.as_str().into());
                }
                self.call("prefab.place", Loose::Map(inputs));
                self.copy(id, None, copy, kind, links);
            }
        }
    }

    fn old_object(
        &mut self,
        id: u64,
        old: &Entity,
        new: &Entity,
        kind: &Kind,
        links: &mut Vec<(u64, Inputs)>,
    ) {
        if old == new {
            return;
        }
        if old.name != new.name {
            let name = new.name.as_str().into();
            self.call("object.rename", [("id", id_of(id)), ("name", name)]);
        }
        let this = || ("ids", Loose::List(vec![id_of(id)]));
        let moved = old.parent != new.parent;
        if moved {
            let parent = new.parent.map_or(Loose::None, id_of);
            self.call("object.set_parent", [this(), ("parent", parent)]);
        }
        let mut place = Inputs::new();
        let (from, to) = (old.transform, new.transform);
        if moved || from.translation != to.translation {
            place.insert("at".into(), numbers(to.translation).into());
        }
        if moved || from.rotation != to.rotation {
            place.insert("turn".into(), degrees(to.rotation).into());
        }
        if moved || from.scale != to.scale {
            place.insert("scale".into(), numbers(to.scale).into());
        }
        if !place.is_empty() {
            place.insert("ids".into(), this().1);
            self.call("object.place", Loose::Map(place));
        }
        let mut change = Inputs::new();
        if old.layer != new.layer {
            let layer = new.layer.as_deref().map_or(false.into(), Loose::from);
            change.insert("layer".into(), layer);
        }
        if old.always != new.always {
            change.insert("always".into(), new.always.into());
        }
        match (&old.content, &new.content) {
            (Content::Own(old), Content::Own(new)) => {
                let level = self.after.level();
                change.extend(different((&**old, &**new), level, kind, parts::parts));
            }
            (Content::Instance(old), Content::Instance(new)) if old.prefab == new.prefab => {
                self.copy(id, Some(old), new, kind, links);
            }
            _ => self.cannot(format!("object {id} is made of something else now")),
        }
        if !change.is_empty() {
            let later = with_links(kind, &mut change);
            if !later.is_empty() {
                links.push((id, later));
            }
            if !change.is_empty() {
                change.insert("ids".into(), this().1);
                self.call("object.change", Loose::Map(change));
            }
        }
    }

    /// What is different in a copy of a prefab.
    fn copy(
        &mut self,
        id: u64,
        old: Option<&PrefabInstance>,
        new: &PrefabInstance,
        kind: &Kind,
        links: &mut Vec<(u64, Inputs)>,
    ) {
        let level = self.after.level();
        let Some(prefab) = level.prefabs.get(&new.prefab) else {
            return;
        };
        let nodes: BTreeSet<u32> = (new.overrides.keys())
            .chain(old.into_iter().flat_map(|old| old.overrides.keys()))
            .copied()
            .collect();
        for node in nodes {
            let (is, was) = (
                new.overrides.get(&node),
                old.and_then(|old| old.overrides.get(&node)),
            );
            let Some(part) = prefab.nodes.get(&node) else {
                continue;
            };
            if is == was {
                continue;
            }
            let object = match prefab.root() == Some(node) {
                true => id,
                false => prefab_child_id(id, node),
            };
            let this = || ("ids".to_owned(), Loose::List(vec![id_of(object)]));
            let place = |change: Option<&live_link::level_document::Override>| {
                let mut at = part.transform;
                if let Some(change) = change {
                    at.translation = change.position.map_or(at.translation, Vec3::from_array);
                    at.rotation = change.rotation.unwrap_or(at.rotation);
                    at.scale = change.scale.map_or(at.scale, Vec3::from_array);
                }
                at
            };
            let (from, to) = (place(was), place(is));
            if object != id && from != to {
                let mut inputs = Inputs::from([this()]);
                if from.translation != to.translation {
                    inputs.insert("at".into(), numbers(to.translation).into());
                }
                if from.rotation != to.rotation {
                    inputs.insert("turn".into(), degrees(to.rotation).into());
                }
                if from.scale != to.scale {
                    inputs.insert("scale".into(), numbers(to.scale).into());
                }
                self.call("object.place", Loose::Map(inputs));
            }
            let before = match old {
                Some(_) => self.before.components(object),
                None => self.after.original_components(object),
            };
            let (Some(before), Some(now)) = (before, self.after.components(object)) else {
                continue;
            };
            let mut change = different((&*before, &*now), level, kind, parts::parts);
            let later = with_links(kind, &mut change);
            if !later.is_empty() {
                links.push((object, later));
            }
            if !change.is_empty() {
                change.extend([this()]);
                self.call("object.change", Loose::Map(change));
            }
        }
    }
}
