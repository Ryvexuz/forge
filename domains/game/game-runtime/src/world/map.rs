//! Which parts a level has: what stands in which square, what hangs together, and what is always
//! there. It is worked out from the level file and never changes while the level runs.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;
use game_script::space::place;
use live_link::level_document::{
    Components, Content, FIRST_RUNTIME_ENTITY_ID, LevelDocument, ResolvedEntity, Shape,
    entity_in_file, prefab_child_id,
};

/// A square of the ground, counted from the origin along x and z.
pub type Cell = [i32; 2];

/// The square that a place is in.
pub fn cell_of(at: Vec3, size: f32) -> Cell {
    [at.x, at.z].map(|v| (v / size).floor() as i32)
}

/// A rectangle on the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub low: [f32; 2],
    pub high: [f32; 2],
}

impl Area {
    pub fn around(at: Vec3, reach: f32) -> Self {
        Self {
            low: [at.x - reach, at.z - reach],
            high: [at.x + reach, at.z + reach],
        }
    }

    pub fn of_cell(cell: Cell, size: f32) -> Self {
        Self {
            low: cell.map(|n| n as f32 * size),
            high: cell.map(|n| (n + 1) as f32 * size),
        }
    }

    fn with(self, other: Self) -> Self {
        Self {
            low: std::array::from_fn(|i| self.low[i].min(other.low[i])),
            high: std::array::from_fn(|i| self.high[i].max(other.high[i])),
        }
    }

    /// Metres from a place to the nearest point of the area, zero inside.
    pub fn distance(&self, to: Vec3) -> f32 {
        let to = [to.x, to.z];
        let [x, z] =
            std::array::from_fn(|i| (self.low[i] - to[i]).max(to[i] - self.high[i]).max(0.0));
        x.hypot(z)
    }

    /// The squares it touches.
    pub fn cells(&self, size: f32) -> impl Iterator<Item = Cell> + use<> {
        let [low, high] = [self.low, self.high].map(|p| p.map(|v| (v / size).floor() as i32));
        (low[0]..=high[0]).flat_map(move |x| (low[1]..=high[1]).map(move |z| [x, z]))
    }
}

/// Where a group of entities belongs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Home {
    Always,
    Cell(Cell),
    /// It is larger than a square and counts by its outline.
    Wide(Area),
}

/// An entity of the file on which no other one is, and everything that hangs on it. A group is
/// loaded as a whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub home: Home,
    pub layer: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Map {
    /// Entities of the file that hang directly on another one of the file.
    children: BTreeMap<u64, Vec<u64>>,
    groups: BTreeMap<EntityId, Group>,
    /// The outermost entities of groups that have nothing else in them.
    alone: HashSet<EntityId>,
    /// Where to look from while nobody plays yet.
    pub start: Vec3,
    /// Things to collide with that one player has around them where most of them are.
    pub crowd: usize,
}

impl Map {
    /// `entities` is the whole level. `size` knows how far a model reaches from its origin.
    pub fn new(
        document: &LevelDocument,
        entities: &[ResolvedEntity],
        size: impl Fn(&str) -> f32,
    ) -> Self {
        let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (id, entity) in &document.entities {
            if let Some(parent) = entity.parent {
                children.entry(parent).or_default().push(*id);
            }
        }
        let mut map = Self {
            children,
            groups: BTreeMap::new(),
            alone: HashSet::new(),
            start: start(entities),
            crowd: 0,
        };
        let mut always = 0;
        let mut solid: BTreeMap<Cell, usize> = BTreeMap::new();
        let cell = document.world.parts.map(|parts| parts.cell);
        let find = |id: EntityId| {
            let index = entities
                .binary_search_by_key(&id, |entity| entity.id)
                .ok()?;
            entities.get(index)
        };
        for (id, entity) in &document.entities {
            if entity.parent.is_some() {
                continue;
            }
            let members = map.members(document, *id);
            if members.len() == 1 {
                map.alone.insert(*id);
            }
            let members: Vec<_> = members.into_iter().filter_map(find).collect();
            // Water is far wider than the place it stands in.
            let water = members.iter().any(|e| e.components.water.is_some());
            let home = match cell.filter(|_| !entity.always && !water) {
                None => Home::Always,
                Some(cell) => {
                    let at = entity.transform.translation;
                    let area = outline(&members, &size);
                    let near = Area::around(at, cell / 2.0);
                    if near.with(area) == near {
                        Home::Cell(cell_of(at, cell))
                    } else {
                        Home::Wide(area)
                    }
                }
            };
            let solids = members.iter();
            let solids = solids.filter(|entity| entity.components.collider.is_some());
            match home {
                Home::Cell(cell) => *solid.entry(cell).or_default() += solids.count(),
                Home::Always | Home::Wide(_) => always += solids.count(),
            }
            let layer = entity.layer.clone();
            map.groups.insert(*id, Group { home, layer });
        }
        let around = document.world.parts.map_or(0, |parts| {
            // On both sides, and one more for what was not put away yet.
            let side = (parts.reach / parts.cell).ceil() as i32;
            most_in_a_square(&solid, 2 * side + 3)
        });
        map.crowd = always + around;
        map
    }

