//! Version 1 levels as version 2 documents.

use std::collections::BTreeSet;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;

use super::{Components, Content, Entity, LevelDocument, MAX_AUTHORED_ENTITY_ID, Terrain, Value};
use crate::level::{LevelEntityKind, LevelError, PlayableLevel};

/// Version 1 does not say how tall the playable space is.
const DEFAULT_WORLD_HEIGHT: f32 = 200.0;

impl LevelDocument {
    /// Converts a version 1 level.
    ///
    /// The four entity kinds become tags (`crystal`, `drone`, `prop`) and spawn points, the biome
    /// becomes the terrain's surface name, and a drone's speed becomes its `speed` property.
    /// Entity ids stay as they are, unless one is too large for version 2: those entities get the
    /// smallest free ids, in file order.
    pub fn from_version_1(level: &PlayableLevel) -> Result<Self, LevelError> {
        level.validate()?;
        let mut doc = Self::new(level.name.clone());
        doc.world.size = [
            level.terrain_world_size,
            DEFAULT_WORLD_HEIGHT,
            level.terrain_world_size,
        ];
        doc.terrain = Some(Terrain {
            size: level.terrain_world_size,
            height_scale: level.terrain_height_scale,
            surface: level.biome.as_str().to_owned(),
            heightfield: level.heightfield.clone(),
            stamps: level.sculpt_stamps.clone(),
            layers: Vec::new(),
            mix: None,
            plants: Vec::new(),
            clearings: Vec::new(),
            file: None,
            land: None,
        });

        let taken: BTreeSet<u64> = level.entities.iter().map(|e| e.id).collect();
        let mut free = (1..=MAX_AUTHORED_ENTITY_ID).filter(|id| !taken.contains(id));
        let mut next_free = || {
            free.next()
                .ok_or_else(|| LevelError::LimitExceeded("no free entity id left".into()))
        };
        for old in &level.entities {
            let mut components = Components::default();
            match old.kind {
                LevelEntityKind::PlayerSpawn => components.spawn = Some("player".to_owned()),
                kind => {
                    components.tags.insert(kind.as_str().to_owned());
                }
            }
            if old.speed != 0.0 {
                components
                    .properties
                    .insert("speed".to_owned(), Value::Number(f64::from(old.speed)));
            }
            let id = if old.id <= MAX_AUTHORED_ENTITY_ID {
                old.id
            } else {
                next_free()?
            };
            doc.entities.insert(
                id,
                Entity {
                    name: old.name.clone(),
                    parent: None,
                    transform: Transform::new(
                        Vec3::from_array(old.pos),
                        Quat::from_axis_angle(Vec3::Y, old.yaw),
                        Vec3::ONE,
                    ),
                    always: false,
                    layer: None,
                    content: Content::Own(Arc::new(components)),
                },
            );
        }
        doc.entities.insert(
            next_free()?,
            Entity::new(
                "Player start",
                Components {
                    spawn: Some("player".to_owned()),
                    ..Components::default()
                },
            )
            .at(level.player_spawn),
        );
        doc.validate()?;
        Ok(doc)
    }
}
