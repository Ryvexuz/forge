//! From the outlines of the ground to convex polygons, and the finer triangles that follow the
//! height of the ground within them.
//!
//! Each region is cut into triangles that keep to its outlines, and those are joined over their
//! longest edges as long as they stay convex (Hertel and Mehlhorn 1983). A polygon that is not
//! flat gets points where it is furthest from the ground, the worst first, until it is close
//! enough everywhere (Garland and Heckbert 1995).

use foundation::vec::Vec3;

use crate::field::{Field, SIDES};
use crate::net::{AROUND, Hit, NONE, Net, turn};
use crate::outline::{Corner, Fixed, Frame, Outlines, UNIT};
use crate::tile::{BORDER, Detail, MAX_CORNERS, NO_NEIGHBOR, Poly, TOGETHER, TileData};

/// How the heights have to follow the ground.
#[derive(Clone, Copy)]
pub(crate) struct Relief {
    /// How far the surface may be from the ground, in metres.
    pub error: f32,
    /// About how far apart the points for that can get, in metres. 0 for no points.
    pub spacing: f32,
    /// How far apart the heights of two sides of an edge can be.
    pub step: f32,
    /// Ground that is further than this above or below is another floor.
    pub floor: f32,
}

/// A polygon with corners in [`UNIT`]s of the tile.
struct Shape {
    region: usize,
    corners: Vec<u32>,
}

/// The surface of a tile whose low corner is at `origin`.
pub(crate) fn surface(
    field: &Field,
    outlines: &Outlines,
    frame: &Frame,
    relief: &Relief,
    origin: [f32; 2],
) -> Result<TileData, String> {
    let mut fixed = Fixed::new();
    let mut net = Net::default();
    let (regions, shapes) = loop {
        let regions = outlines.simplified(frame, &fixed);
        let mut wrong = Vec::new();
        let mut shapes = Vec::new();
        let mut crossed = false;
        for (region, (_, loops)) in regions.iter().enumerate() {
            crossed |= cut(&mut net, region, loops, &mut shapes, &mut wrong);
        }
        if !crossed {
            break (regions, shapes);
        }
        // Where two lines cross because they were made too simple, they are made finer.
        let before = fixed.len();
        fixed.extend(wrong);
        if fixed.len() == before {
            return Err("the outline of the ground crosses itself".into());
        }
    };
    if shapes.len() >= usize::from(BORDER) {
        return Err("too many polygons in one tile".into());
    }
    let mut corners: Vec<Vec<Corner>> = Vec::with_capacity(regions.len());
    let mut names = Vec::with_capacity(regions.len());
    for (region, loops) in regions {
        names.push(region);
        corners.push(loops.into_iter().flatten().collect());
    }
    let scale = field.cell / UNIT as f32;
    let place = |at: [i32; 2], y: f32| {
        let [x, z] = [0, 1].map(|i| origin[i] + at[i] as f32 * scale);
        Vec3::new(x, y, z)
    };
    let mut data = TileData::default();
    let places = outlines.places(field, frame);
    let mut ground = Ground::new(field, frame, relief, scale);
    let (mut triangles, mut all) = (Vec::new(), Vec::new());
    let (mut from, mut base) = (0, 0);
    for (index, shape) in shapes.iter().enumerate() {
        if index == 0 || shapes[index - 1].region != shape.region {
            let region = names[shape.region];
            from += places[from..].partition_point(|&(other, ..)| other < region);
            let count = places[from..].partition_point(|&(other, ..)| other == region);
            ground.enter(&places[from..from + count]);
            base = data.vertices.len();
            for corner in &mut corners[shape.region] {
                if corner.moved {
                    corner.y = ground.height(corner.at, corner.y).unwrap_or(corner.y);
                }
                data.vertices.push(place(corner.at, corner.y));
            }
            if data.vertices.len() > usize::from(u16::MAX) {
                return Err("too many corners in one tile".into());
            }
        }
        let mut poly = Poly {
            corners: [0; MAX_CORNERS],
            neighbors: [NO_NEIGHBOR; MAX_CORNERS],
            count: shape.corners.len() as u8,
            area: ground.area,
        };
        for (to, &corner) in poly.corners.iter_mut().zip(&shape.corners) {
            *to = (base + corner as usize) as u16;
        }
        data.polys.push(poly);
        let outline: Vec<([i32; 2], f32)> = shape
            .corners
            .iter()
            .map(|&corner| {
                let corner = &corners[shape.region][corner as usize];
                (corner.at, corner.y)
            })
            .collect();
        triangles.clear();
        ground.follow(&mut net, &outline, &mut triangles);
        data.details.push(Detail {
            first: all.len() as u32,
            count: triangles.len() as u32,
        });
        if triangles.len() > TOGETHER {
            by_place(&mut triangles);
        }
        let places = triangles.iter();
        all.extend(places.map(|triangle| triangle.map(|(at, y)| place(at, y))));
    }
    data.follow(&all)?;
    join(&mut data, &shapes, &corners, frame, relief);
    Ok(data)
}

