//! The outlines of the ground on which an agent can stand.
//!
//! Places that hang together are gathered into regions, each of one area type and with no two
//! places over each other, and the outline of each region is followed as Recast does it. But
//! where Recast's outline runs along the voxels, here every side of a column gives one point: the
//! place on the line to the next column at which the room is exactly the agent's radius
//! ("marching squares" along the outline). A wall that is straight stays straight whatever way it
//! runs. What two regions share gives both the same points.

use std::collections::BTreeSet;

use foundation::vec::Vec2;

use crate::field::{Field, NONE, SIDES};
use crate::geom::cross;
use crate::room::{PARTS, Room};

/// Parts of a column that points lie on.
pub(crate) const UNIT: i32 = PARTS;
/// The region of places beyond the border of the tile, plus the side.
const OUTSIDE: u32 = u32::MAX - 8;
/// A place that has no region yet.
const WAITS: u32 = u32::MAX - 1;
/// What is on the other side of a point where three or more regions meet.
const JOINT: u32 = u32::MAX;
/// How far from its border a tile keeps what does not cross it.
const OFF_BORDER: f32 = 2.0 / UNIT as f32;
/// From each side of a place to the corner that comes after it.
const CORNERS: [(usize, usize); 4] = [(0, 1), (1, 1), (1, 0), (0, 0)];

/// Which part of a field is the tile, and what its surface has to be like.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    /// Columns before the tile, and across it.
    pub border: usize,
    pub cells: usize,
    pub radius: f32,
    /// Fewer places than this that hang together are left out.
    pub least: usize,
    /// How far a straight line may stray from the outline, in [`UNIT`]s: into what is in the
    /// way, the same before it is moved out of it as a whole, into the free ground, and between
    /// two regions.
    pub into: f32,
    pub cut: f32,
    pub off: f32,
    pub between: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub at: [i32; 2],
    pub y: f32,
    /// The region on the other side, 0 for none, or [`JOINT`].
    other: u32,
}

/// Closed lines around each region, with the region on the left.
pub(crate) struct Outlines {
    /// Region of each place, 0 for none.
    region: Vec<u32>,
    count: u32,
    /// Loops with the region that they belong to, region by region.
    loops: Vec<(u32, Vec<Point>)>,
}

/// A corner of a simplified outline, and which piece of the outline goes on from it.
pub(crate) struct Corner {
    pub at: [i32; 2],
    pub y: f32,
    /// Whether it is not on the outline that was found, so that its height is only about right.
    pub moved: bool,
    /// The point of the outline that it comes from.
    pub source: [i32; 2],
    /// The point of the outline that is furthest from the straight line to the next corner.
    pub inner: Option<[i32; 2]>,
}

/// Points that have to stay where they are, because the outline would cross itself without them.
pub(crate) type Fixed = BTreeSet<[i32; 2]>;

impl Outlines {
    pub(crate) fn new(field: &Field, room: &Room, frame: &Frame) -> Self {
        let mut all = Self {
            region: vec![0; field.spots.len()],
            count: 0,
            loops: Vec::new(),
        };
        all.find_ground(field, room, frame);
        if field.stacked || frame.radius < field.cell {
            all.gather(field, frame);
        } else {
            all.gather_flat(field, frame);
        }
        all.part_corners(field, frame);
        all.follow(field, room, frame);
        all
    }

    /// Marks where an agent can stand: what is in the tile waits for a region.
    fn find_ground(&mut self, field: &Field, room: &Room, frame: &Frame) {
        let (first, end) = (frame.border, frame.border + frame.cells);
        // More than this the places next to the tile are not asked for.
        for z in first - 1..=end {
            for x in first - 1..=end {
                let mark = match (x < first, x >= end, z < first, z >= end) {
                    (false, false, false, false) => WAITS,
                    (true, _, false, false) => OUTSIDE,
                    (_, true, false, false) => OUTSIDE + 2,
                    (false, false, true, _) => OUTSIDE + 3,
                    (false, false, _, true) => OUTSIDE + 1,
                    _ => OUTSIDE + 4,
                };
                for index in field.column(x, z) {
                    if field.spots[index].area != 0 && room.away[index] >= frame.radius - 1.0e-3 {
                        self.region[index] = mark;
                    }
                }
            }
        }
    }

