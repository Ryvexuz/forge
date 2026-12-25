//! Checks that hold for every document that is saved, loaded or unfolded.

use std::collections::BTreeMap;
use std::fmt::Display;

use foundation::quat::Quat;
use foundation::transform::Transform;

use super::{
    Animation, AssetKind, Body, Collider, ComponentKind, Components, Content, LevelDocument,
    LightKind, MAX_AUTHORED_ENTITY_ID, MAX_DOCUMENT_ASSETS, MAX_DOCUMENT_ENTITIES,
    MAX_DOCUMENT_PREFABS, MAX_GROUND_LAYERS, MAX_HEIGHTFIELD_SIDE, MAX_PARENT_DEPTH,
    MAX_PREFAB_NODE_ID, MAX_PREFAB_NODES, MAX_REACH_CELLS, MAX_WORLD_LAYERS, MIN_CELL, Override,
    Parts, Prefab, PrefabInstance, ReverbShape, Shape, Terrain, Value, WorldSettings,
    prefab_child_id,
};
use crate::level::{LevelError, MAX_LEVEL_STAMPS};

type Checked = Result<(), LevelError>;

fn malformed(message: impl Into<String>) -> LevelError {
    LevelError::Malformed(message.into())
}

fn range(message: impl Into<String>) -> LevelError {
    LevelError::OutOfRange(message.into())
}

