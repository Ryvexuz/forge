//! Builds small games from script text.
#![allow(dead_code)]

use std::collections::BTreeMap;

use game_script::headless::HeadlessGame;
use game_script::{Fault, LogLevel, ScriptLimits};
use live_link::level_document::{
    Asset, AssetKind, Body, Collider, Components, Entity, LevelDocument, Prefab, PrefabNode,
    Script, Shape, Value,
};

/// A level under construction.
pub struct Builder {
    pub level: LevelDocument,
    scripts: BTreeMap<String, String>,
    pub limits: ScriptLimits,
    pub seed: u64,
}

pub fn build() -> Builder {
    let mut level = LevelDocument::new("test");
    level.world.gravity = [0.0; 3];
    Builder {
        level,
        scripts: BTreeMap::new(),
        limits: ScriptLimits::default(),
        seed: 1,
    }
}

pub fn script(name: &str) -> Components {
    Components {
        script: Some(Script {
            asset: name.to_owned(),
            params: BTreeMap::new(),
        }),
        ..Components::default()
    }
}

pub fn cube(body: Body) -> Collider {
    Collider::new(Shape::Box([1.0, 1.0, 1.0]), body)
}

impl Builder {
    /// Adds the script `name.luau`. The asset has the same name, with `-` for each folder.
    pub fn script(mut self, name: &str, source: &str) -> Self {
        let asset = Asset {
            kind: AssetKind::Script,
            path: format!("{name}.luau"),
            sha256: "0".repeat(64),
            bytes: source.len() as u64,
        };
        self.level.assets.insert(name.replace('/', "-"), asset);
        self.scripts
            .insert(format!("{name}.luau"), source.to_owned());
        self
    }

    /// Adds an entity named `E<id>` that runs `name`.
    pub fn entity(self, id: u64, name: &str) -> Self {
        self.with(id, script(name), [0.0; 3])
    }

    pub fn with(mut self, id: u64, components: Components, position: [f32; 3]) -> Self {
        let entity = Entity::new(format!("E{id}"), components).at(position);
        self.level.entities.insert(id, entity);
        self
    }

    pub fn param(mut self, id: u64, key: &str, value: Value) -> Self {
        let entity = self.level.entities.get_mut(&id).unwrap();
        let live_link::level_document::Content::Own(components) = &mut entity.content else {
            panic!("entity {id} is a prefab");
        };
        let components = std::sync::Arc::make_mut(components);
        let script = components.script.as_mut().unwrap();
        script.params.insert(key.to_owned(), value);
        self
    }

    /// Adds a prefab of a root and its children.
    pub fn prefab(mut self, name: &str, nodes: Vec<Components>) -> Self {
        let nodes = nodes.into_iter().zip(1_u32..).map(|(components, id)| {
            let node = PrefabNode {
                name: format!("{name} {id}"),
                parent: (id > 1).then_some(1),
                transform: foundation::transform::Transform::IDENTITY,
                components: components.into(),
            };
            (id, node)
        });
        let prefab = Prefab {
            nodes: nodes.collect(),
        };
        self.level.prefabs.insert(name.to_owned(), prefab);
        self
    }

    pub fn start(self) -> HeadlessGame {
        let levels = BTreeMap::from([("test".to_owned(), self.level)]);
        HeadlessGame::new(
            levels,
            &self.scripts,
            "test",
            &["jump"],
            self.limits,
            self.seed,
        )
        .unwrap()
    }
}

/// A game with one script `a` on entity 1.
pub fn single(source: &str) -> HeadlessGame {
    build().script("a", source).entity(1, "a").start()
}

pub fn steps(game: &mut HeadlessGame, count: usize) {
    for _ in 0..count {
        game.step().unwrap();
    }
}

/// What scripts printed so far, without the `a.luau #1: ` in front.
pub fn printed(game: &HeadlessGame) -> Vec<&str> {
    game.world()
        .log
        .iter()
        .filter(|(level, _)| *level == LogLevel::Info)
        .map(|(_, line)| line.split_once(": ").unwrap().1)
        .collect()
}

pub fn warnings(game: &HeadlessGame) -> Vec<&str> {
    game.world()
        .log
        .iter()
        .filter(|(level, _)| *level == LogLevel::Warning)
        .map(|(_, line)| line.as_str())
        .collect()
}

pub fn no_faults(game: &mut HeadlessGame) {
    assert_eq!(game.scripts_mut().take_faults(), []);
}

/// The only fault so far.
#[track_caller]
pub fn fault(game: &mut HeadlessGame) -> Fault {
    let mut faults = game.scripts_mut().take_faults();
    assert_eq!(faults.len(), 1, "{faults:#?}");
    faults.remove(0)
}
