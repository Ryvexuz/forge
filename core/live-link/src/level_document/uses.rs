//! Which files of its table a level uses itself.

use std::collections::{BTreeMap, BTreeSet};

use super::{Animation, Components, Content, LevelDocument, Path, Shape, Value};

impl LevelDocument {
    /// Names from the asset table that the world, the ground, a prefab or an entity uses. What is
    /// in the table besides is for scripts, or is a part of another file.
    pub fn used_assets(&self) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        out.extend(self.world.sky.texture.as_deref());
        out.extend(self.world.color_table.as_deref());
        in_values(&self.world.properties, &mut out);
        for layer in self.terrain.iter().flat_map(|ground| &ground.layers) {
            out.extend(layer.texture.as_deref());
            out.extend(layer.normal.as_deref());
            out.extend(layer.material.as_deref());
            let names = [&layer.step, &layer.hit, &layer.dust];
            out.extend(names.into_iter().flatten().map(String::as_str));
        }
        for plant in self.terrain.iter().flat_map(|ground| &ground.plants) {
            out.extend(plant.model.as_deref());
            out.extend(plant.materials.values().map(String::as_str));
        }
        for prefab in self.prefabs.values() {
            for node in prefab.nodes.values() {
                in_components(&node.components, &mut out);
            }
        }
        for entity in self.entities.values() {
            match &entity.content {
                Content::Own(components) => in_components(components, &mut out),
                Content::Instance(copy) => {
                    for change in copy.overrides.values() {
                        in_components(&change.set, &mut out);
                        in_values(&change.params, &mut out);
                    }
                }
            }
        }
        // A sound can also name an event of a bank.
        out.retain(|name| self.assets.contains_key(*name));
        out
    }
}

fn in_values<'a>(values: &'a BTreeMap<String, Value>, out: &mut BTreeSet<&'a str>) {
    out.extend(values.values().filter_map(|value| match value {
        Value::Asset(name) => Some(name.as_str()),
        _ => None,
    }));
}

fn in_components<'a>(components: &'a Components, out: &mut BTreeSet<&'a str>) {
    // Every field is named here, so that a new one is not forgotten.
    let Components {
        model,
        collider,
        falling: _,
        breakable,
        light: _,
        effect,
        decal,
        sound,
        reverb: _,
        camera: _,
        finish: _,
        spawn: _,
        mind,
        senses: _,
        script,
        walker: _,
        nav_link: _,
        nav_volume: _,
        joint: _,
        vehicle: _,
        wheel: _,
        ragdoll: _,
        parent_joint: _,
        grips: _,
        path,
        rides: _,
        water: _,
        sequence,
        hidden: _,
        tags: _,
        properties,
    } = components;
    if let Some(model) = model {
        out.insert(&model.asset);
        if let Some(Animation::Graph(graph)) = &model.animation {
            out.insert(graph);
        }
        out.extend(model.materials.values().map(String::as_str));
    }
    if let Some(collider) = collider
        && let Shape::Mesh(mesh) = &collider.shape
    {
        out.insert(mesh);
    }
    if let Some(breakable) = breakable {
        let names = [&breakable.inside, &breakable.dust, &breakable.sound];
        out.extend(names.into_iter().flatten().map(String::as_str));
    }
    out.extend(path.iter().flat_map(Path::assets));
    out.extend(effect.iter().map(|effect| effect.asset.as_str()));
    out.extend(decal.iter().map(|decal| decal.asset.as_str()));
    out.extend(sound.iter().map(|sound| sound.asset.as_str()));
    out.extend(sequence.iter().map(|sequence| sequence.asset.as_str()));
    out.extend(mind.iter().map(String::as_str));
    if let Some(script) = script {
        out.insert(&script.asset);
        in_values(&script.params, out);
    }
    in_values(properties, out);
}