/// Puts triangles that are close to each other one after the other: halves them along the longer
/// side of where they lie, over and over.
fn by_place(triangles: &mut [Triangle]) {
    if triangles.len() <= TOGETHER / 2 {
        return;
    }
    let middle =
        |triangle: &Triangle, axis: usize| -> i32 { triangle.iter().map(|(at, _)| at[axis]).sum() };
    let wide = |axis: usize| {
        let all = triangles.iter().map(|triangle| middle(triangle, axis));
        all.clone().max().unwrap_or(0) - all.min().unwrap_or(0)
    };
    let axis = usize::from(wide(1) > wide(0));
    // Those that are level stay in their order.
    triangles.sort_by_key(|triangle| middle(triangle, axis));
    let (low, high) = triangles.split_at_mut(triangles.len() / 2);
    by_place(low);
    by_place(high);
}

/// Cuts one region into convex polygons. If lines cross, says so and adds the points that
/// would keep them apart to `wrong`.
fn cut(
    net: &mut Net,
    region: usize,
    loops: &[Vec<Corner>],
    shapes: &mut Vec<Shape>,
    wrong: &mut Vec<[i32; 2]>,
) -> bool {
    let corners: Vec<&Corner> = loops.iter().flatten().collect();
    // From each corner to the one after it, and to the one before.
    let mut after = Vec::with_capacity(corners.len());
    let mut before = Vec::with_capacity(corners.len());
    for line in loops {
        let (first, count) = (after.len(), line.len());
        for i in 0..count {
            after.push(first + (i + 1) % count);
            before.push(first + (i + count - 1) % count);
        }
    }
    let (low, high) = corners
        .iter()
        .fold(([i32::MAX; 2], [i32::MIN; 2]), |(low, high), corner| {
            let at = corner.at;
            (
                [low[0].min(at[0]), low[1].min(at[1])],
                [high[0].max(at[0]), high[1].max(at[1])],
            )
        });
    let mut crossed = false;
    if corners.len() == 3 && turn(corners[0].at, corners[1].at, corners[2].at) > 0 {
        let corners = vec![0, 1, 2];
        shapes.push(Shape { region, corners });
        return false;
    }
    net.begin(low, high);
    let firm = |corner: usize, wrong: &mut Vec<[i32; 2]>| {
        if corners[corner].moved {
            wrong.push(corners[corner].source);
        }
    };
    // Makes the line from a corner finer, or both lines at one.
    let refine = |corner: usize, wrong: &mut Vec<[i32; 2]>| {
        firm(corner, wrong);
        firm(after[corner], wrong);
        wrong.extend(corners[corner].inner);
    };
    let touches = |corner: usize, wrong: &mut Vec<[i32; 2]>| {
        refine(corner, wrong);
        refine(before[corner], wrong);
    };
    for (index, corner) in corners.iter().enumerate() {
        let point = net.add(corner.at) - AROUND;
        if point as usize != index {
            touches(index, wrong);
            touches(point as usize, wrong);
            return true;
        }
    }
    for (index, &next) in after.iter().enumerate() {
        let hit = net.draw(index as u32 + AROUND, next as u32 + AROUND, index as u32);
        match hit {
            Ok(()) => {}
            Err(Hit::Line(other)) => {
                refine(index, wrong);
                refine(other as usize, wrong);
                crossed = true;
            }
            Err(Hit::Point(point)) => {
                refine(index, wrong);
                touches((point - AROUND) as usize, wrong);
                crossed = true;
            }
        }
    }
    if crossed {
        return true;
    }
    merge(net, region, &after, shapes);
    false
}

