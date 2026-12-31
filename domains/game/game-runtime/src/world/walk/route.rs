//! Long ways over large ground. Surfaces are only where physics has ground, so a walker there
//! cannot see past a lake or a wall that is longer than that. This plans the way on a rough map
//! of the whole ground: squares of it are surveyed when a search comes to them, by the rules of
//! the surfaces and from the same geometry, and the walker is told to which side of its square to
//! go. It plans again whenever it has come to another square, so nothing of a route is kept in a
//! save, and a walker that something has moved is none the worse.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::{Arc, Mutex, PoisonError};

use foundation::vec::Vec3;
use game_script::EntityId;
use live_link::land::Land;
use navigation::{Filter, Link, Survey, Surveyor, Way};

use super::super::crew::{Crew, Task};
use super::super::plants::{self, Grove};
use super::ground;
use super::wide::Raster;

/// The longest side of a square, in metres. Tiles of large ground that are longer are several.
const SQUARE_MOST: f32 = 128.0;
/// Squares that one search may look at. It goes to the best place that it found then, searches
/// on from there, and gives up where that leads no further.
const MOST_SQUARES: usize = 1024;
/// Walkers whose ways are looked for in one go, so that the first of many do not wait for the
/// last.
const AT_ONCE: usize = 4;
/// Surveys that are kept, of all sizes together.
const MOST_KEPT: usize = 8192;
/// How much the distance that is left counts more than the way so far. A little more than one
/// looks at far fewer squares.
const GREED: f32 = 1.05;
/// A goal that moves within a square of this side is the same goal, in metres.
const GOAL_GRID: f32 = 8.0;

/// Column and row of a square.
pub type Square = [i32; 2];

/// Where the squares are.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    /// The low edge of the ground, along x and z.
    low: f32,
    side: f32,
    count: i32,
}

impl Layout {
    fn square_at(self, at: Vec3) -> Square {
        let along = |v: f32| (((v - self.low) / self.side).floor() as i32).clamp(0, self.count - 1);
        [along(at.x), along(at.z)]
    }

    fn corner(self, square: Square) -> [f32; 2] {
        square.map(|n| self.low + n as f32 * self.side)
    }

    fn middle(self, square: Square, height: f32) -> Vec3 {
        let [x, z] = self.corner(square).map(|v| v + self.side * 0.5);
        Vec3::new(x, height, z)
    }

    /// The square beyond a side of this one, if there is ground there.
    fn beside(self, [x, z]: Square, side: u8) -> Option<Square> {
        let next = match side {
            0 => [x - 1, z],
            1 => [x, z + 1],
            2 => [x + 1, z],
            _ => [x, z - 1],
        };
        let on = |v: i32| (0..self.count).contains(&v);
        (on(next[0]) && on(next[1])).then_some(next)
    }
}

/// What the ground of a square is made of.
#[derive(Clone)]
struct Soil {
    land: Land,
    raster: Raster,
    grove: Option<Grove>,
    layout: Layout,
}

impl Soil {
    fn survey(&self, surveyor: &Surveyor, square: Square, cell: f32) -> Result<Survey, String> {
        let [x, z] = self.layout.corner(square);
        let margin = surveyor.margin(cell);
        let low = [x - margin, z - margin];
        let high = [x, z].map(|v| v + self.layout.side + margin);
        let mut ground = Vec::new();
        for piece in self.raster.pieces_over(low, high) {
            let tile = self.land.tile(self.raster.tile_of(piece))?;
            ground.push(self.raster.cut(&tile, piece));
        }
        if let Some(grove) = &self.grove {
            let area = plants::Area {
                x: [low[0], high[0]].map(f64::from),
                z: [low[1], high[1]].map(f64::from),
            };
            let posts = grove.posts(&area)?;
            if !posts.is_empty() {
                ground.push(ground::posts(&posts));
            }
        }
        surveyor.survey([x, z], self.layout.side, cell, &ground)
    }
}

