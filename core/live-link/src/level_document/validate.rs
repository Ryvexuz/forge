//! Checks that hold for every document that is saved, loaded or unfolded.

use std::collections::BTreeMap;
use std::fmt::Display;

use foundation::quat::Quat;
use foundation::transform::Transform;

use super::{
    Animation, AssetKind, Body, BreakPattern, Breakable, Camera, Collider, ComponentKind,
    Components, Content, Entity, Finish, Held, LevelDocument, LightKind, MAX_AUTHORED_ENTITY_ID,
    MAX_BREAK_AGAIN, MAX_BREAK_PIECES, MAX_DOCUMENT_ASSETS, MAX_DOCUMENT_ENTITIES,
    MAX_DOCUMENT_PREFABS, MAX_GROUND_LAYERS, MAX_HEIGHTFIELD_SIDE, MAX_NAV_AREAS, MAX_NAV_SIZES,
    MAX_PARENT_DEPTH, MAX_PREFAB_NODE_ID, MAX_PREFAB_NODES, MAX_REACH_CELLS, MAX_WORLD_LAYERS,
    MIN_CELL, MIN_NAV_CELL, NAV_GROUND, NavSize, Override, Parts, Prefab, PrefabInstance, Shape,
    Terrain, Value, WorldSettings, ZoneShape, moving, prefab_child_id,
};
use crate::level::{LevelError, MAX_LEVEL_STAMPS};

pub(super) type Checked = Result<(), LevelError>;

pub(super) fn malformed(message: impl Into<String>) -> LevelError {
    LevelError::Malformed(message.into())
}

pub(super) fn range(message: impl Into<String>) -> LevelError {
    LevelError::OutOfRange(message.into())
}