/// Joins the triangles that are inside the outlines to convex polygons.
fn merge(net: &Net, region: usize, after: &[usize], shapes: &mut Vec<Shape>) {
    // The ground is on the left of each line. From there over all edges that are no line.
    let mut shape = vec![NONE; net.tris.len()];
    let mut all: Vec<Shape> = Vec::new();
    let mut open = Vec::new();
    for (index, tri) in net.tris.iter().enumerate() {
        let is_in = (0..3).any(|i| {
            tri.line[i] != NONE && {
                let line = tri.line[i] as usize;
                tri.corners[i] == line as u32 + AROUND
                    && tri.corners[(i + 1) % 3] == after[line] as u32 + AROUND
            }
        });
        if is_in {
            open.push(index as u32);
        }
    }
    // By length, then by place: the edges over which two triangles can be joined.
    let mut edges = Vec::new();
    while let Some(index) = open.pop() {
        if shape[index as usize] != NONE {
            continue;
        }
        shape[index as usize] = all.len() as u32;
        let tri = &net.tris[index as usize];
        all.push(Shape {
            region,
            corners: tri.corners.map(|corner| corner - AROUND).to_vec(),
        });
        for i in 0..3 {
            if tri.line[i] == NONE && tri.beside[i] != NONE {
                open.push(tri.beside[i]);
                let (a, b) = (tri.corners[i], tri.corners[(i + 1) % 3]);
                if a < b {
                    let (p, q) = (net.points[a as usize], net.points[b as usize]);
                    let across = [0, 1].map(|i| i64::from(p[i] - q[i]));
                    let length = across[0] * across[0] + across[1] * across[1];
                    edges.push((-length, a - AROUND, b - AROUND, index, tri.beside[i]));
                }
            }
        }
    }
    edges.sort_unstable();
    let at = |corner: u32| net.points[(corner + AROUND) as usize];
    let mut name: Vec<u32> = (0..all.len() as u32).collect();
    let find = |name: &[u32], mut index: u32| {
        while name[index as usize] != index {
            index = name[index as usize];
        }
        index
    };
    for (_, a, b, one, two) in edges {
        let one = find(&name, shape[one as usize]);
        let two = find(&name, shape[two as usize]);
        let (left, right) = (&all[one as usize].corners, &all[two as usize].corners);
        let count = left.len() + right.len() - 2;
        if count > MAX_CORNERS || one == two {
            continue;
        }
        let place = |corners: &[u32], corner| corners.iter().position(|&c| c == corner);
        let (Some(i), Some(j)) = (place(left, b), place(right, a)) else {
            continue;
        };
        // From `b` around the one to `a`, and from there around the other back.
        let mut joined = Vec::with_capacity(count);
        joined.extend((0..left.len() - 1).map(|k| left[(i + k) % left.len()]));
        joined.extend((0..right.len() - 1).map(|k| right[(j + k) % right.len()]));
        let bulges = |k: usize| {
            let corner = |k: usize| at(joined[k % count]);
            turn(corner(k + count - 1), corner(k), corner(k + 1)) >= 0
        };
        if bulges(0) && bulges(left.len() - 1) {
            all[one as usize].corners = joined;
            all[two as usize].corners.clear();
            name[two as usize] = one;
        }
    }
    shapes.extend(all.into_iter().filter(|shape| !shape.corners.is_empty()));
}

/// Finds what is behind each edge of each polygon.
fn join(
    data: &mut TileData,
    shapes: &[Shape],
    corners: &[Vec<Corner>],
    frame: &Frame,
    relief: &Relief,
) {
    let far = frame.cells as i32 * UNIT;
    let mut edges = Vec::new();
    for (index, shape) in shapes.iter().enumerate() {
        let corners = &corners[shape.region];
        for (edge, &from) in shape.corners.iter().enumerate() {
            let to = shape.corners[(edge + 1) % shape.corners.len()];
            let (a, b) = (&corners[from as usize], &corners[to as usize]);
            let on = |i: usize, value: i32| a.at[i] == value && b.at[i] == value;
            let side = [on(0, 0), on(1, far), on(0, far), on(1, 0)];
            if let Some(side) = side.iter().position(|&on| on) {
                data.polys[index].neighbors[edge] = BORDER | side as u16;
            } else {
                edges.push((a.at, b.at, index, edge, 0.5 * (a.y + b.y)));
            }
        }
    }
    edges.sort_unstable_by_key(|&(a, b, index, edge, _)| (a, b, index, edge));
    for &(a, b, index, edge, y) in &edges {
        let first = edges.partition_point(|&(c, d, ..)| (c, d) < (b, a));
        let mut best = (relief.step, NO_NEIGHBOR);
        for &(c, d, other, _, height) in &edges[first..] {
            if (c, d) != (b, a) {
                break;
            }
            let off = (height - y).abs();
            if off <= best.0 && other != index {
                best = (off, other as u16);
            }
        }
        data.polys[index].neighbors[edge] = best.1;
    }
}