    /// Finds the regions where no floor is over another: then all that hangs together and is of
    /// one area is one. Row by row, each place takes the region of the one before it or below it,
    /// and regions that turn out to be one are joined (Rosenfeld and Pfaltz 1966).
    fn gather_flat(&mut self, field: &Field, frame: &Frame) {
        fn root(of: &mut [u32], mut at: u32) -> u32 {
            while of[at as usize] != at {
                of[at as usize] = of[of[at as usize] as usize];
                at = of[at as usize];
            }
            at
        }
        fn unite(of: &mut [u32], a: u32, b: u32) {
            let (a, b) = (root(of, a), root(of, b));
            of[a.max(b) as usize] = a.min(b);
        }
        let (first, end) = (frame.border, frame.border + frame.cells);
        // Which region each is part of, and the same for what hangs together over all areas.
        let (mut regions, mut groups) = (vec![0u32], vec![0u32]);
        let mut sizes = vec![0u32];
        let mut leads_out = vec![false];
        for z in first..end {
            for x in first..end {
                for index in field.column(x, z) {
                    if self.region[index] != WAITS {
                        continue;
                    }
                    let spot = &field.spots[index];
                    let mut own = 0;
                    for side in [0, 3] {
                        let link = spot.links[side];
                        let name = self.label(link);
                        if name == 0 || name >= OUTSIDE {
                            continue;
                        }
                        if own != 0 && name != own {
                            unite(&mut groups, own, name);
                        }
                        if field.spots[link as usize].area == spot.area {
                            if own != 0 && name != own {
                                unite(&mut regions, own, name);
                            }
                            own = if own == 0 { name } else { own };
                        }
                    }
                    if own == 0 {
                        own = regions.len() as u32;
                        regions.push(own);
                        groups.push(own);
                        sizes.push(0);
                        leads_out.push(false);
                        for side in [0, 3] {
                            let name = self.label(spot.links[side]);
                            if name != 0 && name < OUTSIDE {
                                unite(&mut groups, own, name);
                            }
                        }
                    }
                    self.region[index] = own;
                    sizes[own as usize] += 1;
                    if x == first || z == first || x + 1 == end || z + 1 == end {
                        let mut links = spot.links.iter();
                        leads_out[own as usize] |= links.any(|&link| {
                            let name = self.label(link);
                            (OUTSIDE..WAITS).contains(&name)
                        });
                    }
                }
            }
        }
        for name in 1..regions.len() {
            let group = root(&mut groups, name as u32) as usize;
            if group != name {
                sizes[group] += sizes[name];
                leads_out[group] |= leads_out[name];
            }
        }
        let mut names = vec![0u32; regions.len()];
        for name in 1..regions.len() {
            let group = root(&mut groups, name as u32) as usize;
            if leads_out[group] || sizes[group] as usize >= frame.least {
                let root = root(&mut regions, name as u32) as usize;
                if root == name {
                    self.count += 1;
                    names[name] = self.count;
                }
                names[name] = names[root];
            }
        }
        for z in first..end {
            for x in first..end {
                for index in field.column(x, z) {
                    let region = &mut self.region[index];
                    if *region < OUTSIDE {
                        *region = names[*region as usize];
                    }
                }
            }
        }
    }