/// The surveys that have been made.
#[derive(Default)]
struct Kept {
    /// Rises when something is forgotten, so that no survey of what was before comes back.
    generation: u64,
    surveys: BTreeMap<(usize, Square), Arc<Survey>>,
}

fn lock(kept: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place on a route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub at: Vec3,
    /// The square that the way to it from the point before leads through.
    pub square: Square,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub points: Vec<Point>,
    /// The last point is the goal. Otherwise it is the closest place to it that was found.
    pub complete: bool,
    /// A nav link leads to where the map has no ground, so there may be a way all the same.
    pub unsure: bool,
    /// The nav links that it leads over.
    pub links: Vec<u64>,
}

/// A nav link in one direction.
#[derive(Clone, Copy, Debug)]
struct Crossing {
    id: u64,
    from: Vec3,
    to: Vec3,
    /// How far from its ends the ground may be.
    reach: f32,
    cost: f32,
}

#[derive(Clone, Copy, Debug)]
struct Open {
    estimate: f32,
    cost: f32,
    node: Node,
}

impl PartialEq for Open {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Open {}

impl PartialOrd for Open {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Open {
    /// The smallest estimate is the greatest, to come out of the heap first.
    fn cmp(&self, other: &Self) -> Ordering {
        let by_estimate = other.estimate.total_cmp(&self.estimate);
        by_estimate.then_with(|| other.node.cmp(&self.node))
    }
}

/// A way of a square, by the square and its number there; or the far end of a crossing, by its
/// square and [`CROSSED`] and more.
type Node = (Square, u32);

/// What a search knows of the nodes: the cost of the way there, the node before, and the square
/// that the step from it leads through.
type Known = BTreeMap<Node, (f32, Option<Node>, Square)>;

/// The number of the first crossing among the nodes. No square has as many ways.
const CROSSED: u32 = 1 << 31;

/// The node that stands for the goal.
const GOAL: Node = ([-1, -1], 0);

fn flat_distance(a: Vec3, b: Vec3) -> f32 {
    (a.x - b.x).hypot(a.z - b.z)
}

/// Looks for a way over the squares that `survey` shows, and over `crossings`. `None` if the
/// walker stands where the map has nothing.
fn search(
    layout: Layout,
    mut survey: impl FnMut(Square) -> Result<Arc<Survey>, String>,
    from: Vec3,
    to: Vec3,
    climb: f32,
    crossings: &[Crossing],
) -> Result<Option<Found>, String> {
    let (first, last) = (layout.square_at(from), layout.square_at(to));
    let mut seen: BTreeMap<Square, Arc<Survey>> = BTreeMap::new();
    let mut look =
        |square: Square, seen: &mut BTreeMap<Square, Arc<Survey>>| match seen.get(&square) {
            Some(found) => Ok::<_, String>(found.clone()),
            None => {
                let found = survey(square)?;
                seen.insert(square, found.clone());
                Ok(found)
            }
        };
    let start = look(first, &mut seen)?;
    let Some(start_part) = start
        .part_at(from, 2.0)
        .or_else(|| start.part_at(from, 8.0))
    else {
        return Ok(None);
    };
    // A goal where nobody can stand is reached from any part of its square.
    let goal_part = look(last, &mut seen)?.part_at(to, 2.0);
    if first == last && goal_part.is_none_or(|part| part == start_part) {
        let points = vec![Point {
            at: to,
            square: last,
        }];
        return Ok(Some(Found {
            points,
            complete: true,
            ..Found::default()
        }));
    }
    let mut from_square: BTreeMap<Square, Vec<u32>> = BTreeMap::new();
    for (index, crossing) in crossings.iter().enumerate() {
        let square = layout.square_at(crossing.from);
        from_square.entry(square).or_default().push(index as u32);
    }
    let mut unsure = false;

    let mut known = Known::new();
    let mut open = BinaryHeap::new();
    let mut best: Option<(f32, Node)> = None;
    let reach = |known: &mut Known,
                 open: &mut BinaryHeap<Open>,
                 node: Node,
                 at: Vec3,
                 cost: f32,
                 before: Option<Node>,
                 through: Square| {
        if known.get(&node).is_none_or(|&(old, ..)| cost < old) {
            known.insert(node, (cost, before, through));
            let left = if node == GOAL {
                0.0
            } else {
                flat_distance(at, to)
            };
            open.push(Open {
                estimate: cost + left * GREED,
                cost,
                node,
            });
        }
    };
    // From where the walker is, and then from the way or the crossing that is closest to be done.
    let mut now = Some((None, first, start_part, from, 0.0));
    let mut found_goal = false;
    loop {
        // Through this square to its other sides, and over the links that begin in it.
        if let Some((node, square, part, at, cost)) = now.take() {
            let here = look(square, &mut seen)?;
            for (other, next) in here.ways.iter().enumerate() {
                let to_node = (square, other as u32);
                if next.part == part && node != Some(to_node) {
                    let cost = cost + flat_distance(at, next.at);
                    reach(&mut known, &mut open, to_node, next.at, cost, node, square);
                }
            }
            for &index in from_square.get(&square).into_iter().flatten() {
                let crossing = &crossings[index as usize];
                if here.part_at(crossing.from, crossing.reach) == Some(part) {
                    let cost = cost + flat_distance(at, crossing.from) + crossing.cost;
                    let to_node = (layout.square_at(crossing.to), CROSSED + index);
                    reach(
                        &mut known,
                        &mut open,
                        to_node,
                        crossing.to,
                        cost,
                        node,
                        square,
                    );
                }
            }
        }
        let Some(Open { cost, node, .. }) = open.pop() else {
            break;
        };
        if node == GOAL {
            found_goal = true;
            break;
        }
        if known.get(&node).is_some_and(|&(old, ..)| cost > old) {
            continue;
        }
        let (square, index) = node;
        let crossing = index.checked_sub(CROSSED);
        let crossing = crossing.map(|index| &crossings[index as usize]);
        if crossing.is_some() && seen.len() >= MOST_SQUARES && !seen.contains_key(&square) {
            continue;
        }
        let here = look(square, &mut seen)?;
        let (at, part, side) = match crossing {
            Some(crossing) => {
                let Some(part) = here.part_at(crossing.to, crossing.reach) else {
                    unsure = true;
                    continue;
                };
                (crossing.to, part, None)
            }
            None => {
                let way = here.ways[index as usize];
                (way.at, way.part, Some(way))
            }
        };
        let left = flat_distance(at, to);
        if best.is_none_or(|(least, _)| left < least) {
            best = Some((left, node));
        }
        if square == last && goal_part.is_none_or(|goal| goal == part) {
            let cost = cost + left;
            reach(&mut known, &mut open, GOAL, to, cost, Some(node), square);
        }
        now = Some((Some(node), square, part, at, cost));
        // Into the square beyond its side.
        let Some((way, beyond)) =
            side.and_then(|way| Some((way, layout.beside(square, way.side)?)))
        else {
            continue;
        };
        if seen.len() >= MOST_SQUARES && !seen.contains_key(&beyond) {
            continue;
        }
        let there = look(beyond, &mut seen)?;
        for (other, next) in there.ways.iter().enumerate() {
            if meets(&way, next, climb) {
                let to_node = (beyond, other as u32);
                reach(
                    &mut known,
                    &mut open,
                    to_node,
                    next.at,
                    cost,
                    Some(node),
                    square,
                );
            }
        }
    }

    let end = if found_goal {
        Some(GOAL)
    } else {
        best.map(|(_, node)| node)
    };
    let mut points = Vec::new();
    let mut links = Vec::new();
    let mut next = end;
    while let Some(node) = next {
        let Some(&(_, before, through)) = known.get(&node) else {
            break;
        };
        if let Some(index) = node.1.checked_sub(CROSSED) {
            // Its two ends. The far one is there to go to once its own square is.
            let crossing = &crossings[index as usize];
            links.push(crossing.id);
            points.push(Point {
                at: crossing.to,
                square: node.0,
            });
            points.push(Point {
                at: crossing.from,
                square: through,
            });
        } else {
            let at = if node == GOAL {
                to
            } else {
                look(node.0, &mut seen)?.ways[node.1 as usize].at
            };
            points.push(Point {
                at,
                square: through,
            });
        }
        next = before;
    }
    points.reverse();
    // The two sides of a crossing are one place.
    points.dedup_by(|second, first| flat_distance(second.at, first.at) < 0.01 && second.at != to);
    Ok(Some(Found {
        points,
        complete: found_goal,
        unsure,
        links,
    }))
}

/// Whether one can go from a way of a square into one of the square beside it.
fn meets(way: &Way, next: &Way, climb: f32) -> bool {
    next.side == (way.side + 2) % 4
        && way.from.max(next.from) < way.to.min(next.to) - 0.01
        && (way.at.y - next.at.y).abs() <= climb + 1.0
}

/// What a walker that has a long way to go is told.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Aim {
    /// Nothing: it looks for itself.
    Own,
    /// Go there. It is the goal unless `partial`.
    Way { spot: Vec3, partial: bool },
    /// There is no way there.
    None,
}

/// Which way a walker asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Key {
    size: usize,
    from: Square,
    goal: [i32; 2],
}

