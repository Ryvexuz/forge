//! Questions about the surface.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet, VecDeque};

use foundation::rng::Rng;
use foundation::vec::{Vec2, Vec3};

use crate::geom::{closest_on_segment, cross, crossing_on_portal, down, flat, side};
use crate::mesh::NavMesh;
use crate::path::{Hop, NavPoint, Path, PathError, PathPoint, Step, Wall};
use crate::regions::{Patch, area_of};
use crate::tile::{ByPoly, PolyRef, Portal, Tile};
use crate::types::{Filter, usable_point};

/// Polygons a search looks at before it settles for the closest one found.
const SEARCH_LIMIT: usize = 1 << 19;
/// How far a path point may stray from the ground before points are added.
const GROUND_TOLERANCE: f32 = 0.05;

struct Node {
    poly: PolyRef,
    parent: u32,
    hop: Option<Hop>,
    position: Vec3,
    cost: f32,
}

struct Open {
    total: f32,
    remaining: f32,
    order: u32,
    node: u32,
    cost: f32,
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
    /// Smallest first out of a `BinaryHeap`.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .total
            .total_cmp(&self.total)
            .then(other.remaining.total_cmp(&self.remaining))
            .then(other.order.cmp(&self.order))
    }
}

/// A search, which can stop and go on later. Its memory is kept to be used
/// again.
#[derive(Default)]
pub(crate) struct Search {
    nodes: Vec<Node>,
    /// Looked up, never walked through.
    index: ByPoly<u32>,
    open: BinaryHeap<Open>,
    goal: Option<NavPoint>,
    order: u32,
    /// The lowest price of a metre.
    cheapest: f32,
    /// The node closest to the goal, and how far it is from it.
    closest: (f32, u32),
}

/// A way that is looked for a piece at a time, so that a long one holds up nothing. See
/// [`NavMesh::advance_path`].
pub struct PathQuery {
    from: Vec3,
    to: Vec3,
    filter: Filter,
    search: Search,
    /// Where on the surface it began, and on which state of the surface.
    begun: Option<(NavPoint, NavPoint, u64)>,
}

impl PathQuery {
    /// From `from` to `to`, both taken to the closest ground.
    pub fn new(from: Vec3, to: Vec3, filter: Filter) -> Self {
        Self {
            from,
            to,
            filter,
            search: Search::default(),
            begun: None,
        }
    }
}

impl NavMesh {
    /// Goes on with a way for about `allowance` polygons. Returns how much it used and, once it
    /// is done, what [`NavMesh::find_path`] would have. It begins again if the surface changed
    /// under what it found.
    pub fn advance_path(
        &self,
        query: &mut PathQuery,
        allowance: usize,
    ) -> (usize, Option<Result<Path, PathError>>) {
        let (start, goal, revision) = match query.begun {
            Some(begun) => begun,
            None => {
                let extent = self.default_extent();
                let Some(start) = self.nearest(query.from, extent, &query.filter) else {
                    return (8, Some(Err(PathError::StartOffMesh)));
                };
                let Some(goal) = self.nearest(query.to, extent, &query.filter) else {
                    return (8, Some(Err(PathError::GoalOffMesh)));
                };
                self.begin_search(&mut query.search, start, goal, &query.filter);
                let begun = (start, goal, self.revision());
                query.begun = Some(begun);
                begun
            }
        };
        let (used, found) = self.advance_search(&mut query.search, &query.filter, allowance);
        let Some((mut corridor, complete)) = found else {
            return (used, None);
        };
        // Finding the ends and drawing the line cost something too.
        let used = used + 8 + corridor.len();
        self.rename(&mut corridor, revision);
        if revision != self.revision() && !self.still_there(&corridor) {
            query.begun = None;
            return (used, None);
        }
        let path = self.path_along(start, goal, corridor, complete);
        (used, Some(Ok(path)))
    }