type Point = ([i32; 2], f32);
type Triangle = [Point; 3];

/// A place where the height of the ground is known.
#[derive(Clone, Copy)]
struct Sample {
    at: [i32; 2],
    y: f32,
    /// From where to where the surface can be there: next to a step also half way over it,
    /// so that it needs no row of points along each side.
    range: [f32; 2],
    off: f32,
}

impl Sample {
    fn off(&self, y: f32) -> f32 {
        (self.range[0] - y).max(y - self.range[1]).max(0.0)
    }
}

/// The ground of one region.
struct Ground<'a> {
    field: &'a Field,
    relief: &'a Relief,
    cells: usize,
    /// Metres in a unit.
    scale: f32,
    area: u8,
    /// By column of the tile: the place there of this region.
    spots: Vec<u32>,
    /// What has to be emptied for the next region.
    used: Vec<u32>,
    samples: Vec<Sample>,
    /// By triangle of the net: its samples, and how far off the worst of them is.
    within: Vec<(f32, Vec<Sample>)>,
}

impl<'a> Ground<'a> {
    fn new(field: &'a Field, frame: &Frame, relief: &'a Relief, scale: f32) -> Self {
        Self {
            field,
            relief,
            cells: frame.cells,
            scale,
            area: 0,
            spots: vec![NONE; frame.cells * frame.cells],
            used: Vec::new(),
            samples: Vec::new(),
            within: Vec::new(),
        }
    }

    fn enter(&mut self, places: &[(u32, u32, u32)]) {
        for column in self.used.drain(..) {
            self.spots[column as usize] = NONE;
        }
        for &(_, column, spot) in places {
            self.spots[column as usize] = spot;
            self.used.push(column);
        }
        let first = places.first().map(|&(.., spot)| spot);
        self.area = first.map_or(0, |spot| self.field.spots[spot as usize].area - 1);
    }

    /// Height of the ground at a place in the region or on its outline, where it is about `near`.
    ///
    /// The ground beside a platform can be of one region with it. Just outside the region the
    /// platform may then be closer than the ground.
    fn height(&self, at: [i32; 2], near: f32) -> Option<f32> {
        let last = self.cells as i32 - 1;
        let own = at.map(|v| v.div_euclid(UNIT).clamp(0, last));
        let height = |x: i32, z: i32| {
            let spot = self.spots[z as usize * self.cells + x as usize];
            (spot != NONE).then(|| {
                let spot = &self.field.spots[spot as usize];
                let off = [at[0] - x * UNIT - UNIT / 2, at[1] - z * UNIT - UNIT / 2];
                let y = spot.y
                    + (spot.rise[0] * off[0] as f32 + spot.rise[1] * off[1] as f32) * self.scale;
                (off[0] * off[0] + off[1] * off[1], y)
            })
        };
        if let Some((_, y)) = height(own[0], own[1]) {
            return Some(y);
        }
        let mut best: Option<(i32, f32)> = None;
        for z in (own[1] - 1).max(0)..=(own[1] + 1).min(last) {
            for x in (own[0] - 1).max(0)..=(own[0] + 1).min(last) {
                if let Some(found) = height(x, z)
                    && (found.1 - near).abs() <= self.relief.floor
                    && best.is_none_or(|(away, _)| found.0 < away)
                {
                    best = Some(found);
                }
            }
        }
        best.map(|(_, y)| y)
    }

    /// Triangles over a convex polygon that are nowhere too far from the ground.
    fn follow(&mut self, net: &mut Net, outline: &[Point], triangles: &mut Vec<[Point; 3]>) {
        let mut around = Vec::with_capacity(outline.len() + 8);
        for (i, &from) in outline.iter().enumerate() {
            let to = outline[(i + 1) % outline.len()];
            around.push(from);
            if self.relief.spacing <= 0.0 {
                continue;
            }
            // The same whichever of the two polygons at the edge asks.
            let begun = around.len();
            if from.0 <= to.0 {
                self.split(from, to, 0, &mut around);
            } else {
                self.split(to, from, 0, &mut around);
                around[begun..].reverse();
            }
        }
        self.sample(outline);
        let fan = (1..outline.len() - 1).map(|i| [outline[0], outline[i], outline[i + 1]]);
        let fan = fan.filter(|&[a, b, c]| turn(a.0, b.0, c.0) > 0);
        if self.relief.spacing <= 0.0 || (around.len() == outline.len() && self.fits(fan.clone())) {
            triangles.extend(fan);
            return;
        }
        self.refine(net, &around, triangles);
    }

