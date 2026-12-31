//! Many agents: each follows a way over its surface and keeps out of the way of
//! the others. The crowd does not move anyone. It says how fast each agent
//! wants to go; the game moves the bodies and reports where they are.
//!
//! A step is made of passes in which every agent is worked out from what was
//! there before the pass, so the number of threads changes nothing.

use std::collections::{BTreeMap, HashMap};

use foundation::vec::{Vec2, Vec3};
use threads::Pool;

use crate::changes::News;
use crate::geom::{closest_on_segment, flat, flat_distance, side};
use crate::mesh::NavMesh;
use crate::orca::{Line, neighbor_line, past_wall, solve, wall_line};
use crate::path::{Hop, NavPoint, Path, PathPoint, Step};
use crate::query::Search;
use crate::types::{Error, Filter, usable_point};

/// Polygons ahead that steering looks at.
const LOOK_AHEAD: usize = 32;
/// So close to a corner of its way, in metres, a walker has reached it and goes for the next one.
const AT_CORNER: f32 = 0.01;
/// Others may push a walker this far over a wall, in metres, without the wall losing its hold.
const OUTSIDE: f32 = 0.05;
/// Seconds an agent takes over the last stretch to its goal, at least.
const ARRIVAL_TIME: f32 = 0.2;
/// Those that do not get on and have no more than this between them, in metres, are wedged in
/// together.
const WEDGED: f32 = 0.3;
/// The same for whoever walks back already. It turns round only once it has left more room than it
/// was in the way of, or it would go to and fro.
const CLEAR: f32 = 1.5;
/// Turning right by 20 degrees, to pass someone who comes the other way.
const ASIDE: (f32, f32) = (0.939_692_6, 0.342_020_14);

/// Searches that run beside each other. It does not depend on the threads, so
/// that the result does not either.
const SEARCHES_AT_ONCE: usize = 8;
/// A search whose goal has since moved further than this starts again.
const GOAL_DRIFT: f32 = 4.0;
/// A way that falls short of its goal must lead this much closer to it, in metres, than where the
/// walker is already headed. Without this, one that follows something it cannot reach walks to and
/// fro behind the wall between them.
const PARTIAL_GAIN: f32 = 0.5;
/// How far a goal that cannot be reached moves before the walker is said to plan again.
const WORTH_A_LOOK: f32 = 1.0;

/// So many seconds without getting on, and those who come the other way walk back.
const WALK_BACK: u8 = 2;
/// If even that does not let the first of them get on in so many seconds, the two sides change
/// places for as long, and so on. Two that are wedged into a doorway side by side may fit no
/// further in, but the way they came they always get out.
const CHANGE: u8 = 8;

/// So many seconds without getting on, and with it a new search for a way, and a walker is content
/// to stand beside those who wanted to go to the same place and are done.
const GIVES_UP: u8 = 4;
/// So many seconds nobody may have gone past it before that.
const QUIET: f32 = 2.0;

/// So many agents look for those next to them in one go of a thread.
const TOGETHER: usize = 64;

/// Polygons that an agent looks at to get around a broken part of its way at once.
const MEND: usize = 256;
/// A change must be able to shorten a way by this much, in metres, for a walker to look at it.
const WORTH_TURNING: f32 = 0.5;