    /// The point of the surface closest to `point` within `extent` of it on
    /// each axis. A polygon under or over the point within a step's height
    /// counts as distance 0.
    pub fn nearest(&self, point: Vec3, extent: Vec3, filter: &Filter) -> Option<NavPoint> {
        if !usable_point(point) || !extent.is_finite() {
            return None;
        }
        let low = point - extent.abs();
        let high = point + extent.abs();
        let size = self.tile_size();
        let first = (down(low.x / size) as i64, down(low.z / size) as i64);
        let last = (down(high.x / size) as i64, down(high.z / size) as i64);
        let mut best: Option<((f32, f32), NavPoint)> = None;
        let mut visit = |slot: u32, tile: &Tile| {
            for (index, &(min, max)) in tile.bounds.iter().enumerate() {
                if min.x > high.x
                    || max.x < low.x
                    || min.z > high.z
                    || max.z < low.z
                    || min.y > high.y
                    || max.y < low.y
                    || !filter.allows(tile.data.polys[index].area)
                {
                    continue;
                }
                let most = best.as_ref().map_or(f32::MAX, |(held, _)| held.0);
                let Some((at, over)) = tile.closest_within(index, point, most) else {
                    continue;
                };
                let off = at - point;
                if off.x.abs() > extent.x || off.y.abs() > extent.y || off.z.abs() > extent.z {
                    continue;
                }
                let rank = if over {
                    let beyond = (off.y.abs() - self.shape.max_climb).max(0.0);
                    (beyond * beyond, off.y.abs())
                } else {
                    (off.length_sq(), off.y.abs())
                };
                let better = best.as_ref().is_none_or(|(held, _)| {
                    rank.0
                        .total_cmp(&held.0)
                        .then(rank.1.total_cmp(&held.1))
                        .is_lt()
                });
                if better {
                    best = Some((
                        rank,
                        NavPoint {
                            poly: self.reference(slot, index),
                            position: at,
                        },
                    ));
                }
            }
        };
        let wide = (last.0 - first.0 + 1).saturating_mul(last.1 - first.1 + 1);
        if wide > self.coords.len() as i64 {
            for &slot in self.coords.values() {
                if let Some(tile) = self.slots[slot as usize].tile.as_ref() {
                    visit(slot, tile);
                }
            }
        } else {
            for x in first.0..=last.0 {
                for z in first.1..=last.1 {
                    let Some(&slot) = self.coords.get(&(x as i32, z as i32)) else {
                        continue;
                    };
                    if let Some(tile) = self.slots[slot as usize].tile.as_ref() {
                        visit(slot, tile);
                    }
                }
            }
        }
        best.map(|(_, found)| found)
    }

    /// The reach within which a position counts as being on the surface.
    pub fn default_extent(&self) -> Vec3 {
        let across = (self.shape.radius * 2.0).max(self.grid.cell * 4.0);
        Vec3::new(across, self.shape.height.max(self.shape.max_climb), across)
    }

    /// The way from `start` to `goal`, both taken to the closest ground.
    pub fn find_path(&self, start: Vec3, goal: Vec3, filter: &Filter) -> Result<Path, PathError> {
        let extent = self.default_extent();
        let start = self
            .nearest(start, extent, filter)
            .ok_or(PathError::StartOffMesh)?;
        let goal = self
            .nearest(goal, extent, filter)
            .ok_or(PathError::GoalOffMesh)?;
        Ok(self.path_between(&mut Search::default(), start, goal, filter))
    }

    pub(crate) fn path_between(
        &self,
        search: &mut Search,
        start: NavPoint,
        goal: NavPoint,
        filter: &Filter,
    ) -> Path {
        let (corridor, complete) = self.corridor(search, start, goal, filter);
        self.path_along(start, goal, corridor, complete)
    }

    /// The path through the polygons a search found.
    pub(crate) fn path_along(
        &self,
        start: NavPoint,
        goal: NavPoint,
        corridor: Vec<Step>,
        complete: bool,
    ) -> Path {
        let end = match corridor.last() {
            Some(last) if !complete => {
                self.poly(last.poly).map_or(start.position, |(tile, poly)| {
                    tile.closest(poly, goal.position).0
                })
            }
            _ => goal.position,
        };
        let points = self.straight(start.position, end, &corridor, true);
        Path {
            points,
            complete,
            corridor,
        }
    }

    /// The polygons to go through, and whether they end at the goal's.
    pub(crate) fn corridor(
        &self,
        search: &mut Search,
        start: NavPoint,
        goal: NavPoint,
        filter: &Filter,
    ) -> (Vec<Step>, bool) {
        self.begin_search(search, start, goal, filter);
        // A search ends by itself long before this many are looked at.
        let (_, found) = self.advance_search(search, filter, usize::MAX);
        found.unwrap_or_default()
    }

    /// Makes `search` ready to look for the way from `start` to `goal`.
    pub(crate) fn begin_search(
        &self,
        search: &mut Search,
        start: NavPoint,
        goal: NavPoint,
        filter: &Filter,
    ) {
        search.nodes.clear();
        search.index.clear();
        search.open.clear();
        search.goal = Some(goal);
        search.order = 0;
        search.cheapest = filter.cheapest();
        if self.poly(start.poly).is_none() {
            return;
        }
        // As much as most ways need, so that a new search does not grow bit by bit.
        search.nodes.reserve(64);
        search.index.reserve(64);
        search.open.reserve(64);
        let remaining = start.position.distance(goal.position);
        search.nodes.push(Node {
            poly: start.poly,
            parent: u32::MAX,
            hop: None,
            position: start.position,
            cost: 0.0,
        });
        search.index.insert(start.poly, 0);
        search.open.push(Open {
            total: remaining * search.cheapest,
            remaining,
            order: 0,
            node: 0,
            cost: 0.0,
        });
        search.closest = (remaining, 0);
    }