    /// Whether triangles that all begin at one corner of a polygon are close enough to the ground.
    fn fits(&self, fan: impl Iterator<Item = [Point; 3]>) -> bool {
        let planes: Vec<([Point; 3], Plane)> = fan.map(|of| (of, Plane::new(&of))).collect();
        self.samples.iter().all(|sample| {
            let over = |(of, _): &&([Point; 3], Plane)| turn(of[0].0, of[2].0, sample.at) <= 0;
            let found = planes.iter().find(over).or(planes.last());
            found.is_none_or(|(_, plane)| sample.off(plane.at(sample.at)) <= self.relief.error)
        })
    }

    /// Adds points between two on an edge where the line between them is too far from the
    /// ground.
    fn split(&self, a: Point, b: Point, depth: u32, points: &mut Vec<Point>) {
        let way = [b.0[0] - a.0[0], b.0[1] - a.0[1]];
        let steps = way[0].abs().max(way[1].abs()) / UNIT;
        let mut worst = (self.relief.error, None);
        for step in 1..steps {
            let t = step as f32 / steps as f32;
            let at = [0, 1]
                .map(|i| a.0[i] + (i64::from(way[i]) * i64::from(step) / i64::from(steps)) as i32);
            let line = a.1 + (b.1 - a.1) * t;
            let Some(y) = self.height(at, line) else {
                continue;
            };
            let off = (line - y).abs();
            if off > worst.0 {
                worst = (off, Some((at, y)));
            }
        }
        if let (_, Some(middle)) = worst
            && depth < 12
        {
            self.split(a, middle, depth + 1, points);
            points.push(middle);
            self.split(middle, b, depth + 1, points);
        }
    }

    /// The height of a place, and half the way to those around it to which there is a step.
    fn steps_at(&self, spot: u32) -> [f32; 2] {
        let spots = &self.field.spots;
        let from = &spots[spot as usize];
        let half = 0.5 * self.field.cell;
        let mut range = [from.y; 2];
        for (side, link) in from.links.into_iter().enumerate() {
            if link == NONE {
                continue;
            }
            let to = &spots[link as usize];
            let (dx, dz) = SIDES[side];
            let slope = (from.rise[0] + to.rise[0]) * dx as f32 * half
                + (from.rise[1] + to.rise[1]) * dz as f32 * half;
            if (to.y - from.y - slope).abs() > 0.5 * self.relief.error {
                let middle = 0.5 * (from.y + to.y);
                range = [range[0].min(middle), range[1].max(middle)];
            }
        }
        range
    }

    /// Takes the middle of every column in the polygon.
    fn sample(&mut self, outline: &[Point]) {
        self.samples.clear();
        let rows = outline.iter().map(|(at, _)| at[1]);
        let (low, high) = rows.fold((i32::MAX, i32::MIN), |(low, high), z| {
            (low.min(z), high.max(z))
        });
        let half = UNIT / 2;
        // From the first middle that is not before `low` to the last not after `high`.
        let last = self.cells as i32 - 1;
        let first_from = |low: i32| (low - half + UNIT - 1).div_euclid(UNIT).max(0);
        let last_to = |high: i32| (high - half).div_euclid(UNIT).min(last);
        for row in first_from(low)..=last_to(high) {
            let z = row * UNIT + half;
            let (mut left, mut right) = (i32::MIN, i32::MAX);
            for (i, &(a, _)) in outline.iter().enumerate() {
                let b = outline[(i + 1) % outline.len()].0;
                let rise = i64::from(b[1] - a[1]);
                if rise == 0 {
                    continue;
                }
                // Where the row crosses the line, times how much that rises.
                let at = i64::from(a[0]) * rise + i64::from(b[0] - a[0]) * i64::from(z - a[1]);
                if rise > 0 {
                    // The inside is on the left, towards less x.
                    right = right.min(at.div_euclid(rise) as i32);
                } else {
                    left = left.max(-(at.div_euclid(-rise)) as i32);
                }
            }
            if left > right {
                continue;
            }
            for column in first_from(left)..=last_to(right) {
                let spot = self.spots[(row * self.cells as i32 + column) as usize];
                if spot != NONE {
                    let y = self.field.spots[spot as usize].y;
                    self.samples.push(Sample {
                        at: [column * UNIT + half, z],
                        y,
                        range: self.steps_at(spot),
                        off: 0.0,
                    });
                }
            }
        }
    }