    pub fn groups(&self) -> impl Iterator<Item = (EntityId, &Group)> {
        self.groups.iter().map(|(id, group)| (*id, group))
    }

    /// The group with this outermost entity.
    pub fn group(&self, root: EntityId) -> Option<&Group> {
        self.groups.get(&root)
    }

    /// Whether an outermost entity is there from the start and stays, so that every player has it.
    pub fn is_fixed(&self, root: EntityId) -> bool {
        root < FIRST_RUNTIME_ENTITY_ID
            && self
                .group(root)
                .is_none_or(|group| group.home == Home::Always && group.layer.is_none())
    }

    /// The outermost entity of an entity of the level.
    pub fn root_of(&self, document: &LevelDocument, id: EntityId) -> Option<EntityId> {
        let above = |id: &u64| document.entities.get(id)?.parent;
        let first = entity_in_file(id)?;
        document.entities.get(&first)?;
        std::iter::successors(Some(first), above).last()
    }

    /// The entities of the file in a group.
    fn in_file(&self, root: EntityId) -> Vec<u64> {
        let mut out = vec![root];
        let mut next = 0;
        while let Some(id) = out.get(next) {
            out.extend(self.children.get(id).into_iter().flatten());
            next += 1;
        }
        out
    }

    /// Whether an entity is a group by itself.
    pub fn is_alone(&self, root: EntityId) -> bool {
        self.alone.contains(&root)
    }

    /// The ids of everything in a group, in ascending order.
    pub fn members(&self, document: &LevelDocument, root: EntityId) -> Vec<EntityId> {
        let mut out = Vec::new();
        for id in self.in_file(root) {
            out.push(id);
            let content = document.entities.get(&id).map(|entity| &entity.content);
            if let Some(Content::Instance(copy)) = content
                && let Some(prefab) = document.prefabs.get(&copy.prefab)
            {
                let root = prefab.root();
                let others = prefab.nodes.keys().filter(|node| Some(**node) != root);
                out.extend(others.map(|node| prefab_child_id(id, *node)));
            }
        }
        out.sort_unstable();
        out
    }

    /// A group as the level has it, in ascending order.
    pub fn resolve(
        &self,
        document: &LevelDocument,
        root: EntityId,
    ) -> Result<Vec<ResolvedEntity>, String> {
        let mut out = Vec::new();
        for id in self.in_file(root) {
            out.extend(document.resolve_one(id).map_err(|e| e.to_string())?);
        }
        out.sort_unstable_by_key(|entity| entity.id);
        Ok(out)
    }
}