    /// Goes on with a search for at most `allowance` polygons. Returns how many
    /// it looked at and, once it is done, the way and whether that ends at the
    /// goal's polygon. `filter` is the one it began with. The surface may have
    /// changed in between: whoever uses the way checks that it still exists.
    pub(crate) fn advance_search(
        &self,
        search: &mut Search,
        filter: &Filter,
        allowance: usize,
    ) -> (usize, Option<(Vec<Step>, bool)>) {
        let Search {
            nodes,
            index,
            open,
            goal,
            order,
            cheapest,
            closest,
        } = search;
        let Some(goal) = *goal else {
            return (0, Some((Vec::new(), false)));
        };
        if nodes.is_empty() {
            return (0, Some((Vec::new(), false)));
        }
        let cheapest = *cheapest;
        let remaining = |at: Vec3| at.distance(goal.position);
        let mut reached = None;
        let mut used = 0;

        while !open.is_empty() {
            if used >= allowance {
                return (used, None);
            }
            let Some(next) = open.pop() else {
                break;
            };
            used += 1;
            let at = next.node as usize;
            if next.cost > nodes[at].cost {
                continue;
            }
            let (poly, from, cost, parent) = (
                nodes[at].poly,
                nodes[at].position,
                nodes[at].cost,
                nodes[at].parent,
            );
            if poly == goal.poly {
                reached = Some(next.node);
                break;
            }
            let Some((tile, number)) = self.poly(poly) else {
                continue;
            };
            let here = filter.cost(tile.data.polys[number].area);
            let came_from = (parent != u32::MAX && nodes[at].hop.is_none())
                .then(|| nodes[parent as usize].poly);

            let mut offer =
                |to: PolyRef, area: u8, position: Vec3, step_cost: f32, hop: Option<Hop>| {
                    let mut total_cost = cost + step_cost;
                    let mut left = remaining(position);
                    if to == goal.poly {
                        total_cost += left * filter.cost(area);
                        left = 0.0;
                    }
                    let known = index.get(&to).copied();
                    let node = match known {
                        Some(node) => {
                            if total_cost >= nodes[node as usize].cost - 1.0e-4 {
                                return;
                            }
                            let entry = &mut nodes[node as usize];
                            entry.parent = next.node;
                            entry.hop = hop;
                            entry.position = position;
                            entry.cost = total_cost;
                            node
                        }
                        None => {
                            if nodes.len() >= SEARCH_LIMIT {
                                return;
                            }
                            let node = nodes.len() as u32;
                            nodes.push(Node {
                                poly: to,
                                parent: next.node,
                                hop,
                                position,
                                cost: total_cost,
                            });
                            index.insert(to, node);
                            node
                        }
                    };
                    if left < closest.0 {
                        *closest = (left, node);
                    }
                    *order += 1;
                    open.push(Open {
                        total: total_cost + left * cheapest,
                        remaining: left,
                        order: *order,
                        node,
                        cost: total_cost,
                    });
                };

            for portal in tile.portals(number) {
                if Some(portal.to) == came_from || !filter.allows(portal.area) {
                    continue;
                }
                let t = crossing_on_portal(portal.right, portal.left, from, goal.position);
                let entry = portal.right.lerp(portal.left, t);
                let step_cost = from.distance(entry) * here;
                offer(portal.to, portal.area, entry, step_cost, None);
            }
            for end in self.poly_links.get(&poly).into_iter().flatten() {
                let Some(state) = self.links.get(&end.id) else {
                    continue;
                };
                if !state.enabled || !filter.allows(state.link.area) {
                    continue;
                }
                let (Some(start_end), Some(goal_end)) = (state.ends[0], state.ends[1]) else {
                    continue;
                };
                let (near, far) = if end.forward {
                    (start_end, goal_end)
                } else {
                    (goal_end, start_end)
                };
                let step_cost = from.distance(near.1) * here
                    + near.1.distance(far.1) * filter.cost(state.link.area)
                    + state.link.extra_cost;
                let hop = Hop {
                    link: end.id,
                    from: near.1,
                    to: far.1,
                };
                if let Some((to_tile, to_number)) = self.poly(far.0) {
                    let area = to_tile.data.polys[to_number].area;
                    if filter.allows(area) {
                        offer(far.0, area, far.1, step_cost, Some(hop));
                    }
                }
            }
        }

        let complete = reached.is_some();
        let mut at = reached.unwrap_or(closest.1);
        let mut corridor = Vec::new();
        while at != u32::MAX {
            let node = &nodes[at as usize];
            corridor.push(Step {
                poly: node.poly,
                hop: node.hop,
            });
            at = node.parent;
        }
        corridor.reverse();
        (used, Some((corridor, complete)))
    }

    /// The portal from one polygon of a corridor to the next.
    pub(crate) fn portal_between(&self, from: PolyRef, to: PolyRef) -> Option<Portal> {
        let (tile, poly) = self.poly(from)?;
        tile.portals(poly).find(|p| p.to == to)
    }