/// A path search of an agent that did not end in the step it began in.
struct Begun {
    search: Search,
    surface: usize,
    revision: u64,
    filter: Filter,
    start: NavPoint,
    /// Where the agent wanted to go, and the point of the surface for it.
    wanted: Vec3,
    goal: NavPoint,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CrowdSettings {
    /// Neighbours each agent avoids, the closest first.
    pub max_neighbors: usize,
    /// Seconds ahead that collisions with others are avoided.
    pub time_horizon: f32,
    /// Seconds ahead that walls are.
    pub wall_horizon: f32,
    /// Most path searches begun or gone on with in one step; the others wait
    /// their turn.
    pub paths_per_step: usize,
    /// Most polygons the searches of one step look at, together. A search that
    /// needs more goes on in the next step, so no step waits for a long one.
    /// Counted rather than timed, so that the result does not depend on how
    /// fast the computer is.
    pub search_nodes_per_step: usize,
    /// The result does not depend on it.
    pub pool: Pool,
}

impl Default for CrowdSettings {
    fn default() -> Self {
        Self {
            max_neighbors: 10,
            time_horizon: 1.5,
            wall_horizon: 0.25,
            paths_per_step: 64,
            search_nodes_per_step: 2048,
            pool: Pool::one(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentParams {
    /// Which of the surfaces handed to [`Crowd::step`] it walks on.
    pub surface: usize,
    pub radius: f32,
    pub height: f32,
    pub max_speed: f32,
    pub max_acceleration: f32,
    /// This close to the goal it has arrived.
    pub arrive_distance: f32,
    /// Others give way to a higher number.
    pub priority: u8,
    pub filter: Filter,
}

impl Default for AgentParams {
    fn default() -> Self {
        Self {
            surface: 0,
            radius: 0.4,
            height: 1.8,
            max_speed: 3.5,
            max_acceleration: 12.0,
            arrive_distance: 0.15,
            priority: 0,
            filter: Filter::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No goal.
    Idle,
    /// Waits for its path search.
    Planning,
    Moving,
    /// At the goal, or as close to it as others standing there allow.
    Arrived,
    /// The goal cannot be walked to; the agent is as close as it can get.
    Unreachable,
    /// Crossing a link; see [`AgentState::link`].
    OnLink,
    /// No ground of its surface within reach.
    OffMesh,
}

/// What the crowd says about one agent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentState {
    pub position: Vec3,
    /// The velocity to give the body: along the ground, so its height part is
    /// 0, except that nothing is said about how to cross a link.
    pub wanted: Vec3,
    pub status: Status,
    /// The link to cross now. The game carries the agent from `from` to `to`
    /// by a jump, a climb or an opened door.
    pub link: Option<Hop>,
    /// True while the path ends short of the goal.
    pub partial: bool,
    /// Metres of path left.
    pub remaining: f32,
}

struct Agent {
    id: u64,
    params: AgentParams,
    position: Vec3,
    velocity: Vec2,
    goal: Option<Vec3>,
    follow: Option<(u64, f32)>,
    /// Centre and reach of the places of the group it was sent with.
    group: Option<(Vec2, f32)>,
    status: Status,
    /// Where it stood when it had arrived.
    rest: Option<Vec3>,
    ground: Option<NavPoint>,
    corridor: Vec<Step>,
    complete: bool,
    /// Where the corridor ends.
    end: Vec3,
    /// The step since which a search is wanted.
    wants_path: Option<u64>,
    /// The goal moved: see whether the corridor still leads there.
    goal_moved: bool,
    link: Option<Hop>,
    revision: u64,
    walls: Vec<(Vec2, Vec2)>,
    walls_at: Vec3,
    walls_stale: bool,
    remaining: f32,
    /// Where its way bends next, or ends.
    corner: Vec2,
    /// The same when progress was last looked at. Who goes first is seen by this one: beside a
    /// bend it is one and then another, and two would take turns at starting to go.
    aim: Vec2,
    /// Path left when progress was last looked at.
    mark: f32,
    mark_age: f32,
    stalls: u8,
    /// It walks back, to let those through who come the other way.
    back: bool,
    /// Seconds in which nobody has gone past, counted only by one that would give up.
    quiet: f32,
    preferred: Vec2,
    wanted: Vec2,
}

impl Agent {
    fn walking(&self) -> bool {
        matches!(self.status, Status::Moving | Status::OnLink)
    }

    /// How much others have to give way to it.
    fn weight(&self) -> f32 {
        let moving = if self.walking() { 4.0 } else { 1.0 };
        moving * (1.0 + f32::from(self.params.priority))
    }

    fn give_up_path(&mut self) {
        self.corridor.clear();
        self.link = None;
        self.complete = false;
        self.remaining = 0.0;
    }

    fn ask(&mut self, step: u64) {
        self.wants_path.get_or_insert(step);
    }
}

#[derive(Clone, Copy)]
struct Obstacle {
    position: Vec3,
    velocity: Vec3,
    radius: f32,
    height: f32,
}

/// A body as the others see it in this step.
#[derive(Clone, Copy)]
struct Body {
    id: u64,
    position: Vec3,
    velocity: Vec2,
    /// Where it would go if it were alone, or when it walks back.
    heading: Vec2,
    /// Seconds in which it did not get on.
    waits: u8,
    radius: f32,
    height: f32,
    /// Infinite for an obstacle, which gives way to nobody.
    weight: f32,
    walking: bool,
    /// Where it is going, or has arrived.
    spot: Option<Vec2>,
    /// Where its way bends next, or ends.
    corner: Vec2,
    /// Metres of path left.
    remaining: f32,
    /// Of all that are wedged in together, whether it wants to the same side as the first of them.
    along: bool,
    /// It walks back, to let the others through.
    back: bool,
    /// It did so in the last step.
    backed: bool,
}

impl Body {
    /// It does not get on.
    fn stuck(&self) -> bool {
        self.waits > 0
    }

    /// From where it is to where it wants to be in the end.
    fn journey(&self) -> Vec2 {
        self.spot
            .map_or(Vec2::ZERO, |spot| spot - flat(self.position))
    }
}

/// My part in getting out of the way of `other`; the two parts of a pair of
/// agents add up to 1.
fn share(me: &Body, other: &Body) -> f32 {
    if other.weight.is_infinite() {
        return 1.0;
    }
    // Whoever has arrived holds its place against others who want the same
    // one, so that they settle beside it instead of pushing it away.
    let same_spot = me
        .spot
        .zip(other.spot)
        .is_some_and(|(a, b)| a.distance(b) < me.radius + other.radius);
    match (same_spot, me.walking, other.walking) {
        (true, false, true) => 0.0,
        (true, true, false) => 1.0,
        // Neither gets on: side by side in front of a door, each would wait for the other to give
        // way for ever.
        _ if in_line(me, other) => {
            if goes_first(me, other) {
                0.0
            } else {
                1.0
            }
        }
        _ => other.weight / (me.weight + other.weight),
    }
}

/// Two bodies that could touch by the end of the step.
#[derive(Clone)]
struct Pair {
    i: usize,
    j: usize,
    /// How far apart they are, and which way the second is from the first.
    gap: f32,
    normal: Vec2,
    /// When they were last looked at and did not close in too fast.
    fine: u32,
}

impl Pair {
    fn new(bodies: &[Body], i: usize, j: usize) -> Self {
        let (me, other) = (&bodies[i], &bodies[j]);
        let offset = flat(other.position) - flat(me.position);
        let distance = offset.length();
        let normal = if distance > 1.0e-5 {
            offset * (1.0 / distance)
        } else if me.id <= other.id {
            Vec2::new(1.0, 0.0)
        } else {
            Vec2::new(-1.0, 0.0)
        };
        Self {
            i,
            j,
            gap: distance - (me.radius + other.radius),
            normal,
            fine: 0,
        }
    }

    /// How fast they close in.
    fn closing(&self, agents: &[Agent], bodies: &[Body]) -> f32 {
        let theirs = agents
            .get(self.j)
            .map_or(bodies[self.j].velocity, |agent| agent.wanted);
        (agents[self.i].wanted - theirs).dot(self.normal)
    }
}

/// When each agent's wish last became another one, counted in such changes.
struct Turns {
    now: u32,
    last: Vec<u32>,
}

impl Turns {
    fn new(agents: usize) -> Self {
        Self {
            now: 1,
            last: vec![1; agents],
        }
    }

    fn turned(&mut self, agent: usize) {
        self.now += 1;
        self.last[agent] = self.now;
    }

    /// Whether the two were fine and neither has turned since. Obstacles never turn.
    fn settled(&self, pair: &Pair) -> bool {
        let last = self.last.get(pair.j).map_or(0, |&last| last);
        self.last[pair.i].max(last) <= pair.fine
    }
}

/// Whether of the two one goes first and the other makes room.
fn in_line(me: &Body, other: &Body) -> bool {
    held_up(me, other) && wedged(me, other)
}

/// Whether one of two walkers does not get on.
fn held_up(me: &Body, other: &Body) -> bool {
    (me.stuck() || other.stuck()) && me.walking && other.walking
}

/// Whether two walkers are so close to each other that neither gets past.
fn wedged(me: &Body, other: &Body) -> bool {
    let room = if me.backed || other.backed {
        CLEAR
    } else {
        WEDGED
    };
    let most = me.radius + other.radius + room;
    let distance_sq = (flat(other.position) - flat(me.position)).length_sq();
    me.walking && other.walking && distance_sq <= most * most && level(me, other)
}

/// Which of the two that is. All around have to see it the same way, or each holds up the next:
/// how much of its way somebody has left says nothing about who is closer to the door.
fn goes_first(me: &Body, other: &Body) -> bool {
    let order = if against(me, other) {
        // One side goes through and the other steps back.
        other.along.cmp(&me.along)
    } else {
        // Whoever is closer to where both have to go next, and on the way back whoever is further.
        let left = |body: &Body| {
            let at = flat(body.position);
            at.distance(me.corner) + at.distance(other.corner)
        };
        let order = left(me).total_cmp(&left(other));
        if me.back && other.back {
            order.reverse()
        } else {
            order
        }
    };
    order.then(me.id.cmp(&other.id)).is_lt()
}

/// Whether two that are wedged in together want to different sides.
fn against(me: &Body, other: &Body) -> bool {
    me.along != other.along
}

/// Whether they are at the same height, so that they can touch.
fn level(me: &Body, other: &Body) -> bool {
    (other.position.y - me.position.y).abs() < 0.5 * (me.height + other.height)
}

struct Neighborhood {
    cell: f32,
    bodies: Vec<Body>,
    /// Looked up, never walked through.
    cells: HashMap<(i32, i32), Vec<u32>>,
}

impl Neighborhood {
    fn new(bodies: Vec<Body>, cell: f32) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        for (index, body) in bodies.iter().enumerate() {
            cells
                .entry(Self::key(body.position, cell))
                .or_default()
                .push(index as u32);
        }
        Self {
            cell,
            bodies,
            cells,
        }
    }

    fn key(at: Vec3, cell: f32) -> (i32, i32) {
        ((at.x / cell).floor() as i32, (at.z / cell).floor() as i32)
    }

    /// Has all of the first `agents` bodies that are wedged in with each other follow one of them:
    /// of those with the highest priority the one with the least of its way left, so whichever side
    /// gets on stays ahead. If it is held up all the same, the others walk back.
    fn agree(&mut self, agents: usize) {
        // Each leads to one that comes before it, up to the first.
        let mut before: Vec<usize> = (0..agents).collect();
        let first = |before: &[usize], mut at: usize| {
            while before[at] != at {
                at = before[at];
            }
            at
        };
        let bodies = &self.bodies[..agents];
        let widest = bodies.iter().map(|body| body.radius).fold(0.0, f32::max);
        let backed = bodies.iter().any(|body| body.backed);
        let room = if backed { CLEAR } else { WEDGED };
        let mut found = Vec::new();
        for (index, me) in bodies.iter().enumerate().filter(|(_, me)| me.stuck()) {
            self.near(me.position, me.radius + widest + room, &mut found);
            for &(_, other) in &found {
                let other = other as usize;
                if !bodies.get(other).is_some_and(|there| wedged(me, there)) {
                    continue;
                }
                let (a, b) = (first(&before, index), first(&before, other));
                let order = bodies[b].weight.total_cmp(&bodies[a].weight);
                let order = order.then(bodies[a].remaining.total_cmp(&bodies[b].remaining));
                let (ahead, behind) = if order.then(a.cmp(&b)).is_le() {
                    (a, b)
                } else {
                    (b, a)
                };
                before[behind] = ahead;
                before[index] = ahead;
                before[other] = ahead;
            }
        }
        let ahead: Vec<usize> = (0..agents).map(|index| first(&before, index)).collect();
        // Those who go first may be hemmed in by the others, who see no more than who is next to
        // them. After a while they all turn round.
        let mut held = vec![false; agents];
        let mut sides = Vec::with_capacity(agents);
        for (index, &ahead) in ahead.iter().enumerate() {
            let same = bodies[index].journey().dot(bodies[ahead].journey()) >= 0.0;
            let along = same == (bodies[ahead].waits / CHANGE).is_multiple_of(2);
            held[ahead] |= along && bodies[index].waits >= WALK_BACK;
            sides.push(along);
        }
        for ((body, ahead), along) in self.bodies.iter_mut().zip(ahead).zip(sides) {
            body.along = along;
            if !body.along && held[ahead] {
                body.back = true;
                body.heading = -body.heading;
            }
        }
    }

    /// Bodies whose centre is within `range`, in a fixed order.
    fn near(&self, at: Vec3, range: f32, found: &mut Vec<(f32, u32)>) {
        found.clear();
        let low = Self::key(at - Vec3::new(range, 0.0, range), self.cell);
        let high = Self::key(at + Vec3::new(range, 0.0, range), self.cell);
        let mut look = |index: u32| {
            let other = flat(self.bodies[index as usize].position);
            let distance = (other - flat(at)).length_sq();
            if distance <= range * range {
                found.push((distance, index));
            }
        };
        let across = |low: i32, high: i32| i64::from(high) - i64::from(low) + 1;
        let cells = across(low.0, high.0).saturating_mul(across(low.1, high.1));
        if cells > self.bodies.len() as i64 {
            // Who is fast looks far, and most of that is empty.
            (0..self.bodies.len() as u32).for_each(look);
        } else {
            for x in low.0..=high.0 {
                for z in low.1..=high.1 {
                    self.cells
                        .get(&(x, z))
                        .into_iter()
                        .flatten()
                        .for_each(|&index| look(index));
                }
            }
        }
        found.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    }
}

pub struct Crowd {
    settings: CrowdSettings,
    /// By ascending id.
    agents: Vec<Agent>,
    obstacles: BTreeMap<u64, Obstacle>,
    steps: u64,
    /// By agent id. Looked at only for agents that still wait.
    begun: BTreeMap<u64, Begun>,
    /// Memory of finished searches.
    spare: Vec<Search>,
}

impl Crowd {
    pub fn new(settings: CrowdSettings) -> Self {
        Self {
            settings,
            agents: Vec::new(),
            obstacles: BTreeMap::new(),
            steps: 0,
            begun: BTreeMap::new(),
            spare: Vec::new(),
        }
    }

    fn find(&self, id: u64) -> Option<usize> {
        self.agents.binary_search_by_key(&id, |a| a.id).ok()
    }

    /// Adds an agent, or gives the one of `id` new parameters and a new place.
    pub fn add(&mut self, id: u64, params: AgentParams, position: Vec3) -> Result<(), Error> {
        check_params(&params)?;
        if !usable_point(position) {
            return Err(Error::Invalid("agent"));
        }
        let agent = Agent {
            id,
            params,
            position,
            velocity: Vec2::ZERO,
            goal: None,
            follow: None,
            group: None,
            status: Status::Idle,
            rest: None,
            ground: None,
            corridor: Vec::new(),
            complete: false,
            end: position,
            wants_path: None,
            goal_moved: false,
            link: None,
            revision: 0,
            walls: Vec::new(),
            walls_at: position,
            walls_stale: true,
            remaining: 0.0,
            corner: flat(position),
            aim: flat(position),
            mark: 0.0,
            mark_age: 0.0,
            stalls: 0,
            back: false,
            quiet: 0.0,
            preferred: Vec2::ZERO,
            wanted: Vec2::ZERO,
        };
        match self.agents.binary_search_by_key(&id, |a| a.id) {
            Ok(index) => self.agents[index] = agent,
            Err(index) => self.agents.insert(index, agent),
        }
        Ok(())
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        self.agents.remove(index);
        true
    }

    pub fn len(&self) -> usize {
        self.agents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    /// Where the body really is and how it moves, before the next step. False
    /// for an unknown agent or numbers that are not usable.
    pub fn set_state(&mut self, id: u64, position: Vec3, velocity: Vec3) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        if !usable_point(position) || !usable_point(velocity) {
            return false;
        }
        self.agents[index].position = position;
        self.agents[index].velocity = flat(velocity);
        true
    }

    /// Changes how an agent goes, such as its speed, and keeps where it goes.
    pub fn set_params(&mut self, id: u64, params: AgentParams) -> Result<(), Error> {
        check_params(&params)?;
        let Some(index) = self.find(id) else {
            return Err(Error::Invalid("agent"));
        };
        let agent = &mut self.agents[index];
        if agent.params.surface != params.surface {
            agent.ground = None;
            agent.give_up_path();
            if agent.goal.is_some() {
                agent.ask(self.steps);
            }
        }
        agent.params = params;
        Ok(())
    }

    /// Sends the agent to `goal`. Calling it again with a goal that moved is
    /// cheap: the path is searched again only when its end no longer fits.
    pub fn move_to(&mut self, id: u64, goal: Vec3) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        if !usable_point(goal) {
            return false;
        }
        let agent = &mut self.agents[index];
        agent.follow = None;
        agent.group = None;
        set_goal(agent, goal, self.steps);
        true
    }

    /// Keeps the agent within `distance` metres of another one.
    pub fn follow(&mut self, id: u64, leader: u64, distance: f32) -> bool {
        let (Some(index), Some(_)) = (self.find(id), self.find(leader)) else {
            return false;
        };
        if id == leader || !(0.0..=1000.0).contains(&distance) {
            return false;
        }
        self.agents[index].follow = Some((leader, distance));
        self.agents[index].group = None;
        true
    }

    pub fn stop(&mut self, id: u64) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        let agent = &mut self.agents[index];
        agent.follow = None;
        agent.group = None;
        agent.goal = None;
        agent.wants_path = None;
        agent.status = Status::Idle;
        agent.give_up_path();
        true
    }

    /// Sends several agents to places around `goal`, so that they do not all
    /// press for the same spot. Those closest get the far side.
    pub fn move_group(&mut self, ids: &[u64], goal: Vec3, surfaces: &[NavMesh]) -> bool {
        let mut members: Vec<usize> = ids.iter().filter_map(|&id| self.find(id)).collect();
        members.sort_unstable();
        members.dedup();
        let Some(&first) = members.first() else {
            return false;
        };
        let params = &self.agents[first].params;
        let Some(mesh) = surfaces.get(params.surface) else {
            return false;
        };
        let Some(centre) = mesh.nearest(goal, mesh.default_extent(), &params.filter) else {
            return false;
        };
        let spacing = members
            .iter()
            .map(|&i| self.agents[i].params.radius)
            .fold(0.0, f32::max)
            * 2.5;

        // Places on a honeycomb around the goal that can be walked to from it
        // in a straight line.
        let mut places = vec![centre.position];
        let row = spacing * 0.866_025_4;
        let mut ring = 1i32;
        while places.len() < members.len() && ring <= 64 {
            let mut shell = Vec::new();
            for r in -ring..=ring {
                for q in -ring..=ring {
                    let s = -q - r;
                    if q.abs().max(r.abs()).max(s.abs()) != ring {
                        continue;
                    }
                    let offset =
                        Vec3::new(spacing * (q as f32 + 0.5 * r as f32), 0.0, row * r as f32);
                    let target = centre.position + offset;
                    let (wall, reached) = mesh.raycast(centre, target, &params.filter);
                    if wall.is_none() {
                        shell.push(reached.position);
                    }
                }
            }
            places.extend(shell);
            ring += 1;
        }

        let middle = members
            .iter()
            .fold(Vec3::ZERO, |sum, &i| sum + self.agents[i].position)
            * (1.0 / members.len() as f32);
        let ahead = flat(centre.position - middle).normalize();
        places.truncate(members.len());
        places.sort_by(|a, b| flat(*b).dot(ahead).total_cmp(&flat(*a).dot(ahead)));
        members.sort_by(|&a, &b| {
            let away = |i: usize| flat_distance(self.agents[i].position, centre.position);
            away(a).total_cmp(&away(b)).then(a.cmp(&b))
        });
        let reach = places
            .iter()
            .map(|&place| flat_distance(place, centre.position))
            .fold(0.0, f32::max);
        for (order, &index) in members.iter().enumerate() {
            let place = places.get(order).copied().unwrap_or(centre.position);
            let agent = &mut self.agents[index];
            agent.follow = None;
            agent.group = Some((flat(centre.position), reach));
            set_goal(agent, place, self.steps);
        }
        true
    }

    /// Something that moves by itself and that agents walk around.
    pub fn set_obstacle(
        &mut self,
        id: u64,
        position: Vec3,
        velocity: Vec3,
        radius: f32,
        height: f32,
    ) -> bool {
        let usable = usable_point(position)
            && usable_point(velocity)
            && (0.01..=1000.0).contains(&radius)
            && (0.01..=1000.0).contains(&height);
        if usable {
            self.obstacles.insert(
                id,
                Obstacle {
                    position,
                    velocity,
                    radius,
                    height,
                },
            );
        }
        usable
    }

    pub fn remove_obstacle(&mut self, id: u64) -> bool {
        self.obstacles.remove(&id).is_some()
    }

    pub fn state(&self, id: u64) -> Option<AgentState> {
        let agent = &self.agents[self.find(id)?];
        Some(AgentState {
            position: agent.position,
            wanted: Vec3::new(agent.wanted.x, 0.0, agent.wanted.y),
            status: agent.status,
            link: agent.link,
            partial: !agent.corridor.is_empty() && !agent.complete,
            remaining: agent.remaining,
        })
    }

    /// The way an agent is going: from the ground it stands on to where its path ends. `None`
    /// while it has no path.
    pub fn way(&self, id: u64, surfaces: &[NavMesh]) -> Option<Vec<PathPoint>> {
        let agent = &self.agents[self.find(id)?];
        let mesh = surfaces.get(agent.params.surface)?;
        let ground = agent.ground?;
        (!agent.corridor.is_empty())
            .then(|| mesh.straight(ground.position, agent.end, &agent.corridor, true))
    }

    /// Ids in ascending order.
    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.agents.iter().map(|agent| agent.id)
    }

    /// Works out the wanted velocity of every agent for the next `dt` seconds.
    pub fn step(&mut self, surfaces: &[NavMesh], dt: f32) {
        profiler::zone!("crowd");
        if !(dt > 0.0 && dt <= 1.0) {
            return;
        }
        self.steps += 1;
        let step = self.steps;
        self.follow_leaders();

        let settings = self.settings.clone();
        settings.pool.change(&mut self.agents, 32, |agent| {
            match surfaces.get(agent.params.surface) {
                Some(mesh) => locate(agent, mesh, step),
                None => {
                    agent.ground = None;
                    agent.status = Status::OffMesh;
                }
            }
        });

        self.plan(surfaces);

        settings.pool.change(&mut self.agents, 32, |agent| {
            if let Some(mesh) = surfaces.get(agent.params.surface) {
                steer(agent, mesh, &settings, dt, step);
            }
        });

        let neighborhood = self.neighborhood();
        for (agent, body) in self.agents.iter_mut().zip(&neighborhood.bodies) {
            agent.back = body.back;
        }
        let mut numbered: Vec<(usize, &mut Agent)> = self.agents.iter_mut().enumerate().collect();
        settings.pool.change(&mut numbered, 32, |(index, agent)| {
            avoid(*index, agent, &neighborhood, &settings, dt, step);
        });
        self.part(&neighborhood, dt);
        self.settle(&neighborhood, dt);
    }

    fn follow_leaders(&mut self) {
        let goals: Vec<(usize, Option<(Vec3, f32)>)> = self
            .agents
            .iter()
            .enumerate()
            .filter_map(|(index, agent)| {
                let (leader, distance) = agent.follow?;
                let target = self
                    .find(leader)
                    .map(|i| (self.agents[i].position, distance));
                Some((index, target))
            })
            .collect();
        for (index, target) in goals {
            let agent = &mut self.agents[index];
            match target {
                Some((target, distance)) => {
                    let gap = flat_distance(agent.position, target);
                    // Resting near the leader, it waits until the gap has grown.
                    let slack = if agent.goal.is_none() { 1.25 } else { 1.0 };
                    if gap <= distance * slack && (agent.position.y - target.y).abs() < 2.0 {
                        agent.goal = None;
                        agent.wants_path = None;
                        agent.give_up_path();
                        agent.end = agent.position;
                        agent.status = Status::Arrived;
                    } else {
                        set_goal(agent, target, self.steps);
                    }
                }
                None => {
                    agent.follow = None;
                    agent.goal = None;
                    agent.status = Status::Idle;
                    agent.give_up_path();
                }
            }
        }
    }

    /// Runs the path searches whose turn it is, longest waiting first, until
    /// they have looked at as much as one step allows.
    fn plan(&mut self, surfaces: &[NavMesh]) {
        profiler::zone!("ways");
        let agents = &self.agents;
        self.begun.retain(|id, _| {
            agents
                .binary_search_by_key(id, |agent| agent.id)
                .is_ok_and(|index| agents[index].wants_path.is_some())
        });
        let mut waiting: Vec<(u64, usize)> = self
            .agents
            .iter()
            .enumerate()
            .filter(|(_, agent)| agent.ground.is_some() && agent.goal.is_some())
            .filter_map(|(index, agent)| Some((agent.wants_path?, index)))
            .collect();
        waiting.sort_unstable();
        waiting.truncate(self.settings.paths_per_step.max(1));
        let mut left = self.settings.search_nodes_per_step.max(1);
        for group in waiting.chunks(SEARCHES_AT_ONCE) {
            if left == 0 {
                break;
            }
            let share = left.div_ceil(group.len());
            let jobs: Vec<(usize, Option<Begun>)> = group
                .iter()
                .map(|&(_, index)| (index, self.take_search(index, surfaces)))
                .collect();
            let done = self.settings.pool.map(jobs, |(index, begun)| {
                let Some(mut begun) = begun else {
                    return (index, None, 0, None);
                };
                // Its surface was there when it was taken.
                let Some(mesh) = surfaces.get(begun.surface) else {
                    return (index, None, 0, None);
                };
                let (used, found) = mesh.advance_search(&mut begun.search, &begun.filter, share);
                let path = found.map(|(corridor, complete)| {
                    mesh.path_along(begun.start, begun.goal, corridor, complete)
                });
                // Finding the goal and drawing the line cost something too.
                let used = used + 8 + path.as_ref().map_or(0, |path| path.corridor.len());
                (index, Some(begun), used, path)
            });
            for (index, begun, used, path) in done {
                left = left.saturating_sub(used);
                match (begun, path) {
                    (None, _) => self.unreachable(index),
                    (Some(begun), None) => {
                        self.begun.insert(self.agents[index].id, begun);
                    }
                    (Some(begun), Some(path)) => {
                        self.take_path(index, &begun, path, surfaces);
                        self.spare.push(begun.search);
                    }
                }
            }
        }
    }

    /// The search of a waiting agent: the one it began earlier, or a new one.
    /// `None` if there is nothing to search for.
    fn take_search(&mut self, index: usize, surfaces: &[NavMesh]) -> Option<Begun> {
        let agent = &self.agents[index];
        let (start, wanted) = (agent.ground?, agent.goal?);
        let params = &agent.params;
        let begun = self.begun.remove(&agent.id);
        let spare = match begun {
            Some(begun)
                if begun.surface == params.surface
                    && begun.filter == params.filter
                    && begun.wanted.distance(wanted) <= GOAL_DRIFT =>
            {
                return Some(begun);
            }
            begun => begun.map(|begun| begun.search),
        };
        let mesh = surfaces.get(params.surface)?;
        let goal = mesh.nearest(wanted, mesh.default_extent(), &params.filter)?;
        let mut search = spare.or_else(|| self.spare.pop()).unwrap_or_default();
        mesh.begin_search(&mut search, start, goal, &params.filter);
        Some(Begun {
            search,
            surface: params.surface,
            revision: mesh.revision(),
            filter: params.filter.clone(),
            start,
            wanted,
            goal,
        })
    }

    fn unreachable(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        agent.wants_path = None;
        agent.goal_moved = false;
        agent.give_up_path();
        agent.status = Status::Unreachable;
    }

    /// Sends the agent along the path its search ended with.
    fn take_path(&mut self, index: usize, begun: &Begun, mut path: Path, surfaces: &[NavMesh]) {
        let step = self.steps;
        let agent = &mut self.agents[index];
        agent.wants_path = None;
        agent.goal_moved = false;
        let Some(mesh) = surfaces.get(begun.surface) else {
            return;
        };
        if begun.revision != mesh.revision() {
            mesh.rename(&mut path.corridor, begun.revision);
            // Parts of the way may be gone, and a way that fell short may no
            // longer do so.
            if !mesh.still_there(&path.corridor) {
                agent.ask(step);
                return;
            }
            if !path.complete {
                agent.ask(step);
            }
        }
        if !path.complete && agent.link.is_none() {
            let goal = begun.goal.position;
            let holds = !agent.corridor.is_empty() && !agent.complete;
            let headed = if holds { agent.end } else { agent.position };
            if headed.distance(goal) - path.end().distance(goal) < PARTIAL_GAIN {
                if holds {
                    agent.status = Status::Moving;
                } else {
                    agent.give_up_path();
                    agent.status = Status::Unreachable;
                }
                return;
            }
        }
        // The goal moved while the search ran.
        agent.goal_moved = agent
            .goal
            .is_some_and(|goal| goal.distance(begun.wanted) >= 0.01);
        agent.end = path.end();
        agent.complete = path.complete;
        agent.remaining = path.length();
        agent.mark = agent.remaining;
        agent.mark_age = 0.0;
        agent.corridor = path.corridor;
        if agent.link.is_none() {
            agent.status = Status::Moving;
        }
    }

    fn neighborhood(&self) -> Neighborhood {
        let mut bodies: Vec<Body> = self
            .agents
            .iter()
            .map(|agent| Body {
                id: agent.id,
                position: agent.position,
                velocity: agent.velocity,
                heading: agent.preferred,
                waits: if agent.status == Status::Moving {
                    agent.stalls
                } else {
                    0
                },
                radius: agent.params.radius,
                height: agent.params.height,
                weight: agent.weight(),
                walking: agent.walking(),
                spot: (agent.status == Status::Arrived || agent.walking()).then(|| flat(agent.end)),
                corner: agent.aim,
                remaining: agent.remaining,
                along: true,
                back: false,
                backed: agent.back,
            })
            .collect();
        bodies.extend(self.obstacles.iter().map(|(&id, obstacle)| Body {
            id,
            position: obstacle.position,
            velocity: flat(obstacle.velocity),
            heading: Vec2::ZERO,
            waits: 0,
            radius: obstacle.radius,
            height: obstacle.height,
            weight: f32::INFINITY,
            walking: false,
            spot: None,
            corner: flat(obstacle.position),
            remaining: 0.0,
            along: true,
            back: false,
            backed: false,
        }));
        let cell = bodies
            .iter()
            .map(|body| body.radius * 4.0)
            .fold(3.0, f32::max);
        let mut all = Neighborhood::new(bodies, cell);
        if all.bodies.iter().any(Body::stuck) {
            all.agree(self.agents.len());
        }
        all
    }

    /// Takes out of the wanted velocities whatever would still make two bodies
    /// overlap by the end of the step.
    fn part(&mut self, neighborhood: &Neighborhood, dt: f32) {
        let count = self.agents.len();
        let bodies = &neighborhood.bodies;
        let fastest = self
            .agents
            .iter()
            .map(|agent| agent.params.max_speed)
            .fold(0.0, f32::max);
        let widest = bodies.iter().map(|body| body.radius).fold(0.0, f32::max);
        let near = |from: usize| {
            let mut pairs = Vec::new();
            let mut found = Vec::new();
            for i in from..count.min(from + TOGETHER) {
                let me = &bodies[i];
                let range = me.radius + widest + 2.0 * fastest * dt + 0.05;
                neighborhood.near(me.position, range, &mut found);
                for &(_, j) in &found {
                    let j = j as usize;
                    // Each pair once; obstacles come after all agents.
                    if j > i && level(me, &bodies[j]) {
                        pairs.push(Pair::new(bodies, i, j));
                    }
                }
            }
            pairs
        };
        let starts = (0..count).step_by(TOGETHER).collect();
        let mut pairs: Vec<Pair> = self.settings.pool.map(starts, near).concat();
        // Most pairs are fine from the first look on, so each is looked at again only once the wish
        // of one of the two is another.
        let mut turns = Turns::new(count);
        // First share the correction between the two, so that both go on.
        let mut clear = vec![0; count];
        for round in 0..24 {
            let mut changed = false;
            for pair in &mut pairs {
                if turns.settled(pair) {
                    continue;
                }
                let &mut Pair {
                    i, j, gap, normal, ..
                } = pair;
                let closing = pair.closing(&self.agents, bodies);
                // Overlapping bodies part over a few steps.
                let allowed = if gap >= 0.0 {
                    gap / dt
                } else {
                    0.25 * gap / dt
                };
                let excess = closing - allowed;
                if excess <= 1.0e-4 {
                    pair.fine = turns.now;
                    continue;
                }
                changed = true;
                let mut mine = share(&bodies[i], &bodies[j]);
                // Who had to make room for the first in line may be wedged in. That one then goes
                // around it, and if that is no better either, both do what they can.
                if in_line(&bodies[i], &bodies[j]) {
                    mine = match round {
                        0..4 => mine,
                        4..8 => 1.0 - mine,
                        _ => 0.5,
                    };
                }
                self.agents[i].wanted -= normal * (excess * mine);
                turns.turned(i);
                if j < count {
                    self.agents[j].wanted += normal * (excess * (1.0 - mine));
                    turns.turned(j);
                }
            }
            for (index, agent) in self.agents.iter_mut().enumerate() {
                if turns.last[index] <= clear[index] {
                    continue;
                }
                let before = agent.wanted;
                keep_off_walls(agent, dt);
                if agent.wanted == before {
                    clear[index] = turns.now;
                } else {
                    // Along the wall it may close in on somebody else.
                    turns.turned(index);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // Where walls or a third body still leave two closing in too fast, each gives up what it
        // does of that and slides on, and where a wall is in the way of that too they go more
        // slowly, by just enough. Who only stopped would hold up everybody behind, and so for ever
        // where they stand packed. A part of a step that no wall stops is not stopped by one either.
        for round in 0..24 {
            let mut changed = false;
            for pair in &mut pairs {
                if turns.settled(pair) {
                    continue;
                }
                let &mut Pair {
                    i, j, gap, normal, ..
                } = pair;
                let closing = pair.closing(&self.agents, bodies);
                let allowed = gap.max(0.0) / dt;
                if closing <= allowed + 1.0e-3 {
                    pair.fine = turns.now;
                    continue;
                }
                // Each one's part in it. Whoever goes away from the other goes on.
                let mine = self.agents[i].wanted.dot(normal);
                let parts = [(i, mine), (j, closing - mine)];
                let parts =
                    parts.map(|(at, part)| (at, if at < count { part.max(0.0) } else { 0.0 }));
                let both = parts[0].1 + parts[1].1;
                if both <= 0.0 {
                    continue;
                }
                let left = ((allowed - (closing - both)) / both).clamp(0.0, 1.0);
                for (at, part) in parts.into_iter().filter(|part| part.1 > 0.0) {
                    let agent = &mut self.agents[at];
                    let slower = agent.wanted * left;
                    let towards = if at == i { normal } else { -normal };
                    agent.wanted -= towards * (part * (1.0 - left));
                    let slides = agent.wanted;
                    if round < 16 {
                        keep_off_walls(agent, dt);
                    }
                    if round >= 16 || agent.wanted != slides {
                        agent.wanted = slower;
                    }
                    turns.turned(at);
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
        // Whoever is still too fast stands still for this step. Each round only stops agents, so
        // it ends, and then no two bodies of agents overlap more than they already did.
        loop {
            let mut changed = false;
            for pair in &mut pairs {
                if turns.settled(pair) {
                    continue;
                }
                let &mut Pair { i, j, gap, .. } = pair;
                let closing = pair.closing(&self.agents, bodies);
                if closing <= gap.max(0.0) / dt + 1.0e-3 {
                    pair.fine = turns.now;
                    continue;
                }
                for index in [i, j] {
                    if index < count && self.agents[index].wanted != Vec2::ZERO {
                        self.agents[index].wanted = Vec2::ZERO;
                        turns.turned(index);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Who has arrived because others stand where it wanted to, and who makes
    /// no progress and should search again.
    fn settle(&mut self, neighborhood: &Neighborhood, dt: f32) {
        let step = self.steps;
        let mut found = Vec::new();
        let mut arrived = Vec::new();
        let mut passed = Vec::new();
        for (index, agent) in self.agents.iter().enumerate() {
            if agent.status != Status::Moving || !agent.complete {
                continue;
            }
            // Members of a group also count as near anywhere among its places:
            // those that stand there may leave no way through to one of them.
            let among_group = agent.group.is_some_and(|(centre, reach)| {
                flat(agent.position).distance(centre) < reach + agent.params.radius * 2.0
            });
            let near_end =
                among_group || flat_distance(agent.position, agent.end) < agent.params.radius * 8.0;
            // They may stand further around the places than anybody thought, too.
            let gives_up = agent.stalls >= GIVES_UP;
            if !near_end && !gives_up {
                continue;
            }
            neighborhood.near(agent.position, agent.params.radius * 4.0, &mut found);
            let mut crowded = false;
            for &(distance, other) in &found {
                let other = other as usize;
                let Some(there) = self.agents.get(other).filter(|_| other != index) else {
                    continue;
                };
                let both = agent.params.radius + there.params.radius;
                if distance.sqrt() >= both + 0.15 {
                    continue;
                }
                let same_spot = flat_distance(there.end, agent.end) < both;
                let same_group = agent.group.is_some() && agent.group == there.group;
                let done = there.status == Status::Arrived;
                crowded |= if near_end {
                    // Someone who is done stands in the way: at once if it wanted
                    // the same spot, and otherwise once no progress is being made.
                    // Walkers that all want one spot can also block each other with
                    // none of them there; no progress ends that too.
                    (done && same_spot) || (agent.stalls > 0 && (done || same_spot))
                } else {
                    // Others may have pushed it far away since, further than those at rest shift
                    // to make room.
                    let stayed =
                        |at: Vec3| flat_distance(at, there.position) < 12.0 * there.params.radius;
                    done && (same_spot || same_group) && there.rest.is_some_and(stayed)
                };
                // Where others still go past, as in a doorway, it is in their way.
                if !near_end && there.walking() && there.stalls == 0 {
                    passed.push(index);
                    crowded = false;
                    break;
                }
            }
            if crowded && (near_end || agent.quiet >= QUIET) {
                arrived.push(index);
            }
        }
        for index in passed {
            self.agents[index].quiet = 0.0;
        }
        for index in arrived {
            let agent = &mut self.agents[index];
            // It stops from the next step on. In this one those behind it count on it to go on.
            agent.status = Status::Arrived;
        }
        for agent in &mut self.agents {
            if agent.status == Status::Arrived {
                agent.rest.get_or_insert(agent.position);
            } else {
                agent.rest = None;
            }
            if agent.status != Status::Moving {
                agent.mark_age = 0.0;
                agent.stalls = 0;
                continue;
            }
            agent.quiet = if agent.stalls < GIVES_UP {
                0.0
            } else {
                agent.quiet + dt
            };
            agent.mark_age += dt;
            if agent.mark_age < 1.0 {
                continue;
            }
            agent.mark_age = 0.0;
            agent.aim = agent.corner;
            if agent.remaining > agent.mark - 0.2 * agent.params.max_speed.min(1.0) {
                // It goes on counting in rounds of twice CHANGE.
                agent.stalls = agent.stalls.checked_add(1).unwrap_or(u8::MAX - 15);
                if agent.stalls.is_multiple_of(3) {
                    agent.ask(step);
                }
            } else {
                agent.stalls = 0;
                agent.mark = agent.remaining;
            }
        }
    }
}

fn check_params(params: &AgentParams) -> Result<(), Error> {
    let within = |value: f32, low: f32, high: f32| value >= low && value <= high;
    let usable = within(params.radius, 0.01, 100.0)
        && within(params.height, 0.01, 1000.0)
        && within(params.max_speed, 0.0, 1000.0)
        && within(params.max_acceleration, 0.0, 100_000.0)
        && within(params.arrive_distance, 0.001, 1000.0);
    if usable {
        Ok(())
    } else {
        Err(Error::Invalid("agent"))
    }
}

fn set_goal(agent: &mut Agent, goal: Vec3, step: u64) {
    if agent.goal.is_some_and(|old| old.distance(goal) < 0.01) {
        return;
    }
    let moved = agent.goal.map(|old| old.distance(goal));
    agent.goal = Some(goal);
    agent.stalls = 0;
    if agent.corridor.is_empty() || !agent.complete {
        agent.ask(step);
        // One that is under way goes on while it looks again, and one that found no way still has
        // none until the goal has moved by some distance.
        let under_way = agent.status == Status::Moving && !agent.corridor.is_empty();
        let no_way =
            agent.status == Status::Unreachable && moved.is_some_and(|moved| moved < WORTH_A_LOOK);
        if agent.link.is_none() && !under_way && !no_way {
            agent.status = Status::Planning;
        }
    } else {
        agent.goal_moved = true;
        if agent.link.is_none() {
            agent.status = Status::Moving;
        }
    }
}

/// Sees what a change of the surface means for the way of an agent. What is still there of it is
/// kept. Where it is broken it is led around that, if there is a way close by, and otherwise it
/// goes on as far as it can while the agent looks for another one: nobody stands still because
/// something happened far ahead.
fn notice(agent: &mut Agent, mesh: &NavMesh, step: u64) {
    agent.walls_stale = true;
    let news = mesh.news(agent.revision);
    if let Some(news) = &news {
        if let Some(ground) = &mut agent.ground {
            ground.poly = news.name(ground.poly).unwrap_or(ground.poly);
        }
        for s in &mut agent.corridor {
            s.poly = news.name(s.poly).unwrap_or(s.poly);
        }
    }
    let broken = !mesh.still_there(&agent.corridor);
    if broken && !(agent.link.is_none() && agent.goal.is_some() && mend(agent, mesh)) {
        // A link already being crossed is finished.
        agent.corridor.clear();
        agent.complete = false;
    }
    let Some(goal) = agent.goal else {
        return;
    };
    let is_other = news.as_ref().is_none_or(News::is_any);
    let worth_it = if broken {
        true
    } else if agent.complete {
        // Only if it can be shorter than the way that it has. Some ground is cheaper than
        // its length: then nobody knows.
        let length = agent.remaining - WORTH_TURNING;
        let is_even = agent.params.filter.cheapest() >= 1.0;
        news.is_none_or(|news| {
            is_other && (!is_even || news.may_shorten(agent.position, goal, length))
        })
    } else {
        is_other
    };
    if worth_it {
        agent.ask(step);
        if agent.status == Status::Unreachable {
            agent.status = Status::Planning;
        }
    }
}

/// Leads the way of an agent around the parts of it that are gone. False if nothing is left of
/// it to go on with.
fn mend(agent: &mut Agent, mesh: &NavMesh) -> bool {
    let is_whole = |s: &Step| {
        let links = &mesh.links;
        let is_open = |hop: Hop| links.get(&hop.link).is_some_and(|state| state.enabled);
        mesh.is_valid(s.poly) && s.hop.is_none_or(is_open)
    };
    let filter = &agent.params.filter;
    let find = |at: Vec3| mesh.nearest(at, mesh.default_extent(), filter);
    let corridor = &agent.corridor;
    let (Some(first), Some(last)) = (
        corridor.iter().position(|s| !is_whole(s)),
        corridor.iter().rposition(|s| !is_whole(s)),
    ) else {
        return true;
    };
    // From the last polygon before it, or from where the agent is now.
    let start = match first.checked_sub(1).map(|before| corridor[before].poly) {
        Some(poly) => mesh.poly(poly).map(|(tile, index)| NavPoint {
            poly,
            position: tile.closest(index, agent.position).0,
        }),
        None => find(agent.position),
    };
    let Some(start) = start else {
        return false;
    };
    // To the first one after it, to the link that leads on from there, or to the end.
    let after = corridor.get(last + 1).copied();
    let target = match after {
        Some(Step { hop: Some(hop), .. }) => find(hop.from),
        Some(Step { poly, hop: None }) => mesh.poly(poly).map(|(tile, index)| NavPoint {
            poly,
            position: tile.closest(index, start.position).0,
        }),
        None => find(agent.end),
    };
    let mut search = Search::default();
    let around = target.and_then(|target| {
        mesh.begin_search(&mut search, start, target, filter);
        let (_, found) = mesh.advance_search(&mut search, filter, MEND);
        let (around, complete) = found?;
        complete.then_some((around, target))
    });
    if let Some((around, target)) = around {
        let mut whole = corridor[..first.saturating_sub(1)].to_vec();
        whole.extend(around);
        match after {
            // Already there: the way around ends with it.
            Some(Step { hop: None, .. }) => whole.extend_from_slice(&corridor[last + 2..]),
            Some(_) => whole.extend_from_slice(&corridor[last + 1..]),
            None => agent.end = target.position,
        }
        without_loops(&mut whole);
        agent.corridor = whole;
        return true;
    }
    if first == 0 {
        return false;
    }
    agent.corridor.truncate(first);
    agent.complete = false;
    if let Some((tile, index)) = mesh.poly(start.poly) {
        agent.end = tile.closest(index, agent.end).0;
    }
    true
}

/// Takes out what a way goes twice.
fn without_loops(way: &mut Vec<Step>) {
    let mut at = 0;
    while at < way.len() {
        // The last time that it comes through here on foot.
        let poly = way[at].poly;
        if let Some(again) = way.iter().rposition(|s| s.poly == poly)
            && again > at
        {
            way.drain(at + 1..=again);
        }
        at += 1;
    }
}

/// Finds the ground under the agent and drops the part of its corridor that is
/// behind it.
fn locate(agent: &mut Agent, mesh: &NavMesh, step: u64) {
    if agent.revision != mesh.revision() {
        notice(agent, mesh, step);
        agent.revision = mesh.revision();
    }
    if agent.link.is_some() {
        return;
    }
    let at = flat(agent.position);
    let level = agent.params.height * 0.5 + mesh.shape().max_climb;
    let walking = agent
        .corridor
        .iter()
        .enumerate()
        .take(8)
        .take_while(|(i, s)| *i == 0 || s.hop.is_none());
    let mut under = None;
    for (index, s) in walking {
        if let Some((tile, poly)) = mesh.poly(s.poly)
            && tile.covers(poly, at)
        {
            let height = tile.height(poly, at);
            if (height - agent.position.y).abs() <= level {
                under = Some((index, Vec3::new(at.x, height, at.y)));
            }
        }
    }
    if let Some((index, position)) = under {
        agent.corridor.drain(..index);
        agent.ground = Some(NavPoint {
            poly: agent.corridor[0].poly,
            position,
        });
        return;
    }

    // One without a way, as while it waits for its search, mostly stays where
    // it was: that is far cheaper to see than to look for the ground again.
    if agent.corridor.is_empty()
        && let Some(ground) = agent.ground
        && let Some((tile, poly)) = mesh.poly(ground.poly)
        && agent.params.filter.allows(tile.data.polys[poly].area)
        && tile.covers(poly, at)
    {
        let height = tile.height(poly, at);
        if (height - agent.position.y).abs() <= level {
            agent.ground = Some(NavPoint {
                poly: ground.poly,
                position: Vec3::new(at.x, height, at.y),
            });
            return;
        }
    }

    let found = mesh.nearest(agent.position, mesh.default_extent(), &agent.params.filter);
    agent.ground = found;
    let Some(found) = found else {
        agent.status = Status::OffMesh;
        agent.walls.clear();
        return;
    };
    if agent.status == Status::OffMesh {
        agent.status = if agent.goal.is_some() {
            Status::Planning
        } else {
            Status::Idle
        };
        if agent.goal.is_some() {
            agent.ask(step);
        }
    }
    if agent.corridor.is_empty() {
        return;
    }
    let along = agent
        .corridor
        .iter()
        .enumerate()
        .take(16)
        .take_while(|(i, s)| *i == 0 || s.hop.is_none())
        .find(|(_, s)| s.poly == found.poly)
        .map(|(index, _)| index);
    match along {
        Some(index) => {
            agent.corridor.drain(..index);
        }
        None if mesh
            .portal_between(found.poly, agent.corridor[0].poly)
            .is_some() =>
        {
            agent.corridor.insert(
                0,
                Step {
                    poly: found.poly,
                    hop: None,
                },
            );
        }
        None => {
            agent.corridor.clear();
            agent.complete = false;
            if agent.goal.is_some() {
                agent.ask(step);
            }
        }
    }
}

/// Sets the velocity the agent would have if it were alone.
fn steer(agent: &mut Agent, mesh: &NavMesh, settings: &CrowdSettings, dt: f32, step: u64) {
    agent.preferred = Vec2::ZERO;
    let params_speed = agent.params.max_speed;

    if agent.goal_moved {
        agent.goal_moved = false;
        retarget(agent, mesh, step);
    }

    if let Some(ground) = agent.ground
        && (agent.walls_stale || agent.walls_at.distance(agent.position) > 0.25)
    {
        let range = agent.params.radius + params_speed * settings.wall_horizon + 0.5;
        mesh.walls_near(
            ground.poly,
            agent.position,
            range,
            &agent.params.filter,
            &mut agent.walls,
        );
        agent.walls_at = agent.position;
        agent.walls_stale = false;
    }

    let desired = if let Some(hop) = agent.link {
        let to = flat(hop.to) - flat(agent.position);
        let distance = to.length();
        let level = agent.params.height * 0.5;
        if distance <= agent.params.arrive_distance.max(0.1)
            && (hop.to.y - agent.position.y).abs() <= level
        {
            finish_link(agent, hop);
            return;
        }
        agent.remaining = distance;
        to.normalize() * params_speed.min(distance / dt)
    } else {
        match follow_corridor(agent, mesh, step) {
            Some(velocity) => velocity,
            None => return,
        }
    };

    agent.preferred = desired;
}

/// Speeds up and slows down no faster than the agent can.
fn eased(agent: &Agent, desired: Vec2, dt: f32) -> Vec2 {
    let change = desired - agent.velocity;
    let most = agent.params.max_acceleration * dt;
    if change.length_sq() > most * most {
        agent.velocity + change.normalize() * most
    } else {
        desired
    }
}

fn finish_link(agent: &mut Agent, hop: Hop) {
    agent.link = None;
    agent.walls_stale = true;
    let landing = agent
        .corridor
        .iter()
        .position(|s| s.hop.is_some_and(|h| h.link == hop.link));
    match landing {
        Some(index) => {
            agent.corridor.drain(..index);
            agent.corridor[0].hop = None;
            agent.status = Status::Moving;
        }
        None => {
            agent.corridor.clear();
            agent.complete = false;
            agent.status = if agent.goal.is_some() {
                agent.wants_path.get_or_insert(0);
                Status::Planning
            } else {
                Status::Idle
            };
        }
    }
}

/// Keeps the corridor when the goal only moved a little.
fn retarget(agent: &mut Agent, mesh: &NavMesh, step: u64) {
    let (Some(goal), Some(last)) = (agent.goal, agent.corridor.last().copied()) else {
        agent.ask(step);
        return;
    };
    let Some(found) = mesh.nearest(goal, mesh.default_extent(), &agent.params.filter) else {
        agent.ask(step);
        return;
    };
    if found.poly == last.poly {
        agent.end = found.position;
    } else if let Some(at) = agent.corridor.iter().position(|s| s.poly == found.poly) {
        agent.corridor.truncate(at + 1);
        agent.end = found.position;
    } else if mesh.portal_between(last.poly, found.poly).is_some() {
        agent.corridor.push(Step {
            poly: found.poly,
            hop: None,
        });
        agent.end = found.position;
    } else {
        agent.ask(step);
    }
}

fn follow_corridor(agent: &mut Agent, mesh: &NavMesh, step: u64) -> Option<Vec2> {
    if !matches!(agent.status, Status::Moving | Status::Planning) || agent.corridor.is_empty() {
        return Some(Vec2::ZERO);
    }
    let ground = agent.ground?;
    let next_hop = agent
        .corridor
        .iter()
        .take(LOOK_AHEAD)
        .enumerate()
        .skip(1)
        .find_map(|(index, s)| Some((index, s.hop?)));
    let window = next_hop.map_or(agent.corridor.len().min(LOOK_AHEAD), |(index, _)| index);
    let whole = next_hop.is_none() && window == agent.corridor.len();
    let target = match next_hop {
        Some((_, hop)) => hop.from,
        None if whole => agent.end,
        None => mesh
            .portal_between(
                agent.corridor[window - 2].poly,
                agent.corridor[window - 1].poly,
            )
            .map_or(agent.end, |p| p.right.lerp(p.left, 0.5)),
    };
    let from = Vec3::new(agent.position.x, ground.position.y, agent.position.z);
    let points = mesh.straight(from, target, &agent.corridor[..window], false);
    let corner = points
        .iter()
        .skip(1)
        .find(|p| flat_distance(p.position, from) > AT_CORNER)
        .map_or(target, |p| p.position);

    agent.corner = flat(corner);
    if agent.stalls == 0 {
        agent.aim = agent.corner;
    }
    let ahead: f32 = points
        .windows(2)
        .map(|pair| pair[0].position.distance(pair[1].position))
        .sum();
    agent.remaining = if whole {
        ahead
    } else {
        ahead + target.distance(agent.end)
    };

    let to_target = flat_distance(agent.position, target);
    if let Some((_, hop)) = next_hop
        && window == 1
        && to_target <= agent.params.radius * 0.5 + agent.params.arrive_distance
    {
        if mesh.links.get(&hop.link).is_some_and(|state| state.enabled) {
            agent.link = Some(hop);
            agent.status = Status::OnLink;
        } else {
            agent.ask(step);
        }
        return Some(Vec2::ZERO);
    }
    if whole
        && to_target <= agent.params.arrive_distance
        && (agent.end.y - agent.position.y).abs() < agent.params.height
    {
        if agent.wants_path.is_none() {
            agent.status = if agent.complete {
                Status::Arrived
            } else {
                Status::Unreachable
            };
        }
        return Some(Vec2::ZERO);
    }

    // Now and then, look straight at the corner after next, and cut the
    // corridor short if nothing is in the way.
    if points.len() > 2 && step.wrapping_add(agent.id).is_multiple_of(8) {
        shorten(agent, mesh, ground, points[2].position);
    }

    let mut speed = agent.params.max_speed;
    let last_leg = whole && flat_distance(corner, agent.end) < 1.0e-3;
    if last_leg {
        // Slow down so as to stop on the goal, and early enough that turning
        // towards it never needs more acceleration than there is: otherwise a
        // walker that comes in at an angle circles the goal.
        let braking = (agent.params.max_acceleration * to_target).sqrt();
        speed = speed.min(braking).min(to_target / ARRIVAL_TIME);
    }
    Some((flat(corner) - flat(agent.position)).normalize() * speed)
}

fn shorten(agent: &mut Agent, mesh: &NavMesh, ground: NavPoint, target: Vec3) {
    let mut visited = Vec::new();
    let (wall, _) = mesh.walk_line(ground, target, &agent.params.filter, &mut visited);
    if wall.is_some() {
        return;
    }
    let limit = agent
        .corridor
        .iter()
        .skip(1)
        .position(|s| s.hop.is_some())
        .map_or(agent.corridor.len(), |p| p + 1);
    // The furthest polygon of the corridor that the straight walk also reaches.
    let joint = (0..limit.min(LOOK_AHEAD)).rev().find_map(|in_corridor| {
        visited
            .iter()
            .position(|&poly| poly == agent.corridor[in_corridor].poly)
            .map(|in_line| (in_line, in_corridor))
    });
    if let Some((in_line, in_corridor)) = joint
        && in_line < in_corridor
    {
        let straight = visited[..in_line]
            .iter()
            .map(|&poly| Step { poly, hop: None });
        agent
            .corridor
            .splice(..in_corridor, straight.collect::<Vec<_>>());
    }
}

/// The velocity closest to the preferred one that keeps clear of the others.
fn avoid(
    index: usize,
    agent: &mut Agent,
    neighborhood: &Neighborhood,
    settings: &CrowdSettings,
    dt: f32,
    step: u64,
) {
    agent.wanted = Vec2::ZERO;
    if agent.ground.is_none() && agent.link.is_none() {
        return;
    }
    // Someone on a link follows it; the others make room.
    if agent.link.is_some() {
        agent.wanted = eased(agent, agent.preferred, dt);
        return;
    }
    let params = &agent.params;
    let me = flat(agent.position);
    let mut lines: Vec<Line> = Vec::new();
    let mut fronts: Vec<Line> = Vec::new();
    let reach = params.max_speed * settings.wall_horizon;
    for (number, &(a, b)) in agent.walls.iter().enumerate() {
        let t = closest_on_segment(a, b, me);
        let along = b - a;
        let inward = Vec2::new(-along.y, along.x).normalize();
        let offset = me - a.lerp(b, t);
        let (away, distance) = if t > 0.0 && t < 1.0 {
            let distance = (me - a).dot(inward);
            if distance < -OUTSIDE {
                continue;
            }
            (inward, distance.max(0.0))
        } else {
            let distance = offset.length();
            if distance < 1.0e-3 || offset.dot(inward) < 0.0 {
                continue;
            }
            (offset * (1.0 / distance), distance)
        };
        if distance > reach {
            continue;
        }
        // The way already leads on from a corner this close, and so past the wall that ends there.
        let onward = agent.preferred.dot(along);
        let close = if (me - a).dot(inward) < 0.0 {
            OUTSIDE
        } else {
            AT_CORNER
        };
        if (me.distance(b) <= close && onward > 0.0 && goes_around(&agent.walls, number, true))
            || (me.distance(a) <= close && onward < 0.0 && goes_around(&agent.walls, number, false))
        {
            continue;
        }
        let front = wall_line(away, distance, settings.wall_horizon);
        let line = if front.forbids(agent.preferred) > 0.0 {
            // Ways lead close by the ends of walls. Whoever goes past one need not slow down.
            past_wall(me, &agent.walls, number, agent.preferred).unwrap_or(front)
        } else {
            front
        };
        lines.push(line);
        fronts.push(front);
    }
    let walls = lines.len();

    let body = neighborhood.bodies[index];
    let range = 2.0 * params.radius + params.max_speed * settings.time_horizon;
    let mut found = Vec::new();
    neighborhood.near(agent.position, range, &mut found);
    let mut preferred = if body.back {
        body.heading
    } else {
        agent.preferred
    };
    let mut oncoming = false;
    let mut taken = 0;
    for &(_, found) in &found {
        let other = neighborhood.bodies[found as usize];
        let is_me = other.id == agent.id && other.weight.is_finite();
        if is_me
            || (other.position.y - agent.position.y).abs() >= 0.5 * (params.height + other.height)
        {
            continue;
        }
        let offset = flat(other.position) - me;
        if agent.walking()
            && offset.dot(preferred) > 0.0
            && other.velocity.dot(preferred) < 0.0
            && offset.length() < 2.0 * (params.radius + other.radius) + params.max_speed
        {
            oncoming = true;
        }
        // In front of a door that is taken, looking far ahead only keeps everybody at a distance.
        if held_up(&body, &other) && !wedged(&body, &other) {
            continue;
        }
        let mine = share(&body, &other);
        if mine <= 0.0 {
            continue;
        }
        // Who stands about makes room for someone who is hemmed in, though that one stands too, and
        // so does who has to step back for those who come the other way.
        let makes_room = !agent.walking() || (in_line(&body, &other) && against(&body, &other));
        let their_velocity = if other.stuck() && makes_room {
            other.heading
        } else {
            other.velocity
        };
        lines.push(neighbor_line(
            offset,
            agent.velocity,
            their_velocity,
            params.radius + other.radius + 0.01,
            settings.time_horizon,
            dt,
            mine,
        ));
        taken += 1;
        if taken >= settings.max_neighbors {
            break;
        }
    }
    if oncoming {
        let (cos, sin) = ASIDE;
        preferred = Vec2::new(
            preferred.x * cos + preferred.y * sin,
            preferred.y * cos - preferred.x * sin,
        );
    }
    // Only now: turning a velocity that was already limited would turn the
    // agent's own speed a little further every step, until it barely moved.
    preferred = eased(agent, preferred, dt);
    if agent.walking() && taken > 0 {
        // A little unevenness, the same in every run, so that two agents head
        // on do not wait for each other for ever.
        let noise = scramble(agent.id, step);
        let part = |bits: u64| f32::from((bits & 0xffff) as u16) / 32_767.5 - 1.0;
        preferred += Vec2::new(part(noise), part(noise >> 16)) * (0.02 * params.max_speed);
    }
    let speed = params.max_speed;
    let (mut wanted, all_met) = solve(&lines, walls, speed, preferred);
    if !all_met {
        // To make room for others it may have to step back from a corner instead of going past it.
        lines[..walls].copy_from_slice(&fronts);
        wanted = solve(&lines, walls, speed, preferred).0;
    }
    agent.wanted = wanted;
}

fn scramble(a: u64, b: u64) -> u64 {
    let mut x = a.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(b / 30);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Whether one can walk around an end of wall `number`, the second or the first: in an inner corner
/// the next wall closes that way.
fn goes_around(walls: &[(Vec2, Vec2)], number: usize, second: bool) -> bool {
    let (a, b) = walls[number];
    let end = if second { b } else { a };
    !walls.iter().any(|&(c, d)| {
        let (joint, far) = if second { (c, d) } else { (d, c) };
        joint.distance(end) < AT_CORNER && side(a, b, far) > 1.0e-3
    })
}

/// Whether a step from `me` leads in right between wall `number` and the one that goes on from its
/// second or its first end.
fn between(walls: &[(Vec2, Vec2)], number: usize, second: bool, me: Vec2, step: Vec2) -> bool {
    let (a, b) = walls[number];
    let end = if second { b } else { a };
    // Most are too far away for one step.
    let most = step.length() + 2.0 * AT_CORNER;
    if (me - end).length_sq() > most * most * 1.001 {
        return false;
    }
    // At the seam of two tiles they miss each other by some millimetres.
    let off = |&(first, last): &(Vec2, Vec2)| {
        let joint = if second { first } else { last };
        joint.distance(end)
    };
    let others = walls.iter().enumerate().filter(|&(at, _)| at != number);
    let next = others
        .map(|(_, wall)| (off(wall), *wall))
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let Some((_, (c, d))) = next.filter(|next| next.0 < AT_CORNER) else {
        return false;
    };
    // Behind both is inside of what they stand around. It gets there where it is behind the second.
    let mut there = 0.0f32;
    for (from, to) in [(a, b), (c, d)] {
        let (now, then) = (side(from, to, me), side(from, to, me + step));
        if then >= 0.0 {
            return false;
        }
        if now > 0.0 {
            there = there.max(now / (now - then));
        }
    }
    (me + step * there).distance(end) < 2.0 * AT_CORNER
}

/// Takes out of the velocity what would carry the agent over a wall within the
/// step.
fn keep_off_walls(agent: &mut Agent, dt: f32) {
    // In a sharp inner corner, what one wall takes out may lead over the other.
    let mut free = false;
    for _ in 0..4 {
        free = keep_off_each(agent, dt);
        if free {
            break;
        }
    }
    if !free && !keep_off_each(agent, dt) {
        agent.wanted = Vec2::ZERO;
    }
    let speed = agent.params.max_speed;
    if agent.wanted.length_sq() > speed * speed {
        agent.wanted = agent.wanted.normalize() * speed;
    }
}

/// One round over all walls. Whether none of them was in the way.
fn keep_off_each(agent: &mut Agent, dt: f32) -> bool {
    let me = flat(agent.position);
    let mut free = true;
    for (number, &(a, b)) in agent.walls.iter().enumerate() {
        let along = b - a;
        let t = closest_on_segment(a, b, me);
        let inward = Vec2::new(-along.y, along.x).normalize();
        let away = (me - a).dot(inward);
        // Beside an end the wall stops nobody, but in an inner corner somebody may stand right on it.
        let inner = |end: Vec2, second| {
            me.distance(end) <= OUTSIDE && !goes_around(&agent.walls, number, second)
        };
        // Where it meets the next one, in a wall that is hardly bent, neither may let go.
        let into = |second| between(&agent.walls, number, second, me, agent.wanted * dt);
        if (t <= 0.0 && !inner(a, false) && !into(false))
            || (t >= 1.0 && !inner(b, true) && !into(true))
            || away < -OUTSIDE
        {
            continue;
        }
        let distance = away.max(0.0);
        let towards = -agent.wanted.dot(inward);
        if towards > distance / dt {
            // Not if it is past the end of the wall by then, to within a centimetre.
            let length = along.length();
            let there = me + agent.wanted * (distance / towards) - a;
            let at = there.dot(along) / length;
            if (at < AT_CORNER && goes_around(&agent.walls, number, false) && !into(false))
                || (at > length - AT_CORNER
                    && goes_around(&agent.walls, number, true)
                    && !into(true))
            {
                continue;
            }
            // Rounding leaves a trace of it.
            free &= towards - distance / dt < 1.0e-3;
            agent.wanted += inward * (towards - distance / dt);
        }
    }
    free
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f32 = 1.0 / 60.0;

    /// What is left of a wish to go somewhere, for somebody at `me` with these walls around it.
    fn held(walls: &[(Vec2, Vec2)], me: Vec2, wanted: Vec2) -> Vec2 {
        let mut crowd = Crowd::new(CrowdSettings::default());
        let at = Vec3::new(me.x, 0.0, me.y);
        crowd.add(1, AgentParams::default(), at).unwrap();
        let agent = &mut crowd.agents[0];
        agent.walls = walls.to_vec();
        agent.wanted = wanted;
        keep_off_walls(agent, STEP);
        agent.wanted
    }

    /// The ground is where z is larger.
    fn wall(ax: f32, az: f32, bx: f32, bz: f32) -> (Vec2, Vec2) {
        (Vec2::new(ax, az), Vec2::new(bx, bz))
    }

    /// Somebody at a wall goes only along it, and so into a second one who squeezes past.
    /// The two then have to agree again, or both would stop for ever.
    #[test]
    fn a_wall_that_turns_one_to_another_stops_neither() {
        let mut crowd = Crowd::new(CrowdSettings::default());
        let away = Vec2::new(0.866, 0.5);
        let params = AgentParams {
            radius: 0.3,
            ..AgentParams::default()
        };
        for (id, at) in [(1, Vec2::ZERO), (2, away * 0.601)] {
            let at = Vec3::new(at.x, 0.0, at.y);
            crowd.add(id, params.clone(), at).unwrap();
        }
        crowd.agents[0].walls = vec![wall(-5.0, 0.0, 5.0, 0.0)];
        crowd.agents[0].wanted = Vec2::new(1.0, -2.0);
        crowd.agents[1].wanted = Vec2::new(-0.6, 0.8);
        let neighborhood = crowd.neighborhood();
        crowd.part(&neighborhood, STEP);
        let [first, second] = [0, 1].map(|index| crowd.agents[index].wanted);
        assert!(
            (first - second).dot(away) * STEP < 1.1e-3,
            "{first:?} {second:?}"
        );
        assert!(second.length() > 0.8, "{first:?} {second:?}");
    }

    /// Whoever was pushed a few centimetres over a wall gets no further, however long the wall is.
    #[test]
    fn a_long_wall_holds_as_well_as_a_short_one() {
        for length in [0.5, 1.0, 8.5, 60.0] {
            let me = Vec2::new(0.5 * length, -0.04);
            let left = held(&[wall(0.0, 0.0, length, 0.0)], me, Vec2::new(1.0, -2.0));
            assert!(left.y.abs() < 1.0e-3 && left.x > 0.9, "{length}: {left:?}");
        }
    }

    /// Two walls that make an outer corner of a few degrees: nobody slips through where they meet.
    #[test]
    fn hardly_bent_walls_hold_where_they_meet() {
        // At the seam of two tiles there are some millimetres between them.
        for (bend, gap) in [(0.0, 0.0), (0.01, 0.0), (0.05, 0.0), (0.05, 0.004)] {
            let walls = [wall(-4.0, -bend, -gap, 0.0), wall(0.0, 0.0, 4.0, -bend)];
            for x in [-0.004, 0.0, 0.004] {
                for along in [-1.0, 0.0, 1.0] {
                    let me = Vec2::new(x, 0.001);
                    let left = held(&walls, me, Vec2::new(along, -3.0));
                    let then = me + left * STEP;
                    let out = walls.iter().all(|&(a, b)| {
                        (then - a).dot(Vec2::new(a.y - b.y, b.x - a.x).normalize()) < -2.0e-3
                    });
                    assert!(!out, "{bend} {gap} {x} {along}: {left:?}");
                }
            }
        }
    }
}