/// The largest sum of a square that is this many cells wide, wherever it lies.
fn most_in_a_square(cells: &BTreeMap<Cell, usize>, width: i32) -> usize {
    let columns: BTreeSet<i32> = cells.keys().map(|[x, _]| *x).collect();
    let mut most = 0;
    // The fullest square can be moved until it begins with something on both sides.
    for x in columns {
        let mut line: BTreeMap<i32, usize> = BTreeMap::new();
        for ([_, z], count) in cells.range([x, i32::MIN]..[x.saturating_add(width), i32::MIN]) {
            *line.entry(*z).or_default() += count;
        }
        let line: Vec<(i32, usize)> = line.into_iter().collect();
        let (mut first, mut sum) = (0, 0);
        for (z, count) in &line {
            sum += count;
            while line[first].0 <= z - width {
                sum -= line[first].1;
                first += 1;
            }
            most = most.max(sum);
        }
    }
    most
}

/// Where an entity of a level is in the world. `entities` are all of them in ascending order.
pub fn place_of(entities: &[ResolvedEntity], entity: &ResolvedEntity) -> Transform {
    let find = |id: EntityId| {
        let index = entities.binary_search_by_key(&id, |entity| entity.id);
        entities.get(index.ok()?)
    };
    let mut at = entity.transform;
    let mut above = entity.parent.and_then(find);
    while let Some(parent) = above {
        at = place(parent.transform, at);
        above = parent.parent.and_then(find);
    }
    at
}

/// A place where players start, else the first active camera.
fn start(entities: &[ResolvedEntity]) -> Vec3 {
    let camera = |c: &Components| c.camera.as_ref().is_some_and(|camera| camera.active);
    let first = |right: &dyn Fn(&Components) -> bool| {
        let mut all = entities.iter();
        all.find(|entity| right(&entity.components))
    };
    let found = first(&|c| c.spawn.is_some()).or_else(|| first(&camera));
    found.map_or(Vec3::ZERO, |entity| place_of(entities, entity).translation)
}

/// Where the members of a group are in the world.
pub fn places(members: &[&ResolvedEntity]) -> BTreeMap<EntityId, Transform> {
    let mut out = BTreeMap::new();
    // Parents may come after their children.
    let mut open: Vec<_> = members.to_vec();
    let inside: BTreeSet<EntityId> = members.iter().map(|entity| entity.id).collect();
    while !open.is_empty() {
        let before = open.len();
        open.retain(|entity| {
            let parent = entity.parent.filter(|parent| inside.contains(parent));
            let at = match parent {
                None => entity.transform,
                Some(parent) => match out.get(&parent) {
                    Some(parent) => place(*parent, entity.transform),
                    None => return true,
                },
            };
            out.insert(entity.id, at);
            false
        });
        if open.len() == before {
            // A loop, which no checked level has.
            break;
        }
    }
    out
}

fn outline(members: &[&ResolvedEntity], size: impl Fn(&str) -> f32) -> Area {
    let places = places(members);
    let mut out: Option<Area> = None;
    for entity in members {
        let Some(at) = places.get(&entity.id) else {
            continue;
        };
        let scale = at.scale.to_array().map(f32::abs);
        let scale = scale.into_iter().fold(0.0, f32::max);
        let parts = &entity.components;
        let mut reach = parts.model.as_ref().map_or(0.0, |model| size(&model.asset));
        if let Some(collider) = &parts.collider {
            let shape = match &collider.shape {
                Shape::Box(sides) => Vec3::from_array(*sides).length() / 2.0,
                Shape::Sphere { radius } => *radius,
                Shape::Capsule { radius, height } => radius.max(height / 2.0),
                Shape::Mesh(asset) => size(asset),
            };
            reach = reach.max(shape + Vec3::from_array(collider.offset).length());
        }
        let area = Area::around(at.translation, reach * scale);
        out = Some(out.map_or(area, |out| out.with(area)));
    }
    out.unwrap_or(Area::around(Vec3::ZERO, 0.0))
}

#[cfg(test)]
mod tests {
    use live_link::level_document::{
        Body, Collider, Entity, Parts, Prefab, PrefabInstance, PrefabNode,
    };

    use super::*;