    /// The shortest line from `start` to `end` through the corridor. With
    /// `ground`, also the points where the surface under a leg bends.
    pub(crate) fn straight(
        &self,
        start: Vec3,
        end: Vec3,
        corridor: &[Step],
        ground: bool,
    ) -> Vec<PathPoint> {
        let plain = |position| PathPoint {
            position,
            link: None,
        };
        let mut points = vec![plain(start)];
        let mut portals = Vec::with_capacity(corridor.len());
        let mut polys = Vec::with_capacity(corridor.len());
        polys.extend(corridor.first().map(|step| step.poly));
        let mut from = start;
        for pair in corridor.windows(2) {
            match pair[1].hop {
                None => {
                    if let Some(portal) = self.portal_between(pair[0].poly, pair[1].poly) {
                        portals.push((portal.right, portal.left));
                        polys.push(pair[1].poly);
                    }
                }
                Some(hop) => {
                    self.walk_to(from, hop.from, &portals, &polys, ground, &mut points);
                    if let Some(last) = points.last_mut() {
                        last.link = Some(hop.link);
                    }
                    points.push(plain(hop.to));
                    from = hop.to;
                    portals.clear();
                    polys.clear();
                    polys.push(pair[1].poly);
                }
            }
        }
        self.walk_to(from, end, &portals, &polys, ground, &mut points);
        points
    }

    /// Adds the way from `from` to `to` through one run of walked polygons.
    fn walk_to(
        &self,
        from: Vec3,
        to: Vec3,
        portals: &[(Vec3, Vec3)],
        polys: &[PolyRef],
        ground: bool,
        out: &mut Vec<PathPoint>,
    ) {
        let corners = pull(from, to, portals);
        let mut profile = Vec::new();
        for pair in corners.windows(2) {
            let ((from, first), (to, last)) = (pair[0], pair[1]);
            if flat(from).distance(flat(to)) < 1.0e-4 && (from.y - to.y).abs() < 1.0e-4 {
                continue;
            }
            if ground && !polys.is_empty() {
                profile.clear();
                let low = first.saturating_sub(1).min(polys.len() - 1);
                let high = last.min(polys.len() - 1);
                let high = high.max(low);
                if !self.is_level(&polys[low..=high], from.y, to.y) {
                    let portals = &portals[low..high.min(portals.len())];
                    self.ground_below(from, to, portals, &polys[low..=high], &mut profile);
                }
                bends(from, to, (0.0, from.y), (1.0, to.y), &profile, out);
            }
            out.push(PathPoint {
                position: to,
                link: None,
            });
        }
    }

    /// Whether no ground of `polys` can be further than the tolerance from a line between two
    /// places as high as `one` and `two`.
    fn is_level(&self, polys: &[PolyRef], one: f32, two: f32) -> bool {
        let (least, most) = (
            one.max(two) - GROUND_TOLERANCE,
            one.min(two) + GROUND_TOLERANCE,
        );
        polys.iter().all(|&poly| {
            self.poly(poly).is_none_or(|(tile, number)| {
                let (low, high) = tile.bounds[number];
                low.y >= least && high.y <= most
            })
        })
    }

    /// How high the ground is along the line from `from` to `to`, which goes through `polys` and
    /// the `portals` between them, wherever that can change its slope.
    fn ground_below(
        &self,
        from: Vec3,
        to: Vec3,
        portals: &[(Vec3, Vec3)],
        polys: &[PolyRef],
        profile: &mut Vec<(f32, f32)>,
    ) {
        // The height of ground that is the same all over the polygon.
        let height = |index: usize| {
            let (tile, number) = self.poly(*polys.get(index)?)?;
            let (low, high) = tile.bounds[number];
            (high.y - low.y <= 1.0e-4).then_some(low.y)
        };
        let (start, way) = (flat(from), flat(to) - flat(from));
        // How far along the line goes through a portal, unless it goes along it.
        let through = |index: usize| {
            let &(right, left) = portals.get(index)?;
            let edge = flat(left) - flat(right);
            let across = cross(way, edge);
            (across * across > 1.0e-6 * way.length_sq() * edge.length_sq())
                .then(|| cross(flat(right) - start, edge) / across)
        };
        let mut before = None;
        let mut here = height(0);
        for (index, &poly) in polys.iter().enumerate() {
            let after = height(index + 1);
            let last = index + 1 == polys.len();
            if let Some(y) = here {
                let same =
                    |other: Option<f32>| other.is_some_and(|other| (other - y).abs() <= 1.0e-4);
                // Nothing changes where the next one is as high. The ends are known.
                let enters = index > 0 && !same(before);
                let leaves = !last && !same(after);
                let begin = if enters {
                    through(index - 1)
                } else {
                    Some(0.0)
                };
                let end = if leaves { through(index) } else { Some(0.0) };
                if let (Some(begin), Some(end)) = (begin, end) {
                    for (there, t) in [(enters, begin), (leaves, end)] {
                        if there && t > 1.0e-3 && t < 0.999 {
                            profile.push((t, y));
                        }
                    }
                } else {
                    self.sample_below(poly, from, to, profile);
                }
            } else {
                self.sample_below(poly, from, to, profile);
            }
            (before, here) = (here, after);
        }
    }