struct State {
    key: Key,
    found: Option<(Key, Found)>,
    asked: bool,
}

#[derive(Clone, Copy)]
struct Request {
    walker: EntityId,
    key: Key,
    from: Vec3,
    to: Vec3,
}

type Answer = (EntityId, Key, Result<Option<Found>, String>);

/// The long ways of the walkers of large ground.
pub struct Routes {
    soil: Soil,
    kept: Arc<Mutex<Kept>>,
    walkers: BTreeMap<EntityId, State>,
    requests: Vec<Request>,
    task: Option<Task<Vec<Answer>>>,
    /// Who waits for the task.
    waiting: Vec<EntityId>,
    /// The nav links that are there.
    links: BTreeMap<u64, Link>,
    /// Where each thing of the surfaces is, to forget the surveys of what has changed.
    things: BTreeMap<u64, [[f32; 2]; 2]>,
}

impl Routes {
    pub fn new(land: Land, size: f32, grove: Option<Grove>) -> Self {
        let raster = Raster::new(&land, size);
        let tile = size / land.tiles() as f32;
        let parts = (tile / SQUARE_MOST).ceil().max(1.0);
        let layout = Layout {
            low: -size * 0.5,
            side: tile / parts,
            count: land.tiles() as i32 * parts as i32,
        };
        Self {
            soil: Soil {
                land,
                raster,
                grove,
                layout,
            },
            kept: Arc::default(),
            walkers: BTreeMap::new(),
            requests: Vec::new(),
            task: None,
            waiting: Vec::new(),
            links: BTreeMap::new(),
            things: BTreeMap::new(),
        }
    }