    /// Finds the regions where there are several floors: no two places of one are over each
    /// other.
    fn gather(&mut self, field: &Field, frame: &Frame) {
        let (first, end) = (frame.border, frame.border + frame.cells);
        // By column of the tile: the last place there that got into a region.
        let mut taken = vec![NONE; frame.cells * frame.cells];
        let mut queue: Vec<(u32, u32)> = Vec::new();
        // Regions that hang together are kept or left out together.
        let mut groups: Vec<(u32, usize, bool)> = Vec::new();
        let mut again: Vec<(u32, u32)> = Vec::new();
        for z in first..end {
            for x in first..end {
                for index in field.column(x, z) {
                    if self.region[index] != WAITS {
                        continue;
                    }
                    let begun = self.count;
                    let (mut size, mut leads_out) = (0, false);
                    again.push((index as u32, (z * field.width + x) as u32));
                    while let Some((start, column)) = again.pop() {
                        if self.region[start as usize] != WAITS {
                            continue;
                        }
                        self.count += 1;
                        let name = self.count;
                        let area = field.spots[start as usize].area;
                        queue.clear();
                        let slot = |column: u32| {
                            let (x, z) =
                                (column as usize % field.width, column as usize / field.width);
                            (z - first) * frame.cells + (x - first)
                        };
                        self.region[start as usize] = name;
                        taken[slot(column)] = start;
                        queue.push((start, column));
                        let mut next = 0;
                        // In rings around the start, so that where two parts of a winding stair
                        // are over each other the line between them is short.
                        while next < queue.len() {
                            let (spot, column) = queue[next];
                            next += 1;
                            for (side, link) in
                                field.spots[spot as usize].links.into_iter().enumerate()
                            {
                                if link == NONE {
                                    continue;
                                }
                                let region = self.region[link as usize];
                                leads_out |= (OUTSIDE..WAITS).contains(&region);
                                if region != WAITS {
                                    continue;
                                }
                                let (dx, dz) = SIDES[side];
                                let there =
                                    column.wrapping_add_signed(dx + dz * field.width as i32);
                                let apart = || {
                                    let there = there as usize;
                                    self.apart(field, frame, &taken, name, link, there)
                                };
                                let over = taken[slot(there)];
                                if field.spots[link as usize].area != area
                                    || (over != NONE && self.region[over as usize] == name)
                                    || apart()
                                {
                                    again.push((link, there));
                                    continue;
                                }
                                self.region[link as usize] = name;
                                taken[slot(there)] = link;
                                queue.push((link, there));
                            }
                        }
                        size += queue.len();
                    }
                    groups.push((begun, size, leads_out));
                }
            }
        }
        if groups
            .iter()
            .all(|&(_, size, leads_out)| leads_out || size >= frame.least)
        {
            return;
        }
        let small = |name: u32| {
            let group = groups.partition_point(|&(begun, _, _)| begun < name) - 1;
            let (_, size, leads_out) = groups[group];
            !leads_out && size < frame.least
        };
        for region in &mut self.region {
            if *region != 0 && *region < OUTSIDE && small(*region) {
                *region = 0;
            }
        }
    }

    /// Whether a region has something beside a place, or diagonal to it, that is not what one
    /// comes to by stepping there: then two of its floors would reach over each other. `taken` has
    /// the last place of each column of the tile that got into a region.
    fn apart(
        &self,
        field: &Field,
        frame: &Frame,
        taken: &[u32],
        region: u32,
        spot: u32,
        column: usize,
    ) -> bool {
        let (x, z) = (column % field.width, column / field.width);
        let has = |(x, z): (usize, usize)| {
            let (x, z) = (x.wrapping_sub(frame.border), z.wrapping_sub(frame.border));
            if x >= frame.cells || z >= frame.cells {
                return NONE;
            }
            let other = taken[z * frame.cells + x];
            if other != NONE && self.region[other as usize] == region {
                other
            } else {
                NONE
            }
        };
        (0..4).any(|side| {
            let turn = (side + 1) % 4;
            let beside = moved([x, z], side);
            let diagonal = moved(beside, turn);
            let (one, two) = (has(beside.into()), has(diagonal.into()));
            let links = field.spots[spot as usize].links;
            let by = |first: usize, then: usize| {
                links[first] != NONE && field.spots[links[first] as usize].links[then] == two
            };
            (one != NONE && links[side] != one)
                || (two != NONE && !by(side, turn) && !by(turn, side))
        })
    }

    fn label(&self, spot: u32) -> u32 {
        if spot == NONE {
            0
        } else {
            self.region[spot as usize]
        }
    }

    /// The places of the tile in each region, as region, column of the tile and place.
    pub(crate) fn places(&self, field: &Field, frame: &Frame) -> Vec<(u32, u32, u32)> {
        let mut places = Vec::with_capacity(frame.cells * frame.cells);
        for z in 0..frame.cells {
            for x in 0..frame.cells {
                for spot in field.column(x + frame.border, z + frame.border) {
                    let region = self.region[spot];
                    if region != 0 {
                        places.push((region, (z * frame.cells + x) as u32, spot as u32));
                    }
                }
            }
        }
        if self.count > 1 {
            places.sort_by_key(|&(region, ..)| region);
        }
        places
    }