/// Whether other lines, and scripts, can call something that: assets, prefabs, tags, properties and so on.
pub fn is_identifier(raw: &str) -> bool {
    let mut chars = raw.chars();
    raw.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

pub(super) fn identifier(what: &str, raw: &str) -> Checked {
    if is_identifier(raw) {
        return Ok(());
    }
    Err(LevelError::InvalidName(format!(
        "{what} `{}` must be 1 to 64 letters, digits, `_`, `-` or `.`, and start with a letter or `_`",
        raw.escape_debug()
    )))
}

pub(super) fn display_name(raw: &str) -> Checked {
    if raw.is_empty() || raw.len() > 128 || raw.contains(['\n', '\r', '\0']) {
        return Err(LevelError::InvalidName(format!(
            "`{}` must be 1 to 128 bytes on a single line",
            raw.escape_debug()
        )));
    }
    Ok(())
}

pub(super) fn finite(what: impl Display, values: &[f32]) -> Checked {
    if values.iter().all(|v| v.is_finite()) {
        return Ok(());
    }
    Err(LevelError::NonFinite(what.to_string()))
}

pub(super) fn at_least_zero(what: impl Display, values: &[f32]) -> Checked {
    finite(&what, values)?;
    if values.iter().all(|&v| v >= 0.0) {
        return Ok(());
    }
    Err(range(format!("{what} must not be negative")))
}

pub(super) fn positive(what: impl Display, values: &[f32]) -> Checked {
    finite(&what, values)?;
    if values.iter().all(|&v| v > 0.0) {
        return Ok(());
    }
    Err(range(format!("{what} must be greater than zero")))
}

pub(super) fn limit(what: &str, count: usize, max: usize) -> Checked {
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
            for plant in &terrain.plants {
                if let Some(model) = &plant.model {
                    let at = format!("plant `{}`", plant.name);
                    self.check_asset(&at, model, AssetKind::Model)?;
                    self.check_worn(&at, &plant.materials)?;
                }
            }
            for layer in &terrain.layers {
                let at = format!("terrain layer `{}`", layer.name);
                for asset in [&layer.texture, &layer.normal].into_iter().flatten() {
                    self.check_picture(&at, asset)?;
                }
                if let Some(material) = &layer.material {
                    self.check_asset(&at, material, AssetKind::Material)?;
                }
                for sound in [&layer.step, &layer.hit].into_iter().flatten() {
                    self.check_sound(&at, sound)?;
                }
                if let Some(effect) = &layer.dust {
                    self.check_asset(&at, effect, AssetKind::Effect)?;
                }
            }
        }
        for (name, prefab) in &self.prefabs {
            identifier("prefab name", name)?;
            self.check_prefab(name, prefab)?;
        }
        for (&id, entity) in &self.entities {
            self.check_entity(id, entity)?;
        }
        check_parents("entity", &self.entities, &self.entities, |entity| {
            entity.parent
        })
    }

    /// The same as [`Self::validate`] for a level in which everything but these entities was in
    /// order before, and is as it was. That holds only if nothing else depends on what is new about
    /// them, so an entity that was there already must have the parent it had, be no copy of a
    /// prefab before or after, and not have become a vehicle or ceased to be one.
    pub fn validate_entities(&self, ids: &[u64]) -> Result<(), LevelError> {
        limit("entities", self.entities.len(), MAX_DOCUMENT_ENTITIES)?;
        for (&id, entity) in ids.iter().filter_map(|id| self.entities.get_key_value(id)) {
            self.check_entity(id, entity)?;
        }
        let changed = ids.iter().filter_map(|id| self.entities.get_key_value(id));
        check_parents("entity", changed, &self.entities, |entity| entity.parent)
    }

    fn check_entity(&self, id: u64, entity: &Entity) -> Checked {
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
                self.check_whole(&at, components, entity.transform.scale.to_array())?;
                let above = entity.parent.and_then(|above| self.entities.get(&above));
                let above = above.map(|above| match &above.content {
                    Content::Own(parts) => parts.vehicle.is_some(),
                    // It may be one by what the copy changes.
                    Content::Instance(_) => true,
                });
                moving::check_wheel(&at, components, above)?;
                moving::check_hanging(&at, components, entity.parent.is_some())?;
            }
            Content::Instance(instance) => {
                self.check_instance(&at, instance)?;
                let below = entity.parent.is_some();
                let scale = entity.transform.scale.to_array();
                self.check_copied_parts(&at, instance, scale, below)?;
            }
        }
        Ok(())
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

    pub(super) fn check_asset(&self, at: &str, name: &str, kind: AssetKind) -> Checked {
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

    /// A picture whose white is as bright as it gets. Only the sky can be brighter.
    pub(super) fn check_picture(&self, at: &str, name: &str) -> Checked {
        self.check_asset(at, name, AssetKind::Texture)?;
        match self.assets.get(name) {
            Some(asset) if asset.path.ends_with(".hdr") => Err(malformed(format!(
                "{at} uses `{}`, but only the sky can be an .hdr file",
                asset.path
            ))),
            _ => Ok(()),
        }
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
        at_least_zero("bounce", &[world.sky.bounce])?;
        if world.sky.bounce > 1.0 {
            return Err(range("bounce is a share from 0 to 1"));
        }
        at_least_zero("mirrors", &[world.sky.mirrors])?;
        if world.sky.mirrors > 1.0 {
            return Err(range("mirrors is a share from 0 to 1"));
        }
        if let Some(air) = &world.sky.air {
            at_least_zero(
                "air",
                &[
                    air.dust,
                    air.density,
                    air.clouds,
                    air.ice,
                    air.above,
                    air.stars,
                ],
            )?;
            if air.dust > 100.0 || air.density > 100.0 {
                return Err(range(
                    "dust and air are at most 100 times those of a clear day",
                ));
            }
            if air.clouds > 1.0 || air.ice > 1.0 {
                return Err(range("clouds and ice cover a share from 0 to 1"));
            }
            if !(100.0..=10_000.0).contains(&air.clouds_from)
                || !(100.0..=10_000.0).contains(&air.clouds_high)
            {
                return Err(range(
                    "clouds begin at 100 to 10000 metres and are as high as that",
                ));
            }
            if air.above > 50_000.0 {
                return Err(range("a level is at most 50000 metres above the sea"));
            }
            if !air.land.iter().all(|part| (0.0..=1.0).contains(part)) {
                return Err(range("land sends back a share from 0 to 1 of each colour"));
            }
            air.moon.check()?;
        }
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
        let look = &world.look;
        let shares = [look.adapt, look.even[0], look.even[1]];
        if !shares.iter().all(|share| (0.0..=1.0).contains(share)) {
            return Err(range("a look adapts and evens by shares from 0 to 1"));
        }
        if !(-16.0..=16.0).contains(&look.exposure) {
            return Err(range("the exposure of a look goes from -16 to 16 stops"));
        }
        if !(1700.0..=20_000.0).contains(&look.white) {
            return Err(range("the white of a look goes from 1700 to 20000 kelvin"));
        }
        let [down, up] = look.stops;
        if !(-16.0..=0.0).contains(&down) || !(0.0..=16.0).contains(&up) {
            return Err(range(
                "a look goes from -16 to 0 stops down and from 0 to 16 up",
            ));
        }
        finished(world.finish)?;
        if let Some(table) = &world.color_table {
            self.check_asset("the finish", table, AssetKind::ColorTable)?;
        }
        if let Some(mist) = &world.mist {
            at_least_zero("mist colour", &mist.color)?;
            at_least_zero("mist density and height", &[mist.density, mist.height])?;
            finite("mist floor", &[mist.floor])?;
            if !(-0.95..=0.95).contains(&mist.forward) {
                return Err(range("mist goes forward by a share from -0.95 to 0.95"));
            }
        }
        if let Some(parts) = &world.parts {
            check_parts(parts)?;
        }
        check_navigation(world)?;
        limit("layers", world.layers.len(), MAX_WORLD_LAYERS)?;
        world
            .layers
            .keys()
            .try_for_each(|name| identifier("layer name", name))?;
        self.check_values("the world", &world.properties, &|id| self.names_entity(id))
    }

    /// What a model or a plant wears in place of its own materials.
    fn check_worn(&self, at: &str, materials: &BTreeMap<String, String>) -> Checked {
        for (part, material) in materials {
            self.check_asset(at, material, AssetKind::Material)?;
            if !part.is_empty() {
                display_name(part)?;
            }
        }
        Ok(())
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
            self.check_worn(at, &model.materials)?;
        }
        if let Some(collider) = &c.collider {
            self.check_collider(at, collider)?;
        }
        if let Some(breakable) = &c.breakable {
            self.check_breaking(at, breakable)?;
        }
        if let Some(light) = &c.light {
            at_least_zero(format_args!("{at} light colour"), &light.color)?;
            at_least_zero(format_args!("{at} light intensity"), &[light.intensity])?;
            positive(format_args!("{at} light size"), &[light.size])?;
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
        if let Some(decal) = &c.decal {
            self.check_asset(at, &decal.asset, AssetKind::Decal)?;
            positive(format_args!("{at} decal size"), &[decal.size])?;
            at_least_zero(format_args!("{at} decal tint"), &decal.tint)?;
        }
        if let Some(sound) = &c.sound {
            if let Some(event) = &sound.event {
                self.check_asset(at, &sound.asset, AssetKind::SoundBank)?;
                display_name(event)?;
            } else {
                self.check_sound(at, &sound.asset)?;
            }
            at_least_zero(
                format_args!("{at} sound volume and range"),
                &[sound.volume, sound.range],
            )?;
            positive(format_args!("{at} sound pitch"), &[sound.pitch])?;
        }
        if let Some(reverb) = &c.reverb {
            match reverb.shape {
                ZoneShape::Sphere { radius } => {
                    positive(format_args!("{at} reverb radius"), &[radius])?;
                }
                ZoneShape::Box(size) => {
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
        if let Some(zone) = &c.finish {
            match zone.shape {
                ZoneShape::Sphere { radius } => {
                    positive(format_args!("{at} finish radius"), &[radius])?;
                }
                ZoneShape::Box(size) => {
                    positive(format_args!("{at} finish size"), &size)?;
                }
            }
            at_least_zero(format_args!("{at} finish fade"), &[zone.fade])?;
            finished(zone.finish)?;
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
            if camera
                .focus
                .is_some_and(|focus| !(focus > 0.0 && focus.is_finite()))
            {
                return Err(range(format!("{at} camera focuses at a distance above 0")));
            }
            if !(Camera::STOPS.contains(&camera.stop) && Camera::BLADES.contains(&camera.blades)) {
                let ([least, most], blades) = (
                    [Camera::STOPS.start(), Camera::STOPS.end()],
                    Camera::BLADES.end(),
                );
                return Err(range(format!(
                    "{at} camera has a stop from {least} to {most} and at most {blades} blades"
                )));
            }
        }
        if let Some(walker) = &c.walker {
            self.has_navigation(at, "walker")?;
            let speed = format_args!("{at} walker speed");
            positive(speed, &[walker.speed, walker.acceleration])?;
            at_most(
                format_args!("{at} walker speed and acceleration"),
                &[walker.speed, walker.acceleration],
                1000.0,
            )?;
            if let Some(size) = &walker.size
                && !self
                    .world
                    .navigation
                    .iter()
                    .any(|n| n.name.as_ref() == Some(size))
            {
                return Err(malformed(format!(
                    "{at} walks as `{}`, which the world has no `navigation` line for",
                    size.escape_debug()
                )));
            }
        }
        if let Some(link) = &c.nav_link {
            self.has_navigation(at, "nav-link")?;
            finite(format_args!("{at} link end"), &link.end)?;
            at_least_zero(format_args!("{at} link cost"), &[link.cost])?;
            at_most(format_args!("{at} link cost"), &[link.cost], 1.0e6)?;
            if let Some(area) = &link.area {
                self.has_area(at, area)?;
            }
        }
        if let Some(volume) = &c.nav_volume {
            self.has_navigation(at, "nav-volume")?;
            positive(format_args!("{at} volume size"), &volume.size)?;
            if let Some(area) = &volume.area {
                self.has_area(at, area)?;
            }
        }
        if let Some(joint) = &c.joint {
            joint.check(at)?;
            if let Some(lost) = joint.links().find(|id| !entity_exists(*id)) {
                return Err(malformed(format!(
                    "{at} is joined to entity {lost}, which does not exist"
                )));
            }
        }
        if let Some(falling) = &c.falling {
            falling.check(at)?;
        }
        if let Some(vehicle) = &c.vehicle {
            vehicle.check(at)?;
        }
        if let Some(wheel) = &c.wheel {
            wheel.check(at)?;
        }
        if let Some(ragdoll) = &c.ragdoll {
            ragdoll.check(at)?;
        }
        if let Some(joint) = &c.parent_joint {
            display_name(joint)?;
        }
        if let Some(grips) = &c.grips {
            super::grips::check(at, grips)?;
        }
        if let Some(path) = &c.path {
            path.check(at, self)?;
        }
        if let Some(rides) = &c.rides {
            rides.check(at, entity_exists)?;
            let body = c.collider.as_ref().map(|collider| collider.body);
            if matches!(body, Some(Body::Static | Body::Dynamic { .. })) {
                return Err(malformed(format!(
                    "{at} rides along a path, so its collider has to be `kinematic`, `character` or \
                     `sensor`"
                )));
            }
        }
        if let Some(water) = &c.water {
            water.check(at, c.path.is_some())?;
        }
        if let Some(sequence) = &c.sequence {
            self.check_asset(at, &sequence.asset, AssetKind::Sequence)?;
            sequence.check(at, entity_exists)?;
        }
        if let Some(group) = &c.spawn {
            identifier("spawn group", group)?;
        }
        if let Some(mind) = &c.mind {
            self.check_asset(at, mind, AssetKind::Mind)?;
        }
        if let Some(senses) = &c.senses {
            senses.check(at)?;
        }
        if let Some(script) = &c.script {
            self.check_asset(at, &script.asset, AssetKind::Script)?;
            self.check_values(at, &script.params, entity_exists)?;
        }
        c.tags.iter().try_for_each(|tag| identifier("tag", tag))?;
        self.check_values(at, &c.properties, entity_exists)
    }

    fn has_navigation(&self, at: &str, what: &str) -> Checked {
        if self.world.navigation.is_empty() {
            return Err(malformed(format!(
                "{at} has a `{what}`, but the world has no `navigation` line"
            )));
        }
        Ok(())
    }

    fn has_area(&self, at: &str, area: &str) -> Checked {
        if area == NAV_GROUND || self.world.nav_areas.contains_key(area) {
            return Ok(());
        }
        Err(malformed(format!(
            "{at} names the area `{}`, which the world has no `nav-area` line for",
            area.escape_debug()
        )))
    }

    fn check_sound(&self, at: &str, name: &str) -> Checked {
        let mut kinds = self.assets.values().map(|asset| asset.kind);
        if self.assets.contains_key(name) || !kinds.any(|kind| kind == AssetKind::SoundBank) {
            return self.check_asset(at, name, AssetKind::Sound);
        }
        // Event name inside one of the level's sound banks; checked when the banks load.
        identifier("sound event name", name)
    }

    fn check_breaking(&self, at: &str, b: &Breakable) -> Checked {
        let count = match b.pattern {
            BreakPattern::Chunks(count) | BreakPattern::Shards(count) => count,
            BreakPattern::Planks { width, length } => {
                positive(format_args!("{at} plank size"), &[width, length])?;
                2
            }
            BreakPattern::Bricks(size) => {
                positive(format_args!("{at} brick size"), &size)?;
                2
            }
        };
        if count < 2 || !(1..=MAX_BREAK_AGAIN).contains(&b.again) {
            return Err(range(format!(
                "{at} breaks into 2 pieces or more, and each of those into 1 to {MAX_BREAK_AGAIN}"
            )));
        }
        if count.saturating_mul(b.again) > MAX_BREAK_PIECES {
            return Err(range(format!(
                "{at} breaks into more than {MAX_BREAK_PIECES} pieces"
            )));
        }
        positive(
            format_args!("{at} breaking strength and density"),
            &[b.strength, b.density],
        )?;
        if let Some(bears) = b.bears {
            positive(format_args!("{at} breaking load"), &[bears])?;
        }
        at_least_zero(format_args!("{at} colour inside"), &b.inside_color)?;
        if let Some(texture) = &b.inside {
            self.check_picture(at, texture)?;
        }
        if let Some(effect) = &b.dust {
            self.check_asset(at, effect, AssetKind::Effect)?;
        }
        match &b.sound {
            Some(sound) => self.check_sound(at, sound),
            None => Ok(()),
        }
    }

    /// What depends on several parts of an entity. `c` is a whole entity, not a change to one.
    fn check_whole(&self, at: &str, c: &Components, scale: [f32; 3]) -> Checked {
        self.check_walker(at, c, scale)?;
        moving::check_whole(at, c)?;
        let Some(breakable) = &c.breakable else {
            return Ok(());
        };
        if c.model.is_none() {
            return Err(malformed(format!(
                "{at} is breakable, which needs a model to break"
            )));
        }
        match c.collider.as_ref().map(|collider| collider.body) {
            Some(Body::Static) if breakable.held == Held::Loose => Err(malformed(format!(
                "{at} is breakable and does not fall, so it has to be held by its bottom, top or \
                 edges"
            ))),
            Some(Body::Dynamic { .. }) if breakable.held != Held::Loose => Err(malformed(format!(
                "{at} is breakable and falls, so nothing can hold it; it has to be loose"
            ))),
            Some(Body::Static | Body::Dynamic { .. }) => Ok(()),
            _ => Err(malformed(format!(
                "{at} is breakable, which needs a static or dynamic collider"
            ))),
        }
    }

    /// A walker needs a body to move, and the surface it walks on must be made for one at least
    /// as big as that body. `c` is a whole entity, not a change to one.
    fn check_walker(&self, at: &str, c: &Components, scale: [f32; 3]) -> Checked {
        let Some(walker) = &c.walker else {
            return Ok(());
        };
        let Some(collider) = c
            .collider
            .as_ref()
            .filter(|c| matches!(c.body, Body::Character { .. } | Body::Kinematic))
        else {
            return Err(malformed(format!(
                "{at} is a walker, which needs a character or kinematic collider"
            )));
        };
        let Some(size) = self.walker_size(walker.size.as_deref()) else {
            return Ok(());
        };
        let across = scale[0].abs().max(scale[2].abs());
        let (radius, height) = match collider.shape {
            Shape::Capsule { radius, height } => (radius * across, height * scale[1].abs()),
            Shape::Sphere { radius } => {
                let radius = radius * across.max(scale[1].abs());
                (radius, 2.0 * radius)
            }
            Shape::Box([x, y, z]) => (
                0.5 * (x * scale[0]).abs().max((z * scale[2]).abs()),
                y * scale[1].abs(),
            ),
            Shape::Mesh(_) => return Ok(()),
        };
        // Room for rounding in scaled sizes.
        const SLACK: f32 = 1.0e-3;
        if radius > size.radius + SLACK || height > size.height + SLACK {
            let name = match &size.name {
                Some(name) => format!("navigation size `{name}`"),
                None => "the first navigation size".to_owned(),
            };
            return Err(range(format!(
                "{at}: its collider (radius {radius}, height {height}) does not fit {name} \
                 (radius {}, height {}), so it would walk into walls",
                size.radius, size.height
            )));
        }
        Ok(())
    }

    fn walker_size(&self, name: Option<&str>) -> Option<&NavSize> {
        match name {
            None => self.world.navigation.first(),
            Some(name) => self
                .world
                .navigation
                .iter()
                .find(|size| size.name.as_deref() == Some(name)),
        }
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
            let above = node.parent.and_then(|above| prefab.nodes.get(&above));
            let above = above.map(|above| above.components.vehicle.is_some());
            moving::check_wheel(&at, &node.components, above)?;
            moving::check_hanging(&at, &node.components, node.parent.is_some())?;
        }
        check_parents(
            &format!("prefab `{name}` node"),
            &prefab.nodes,
            &prefab.nodes,
            |node| node.parent,
        )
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

    /// The walkers and breakable parts of a copy, with what the copy changes. The prefab itself is
    /// checked as a part of the document, but only the copy knows its size.
    fn check_copied_parts(
        &self,
        at: &str,
        instance: &PrefabInstance,
        scale: [f32; 3],
        below: bool,
    ) -> Checked {
        let Some(prefab) = self.prefabs.get(&instance.prefab) else {
            return Ok(());
        };
        for (&id, node) in &prefab.nodes {
            let change = instance.overrides.get(&id);
            let depends = |parts: &Components| {
                parts.walker.is_some()
                    || parts.breakable.is_some()
                    || parts.joint.is_some()
                    || parts.falling.is_some()
                    || parts.vehicle.is_some()
                    || parts.wheel.is_some()
                    || parts.ragdoll.is_some()
                    || parts.parent_joint.is_some()
            };
            if !depends(&node.components) && change.is_none_or(|change| !depends(&change.set)) {
                continue;
            }
            let mut transform = node.transform;
            let mut components = node.components.clone();
            if let Some(change) = change {
                change.apply(&mut transform, &mut components);
            }
            let scale = match node.parent {
                None => scale,
                Some(_) => transform.scale.to_array(),
            };
            let at = format!("{at} node {id}");
            self.check_whole(&at, &components, scale)?;
            moving::check_hanging(&at, &components, node.parent.is_some() || below)?;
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

fn at_most(what: impl Display, values: &[f32], max: f32) -> Checked {
    if values.iter().all(|&v| v <= max) {
        return Ok(());
    }
    Err(range(format!("{what} must not be above {max}")))
}

pub(super) fn between(what: impl Display, value: f32, low: f32, high: f32) -> Checked {
    if (low..=high).contains(&value) {
        return Ok(());
    }
    Err(range(format!(
        "{what} must be from {low} to {high}, not {value}"
    )))
}

fn check_navigation(world: &WorldSettings) -> Checked {
    limit("navigation sizes", world.navigation.len(), MAX_NAV_SIZES)?;
    for (index, size) in world.navigation.iter().enumerate() {
        match &size.name {
            Some(name) => identifier("navigation size", name)?,
            None if index == 0 => {}
            None => {
                return Err(malformed(
                    "only the first `navigation` line may go without a name",
                ));
            }
        }
        if size.name.is_some()
            && world.navigation[..index]
                .iter()
                .any(|other| other.name == size.name)
        {
            return Err(malformed(format!(
                "navigation size `{}` is given twice",
                size.name.as_deref().unwrap_or_default()
            )));
        }
        between("navigation radius", size.radius, MIN_NAV_CELL, 10.0)?;
        between("navigation height", size.height, 0.1, 100.0)?;
        between("navigation climb", size.climb, 0.0, size.height)?;
        between("navigation slope", size.slope, 0.0, 89.0)?;
        if let Some(cell) = size.cell {
            between("navigation cell", cell, MIN_NAV_CELL, 1.0)?;
        }
        // The builder looks this many squares around a tile.
        if size.radius > 64.0 * size.cell_size() {
            return Err(range(format!(
                "navigation radius {} needs a cell of at least {}",
                size.radius,
                size.radius / 64.0
            )));
        }
    }
    limit(
        "ground areas",
        world
            .nav_areas
            .keys()
            .filter(|name| *name != NAV_GROUND)
            .count(),
        MAX_NAV_AREAS,
    )?;
    for (name, &cost) in &world.nav_areas {
        identifier("area name", name)?;
        between(format_args!("the cost of area `{name}`"), cost, 1.0, 1000.0)?;
    }
    if world.navigation.is_empty() && !world.nav_areas.is_empty() {
        return Err(malformed(
            "`nav-area` needs a `navigation` line in the world",
        ));
    }
    Ok(())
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
        let holds = [layer.friction, layer.grip.unwrap_or_default()];
        at_least_zero("terrain layer friction and grip", &holds)?;
        if !(0.0..=1.0).contains(&layer.bounce) {
            return Err(range("terrain layer bounce must be 0 to 1"));
        }
    }
    super::plants::check(terrain)?;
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
fn check_parents<'a, K: Copy + Ord + Display + 'a, T: 'a>(
    what: &str,
    checked: impl IntoIterator<Item = (&'a K, &'a T)>,
    items: &BTreeMap<K, T>,
    parent: impl Fn(&T) -> Option<K>,
) -> Checked {
    for (id, item) in checked {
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

fn finished(mut finish: Finish) -> Result<(), LevelError> {
    for (name, value, [least, most]) in finish.numbers() {
        if !(least..=most).contains(value) {
            return Err(range(format!(
                "the {name} of a finish is from {least} to {most}"
            )));
        }
    }
    for (name, color) in finish.colors() {
        if !(color.iter()).all(|part| (0.0..=Finish::MOST_COLOR).contains(part)) {
            let most = Finish::MOST_COLOR;
            return Err(range(format!(
                "the {name} parts of a finish have a colour from 0 to {most}"
            )));
        }
    }
    Ok(())
}