    /// The surveys that are kept, and the bytes they take.
    pub fn kept(&self) -> (usize, usize) {
        let kept = lock(&self.kept);
        let bytes = kept.surveys.values().map(|survey| survey.bytes()).sum();
        (kept.surveys.len(), bytes)
    }

    /// A nav link is there now, or is gone. Who found no way may have one now, and who goes over
    /// it may have none.
    pub fn linked(&mut self, id: u64, link: Option<Link>) {
        let old = match link {
            Some(link) => self.links.insert(id, link),
            None => self.links.remove(&id),
        };
        if old == link {
            return;
        }
        for state in self.walkers.values_mut() {
            let found = state.found.as_ref().map(|(_, found)| found);
            if found.is_none_or(|found| !found.complete || found.links.contains(&id)) {
                // No walker asks for this size, so it is another way that it wants next.
                state.key.size = usize::MAX;
                state.found = None;
            }
        }
    }

    /// The nav links that walkers with `filter` can take, each way by itself.
    fn crossings(&self, filter: &Filter) -> Vec<Crossing> {
        let mut all = Vec::new();
        for (&id, link) in &self.links {
            if !filter.allows(link.area) {
                continue;
            }
            let length = link.start.distance(link.end);
            let there = Crossing {
                id,
                from: link.start,
                to: link.end,
                // The columns of the map are wide.
                reach: link.snap_radius + 1.0,
                cost: length * filter.cost(link.area) + link.extra_cost,
            };
            all.push(there);
            if link.bidirectional {
                all.push(Crossing {
                    from: link.end,
                    to: link.start,
                    ..there
                });
            }
        }
        all
    }