    fn refine(&mut self, net: &mut Net, around: &[Point], triangles: &mut Vec<[Point; 3]>) {
        let (low, high) =
            around
                .iter()
                .fold(([i32::MAX; 2], [i32::MIN; 2]), |(low, high), (at, _)| {
                    (
                        [low[0].min(at[0]), low[1].min(at[1])],
                        [high[0].max(at[0]), high[1].max(at[1])],
                    )
                });
        net.begin(low, high);
        let mut heights = vec![f32::NAN; AROUND as usize];
        for &(at, y) in around {
            if net.add(at) as usize == heights.len() {
                heights.push(y);
            }
        }
        let count = heights.len() as u32;
        for i in AROUND..count {
            let next = if i + 1 == count { AROUND } else { i + 1 };
            // Nothing can be in the way on the outline of a convex polygon.
            let _ = net.draw(i, next, i);
        }
        let error = self.relief.error;
        let corners = |net: &Net, heights: &[f32], tri: u32| {
            let corners = net.tris[tri as usize].corners;
            corners.map(|corner| (net.points[corner as usize], heights[corner as usize]))
        };
        let mut samples = std::mem::take(&mut self.samples);
        let mut changed: Vec<u32> = (0..net.tris.len() as u32).collect();
        for (_, within) in &mut self.within {
            within.clear();
        }
        // As many points as there would be at this distance from each other, and some more
        // where the ground is rough.
        let room = self.scale * UNIT as f32 / self.relief.spacing;
        let mut left = (samples.len() as f32 * room * room * 2.0) as usize + 4;
        loop {
            self.within
                .resize(self.within.len().max(net.tris.len()), (0.0, Vec::new()));
            for &tri in &changed {
                samples.append(&mut self.within[tri as usize].1);
                self.within[tri as usize].0 = 0.0;
            }
            for &tri in &changed {
                if samples.is_empty() {
                    break;
                }
                let of = corners(net, &heights, tri);
                let plane = Plane::new(&of);
                let (worst, within) = &mut self.within[tri as usize];
                if of.iter().any(|(_, y)| y.is_nan()) {
                    // One that leads to a corner of the square around everything.
                    continue;
                }
                let mut i = 0;
                while i < samples.len() {
                    if (0..3).any(|k| turn(of[k].0, of[(k + 1) % 3].0, samples[i].at) < 0) {
                        i += 1;
                        continue;
                    }
                    let mut sample = samples.swap_remove(i);
                    sample.off = sample.off(plane.at(sample.at));
                    *worst = worst.max(sample.off);
                    within.push(sample);
                }
            }
            samples.clear();
            let mut worst = (error, None);
            for (tri, (off, _)) in self.within[..net.tris.len()].iter().enumerate() {
                if *off > worst.0 {
                    worst = (*off, Some(tri));
                }
            }
            let Some(tri) = worst.1 else {
                break;
            };
            let within = &self.within[tri].1;
            let Some(sample) = within.iter().copied().find(|sample| sample.off == worst.0) else {
                break;
            };
            if left == 0 {
                break;
            }
            left -= 1;
            if net.add(sample.at) as usize == heights.len() {
                heights.push(sample.y);
            } else {
                self.within[tri].0 = 0.0;
                continue;
            }
            changed.clone_from(&net.changed);
        }
        self.samples = samples;
        for tri in 0..net.tris.len() as u32 {
            let of = corners(net, &heights, tri);
            if of.iter().all(|(_, y)| y.is_finite()) {
                triangles.push(of);
            }
        }
    }
}

/// The height over a triangle.
struct Plane {
    from: [i32; 2],
    level: f32,
    rise: [f32; 2],
}

impl Plane {
    fn new(&[a, b, c]: &[Point; 3]) -> Self {
        let twice = turn(a.0, b.0, c.0) as f32;
        let off = |p: Point| [(p.0[0] - a.0[0]) as f32, (p.0[1] - a.0[1]) as f32];
        let (ab, ac) = (off(b), off(c));
        let (up, over) = (b.1 - a.1, c.1 - a.1);
        Self {
            from: a.0,
            level: a.1,
            rise: [
                (up * ac[1] - over * ab[1]) / twice,
                (over * ab[0] - up * ac[0]) / twice,
            ],
        }
    }

    fn at(&self, at: [i32; 2]) -> f32 {
        let off = [0, 1].map(|i| (at[i] - self.from[i]) as f32);
        self.level + self.rise[0] * off[0] + self.rise[1] * off[1]
    }
}