    /// Where a region would touch itself at a corner between two of another one, the place gets a
    /// region of its own, so that every outline is simple.
    fn part_corners(&mut self, field: &Field, frame: &Frame) {
        if self.count <= 1 {
            return;
        }
        let link = |spot: u32, side: usize| match spot {
            NONE => NONE,
            spot => field.spots[spot as usize].links[side],
        };
        // A new region can part others in turn.
        let mut again = true;
        while again {
            again = false;
            for z in frame.border..frame.border + frame.cells {
                for x in frame.border..frame.border + frame.cells {
                    for a in field.column(x, z) {
                        let own = self.region[a];
                        if own == 0 {
                            continue;
                        }
                        for side in [2, 0] {
                            let (b, c) = (link(a as u32, side), link(a as u32, 1));
                            let over = link(b, 1);
                            let d = if over == NONE { link(c, side) } else { over };
                            let (b, c) = (self.label(b), self.label(c));
                            let touches = b != own && c != own && (b != 0 || c != 0);
                            if touches && self.label(d) == own && self.region[a] == own {
                                self.count += 1;
                                self.region[a] = self.count;
                                again = true;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Follows the outline of every region.
    fn follow(&mut self, field: &Field, room: &Room, frame: &Frame) {
        let mut done = vec![0u8; field.spots.len()];
        let tracer = Tracer {
            field,
            room,
            frame,
            region: &self.region,
        };
        for z in frame.border..frame.border + frame.cells {
            for x in frame.border..frame.border + frame.cells {
                for index in field.column(x, z) {
                    let own = self.region[index];
                    if own == 0 {
                        continue;
                    }
                    for (side, link) in field.spots[index].links.into_iter().enumerate() {
                        if done[index] >> side & 1 == 0 && self.label(link) != own {
                            let line = tracer.trace(index as u32, [x, z], side, &mut done);
                            self.loops.push((own, line));
                        }
                    }
                }
            }
        }
        self.loops.sort_by_key(|(region, _)| *region);
    }

    /// The simplified outlines of each region: its loops one after the other.
    pub(crate) fn simplified(&self, frame: &Frame, fixed: &Fixed) -> Vec<(u32, Vec<Vec<Corner>>)> {
        let mut all: Vec<(u32, Vec<Vec<Corner>>)> = Vec::new();
        for (region, line) in &self.loops {
            let corners = simplify(line, frame, fixed);
            if corners.len() < 3 {
                continue;
            }
            match all.last_mut() {
                Some((last, loops)) if last == region => loops.push(corners),
                _ => all.push((*region, vec![corners])),
            }
        }
        all
    }
}

struct Tracer<'a> {
    field: &'a Field,
    room: &'a Room,
    frame: &'a Frame,
    region: &'a [u32],
}

impl Tracer<'_> {
    fn label(&self, spot: u32) -> u32 {
        if spot == NONE {
            0
        } else {
            self.region[spot as usize]
        }
    }

    fn link(&self, spot: u32, side: usize) -> u32 {
        if spot == NONE {
            NONE
        } else {
            self.field.spots[spot as usize].links[side]
        }
    }

    /// Follows the outline that begins at one side of a place until it closes.
    fn trace(&self, start: u32, from: [usize; 2], first: usize, done: &mut [u8]) -> Vec<Point> {
        let own = self.region[start as usize];
        let mut line = Vec::new();
        let (mut spot, mut side, mut at) = (start, first, from);
        loop {
            done[spot as usize] |= 1 << side;
            let other = self.label(self.link(spot, side));
            line.push(self.side_point(spot, at, side, other));

            // The four places around the corner that comes next.
            let turn = (side + 1) % 4;
            let (b, c) = (self.link(spot, side), self.link(spot, turn));
            let over_c = self.link(c, side);
            let over_b = self.link(b, turn);
            let d = if over_c == NONE { over_b } else { over_c };
            let around = [spot, b, d, c];
            let labels = around.map(|spot| self.label(spot));
            // On around the corner, over what belongs to the region.
            let (mut next, mut next_side, mut next_at) = (spot, turn, at);
            for _ in 0..3 {
                let beyond = self.link(next, next_side);
                if self.label(beyond) != own {
                    break;
                }
                next_at = moved(next_at, next_side);
                (next, next_side) = (beyond, (next_side + 3) % 4);
            }
            let then = self.label(self.link(next, next_side));
            let mut kinds = 0;
            for (i, label) in labels.iter().enumerate() {
                kinds += usize::from(!labels[..i].contains(label));
            }
            if other != then || (kinds >= 3 && other != 0) {
                line.push(self.joint(around, labels, at, side));
            }
            (spot, side, at) = (next, next_side, next_at);
            if (spot, side) == (start, first) {
                break;
            }
        }
        // The region was on the right.
        line.reverse();
        line
    }

    /// Middle of a column in [`UNIT`]s from the corner of the tile.
    fn middle(&self, at: [usize; 2]) -> [i32; 2] {
        at.map(|v| (v as i32 - self.frame.border as i32) * UNIT + UNIT / 2)
    }

    /// Where a place is, from the corner of the tile. The middle of the column if there is none.
    fn node(&self, spot: u32, at: [usize; 2]) -> [i32; 2] {
        let middle = self.middle(at);
        if spot == NONE {
            return middle;
        }
        let aside = self.room.aside[spot as usize];
        [0, 1].map(|i| middle[i] + i32::from(aside[i]))
    }

    /// A place of the tile as one of the field, in metres.
    fn metres(&self, at: [i32; 2]) -> Vec2 {
        let border = self.frame.border as i32 * UNIT;
        let [x, z] = at.map(|v| (v + border) as f32 * (self.field.cell / UNIT as f32));
        Vec2::new(x, z)
    }

    fn height(&self, spot: u32, at: [usize; 2], point: [i32; 2]) -> f32 {
        let spot = &self.field.spots[spot as usize];
        let middle = self.middle(at);
        let scale = self.field.cell / UNIT as f32;
        spot.y
            + spot.rise[0] * (point[0] - middle[0]) as f32 * scale
            + spot.rise[1] * (point[1] - middle[1]) as f32 * scale
    }

    /// Where the outline crosses the line from a place to the next column on one side.
    fn side_point(&self, spot: u32, at: [usize; 2], side: usize, other: u32) -> Point {
        let point = if other == 0 {
            self.wall_point(spot, at, side)
        } else {
            let beside = self.link(spot, side);
            let (a, b) = (self.node(spot, at), self.node(beside, moved(at, side)));
            [0, 1].map(|i| (a[i] + b[i]).div_euclid(2))
        };
        Point {
            at: point,
            y: self.height(spot, at, point),
            other,
        }
    }

    fn wall_point(&self, spot: u32, at: [usize; 2], side: usize) -> [i32; 2] {
        let beside = self.link(spot, side);
        // What is closest there may be known only to the places next to these.
        let (left, right) = ((side + 3) % 4, (side + 1) % 4);
        let near = [
            spot,
            beside,
            self.link(spot, left),
            self.link(spot, right),
            self.link(beside, left),
            self.link(beside, right),
        ];
        let ends = (self.node(spot, at), self.node(beside, moved(at, side)));
        let mut share = self.reach(&near, ends);
        // An agent that is hardly wider than a column can stand on both sides of a step.
        if self.frame.radius < self.field.cell {
            share = share.min(0.5 - OFF_BORDER);
        }
        let far = self.frame.cells as i32 * UNIT;
        along(ends, share).map(|v| v.clamp(2, far - 2))
    }

    /// Which share of the way from one place to another has room for the agent, going by what is
    /// closest to `spots`.
    fn reach(&self, spots: &[u32], (from, to): ([i32; 2], [i32; 2])) -> f32 {
        let (from, to) = (self.metres(from), self.metres(to));
        let way = to - from;
        let room = |share: f32| self.room.from(spots, from + way * share).0 - self.frame.radius;
        let (mut near, mut far) = (0.0f32, 1.0f32);
        let (mut has, mut lacks) = (room(near).max(0.0), room(far));
        if lacks >= 0.0 {
            // Something thinner than the radius would let one see. The side of the column, then.
            return 0.5;
        }
        // False position with the Illinois rule: the room falls about evenly.
        let mut kept = 0;
        for _ in 0..6 {
            let share = near + (far - near) * has / (has - lacks);
            let found = room(share);
            if found.abs() < 2.0e-4 {
                return share;
            }
            if found >= 0.0 {
                near = share;
                has = found;
                if kept == 1 {
                    lacks *= 0.5;
                }
                kept = 1;
            } else {
                far = share;
                lacks = found;
                if kept == -1 {
                    has *= 0.5;
                }
                kept = -1;
            }
        }
        near
    }

    /// Where three or more regions meet, or a line between two ends at a wall. `around` are the
    /// four places there, beginning with the one at `at` and that beside it on `side`. Whichever
    /// of them asks, the answer is the same.
    fn joint(&self, around: [u32; 4], labels: [u32; 4], at: [usize; 2], side: usize) -> Point {
        let turn = (side + 1) % 4;
        let columns = [
            at,
            moved(at, side),
            moved(moved(at, side), turn),
            moved(at, turn),
        ];
        // The side of each on which the next one is, and the one before.
        let ahead = [side, turn, (side + 2) % 4, (side + 3) % 4];
        let (cx, cz) = CORNERS[side];
        let corner = [at[0] + cx, at[1] + cz];
        let tile = corner.map(|v| (v as i32 - self.frame.border as i32) * UNIT);
        let ends = |v: i32| v == 0 || v == self.frame.cells as i32 * UNIT;
        let is_out = |label: u32| label >= OUTSIDE;
        let point = if ends(tile[0]) && ends(tile[1]) && labels.iter().any(|&l| is_out(l)) {
            tile
        } else if labels.iter().any(|&l| is_out(l)) {
            // On the border. Two of the four are on each side of it; one pair can be crossed.
            let line = usize::from(!ends(tile[0]));
            let mut point = tile;
            for i in 0..4 {
                let j = (i + 1) % 4;
                let crosses =
                    is_out(labels[i]) != is_out(labels[j]) && labels[i] != 0 && labels[j] != 0;
                let (k, l) = ((i + 2) % 4, (i + 3) % 4);
                if crosses
                    && columns[i][1 - line] == columns[j][1 - line]
                    && (labels[k] == 0 || labels[l] == 0)
                {
                    let nodes =
                        [0, 1, 2, 3].map(|n| self.node(around[(i + n) % 4], columns[(i + n) % 4]));
                    let spots = [0, 1, 2, 3].map(|n| around[(i + n) % 4]);
                    point[1 - line] = self.border_point(spots, nodes, tile[line], line);
                }
            }
            point
        } else {
            let (mut sum, mut count) = ([0i32; 2], 0);
            for i in 0..4 {
                let j = (i + 1) % 4;
                let (from, towards) = match (labels[i], labels[j]) {
                    (0, 0) => continue,
                    (_, 0) => (i, ahead[i]),
                    (0, _) => (j, (ahead[i] + 2) % 4),
                    _ => continue,
                };
                let one = self.wall_point(around[from], columns[from], towards);
                sum = [sum[0] + one[0], sum[1] + one[1]];
                count += 1;
            }
            if count == 0 {
                tile
            } else {
                sum.map(|v| v.div_euclid(count))
            }
        };
        Point {
            at: point,
            y: self.height(around[0], at, point),
            other: JOINT,
        }
    }

    /// How far along the border the ground can be crossed: from between the first two of four
    /// places, which are on both sides of it, towards between the two others. Both tiles see the
    /// same places and get the same answer.
    fn border_point(&self, spots: [u32; 4], nodes: [[i32; 2]; 4], border: i32, line: usize) -> i32 {
        let along_it = |i: usize, j: usize| {
            let mut at = [border; 2];
            at[1 - line] = (nodes[i][1 - line] + nodes[j][1 - line]).div_euclid(2);
            at
        };
        let ends = (along_it(0, 1), along_it(3, 2));
        let (from, to) = (self.metres(ends.0), self.metres(ends.1));
        let room = |share: f32| self.room.from(&spots, from.lerp(to, share)).0 - self.frame.radius;
        let (mut near, mut far) = (0.0f32, 1.0f32);
        for _ in 0..8 {
            let share = 0.5 * (near + far);
            if room(share) >= 0.0 {
                near = share;
            } else {
                far = share;
            }
        }
        along(ends, near)[1 - line]
    }
}

/// A share of the way between two places, but at neither of them, so that no two lines meet
/// there.
fn along((from, to): ([i32; 2], [i32; 2]), share: f32) -> [i32; 2] {
    let share = share.clamp(OFF_BORDER, 1.0 - OFF_BORDER);
    [0, 1].map(|i| from[i] + ((to[i] - from[i]) as f32 * share).round() as i32)
}

fn moved(at: [usize; 2], side: usize) -> [usize; 2] {
    let (dx, dz) = SIDES[side];
    [
        at[0].wrapping_add_signed(dx as isize),
        at[1].wrapping_add_signed(dz as isize),
    ]
}

/// A point of a loop that is kept, and the straight line that goes on from there.
#[derive(Clone, Copy)]
struct Kept {
    index: usize,
    /// Whether it cannot be moved.
    firm: bool,
    /// Whether the line runs along a wall.
    wall: bool,
}

/// Straight lines instead of all the points of a loop. A piece of outline that two regions share
/// comes out the same for both, whichever way they run along it.
fn simplify(line: &[Point], frame: &Frame, fixed: &Fixed) -> Vec<Corner> {
    let count = line.len();
    let mut kept = Vec::new();
    if let Some(first) = line.iter().position(|point| point.other == JOINT) {
        let mut begin = first;
        loop {
            let mut end = begin + 1;
            while line[end % count].other != JOINT {
                end += 1;
            }
            straighten(line, begin, end, frame, fixed, &mut kept);
            begin = end % count;
            if begin == first {
                break;
            }
        }
    } else {
        // From one corner to the one opposite, and back.
        let by_place = |&i: &usize| line[i].at;
        let least = (0..count).min_by_key(by_place).unwrap_or(0);
        let most = (0..count).max_by_key(by_place).unwrap_or(0);
        for (from, to) in [(least, most), (most, least)] {
            let to = if to > from { to } else { to + count };
            straighten(line, from, to, frame, fixed, &mut kept);
        }
    }
    drop_spare(line, frame, &mut kept);
    let mut corners = push_out(line, frame, &kept);
    corners.dedup_by(|b, a| a.at == b.at);
    while corners.len() > 1 && corners[0].at == corners[corners.len() - 1].at {
        corners.pop();
    }
    corners
}

/// How far the points between two others are off the straight line between those, on its left and
/// on its right, and which is the worst of them measured in `limits`, if that is over 1.
fn strays(
    line: &[Point],
    from: usize,
    to: usize,
    limits: [f32; 2],
    forward: bool,
) -> ([f32; 2], Option<usize>) {
    let count = line.len();
    let (a, b) = (line[from % count].at, line[to % count].at);
    let off = |from: [i32; 2], to: [i32; 2]| [0, 1].map(|i| (to[i] - from[i]) as f32);
    let way = off(a, b);
    let square = |v: [f32; 2]| v[0] * v[0] + v[1] * v[1];
    let length = square(way).sqrt();
    let mut most = [0.0f32; 2];
    let mut worst = (1.0f32, None);
    for step in from + 1..to {
        let i = if forward { step } else { to + from - step };
        let at = line[i % count].at;
        let past = off(a, at);
        let along = past[0] * way[0] + past[1] * way[1];
        let side = way[0] * past[1] - way[1] * past[0];
        let away = if along <= 0.0 || length == 0.0 {
            square(past).sqrt()
        } else if along >= length * length {
            square(off(b, at)).sqrt()
        } else {
            side.abs() / length
        };
        let hand = usize::from(side <= 0.0);
        most[hand] = most[hand].max(away);
        let share = away / limits[hand];
        if share > worst.0 {
            worst = (share, Some(i));
        }
    }
    (most, worst.1)
}

/// How far a line along a wall can be off the points between its ends. A point on the left of it
/// means that it runs through what is in the way. Then the whole line is pushed out later, if its
/// ends can be.
fn wall_limits(from: &Kept, to: &Kept, frame: &Frame) -> [f32; 2] {
    let into = if from.firm || to.firm {
        frame.into
    } else {
        frame.cut
    };
    [into, frame.off]
}

/// Adds the points of one piece of a loop that are kept, without its last one (Douglas and
/// Peucker 1973).
fn straighten(
    line: &[Point],
    begin: usize,
    end: usize,
    frame: &Frame,
    fixed: &Fixed,
    kept: &mut Vec<Kept>,
) {
    let count = line.len();
    let at = |i: usize| line[i % count].at;
    let other = if end - begin > 1 {
        line[(begin + 1) % count].other
    } else {
        JOINT
    };
    let wall = other == 0;
    let new = |index: usize| Kept {
        index,
        firm: line[index % count].other == JOINT || fixed.contains(&at(index)),
        wall,
    };
    let first = kept.len();
    kept.push(new(begin));
    if other >= OUTSIDE {
        return;
    }
    if !fixed.is_empty() {
        let inner = (begin + 1..end).map(new);
        kept.extend(inner.filter(|kept| kept.firm));
    }
    let forward = (at(begin), at(begin + 1)) <= (at(end), at(end - 1));
    let mut open = Vec::new();
    for i in first..kept.len() {
        let next = kept.get(i + 1).copied();
        open.push((kept[i], next.unwrap_or_else(|| new(end))));
    }
    while let Some((from, to)) = open.pop() {
        let limits = if wall {
            wall_limits(&from, &to, frame)
        } else {
            [frame.between; 2]
        };
        if let (_, Some(worst)) = strays(line, from.index, to.index, limits, forward) {
            let worst = new(worst);
            kept.push(worst);
            open.push((from, worst));
            open.push((worst, to));
        }
    }
    kept[first..].sort_unstable_by_key(|kept| kept.index);
}

/// Leaves out points along walls that were only kept because a piece had to begin somewhere.
fn drop_spare(line: &[Point], frame: &Frame, kept: &mut Vec<Kept>) {
    let count = line.len();
    let mut i = 0;
    while i < kept.len() && kept.len() > 3 {
        let before = kept[(i + kept.len() - 1) % kept.len()];
        let after = kept[(i + 1) % kept.len()];
        if before.wall && kept[i].wall && !kept[i].firm {
            let from = before.index % count;
            let to = from + (after.index + count - from) % count;
            let limits = wall_limits(&before, &after, frame);
            if strays(line, from, to, limits, true).1.is_none() {
                kept.remove(i);
                continue;
            }
        }
        i += 1;
    }
}

/// Where a straight line runs, and its direction with a length of 1.
type Line = (Vec2, Vec2);

fn line_between(from: Vec2, to: Vec2) -> Option<Line> {
    let way = to - from;
    let length = way.length();
    (length > 0.0).then(|| (from, way / length))
}

/// The line along the wall between two points that are kept. Those two are often on the round of
/// a corner, so it goes by two others that are well between them. It keeps out of what is in the
/// way but for `into`.
fn along_wall(line: &[Point], from: usize, to: usize, frame: &Frame) -> Option<Line> {
    let count = line.len();
    let at = |i: usize| {
        let [x, z] = line[i % count].at;
        Vec2::new(x as f32, z as f32)
    };
    // How far the points are off it, at most, on its left and on its right.
    let off = |(start, way): Line| {
        let mut most = [0.0f32; 2];
        for i in from..=to {
            let side = cross(way, at(i) - start);
            most[0] = most[0].max(side);
            most[1] = most[1].max(-side);
        }
        most
    };
    let inner = to - from - 1;
    let fitted = if inner >= 4 {
        let quarter = inner / 4;
        line_between(at(from + 1 + quarter), at(to - 1 - quarter))
            .map(|line| (line, off(line)))
            .filter(|(_, [left, right])| *left <= frame.cut && *right <= frame.off)
    } else {
        None
    };
    let ((start, way), [left, _]) = match fitted {
        Some(fitted) => fitted,
        None => {
            let line = line_between(at(from), at(to))?;
            (line, off(line))
        }
    };
    let out = (left - frame.into).max(0.0);
    Some((start + Vec2::new(-way.y, way.x) * out, way))
}

/// The corners of a loop: where the lines along its walls cross.
fn push_out(line: &[Point], frame: &Frame, kept: &[Kept]) -> Vec<Corner> {
    let count = line.len();
    let ends = |i: usize| {
        let next = kept[(i + 1) % kept.len()].index % count;
        let from = kept[i].index % count;
        (from, from + (next + count - from) % count)
    };
    // What each line can be moved to, and what is furthest from it.
    let lines: Vec<(Option<Line>, Option<[i32; 2]>)> = (0..kept.len())
        .map(|i| {
            let (from, to) = ends(i);
            if to - from < 2 {
                return (None, None);
            }
            let (_, worst) = strays(line, from, to, [1.0; 2], true);
            let free = kept[i].wall && !kept[i].firm && !kept[(i + 1) % kept.len()].firm;
            let along = free.then(|| along_wall(line, from, to, frame));
            (along.flatten(), worst.map(|i| line[i % count].at))
        })
        .collect();
    let far = (frame.cells as i32 * UNIT - 2) as f32;
    let corner = |i: usize| {
        let point = &line[kept[i].index % count];
        let before = (i + kept.len() - 1) % kept.len();
        let mut corner = Corner {
            at: point.at,
            y: point.y,
            moved: false,
            source: point.at,
            inner: lines[i].1,
        };
        if kept[i].firm {
            return corner;
        }
        let source = Vec2::new(point.at[0] as f32, point.at[1] as f32);
        let onto = |&(start, way): &Line| start + way * (source - start).dot(way);
        let place = match (&lines[before].0, &lines[i].0) {
            (None, None) => return corner,
            (Some(one), None) | (None, Some(one)) => onto(one),
            (Some(one), Some(two)) => {
                let turns = cross(one.1, two.1);
                let crossing = one.0 + one.1 * (cross(two.0 - one.0, two.1) / turns);
                let near = crossing.distance(source) <= 1.5 * UNIT as f32;
                if turns.abs() > 0.1 && near {
                    crossing
                } else {
                    (onto(one) + onto(two)) * 0.5
                }
            }
        };
        corner.at = [place.x, place.y].map(|v| v.clamp(2.0, far).round() as i32);
        corner.moved = corner.at != point.at;
        corner
    };
    (0..kept.len()).map(corner).collect()
}