    pub fn forget_walker(&mut self, id: EntityId) {
        self.walkers.remove(&id);
    }

    /// Something of the surfaces is now between `low` and `high`, or nowhere.
    pub fn changed(&mut self, id: u64, bounds: Option<(Vec3, Vec3)>) {
        let new = bounds.map(|(low, high)| [[low.x, low.z], [high.x, high.z]]);
        let old = match new {
            Some(new) => self.things.insert(id, new),
            None => self.things.remove(&id),
        };
        for [low, high] in old.into_iter().chain(new) {
            self.forget(low, high);
        }
    }

    /// Forgets the surveys that look at something between `low` and `high`.
    pub fn forget(&mut self, low: [f32; 2], high: [f32; 2]) {
        // A survey looks a little around its square.
        let spare = 4.0;
        let layout = self.soil.layout;
        let square = |[x, z]: [f32; 2]| layout.square_at(Vec3::new(x, 0.0, z));
        let first = square(low.map(|v| v - spare));
        let last = square(high.map(|v| v + spare));
        let mut kept = lock(&self.kept);
        kept.generation += 1;
        kept.surveys.retain(|&(_, [x, z]), _| {
            !(first[0]..=last[0]).contains(&x) || !(first[1]..=last[1]).contains(&z)
        });
    }

    /// Where a walker at `feet` that wants to go to `to` should head. `stuck` is for one that
    /// found no way to it by itself. `loaded` tells where the surfaces have their ground.
    pub fn aim(
        &mut self,
        id: EntityId,
        size: usize,
        feet: Vec3,
        to: Vec3,
        stuck: bool,
        loaded: impl Fn(Vec3) -> bool,
    ) -> Aim {
        let layout = self.soil.layout;
        let (from, last) = (layout.square_at(feet), layout.square_at(to));
        let key = Key {
            size,
            from,
            goal: [to.x, to.z].map(|v| (v / GOAL_GRID).floor() as i32),
        };
        let state = match self.walkers.get_mut(&id) {
            Some(state) => state,
            // Within one square it finds its way by itself.
            None if from == last && !stuck => return Aim::Own,
            None => self.walkers.entry(id).or_insert(State {
                key: Key {
                    size: usize::MAX,
                    ..key
                },
                found: None,
                asked: false,
            }),
        };
        if state.key != key && !state.asked {
            state.key = key;
            state.asked = true;
            self.requests.push(Request {
                walker: id,
                key,
                from: feet,
                to,
            });
        }
        // The way found from another square will do until the new one is there.
        let asked = state.asked;
        let Some((found_for, found)) = &state.found else {
            return Aim::Own;
        };
        if found_for.goal != key.goal || found_for.size != size {
            return Aim::Own;
        }
        let there = |point: &Point| {
            let middle = layout.middle(point.square, point.at.y);
            // Just within the square that leads to it, for a place on the line between two.
            let inward = middle - point.at;
            let length = inward.x.hypot(inward.z).max(1.0);
            let within = point.at + Vec3::new(inward.x, 0.0, inward.z) * (1.0 / length);
            loaded(within) && loaded(middle)
        };
        // What lies before the square that the walker is in is behind it, and its ground may be
        // gone. A way found from a square further back begins there.
        let behind = found.points.iter().position(|point| point.square == from);
        let behind = behind.unwrap_or(0);
        let ahead = found.points[behind..].iter();
        let count = behind + ahead.take_while(|&point| there(point)).count();
        if found.complete && count == found.points.len() {
            return Aim::Way {
                spot: to,
                partial: false,
            };
        }
        let end = (count > behind).then(|| found.points[count - 1].at);
        // The way from this very square leads no closer than where the walker is.
        let nearer = end.is_some_and(|at| flat_distance(feet, at) >= 4.0);
        if *found_for == key
            && !found.complete
            && count == found.points.len()
            && !nearer
            && !found.unsure
            && !asked
        {
            return Aim::None;
        }
        let Some(at) = end else {
            return Aim::Own;
        };
        Aim::Way {
            spot: at,
            partial: true,
        }
    }