/// Short names that other lines refer to: assets, prefabs, tags, properties and so on.
pub(super) fn is_identifier(raw: &str) -> bool {
    let mut chars = raw.chars();
    raw.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn identifier(what: &str, raw: &str) -> Checked {
    if is_identifier(raw) {
        return Ok(());
    }
    Err(LevelError::InvalidName(format!(
        "{what} `{}` must be 1 to 64 letters, digits, `_`, `-` or `.`, and start with a letter or `_`",
        raw.escape_debug()
    )))
}

fn display_name(raw: &str) -> Checked {
    if raw.is_empty() || raw.len() > 128 || raw.contains(['\n', '\r', '\0']) {
        return Err(LevelError::InvalidName(format!(
            "`{}` must be 1 to 128 bytes on a single line",
            raw.escape_debug()
        )));
    }
    Ok(())
}

fn finite(what: impl Display, values: &[f32]) -> Checked {
    if values.iter().all(|v| v.is_finite()) {
        return Ok(());
    }
    Err(LevelError::NonFinite(what.to_string()))
}

fn at_least_zero(what: impl Display, values: &[f32]) -> Checked {
    finite(&what, values)?;
    if values.iter().all(|&v| v >= 0.0) {
        return Ok(());
    }
    Err(range(format!("{what} must not be negative")))
}

fn positive(what: impl Display, values: &[f32]) -> Checked {
    finite(&what, values)?;
    if values.iter().all(|&v| v > 0.0) {
        return Ok(());
    }
    Err(range(format!("{what} must be greater than zero")))
}

fn limit(what: &str, count: usize, max: usize) -> Checked {
    if count <= max {
        return Ok(());
    }
    Err(LevelError::LimitExceeded(format!(
        "{count} {what}, at most {max} are allowed"
    )))
}

fn scale(at: &str, scale: [f32; 3]) -> Checked {
    finite(format_args!("{at} scale"), &scale)?;
    if scale.iter().any(|s| s.abs() <= 1e-7) {
        return Err(range(format!("{at} scale must not be zero")));
    }
    Ok(())
}

fn rotation(at: &str, q: Quat) -> Checked {
    finite(format_args!("{at} rotation"), &q.to_xyzw())?;
    if (q.norm() - 1.0).abs() > 1e-3 {
        return Err(range(format!("{at} rotation is not a unit quaternion")));
    }
    Ok(())
}

fn transform(at: &str, t: &Transform) -> Checked {
    finite(format_args!("{at} position"), &t.translation.to_array())?;
    rotation(at, t.rotation)?;
    scale(at, t.scale.to_array())
}

impl LevelDocument {
    pub fn validate(&self) -> Result<(), LevelError> {
        display_name(&self.name)?;
        limit("assets", self.assets.len(), MAX_DOCUMENT_ASSETS)?;
        limit("prefabs", self.prefabs.len(), MAX_DOCUMENT_PREFABS)?;
        limit("entities", self.entities.len(), MAX_DOCUMENT_ENTITIES)?;
        self.check_asset_table()?;
        self.check_world(&self.world)?;
        if let Some(terrain) = &self.terrain {
            check_terrain(terrain)?;
            if let Some(file) = &terrain.file {
                self.check_asset("terrain", file, AssetKind::Ground)?;
            }
            for layer in &terrain.layers {
                for asset in [&layer.texture, &layer.normal].into_iter().flatten() {
                    let at = format!("terrain layer `{}`", layer.name);
                    self.check_asset(&at, asset, AssetKind::Texture)?;
                }
            }
        }
        for (name, prefab) in &self.prefabs {
            identifier("prefab name", name)?;
            self.check_prefab(name, prefab)?;
        }
        for (&id, entity) in &self.entities {
            if id == 0 || id > MAX_AUTHORED_ENTITY_ID {
                return Err(range(format!(
                    "entity id {id} is outside 1 to {MAX_AUTHORED_ENTITY_ID}"
                )));
            }
            let at = format!("entity {id}");
            display_name(&entity.name)?;
            transform(&at, &entity.transform)?;
            if let Some(layer) = &entity.layer
                && !self.world.layers.contains_key(layer)
            {
                return Err(malformed(format!(
                    "{at} is in layer `{layer}`, which the world does not list"
                )));
            }
            match &entity.content {
                Content::Own(components) => {
                    self.check_components(&at, components, &|target| self.names_entity(target))?;
                }
                Content::Instance(instance) => self.check_instance(&at, instance)?,
            }
        }
        check_parents("entity", &self.entities, |entity| entity.parent)
    }

    /// Whether an id is an entity of this level, including children that prefabs add.
    fn names_entity(&self, id: u64) -> bool {
        if self.entities.contains_key(&id) {
            return true;
        }
        let (instance, node) = ((id >> 16) & MAX_AUTHORED_ENTITY_ID, id as u32 & 0xffff);
        if prefab_child_id(instance, node) != id {
            return false;
        }
        let Some(Content::Instance(placed)) = self.entities.get(&instance).map(|e| &e.content)
        else {
            return false;
        };
        self.prefabs
            .get(&placed.prefab)
            .and_then(|prefab| prefab.nodes.get(&node))
            .is_some_and(|node| node.parent.is_some())
    }

    fn check_asset(&self, at: &str, name: &str, kind: AssetKind) -> Checked {
        let asset = self
            .assets
            .get(name)
            .ok_or_else(|| malformed(format!("{at} uses asset `{name}`, which is not listed")))?;
        if asset.kind == kind {
            return Ok(());
        }
        Err(malformed(format!(
            "{at} needs a {}, but asset `{name}` is a {}",
            kind.as_str(),
            asset.kind.as_str()
        )))
    }

    fn check_value(
        &self,
        at: &str,
        key: &str,
        value: &Value,
        entity_exists: &dyn Fn(u64) -> bool,
    ) -> Checked {
        match value {
            Value::Bool(_) | Value::Text(_) => Ok(()),
            Value::Number(n) if n.is_finite() => Ok(()),
            Value::Number(_) => Err(LevelError::NonFinite(format!("{at} `{key}`"))),
            Value::Vec3(v) => finite(format_args!("{at} `{key}`"), v),
            Value::Entity(id) if entity_exists(*id) => Ok(()),
            Value::Entity(id) => Err(malformed(format!(
                "{at} `{key}` points to entity {id}, which does not exist"
            ))),
            Value::Asset(name) if self.assets.contains_key(name) => Ok(()),
            Value::Asset(name) => Err(malformed(format!(
                "{at} `{key}` uses asset `{name}`, which is not listed"
            ))),
        }
    }

    fn check_values(
        &self,
        at: &str,
        values: &BTreeMap<String, Value>,
        entity_exists: &dyn Fn(u64) -> bool,
    ) -> Checked {
        values.iter().try_for_each(|(key, value)| {
            identifier("property or parameter name", key)?;
            self.check_value(at, key, value, entity_exists)
        })
    }

    fn check_world(&self, world: &WorldSettings) -> Checked {
        positive("world size", &world.size)?;
        finite("world gravity", &world.gravity)?;
        finite("world wind", &world.wind)?;
        at_least_zero("sky colour", &world.sky.top)?;
        at_least_zero("sky colour", &world.sky.horizon)?;
        at_least_zero("sky ambient", &[world.sky.ambient])?;
        if let Some(texture) = &world.sky.texture {
            self.check_asset("the sky", texture, AssetKind::Texture)?;
        }
        if let Some(sun) = &world.sun {
            finite("sun direction", &sun.direction)?;
            if sun.direction == [0.0; 3] {
                return Err(range("sun direction must not be zero"));
            }
            at_least_zero("sun colour", &sun.color)?;
            at_least_zero("sun intensity", &[sun.intensity])?;
        }
        if let Some(fog) = &world.fog {
            at_least_zero("fog colour", &fog.color)?;
            at_least_zero("fog density and start", &[fog.density, fog.start])?;
        }
        if let Some(parts) = &world.parts {
            check_parts(parts)?;
        }
        limit("layers", world.layers.len(), MAX_WORLD_LAYERS)?;
        world
            .layers
            .keys()
            .try_for_each(|name| identifier("layer name", name))?;
        self.check_values("the world", &world.properties, &|id| self.names_entity(id))
    }

    fn check_components(
        &self,
        at: &str,
        c: &Components,
        entity_exists: &dyn Fn(u64) -> bool,
    ) -> Checked {
        if let Some(model) = &c.model {
            self.check_asset(at, &model.asset, AssetKind::Model)?;
            match &model.animation {
                Some(Animation::Clip(clip)) => display_name(clip)?,
                Some(Animation::Graph(asset)) => {
                    self.check_asset(at, asset, AssetKind::Animation)?;
                }
                None => {}
            }
        }
        if let Some(collider) = &c.collider {
            self.check_collider(at, collider)?;
        }
        if let Some(light) = &c.light {
            at_least_zero(format_args!("{at} light colour"), &light.color)?;
            at_least_zero(format_args!("{at} light intensity"), &[light.intensity])?;
            match light.kind {
                LightKind::Directional => {}
                LightKind::Point { range } => positive(format_args!("{at} light range"), &[range])?,
                LightKind::Spot {
                    range: reach,
                    inner,
                    outer,
                } => {
                    positive(format_args!("{at} light range"), &[reach])?;
                    at_least_zero(format_args!("{at} light angles"), &[inner, outer])?;
                    if inner > outer || outer >= 90.0 {
                        return Err(range(format!(
                            "{at} light needs inner angle <= outer angle < 90"
                        )));
                    }
                }
            }
        }
        if let Some(effect) = &c.effect {
            self.check_asset(at, &effect.asset, AssetKind::Effect)?;
            at_least_zero(
                format_args!("{at} effect amount, size and speed"),
                &[effect.amount, effect.size, effect.speed],
            )?;
            at_least_zero(format_args!("{at} effect tint"), &effect.tint)?;
        }
        if let Some(sound) = &c.sound {
            if let Some(event) = &sound.event {
                self.check_asset(at, &sound.asset, AssetKind::SoundBank)?;
                display_name(event)?;
            } else if self.assets.contains_key(&sound.asset)
                || !self
                    .assets
                    .values()
                    .any(|asset| asset.kind == AssetKind::SoundBank)
            {
                self.check_asset(at, &sound.asset, AssetKind::Sound)?;
            } else {
                // Event name inside one of the level's sound banks; checked when the banks load.
                identifier("sound event name", &sound.asset)?;
            }
            at_least_zero(
                format_args!("{at} sound volume and range"),
                &[sound.volume, sound.range],
            )?;
            positive(format_args!("{at} sound pitch"), &[sound.pitch])?;
        }
        if let Some(reverb) = &c.reverb {
            match reverb.shape {
                ReverbShape::Sphere { radius } => {
                    positive(format_args!("{at} reverb radius"), &[radius])?;
                }
                ReverbShape::Box(size) => {
                    positive(format_args!("{at} reverb size"), &size)?;
                }
            }
            at_least_zero(format_args!("{at} reverb fade"), &[reverb.fade])?;
            positive(format_args!("{at} reverb decay"), &[reverb.decay])?;
            finite(
                format_args!("{at} reverb mix"),
                &[reverb.damping, reverb.wet, reverb.send],
            )?;
            for (label, value) in [
                ("damping", reverb.damping),
                ("wet", reverb.wet),
                ("send", reverb.send),
            ] {
                if !(0.0..=1.0).contains(&value) {
                    return Err(range(format!(
                        "{at} reverb {label} must be between 0 and 1"
                    )));
                }
            }
        }
        if let Some(camera) = &c.camera {
            positive(
                format_args!("{at} camera"),
                &[camera.fov, camera.near, camera.far],
            )?;
            if camera.fov >= 180.0 || camera.near >= camera.far {
                return Err(range(format!(
                    "{at} camera needs a field of view below 180 and near < far"
                )));
            }
        }
        if let Some(group) = &c.spawn {
            identifier("spawn group", group)?;
        }
        if let Some(script) = &c.script {
            self.check_asset(at, &script.asset, AssetKind::Script)?;
            self.check_values(at, &script.params, entity_exists)?;
        }
        c.tags.iter().try_for_each(|tag| identifier("tag", tag))?;
        self.check_values(at, &c.properties, entity_exists)
    }

    fn check_collider(&self, at: &str, collider: &Collider) -> Checked {
        match &collider.shape {
            Shape::Box(size) => positive(format_args!("{at} collider size"), size)?,
            Shape::Sphere { radius } => positive(format_args!("{at} collider radius"), &[*radius])?,
            Shape::Capsule { radius, height } => {
                positive(format_args!("{at} collider size"), &[*radius, *height])?;
                if *height < 2.0 * radius {
                    return Err(range(format!(
                        "{at} capsule height includes both ends, so it must be at least twice the radius"
                    )));
                }
            }
            Shape::Mesh(asset) => {
                self.check_asset(at, asset, AssetKind::Model)?;
                if matches!(collider.body, Body::Dynamic { .. }) {
                    return Err(malformed(format!(
                        "{at} has a dynamic mesh collider; moving bodies need a box, sphere or capsule"
                    )));
                }
            }
        }
        if matches!(collider.body, Body::Character { .. })
            && !matches!(collider.shape, Shape::Capsule { .. })
        {
            return Err(malformed(format!(
                "{at} is a character, which needs a capsule"
            )));
        }
        if let Body::Dynamic { mass } | Body::Character { mass } = collider.body {
            positive(format_args!("{at} mass"), &[mass])?;
        }
        finite(format_args!("{at} collider offset"), &collider.offset)?;
        at_least_zero(
            format_args!("{at} friction and bounce"),
            &[collider.friction, collider.bounce],
        )
    }

    fn check_prefab(&self, name: &str, prefab: &Prefab) -> Checked {
        limit("prefab nodes", prefab.nodes.len(), MAX_PREFAB_NODES)?;
        let root = prefab.root().ok_or_else(|| {
            malformed(format!(
                "prefab `{name}` needs exactly one node without a parent"
            ))
        })?;
        for (&id, node) in &prefab.nodes {
            let at = format!("prefab `{name}` node {id}");
            if id == 0 || id > MAX_PREFAB_NODE_ID {
                return Err(range(format!("{at}: ids are 1 to {MAX_PREFAB_NODE_ID}")));
            }
            display_name(&node.name)?;
            transform(&at, &node.transform)?;
            if id == root && node.transform != Transform::IDENTITY {
                return Err(malformed(format!(
                    "{at} is the root, so it is placed by each instance and cannot have a transform"
                )));
            }
            self.check_components(&at, &node.components, &|target| {
                u32::try_from(target).is_ok_and(|target| prefab.nodes.contains_key(&target))
            })?;
        }
        check_parents(&format!("prefab `{name}` node"), &prefab.nodes, |node| {
            node.parent
        })
    }

    fn check_instance(&self, at: &str, instance: &PrefabInstance) -> Checked {
        let name = &instance.prefab;
        let prefab = self.prefabs.get(name).ok_or_else(|| {
            malformed(format!("{at} is a copy of `{name}`, which is not a prefab"))
        })?;
        for (&id, change) in &instance.overrides {
            let at = format!("{at} override {id}");
            let node = prefab
                .nodes
                .get(&id)
                .ok_or_else(|| malformed(format!("{at}: prefab `{name}` has no such node")))?;
            self.check_override(&at, node.parent.is_none(), &node.components, change)?;
        }
        Ok(())
    }

    fn check_override(
        &self,
        at: &str,
        is_root: bool,
        original: &Components,
        change: &Override,
    ) -> Checked {
        if *change == Override::default() {
            return Err(malformed(format!("{at} changes nothing")));
        }
        let moves =
            change.position.is_some() || change.rotation.is_some() || change.scale.is_some();
        if is_root && moves {
            return Err(malformed(format!(
                "{at}: move the root with the entity's own position, rotation and scale"
            )));
        }
        if let Some(position) = change.position {
            finite(format_args!("{at} position"), &position)?;
        }
        change.rotation.map_or(Ok(()), |q| rotation(at, q))?;
        change.scale.map_or(Ok(()), |s| scale(at, s))?;
        let exists = |id| self.names_entity(id);
        self.check_components(at, &change.set, &exists)?;
        self.check_values(at, &change.params, &exists)?;
        if change
            .set
            .script
            .as_ref()
            .is_some_and(|s| !s.params.is_empty())
        {
            return Err(malformed(format!(
                "{at}: parameters of an override belong in `params`"
            )));
        }
        let keeps_script =
            original.script.is_some() && !change.remove.contains(&ComponentKind::Script);
        if !change.params.is_empty() && !keeps_script && change.set.script.is_none() {
            return Err(malformed(format!(
                "{at} sets parameters, but there is no script"
            )));
        }
        Ok(())
    }
}

fn check_parts(parts: &Parts) -> Checked {
    let Parts {
        cell, reach, far, ..
    } = *parts;
    positive("size and reach of parts", &[cell, reach])?;
    at_least_zero("far distance of parts", &[far])?;
    if cell < MIN_CELL || reach < cell / 2.0 || reach > cell * MAX_REACH_CELLS {
        return Err(range(format!(
            "parts must be at least {MIN_CELL} m wide, with a reach from half to {MAX_REACH_CELLS} times that"
        )));
    }
    if far > 0.0 && far <= reach {
        return Err(range("stand-ins must reach further than the parts"));
    }
    Ok(())
}

fn check_terrain(terrain: &Terrain) -> Checked {
    positive("terrain size", &[terrain.size])?;
    at_least_zero("terrain height scale", &[terrain.height_scale])?;
    identifier("terrain surface", &terrain.surface)?;
    limit("terrain stamps", terrain.stamps.len(), MAX_LEVEL_STAMPS)?;
    for stamp in &terrain.stamps {
        finite("terrain stamp", &stamp.center)?;
        finite("terrain stamp", &[stamp.delta_y])?;
        positive("terrain stamp radius", &[stamp.radius])?;
    }
    let own = terrain.heightfield.is_some() || terrain.mix.is_some() || !terrain.stamps.is_empty();
    if terrain.file.is_some() && own {
        return Err(malformed(
            "a terrain has either a `file` or `heights`, `mix` and `stamp` of its own",
        ));
    }
    if let Some(land) = &terrain.land
        && land.layers() != terrain.layers.len()
    {
        return Err(malformed(format!(
            "the terrain has {} layers and its file {}",
            terrain.layers.len(),
            land.layers()
        )));
    }
    if let Some(field) = &terrain.heightfield {
        let sides = 2..=MAX_HEIGHTFIELD_SIDE;
        if !sides.contains(&field.ncols) || !sides.contains(&field.nrows) {
            return Err(range(format!(
                "heightfield {}x{} must be 2 to {MAX_HEIGHTFIELD_SIDE} on each side",
                field.ncols, field.nrows
            )));
        }
        if field.heights.len() != field.ncols * field.nrows {
            return Err(malformed(format!(
                "heightfield {}x{} holds {} heights",
                field.ncols,
                field.nrows,
                field.heights.len()
            )));
        }
        finite("heightfield", &field.heights)?;
    }
    limit("terrain layers", terrain.layers.len(), MAX_GROUND_LAYERS)?;
    for (i, layer) in terrain.layers.iter().enumerate() {
        identifier("terrain layer", &layer.name)?;
        if terrain.layers[..i].iter().any(|l| l.name == layer.name) {
            return Err(malformed(format!(
                "terrain layer `{}` is given twice",
                layer.name
            )));
        }
        positive("terrain layer tile", &[layer.tile])?;
        at_least_zero("terrain layer color", &layer.color)?;
        if !(0.0..=1.0).contains(&layer.roughness) {
            return Err(range("terrain layer roughness must be 0 to 1"));
        }
    }
    if let Some(mix) = &terrain.mix {
        let sides = 2..=MAX_HEIGHTFIELD_SIDE;
        if !sides.contains(&mix.ncols) || !sides.contains(&mix.nrows) {
            return Err(range(format!(
                "terrain mix {}x{} must be 2 to {MAX_HEIGHTFIELD_SIDE} on each side",
                mix.ncols, mix.nrows
            )));
        }
        let layers = terrain.layers.len();
        if layers == 0 || mix.shares.len() != mix.ncols * mix.nrows * layers {
            return Err(malformed(format!(
                "terrain mix {}x{} of {layers} layers holds {} shares",
                mix.ncols,
                mix.nrows,
                mix.shares.len()
            )));
        }
        let full = |point: &[u8]| point.iter().map(|&s| u32::from(s)).sum::<u32>() == 255;
        if !mix.shares.chunks(layers).all(full) {
            return Err(range("the shares of a terrain mix must add up to 255"));
        }
    }
    Ok(())
}

/// Parents must exist and must not form a loop. A loop is an endless chain, so the depth limit
/// finds both.
fn check_parents<K: Copy + Ord + Display, T>(
    what: &str,
    items: &BTreeMap<K, T>,
    parent: impl Fn(&T) -> Option<K>,
) -> Checked {
    for (id, item) in items {
        let mut above = parent(item);
        let mut depth = 0;
        while let Some(current) = above {
            let next = items.get(&current).ok_or_else(|| {
                malformed(format!(
                    "{what} {id} has parent {current}, which does not exist"
                ))
            })?;
            depth += 1;
            if depth > MAX_PARENT_DEPTH {
                return Err(malformed(format!(
                    "{what} {id} has a parent loop, or more than {MAX_PARENT_DEPTH} parents above it"
                )));
            }
            above = parent(next);
        }
    }
    Ok(())
}