    /// Where the line from `from` to `to` comes onto each of the polygon's triangles, and where it
    /// leaves the last one: how far along, and how high the ground is there.
    fn sample_below(&self, poly: PolyRef, from: Vec3, to: Vec3, profile: &mut Vec<(f32, f32)>) {
        let Some((tile, number)) = self.poly(poly) else {
            return;
        };
        let start = flat(from);
        let way = flat(to) - start;
        let length_sq = way.length_sq();
        if length_sq <= 1.0e-12 {
            return;
        }
        let per = 1.0 / length_sq;
        const SLACK: f32 = 1.0e-3;
        // Which side of the way the corners of a box are on.
        let beside = |[low, high]: [Vec2; 2]| {
            let (middle, half) = ((low + high) * 0.5 - start, (high - low) * 0.5);
            cross(way, middle).abs() <= half.x * way.y.abs() + half.y * way.x.abs() + SLACK
        };
        let begin = profile.len();
        let mut keep = |along: f32, y: f32| {
            let t = along * per;
            if t > 1.0e-3 && t < 0.999 {
                profile.push((t, y));
            }
        };
        let along = |at: Vec3| (flat(at) - start).dot(way);
        // Where the way leaves the last triangle: how far along the two ends of that edge are, how
        // high, and how far beside the way.
        let mut most = f32::MIN;
        let mut out = [(0.0, 0.0, 0.0); 2];
        for [a, b, c] in tile.ground_in(number, beside) {
            // Most triangles are on one side of the way as a whole.
            let aside = |at: Vec3| cross(way, flat(at) - start);
            let (one, two, three) = (aside(a), aside(b), aside(c));
            let (low, high) = (one.min(two).min(three), one.max(two).max(three));
            if low > SLACK || high < -SLACK {
                continue;
            }
            // A corner on the way, or an edge along it: there may be no triangle on the other side
            // that has the same.
            if one.abs().min(two.abs()).min(three.abs()) <= SLACK {
                for (side, at) in [(one, a), (two, b), (three, c)] {
                    if side.abs() <= SLACK {
                        keep(along(at), at.y);
                    }
                }
            }
            if low > 0.0 || high <= 0.0 {
                continue;
            }
            // The inside is on the left of every edge, so the way comes in over the one from its left
            // to its right. Where it goes out it comes into the next triangle, which has the same two
            // corners.
            let (p, q, r) = match (one > 0.0, two > 0.0) {
                (true, false) => ((a, one), (b, two), (c, three)),
                (_, true) if three <= 0.0 => ((b, two), (c, three), (a, one)),
                _ => ((c, three), (a, one), (b, two)),
            };
            let over = p.1 / (p.1 - q.1);
            let (from, to) = (along(p.0), along(q.0));
            let place = from + (to - from) * over;
            keep(place, p.0.y + (q.0.y - p.0.y) * over);
            if place > most {
                most = place;
                // The third corner is on either side.
                let ends = if r.1 > 0.0 { (q, r) } else { (r, p) };
                out = [ends.0, ends.1].map(|(at, side)| (along(at), at.y, side));
            }
        }
        // Only the last one has none after it, and the ground of the next polygon may be higher or
        // lower, as at a kerb.
        if most > f32::MIN {
            let [p, q] = out;
            let over = p.2 / (p.2 - q.2);
            keep(p.0 + (q.0 - p.0) * over, p.1 + (q.1 - p.1) * over);
        }
        // The polygons follow each other along the way. Sorting them together could turn round the
        // two heights that there are where one ends and the next begins.
        profile[begin..].sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    /// Walks in a straight line over the surface from `from` towards `target`.
    /// Returns what it ran into, if anything, and where it got to.
    pub fn raycast(
        &self,
        from: NavPoint,
        target: Vec3,
        filter: &Filter,
    ) -> (Option<Wall>, NavPoint) {
        self.walk_line(from, target, filter, &mut Vec::new())
    }

    /// [`NavMesh::raycast`], listing the polygons walked through.
    pub(crate) fn walk_line(
        &self,
        from: NavPoint,
        target: Vec3,
        filter: &Filter,
        visited: &mut Vec<PolyRef>,
    ) -> (Option<Wall>, NavPoint) {
        visited.clear();
        if self.poly(from.poly).is_none() || !usable_point(target) {
            let wall = Wall {
                point: from.position,
                normal: Vec3::ZERO,
                fraction: 0.0,
            };
            return (Some(wall), from);
        }
        let start = flat(from.position);
        let way = flat(target) - start;
        let mut current = from.poly;
        visited.push(current);
        for _ in 0..16_384 {
            let Some((tile, poly)) = self.poly(current) else {
                break;
            };
            let count = tile.data.polys[poly].count();
            // Where the line leaves this polygon.
            let mut exit = f32::MAX;
            let mut leaving = [(0.0f32, Vec2::ZERO); 6];
            for (edge, leaves) in leaving.iter_mut().enumerate().take(count) {
                let (a, b) = tile.edge(poly, edge);
                let along = flat(b) - flat(a);
                let outward = Vec2::new(along.y, -along.x);
                let speed = outward.dot(way);
                *leaves = if speed > 1.0e-9 {
                    let t = outward.dot(flat(a) - start) / speed;
                    (t, outward)
                } else {
                    (f32::MAX, outward)
                };
                exit = exit.min(leaves.0);
            }
            if exit >= 1.0 {
                let over = flat(target);
                let at = Vec3::new(target.x, tile.height(poly, over), target.z);
                return (
                    None,
                    NavPoint {
                        poly: current,
                        position: at,
                    },
                );
            }
            let exit = exit.max(0.0);
            let point = start + way * exit;
            // Through a corner more than one edge is left at once; try each.
            let slack = 1.0e-4 / way.length().max(1.0e-4);
            let mut next = None;
            let mut blocked_edge = 0;
            for (edge, leaves) in leaving.iter().enumerate().take(count) {
                if leaves.0 > exit + slack {
                    continue;
                }
                blocked_edge = edge;
                for portal in tile.portals(poly) {
                    if usize::from(portal.edge) != edge {
                        continue;
                    }
                    let (right, left) = (flat(portal.right), flat(portal.left));
                    let t = closest_on_segment(right, left, point);
                    let open = self.poly(portal.to).is_some_and(|(other, number)| {
                        filter.allows(other.data.polys[number].area)
                    });
                    if open && right.lerp(left, t).distance(point) <= 1.0e-3 {
                        next = Some(portal.to);
                        break;
                    }
                }
                if next.is_some() {
                    break;
                }
            }
            match next {
                Some(to) if !visited.contains(&to) => {
                    current = to;
                    visited.push(current);
                }
                _ => {
                    let normal = -leaving[blocked_edge].1.normalize();
                    let at = Vec3::new(point.x, tile.height(poly, point), point.y);
                    let wall = Wall {
                        point: at,
                        normal: Vec3::new(normal.x, 0.0, normal.y),
                        fraction: exit,
                    };
                    return (
                        Some(wall),
                        NavPoint {
                            poly: current,
                            position: at,
                        },
                    );
                }
            }
        }
        let wall = Wall {
            point: from.position,
            normal: Vec3::ZERO,
            fraction: 0.0,
        };
        (Some(wall), from)
    }

    /// A point anywhere on the surface, each square metre as likely as any
    /// other. `None` if there is none that `filter` allows.
    pub fn random_point(&self, rng: &mut Rng, filter: &Filter) -> Option<NavPoint> {
        let regions = self.regions(filter);
        self.pick_among(&regions.patches(), rng, |_| true)
    }

    /// A point that can be walked to from `from`, at most `radius` metres from
    /// it as the crow flies, each square metre of that as likely as any other.
    pub fn random_reachable_point(
        &self,
        from: NavPoint,
        radius: f32,
        rng: &mut Rng,
        filter: &Filter,
    ) -> Option<NavPoint> {
        self.random_reachable_points(from, radius, 1, rng, filter)
            .pop()
    }

    /// As [`NavMesh::random_reachable_point`], but `count` of them, which is
    /// quicker than one after the other.
    pub fn random_reachable_points(
        &self,
        from: NavPoint,
        radius: f32,
        count: usize,
        rng: &mut Rng,
        filter: &Filter,
    ) -> Vec<NavPoint> {
        if self.poly(from.poly).is_none() || radius.is_nan() || radius < 0.0 {
            return Vec::new();
        }
        let near = |at: Vec3| flat(at).distance(flat(from.position)) <= radius;
        let regions = self.regions(filter);
        let size = self.grid.tile_size();
        // Saturates for a radius beyond any surface.
        let tile = |at: Vec3| ((at.x / size).floor() as i32, (at.z / size).floor() as i32);
        let low = tile(from.position - Vec3::splat(radius));
        let high = tile(from.position + Vec3::splat(radius));
        let patches = regions.patches_from(self, from.poly, low, high);
        let mut found = Vec::with_capacity(count);
        while found.len() < count {
            match self.pick_among(&patches, rng, near) {
                Some(point) => found.push(point),
                None => break,
            }
        }
        // So little of those tiles is within reach that picking among them
        // kept missing: then there is little to walk over too.
        while found.len() < count {
            match self.point_near(from, radius, rng, filter) {
                Some(point) => found.push(point),
                None => break,
            }
        }
        found
    }

    /// A point of `patches`, chosen by area, that `wanted` takes.
    fn pick_among(
        &self,
        patches: &[&Patch],
        rng: &mut Rng,
        wanted: impl Fn(Vec3) -> bool,
    ) -> Option<NavPoint> {
        let total: f64 = patches.iter().map(|patch| patch.area()).sum();
        if total <= 0.0 {
            return None;
        }
        for _ in 0..32 {
            let mut target = rng.next_f64_unit() * total;
            let patch = patches.iter().find(|patch| {
                let inside = target < patch.area();
                if !inside {
                    target -= patch.area();
                }
                inside
            });
            // Past the last one only by rounding.
            let Some(patch) = patch else {
                continue;
            };
            let index = patch.polys.partition_point(|&(_, area)| area <= target);
            let Some(&(poly, _)) = patch.polys.get(index) else {
                continue;
            };
            let poly = self.reference(patch.slot(), usize::from(poly));
            let found = self.point_on(poly, rng)?;
            if wanted(found.position) {
                return Some(found);
            }
        }
        None
    }

    /// As [`NavMesh::random_reachable_point`], by walking outwards from `from`
    /// over the polygons within `radius`.
    fn point_near(
        &self,
        from: NavPoint,
        radius: f32,
        rng: &mut Rng,
        filter: &Filter,
    ) -> Option<NavPoint> {
        let near = |poly: PolyRef| {
            self.poly(poly).is_some_and(|(tile, number)| {
                flat(tile.closest(number, from.position).0).distance(flat(from.position)) <= radius
            })
        };
        let mut seen = HashSet::from([from.poly]);
        let mut queue = VecDeque::from([from.poly]);
        let mut reached = Vec::new();
        while let Some(poly) = queue.pop_front() {
            reached.push(poly);
            let Some((tile, number)) = self.poly(poly) else {
                continue;
            };
            let walked = tile.portals(number).map(|p| p.to);
            let linked = self
                .poly_links
                .get(&poly)
                .into_iter()
                .flatten()
                .filter_map(|end| {
                    let state = self.links.get(&end.id)?;
                    if !state.enabled || !filter.allows(state.link.area) {
                        return None;
                    }
                    state.ends[usize::from(end.forward)].map(|far| far.0)
                });
            for to in walked.chain(linked) {
                let open = self
                    .poly(to)
                    .is_some_and(|(t, n)| filter.allows(t.data.polys[n].area));
                if open && !seen.contains(&to) && near(to) {
                    seen.insert(to);
                    queue.push_back(to);
                }
            }
        }
        // A point of the circle, if there is surface under it: right for a
        // circle much smaller than the polygons around it.
        for _ in 0..32 {
            let (turn, out) = (rng.next_f32_unit(), rng.next_f32_unit().sqrt() * radius);
            let angle = turn * std::f32::consts::TAU;
            let at = flat(from.position) + Vec2::new(libm::cosf(angle), libm::sinf(angle)) * out;
            let under: Vec<(PolyRef, &Tile, usize)> = reached
                .iter()
                .filter_map(|&reference| {
                    let (tile, poly) = self.poly(reference)?;
                    (filter.allows(tile.data.polys[poly].area) && tile.covers(poly, at))
                        .then_some((reference, tile, poly))
                })
                .collect();
            if under.is_empty() {
                continue;
            }
            let (reference, tile, poly) = under[rng.next_u64() as usize % under.len()];
            return Some(NavPoint {
                poly: reference,
                position: Vec3::new(at.x, tile.height(poly, at), at.y),
            });
        }
        // Little of the circle is surface, as at the end of a narrow ledge.
        for _ in 0..32 {
            let found = self.pick(&reached, rng, filter)?;
            if flat(found.position).distance(flat(from.position)) <= radius {
                return Some(found);
            }
        }
        Some(from)
    }

    /// A point on `reference`, each square metre of it as likely.
    fn point_on(&self, reference: PolyRef, rng: &mut Rng) -> Option<NavPoint> {
        let (tile, poly) = self.poly(reference)?;
        let triangles = (2..tile.data.polys[poly].count()).map(|i| {
            let corner = |i| flat(tile.corner(poly, i));
            let corners = [corner(0), corner(i - 1), corner(i)];
            let area = side(corners[0], corners[1], corners[2]).max(0.0);
            (corners, area)
        });
        let total: f32 = triangles.clone().map(|t| t.1).sum();
        let mut target = rng.next_f32_unit() * total;
        let mut chosen = None;
        for (corners, area) in triangles {
            chosen = Some(corners);
            target -= area;
            if target <= 0.0 {
                break;
            }
        }
        let [a, b, c] = chosen?;
        let root = rng.next_f32_unit().sqrt();
        let second = rng.next_f32_unit();
        let at = a * (1.0 - root) + b * (root * (1.0 - second)) + c * (root * second);
        Some(NavPoint {
            poly: reference,
            position: Vec3::new(at.x, tile.height(poly, at), at.y),
        })
    }

    /// A point on one of `polys`, chosen by area.
    fn pick(&self, polys: &[PolyRef], rng: &mut Rng, filter: &Filter) -> Option<NavPoint> {
        let area = |reference: PolyRef| {
            let found = self
                .poly(reference)
                .filter(|(tile, poly)| filter.allows(tile.data.polys[*poly].area));
            found.map_or(0.0, |(tile, poly)| area_of(tile, poly))
        };
        let areas: Vec<f64> = polys.iter().map(|&poly| area(poly)).collect();
        let total: f64 = areas.iter().sum();
        if total <= 0.0 {
            return None;
        }
        let mut target = rng.next_f64_unit() * total;
        for (&poly, area) in polys.iter().zip(areas) {
            target -= area;
            if target <= 0.0 && area > 0.0 {
                return self.point_on(poly, rng);
            }
        }
        None
    }

    /// The stretches of edge within `range` of `at` that cannot be crossed,
    /// each with the surface on its left.
    pub(crate) fn walls_near(
        &self,
        from: PolyRef,
        at: Vec3,
        range: f32,
        filter: &Filter,
        walls: &mut Vec<(Vec2, Vec2)>,
    ) {
        walls.clear();
        if self.poly(from).is_none() {
            return;
        }
        let centre = flat(at);
        let close = |a: Vec2, b: Vec2| {
            a.lerp(b, closest_on_segment(a, b, centre)).distance(centre) <= range
        };
        let mut seen = vec![from];
        let mut next = 0;
        while next < seen.len() && seen.len() <= 128 {
            let poly = seen[next];
            next += 1;
            let Some((tile, number)) = self.poly(poly) else {
                continue;
            };
            for edge in 0..tile.data.polys[number].count() {
                let (a, b) = tile.edge(number, edge);
                let (a2, b2) = (flat(a), flat(b));
                if !close(a2, b2) {
                    continue;
                }
                let along = b2 - a2;
                let length_sq = along.length_sq().max(1.0e-12);
                // The parts of this edge that lead somewhere.
                let mut open: [(f32, f32); 8] = [(0.0, 0.0); 8];
                let mut count = 0;
                for portal in tile.portals(number) {
                    if usize::from(portal.edge) != edge {
                        continue;
                    }
                    let allowed = self
                        .poly(portal.to)
                        .is_some_and(|(t, n)| filter.allows(t.data.polys[n].area));
                    if !allowed {
                        continue;
                    }
                    if !seen.contains(&portal.to) {
                        seen.push(portal.to);
                    }
                    if count < open.len() {
                        let t = |p: Vec3| (flat(p) - a2).dot(along) / length_sq;
                        open[count] = (t(portal.right), t(portal.left));
                        count += 1;
                    }
                }
                open[..count].sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut covered = 0.0;
                for &(low, high) in open[..count].iter().chain([&(1.0, 1.0)]) {
                    if low - covered > 0.02 {
                        let (p, q) = (a2 + along * covered, a2 + along * low);
                        if close(p, q) {
                            walls.push((p, q));
                        }
                    }
                    covered = f32::max(covered, high);
                }
            }
        }
    }
}

/// Adds the points of `profile` (distance along, height) that the straight line
/// between the ends misses by more than the tolerance.
fn bends(
    from: Vec3,
    to: Vec3,
    low: (f32, f32),
    high: (f32, f32),
    profile: &[(f32, f32)],
    out: &mut Vec<PathPoint>,
) {
    let mut worst = (GROUND_TOLERANCE, None);
    for (index, &(t, y)) in profile.iter().enumerate() {
        let span = (high.0 - low.0).max(1.0e-6);
        let line = low.1 + (high.1 - low.1) * (t - low.0) / span;
        if (y - line).abs() > worst.0 {
            worst = ((y - line).abs(), Some(index));
        }
    }
    let Some(index) = worst.1 else {
        return;
    };
    let (t, y) = profile[index];
    bends(from, to, low, (t, y), &profile[..index], out);
    let mut position = from.lerp(to, t);
    position.y = y;
    out.push(PathPoint {
        position,
        link: None,
    });
    bends(from, to, (t, y), high, &profile[index + 1..], out);
}

/// The funnel: keeps the widest view from the last corner through the portals,
/// and adds a corner where a side of it closes. Returns the corners from
/// `start` to `end`, each with the number of the portal it is at, counted
/// from 1.
fn pull(start: Vec3, end: Vec3, portals: &[(Vec3, Vec3)]) -> Vec<(Vec3, usize)> {
    let gate = |i: usize| {
        if i < portals.len() {
            portals[i]
        } else {
            (end, end)
        }
    };
    // Corners, each with the number of the portal it is at.
    let mut corners: Vec<(Vec3, usize)> = vec![(start, 0)];
    let (mut apex, mut right, mut left) = (start, start, start);
    let (mut right_at, mut left_at) = (0, 0);
    let mut i = 0;
    let mut turns = 0;
    while i <= portals.len() {
        let (new_right, new_left) = gate(i);
        let same = |a: Vec3, b: Vec3| flat(a).distance(flat(b)) < 1.0e-5;
        if side(flat(apex), flat(right), flat(new_right)) >= 0.0 {
            if same(apex, right) || side(flat(apex), flat(left), flat(new_right)) < 0.0 {
                right = new_right;
                right_at = i + 1;
            } else {
                // The right side crossed the left one: turn at the left.
                corners.push((left, left_at));
                apex = left;
                right = apex;
                right_at = left_at;
                i = left_at;
                turns += 1;
                if turns > 4 * portals.len() + 8 {
                    break;
                }
                continue;
            }
        }
        if side(flat(apex), flat(left), flat(new_left)) <= 0.0 {
            if same(apex, left) || side(flat(apex), flat(right), flat(new_left)) > 0.0 {
                left = new_left;
                left_at = i + 1;
            } else {
                corners.push((right, right_at));
                apex = right;
                left = apex;
                left_at = right_at;
                i = right_at;
                turns += 1;
                if turns > 4 * portals.len() + 8 {
                    break;
                }
                continue;
            }
        }
        i += 1;
    }
    corners.push((end, portals.len() + 1));
    corners
}