    /// Takes the ways that have been found, and looks for those that are asked for: beside the
    /// game with a crew, else at once. `surveyor` makes the one of a size of walker, with the
    /// width of the columns that its squares are looked at with.
    pub fn step(
        &mut self,
        crew: Option<&Crew>,
        surveyor: impl Fn(usize) -> Option<(Surveyor, f32, f32)>,
        filter: &Filter,
    ) -> Result<(), String> {
        let mut problem = Ok(());
        if let Some(task) = &self.task {
            let Some(answers) = task.poll() else {
                return Ok(());
            };
            self.task = None;
            match answers {
                Ok(answers) => problem = self.take(answers),
                Err(error) => {
                    for walker in &self.waiting {
                        if let Some(state) = self.walkers.get_mut(walker) {
                            state.asked = false;
                        }
                    }
                    problem = Err(error);
                }
            }
        }
        if self.requests.is_empty() {
            return problem;
        }
        // Those who have waited longest first. Where the game waits, all of them.
        let count = match crew {
            Some(_) => self.requests.len().min(AT_ONCE),
            None => self.requests.len(),
        };
        let requests: Vec<Request> = self.requests.drain(..count).collect();
        let mut surveyors = BTreeMap::new();
        for request in &requests {
            let size = request.key.size;
            if let std::collections::btree_map::Entry::Vacant(entry) = surveyors.entry(size)
                && let Some(made) = surveyor(size)
            {
                entry.insert(made);
            }
        }
        let (soil, kept) = (self.soil.clone(), self.kept.clone());
        let crossings = self.crossings(filter);
        let generation = lock(&kept).generation;
        self.waiting = requests.iter().map(|request| request.walker).collect();
        let work = move || -> Vec<Answer> {
            let mut answers = Vec::new();
            for Request {
                walker,
                key,
                from,
                to,
            } in requests
            {
                let Some((surveyor, cell, climb)) = surveyors.get(&key.size) else {
                    continue;
                };
                let survey = |square: Square| -> Result<Arc<Survey>, String> {
                    let name = (key.size, square);
                    if let Some(found) = lock(&kept).surveys.get(&name) {
                        return Ok(found.clone());
                    }
                    let made = Arc::new(soil.survey(surveyor, square, *cell)?);
                    let mut kept = lock(&kept);
                    if kept.generation == generation {
                        if kept.surveys.len() >= MOST_KEPT {
                            kept.surveys.clear();
                        }
                        kept.surveys.insert(name, made.clone());
                    }
                    Ok(made)
                };
                let found = search(soil.layout, survey, from, to, *climb, &crossings);
                answers.push((walker, key, found));
            }
            answers
        };
        match crew {
            Some(crew) => self.task = Some(crew.run(work)),
            None => problem = self.take(work()),
        }
        problem
    }

    /// Returns what went wrong with one of them, if any did.
    fn take(&mut self, answers: Vec<Answer>) -> Result<(), String> {
        let mut problem = Ok(());
        for (walker, key, found) in answers {
            let found = found.unwrap_or_else(|error| {
                problem = Err(error);
                None
            });
            if let Some(state) = self.walkers.get_mut(&walker) {
                state.asked = false;
                state.found = found.map(|found| (key, found));
            }
        }
        problem
    }
}