    fn level() -> LevelDocument {
        let mut level = LevelDocument::new("test");
        level.world.parts = Some(Parts::new(100.0));
        let nodes = [(1, None), (2, Some(1))].map(|(id, parent)| {
            let node = PrefabNode {
                name: format!("n{id}"),
                parent,
                transform: Transform::IDENTITY,
                components: Default::default(),
            };
            (id, node)
        });
        let nodes = nodes.into_iter().collect();
        level.prefabs.insert("pair".into(), Prefab { nodes });
        let plain = |x: f32, z: f32| Entity::new("e", Components::default()).at([x, 0.0, z]);
        level.entities.insert(9, plain(250.0, -1.0));
        level.entities.insert(
            2,
            Entity {
                parent: Some(9),
                content: Content::Instance(PrefabInstance {
                    prefab: "pair".into(),
                    overrides: BTreeMap::new(),
                }),
                ..plain(1.0, 0.0)
            },
        );
        level.entities.insert(
            3,
            Entity {
                always: true,
                ..plain(0.0, 0.0)
            },
        );
        let mut wall = plain(0.0, 0.0);
        if let Content::Own(components) = &mut wall.content {
            std::sync::Arc::make_mut(components).collider =
                Some(Collider::new(Shape::Box([300.0, 1.0, 1.0]), Body::Static));
        }
        level.entities.insert(4, wall);
        // Its child is far away, so the group is wide.
        level.entities.insert(5, plain(500.0, 500.0));
        level.entities.insert(
            6,
            Entity {
                parent: Some(5),
                ..plain(400.0, 0.0)
            },
        );
        level
    }

    #[test]
    fn groups_are_found_with_all_that_hangs_on_them() {
        let level = level();
        let all = level.resolve().unwrap();
        let map = Map::new(&level, &all, |_| 0.0);
        let child = prefab_child_id(2, 2);
        assert_eq!(map.members(&level, 9), [2, 9, child]);
        assert_eq!(
            [4, 5, 9, 77].map(|id| map.is_alone(id)),
            [true, false, false, false]
        );
        assert_eq!(map.root_of(&level, child), Some(9));
        assert_eq!(map.root_of(&level, 77), None);
        let home = |id| map.group(id).unwrap().home;
        assert_eq!(home(9), Home::Cell([2, -1]));
        assert_eq!(home(3), Home::Always);
        assert!(matches!(home(4), Home::Wide(_)));
        let Home::Wide(area) = home(5) else {
            panic!("{:?}", home(5));
        };
        assert_eq!((area.low, area.high), ([500.0, 500.0], [900.0, 500.0]));
        assert!(map.group(2).is_none(), "it hangs on another one");
        // Group by group it is the same as all at once.
        let mut parts: Vec<_> = (map.groups())
            .flat_map(|(root, _)| map.resolve(&level, root).unwrap())
            .collect();
        parts.sort_by_key(|entity| entity.id);
        assert_eq!(parts, all);
    }

    #[test]
    fn distances_and_squares_agree() {
        let area = Area::around(Vec3::new(10.0, 5.0, -20.0), 100.0);
        let cells: Vec<_> = area.cells(100.0).collect();
        assert_eq!(cells.len(), 9);
        for cell in cells {
            assert!(
                Area::of_cell(cell, 100.0).distance(Vec3::new(10.0, 0.0, -20.0)) <= 100.0 * 1.5
            );
        }
        let at = Vec3::new(-0.5, 0.0, 199.0);
        assert_eq!(cell_of(at, 100.0), [-1, 1]);
        assert_eq!(Area::of_cell([-1, 1], 100.0).distance(at), 0.0);
        let far = Area::of_cell([0, 0], 100.0).distance(Vec3::new(103.0, 9.0, 104.0));
        assert!((far - 5.0).abs() < 1e-4);
    }

    #[test]
    fn the_fullest_square_is_found_wherever_it_lies() {
        let cells: BTreeMap<Cell, usize> = [
            ([-3, 0], 5),
            ([-2, 1], 1),
            ([0, 0], 4),
            ([1, -1], 3),
            ([2, 5], 9),
        ]
        .into();
        for (width, most) in [(1, 9), (2, 9), (4, 10), (5, 13), (6, 19), (7, 22), (90, 22)] {
            assert_eq!(most_in_a_square(&cells, width), most, "{width}");
        }
        assert_eq!(most_in_a_square(&BTreeMap::new(), 3), 0);
    }
}
