//! Models made of simple shapes: walls with doors in them, roofs, posts, steps, boats.
//!
//! Every [`Block`] is an outline that is as thick as it says, with holes, a bevel and a smaller end if
//! wanted. Boxes, wedges, gables, arches and cylinders are all that. Pictures lie on them in metres.

use serde_json::json;

use crate::glb::{File, Of};

/// More than this in one model would be a mistake.
pub const MOST_BLOCKS: usize = 4096;
pub const MOST_POINTS: usize = 256;
const MOST_CORNERS: usize = 2_000_000;

/// Faces of a body that turn by less than this look like one surface: the cosine of 38 degrees.
const CREASE: f32 = 0.788;

/// Closer together than this is the same place. A tenth of a millimetre.
const SAME: f32 = 1e-4;

/// What a surface is called, and what it looks like where nothing else is said in the level.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub name: String,
    /// Without one it is light grey, and bevels are painted so that ready-made materials wear there.
    pub color: Option<[f32; 3]>,
    pub roughness: f32,
    pub metal: f32,
    /// Light that comes out of it.
    pub glow: [f32; 3],
    /// How much one sees through it, from 0 to 1 for the clearest glass.
    pub clear: f32,
}

/// A shape around its middle. It is as thick as `deep` along its Z axis.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Places around it, seen from the front, where X goes to the right and Y up. In metres.
    pub outline: Vec<[f32; 2]>,
    pub holes: Vec<Vec<[f32; 2]>>,
    /// For boats and other bodies: how they are cut at places along Z, from the back to the front, each
    /// with as many points. They take the place of the outline, the holes, `deep`, `narrow` and `bevel`.
    pub sections: Vec<(f32, Vec<[f32; 2]>)>,
    pub deep: f32,
    /// How large the front is, as a part of the back. 0 is a point.
    pub narrow: f32,
    pub bevel: f32,
    /// The sides are one smooth surface, as of a cylinder.
    pub round: bool,
    /// Which of the looks it has.
    pub look: usize,
    /// Its X, Y and Z axis and its middle, in the space of the model.
    pub place: [[f32; 3]; 4],
}

/// A model that was made.
#[derive(Clone, Debug, PartialEq)]
pub struct Built {
    pub glb: Vec<u8>,
    /// The least and the greatest place along each axis.
    pub low: [f32; 3],
    pub high: [f32; 3],
    pub triangles: usize,
}

/// The file with all of the blocks as one thing.
pub fn build(name: &str, looks: &[Look], blocks: &[Block]) -> Result<Built, String> {
    if blocks.is_empty() {
        return Err("a model needs at least one part".to_owned());
    }
    if blocks.len() > MOST_BLOCKS {
        return Err(format!("a model has at most {MOST_BLOCKS} parts"));
    }
    let mut meshes = vec![Mesh::default(); looks.len()];
    for (number, block) in blocks.iter().enumerate() {
        let mesh = meshes.get_mut(block.look);
        let mesh = mesh.ok_or_else(|| format!("part {}: there is no such look", number + 1))?;
        mesh.add(block)
            .map_err(|why| format!("part {}: {why}", number + 1))?;
        if mesh.places.len() > MOST_CORNERS {
            return Err(format!("a model has at most {MOST_CORNERS} corners"));
        }
    }
    let mut file = File::default();
    let mut primitives = Vec::new();
    for (look, mesh) in looks.iter().zip(&meshes) {
        if mesh.corners.is_empty() {
            continue;
        }
        let color = look.color.unwrap_or([0.6, 0.6, 0.6]);
        let mut material = json!({"name": look.name, "pbrMetallicRoughness": {
            "baseColorFactor": [color[0], color[1], color[2], 1.0 - look.clear.clamp(0.0, 1.0)],
            "roughnessFactor": look.roughness, "metallicFactor": look.metal}});
        if look.clear > 0.0 {
            material["alphaMode"] = json!("BLEND");
        }
        let brightest = look.glow.into_iter().fold(0.0, f32::max);
        if brightest > 0.0 {
            // The file keeps colours up to 1, and how bright they are beside that.
            let scale = brightest.max(1.0);
            material["emissiveFactor"] = json!(look.glow.map(|v| v / scale));
            if scale > 1.0 {
                material["extensions"] =
                    json!({"KHR_materials_emissive_strength": {"emissiveStrength": scale}});
            }
        }
        let material = file.push("materials", material);
        let mut attributes = json!({
            "POSITION": file.floats(mesh.places.as_flattened(), Of::Three, true),
            "NORMAL": file.floats(mesh.normals.as_flattened(), Of::Three, true),
            "TEXCOORD_0": file.floats(mesh.uvs.as_flattened(), Of::Two, true)});
        if look.color.is_none() {
            attributes["COLOR_0"] = json!(file.fours(&mesh.paint, true));
        }
        let indices = file.indices(&mesh.corners);
        primitives
            .push(json!({"attributes": attributes, "indices": indices, "material": material}));
    }
    let mesh = file.push("meshes", json!({"name": name, "primitives": primitives}));
    let node = file.push("nodes", json!({"name": name, "mesh": mesh}));
    file.push("scenes", json!({"nodes": [node]}));
    let places = || meshes.iter().flat_map(|mesh| &mesh.places);
    let far = |least: fn(f32, f32) -> f32, from: f32| {
        places().fold([from; 3], |far, place| {
            std::array::from_fn(|k| least(far[k], place[k]))
        })
    };
    Ok(Built {
        low: far(f32::min, f32::INFINITY),
        high: far(f32::max, f32::NEG_INFINITY),
        triangles: meshes.iter().map(|mesh| mesh.corners.len() / 3).sum(),
        glb: file.finish(std::path::Path::new("parts"))?,
    })
}

#[derive(Clone, Default)]
struct Mesh {
    places: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    paint: Vec<[u16; 4]>,
    corners: Vec<u32>,
}

/// Not painted.
const PLAIN: [u16; 4] = [u16::MAX; 4];
/// Less green, where edges are worn.
const WORN: [u16; 4] = [u16::MAX, u16::MAX / 3, u16::MAX, u16::MAX];

impl Mesh {
    fn add(&mut self, block: &Block) -> Result<(), String> {
        if !block.sections.is_empty() {
            return self.body(block);
        }
        let round = clean(&block.outline, true)?;
        let narrow = block.narrow;
        if !(block.deep.is_finite() && block.deep > 0.0) {
            return Err("it is as thick as nothing".to_owned());
        }
        if !(0.0..=16.0).contains(&narrow) {
            return Err("the end is from 0 to 16 times as large".to_owned());
        }
        // A bevel leaves something of each side.
        let shortest = edges(&round).map(length).fold(block.deep, f32::min);
        let bevel = block.bevel.clamp(0.0, shortest * 0.3);
        let (outline, cut) = match bevel > SAME && !block.round {
            true => cut_corners(&round, bevel),
            false => (round.clone(), vec![false; round.len()]),
        };
        if narrow == 0.0 && !block.holes.is_empty() {
            return Err("nothing goes through a point".to_owned());
        }
        let holes = block.holes.iter().map(|hole| clean(hole, false));
        let holes: Vec<Vec<[f32; 2]>> = holes.collect::<Result<_, _>>()?;
        let half = block.deep * 0.5;
        let larger = |points: &[[f32; 2]], by: f32| -> Vec<[f32; 2]> {
            points.iter().map(|p| [p[0] * by, p[1] * by]).collect()
        };
        // The rings around it, from the back to the front, with their distance from the middle.
        let mut rings = vec![(outline.clone(), -half), (larger(&outline, narrow), half)];
        if bevel > SAME {
            let front = &rings[1].0;
            let small = (narrow > 0.0).then(|| inset(front, bevel.min(bevel * narrow)));
            rings.insert(1, (outline.clone(), -half + bevel));
            rings[0].0 = inset(&outline, bevel);
            if let Some(small) = small {
                let front = std::mem::replace(&mut rings[2].0, small);
                rings.insert(2, (front, half - bevel));
            }
        }
        let last = rings.len() - 1;
        for (number, pair) in rings.windows(2).enumerate() {
            let worn = bevel > SAME && (number == 0 || (number == last - 1 && narrow > 0.0));
            self.side(block, [&pair[0], &pair[1]], worn, &cut);
        }
        let (back, front) = (&rings[0], &rings[last]);
        for (ring, forwards) in [(back, false), (front, true)] {
            if ring
                .0
                .iter()
                .all(|p| p[0].abs() < SAME && p[1].abs() < SAME)
            {
                continue;
            }
            let by = if forwards { narrow } else { 1.0 };
            let holes: Vec<_> = holes.iter().map(|hole| larger(hole, by)).collect();
            self.cap(block, ring, &holes, forwards)?;
        }
        for hole in &holes {
            let none = vec![false; hole.len()];
            let ends = [(hole.clone(), -half), (larger(hole, narrow), half)];
            self.side(block, [&ends[0], &ends[1]], false, &none);
        }
        Ok(())
    }

    /// A body through all of its sections. It is smooth where it turns by less than [`CREASE`].
    fn body(&mut self, block: &Block) -> Result<(), String> {
        let count = block.sections[0].1.len();
        let several = 2..=MOST_POINTS;
        if !several.contains(&block.sections.len()) {
            return Err(format!("it has from 2 to {MOST_POINTS} sections"));
        }
        let mut rings = Vec::with_capacity(block.sections.len());
        for (number, (at, points)) in block.sections.iter().enumerate() {
            let wrong = |why: String| format!("section {}: {why}", number + 1);
            if points.len() != count {
                let why = format!("it has {} points and the first has {count}", points.len());
                return Err(wrong(why));
            }
            let after = rings
                .last()
                .is_none_or(|(before, _): &(f32, _)| *at > before + SAME);
            if !(at.is_finite() && at.abs() < 1e4 && after) {
                return Err(wrong(
                    "it should be further along than the one before".to_owned(),
                ));
            }
            // An end may be an edge or a point. Others are outlines like any other.
            let end = number == 0 || number + 1 == block.sections.len();
            let flat = flat(points);
            if !(end
                && flat
                && points
                    .iter()
                    .flatten()
                    .all(|v| v.is_finite() && v.abs() < 1e4))
            {
                clean(points, true).map_err(wrong)?;
            }
            rings.push((*at, points.clone()));
        }
        // All of them go round to the left.
        let turns: f32 = rings.iter().map(|(_, points)| twice_the_area(points)).sum();
        if rings
            .iter()
            .any(|(_, points)| !flat(points) && twice_the_area(points) * turns < 0.0)
        {
            return Err("its sections go around in different directions".to_owned());
        }
        if turns < 0.0 {
            rings.iter_mut().for_each(|(_, points)| points.reverse());
        }
        let at = |ring: usize, point: usize| -> [f32; 3] {
            let (z, points) = &rings[ring];
            let [x, y] = points[point % count];
            [x, y, *z]
        };
        let faces: Vec<Vec<[f32; 3]>> = (0..rings.len() - 1)
            .map(|ring| {
                let face = |i| {
                    let (a, b, c, d) = (
                        at(ring, i),
                        at(ring, i + 1),
                        at(ring + 1, i + 1),
                        at(ring + 1, i),
                    );
                    cross(minus(c, a), minus(d, b))
                };
                (0..count).map(face).collect()
            })
            .collect();
        // The faces at a corner that are part of the same surface as this one. Large ones count for more.
        let normal = |ring: usize, i: usize, corner: [usize; 2]| {
            let own = unit(faces[ring][i]);
            let mut sum = [0.0; 3];
            for ring in [ring + corner[0], (ring + corner[0]).wrapping_sub(1)] {
                for i in [(i + corner[1]) % count, (i + corner[1] + count - 1) % count] {
                    let Some(face) = faces.get(ring).map(|faces| faces[i]) else {
                        continue;
                    };
                    let turned: f32 = (0..3).map(|k| own[k] * unit(face)[k]).sum();
                    if turned > CREASE {
                        sum = plus(sum, face);
                    }
                }
            }
            if sum == [0.0; 3] { own } else { unit(sum) }
        };
        let mut along = vec![0.0; count + 1];
        for i in 0..count {
            let widest = rings
                .iter()
                .map(|(_, points)| length([points[i], points[(i + 1) % count]]));
            along[i + 1] = along[i] + widest.fold(0.0, f32::max);
        }
        for ring in 0..rings.len() - 1 {
            for i in 0..count {
                let corners = [[0, 0], [0, 1], [1, 1], [1, 0]];
                let quad = corners.map(|[up, on]| at(ring + up, i + on));
                let first = self.places.len() as u32;
                for (corner, place) in corners.into_iter().zip(quad) {
                    let uv = [along[i + corner[1]], -place[2]];
                    self.corner(block, place, normal(ring, i, corner), uv, PLAIN);
                }
                for three in [[0, 1, 2], [0, 2, 3]] {
                    let [a, b, c] = three.map(|k: usize| quad[k]);
                    if area(a, b, c) > SAME * SAME {
                        self.corners.extend(three.map(|k| first + k as u32));
                    }
                }
            }
        }
        for (ring, forwards) in [(&rings[0], false), (&rings[rings.len() - 1], true)] {
            if !flat(&ring.1) {
                self.cap(block, &(clean(&ring.1, true)?, ring.0), &[], forwards)?;
            }
        }
        Ok(())
    }

    /// The faces between two rings.
    fn side(&mut self, block: &Block, rings: [&(Vec<[f32; 2]>, f32); 2], worn: bool, cut: &[bool]) {
        let count = rings[0].0.len();
        let at = |ring: usize, point: usize| -> [f32; 3] {
            let p = rings[ring].0[point % count];
            [p[0], p[1], rings[ring].1]
        };
        let faces: Vec<[f32; 3]> = (0..count)
            .map(|i| {
                // One of the two edges can be a point.
                let (a, b, c, d) = (at(0, i), at(0, i + 1), at(1, i + 1), at(1, i));
                unit(cross(minus(c, a), minus(d, b)))
            })
            .collect();
        let mut along = 0.0;
        for i in 0..count {
            let quad = [at(0, i), at(0, i + 1), at(1, i + 1), at(1, i)];
            let wide = length([[quad[0][0], quad[0][1]], [quad[1][0], quad[1][1]]])
                .max(length([[quad[2][0], quad[2][1]], [quad[3][0], quad[3][1]]]));
            let mut normals = [faces[i]; 4];
            if block.round {
                let before = unit(plus(faces[(i + count - 1) % count], faces[i]));
                let after = unit(plus(faces[i], faces[(i + 1) % count]));
                normals = [before, after, after, before];
            }
            let high = (rings[0].1, rings[1].1);
            let uvs = [
                [along, -high.0],
                [along + wide, -high.0],
                [along + wide, -high.1],
                [along, -high.1],
            ];
            let paint = if worn || cut[i] { WORN } else { PLAIN };
            let first = self.places.len() as u32;
            for ((place, normal), uv) in quad.into_iter().zip(normals).zip(uvs) {
                self.corner(block, place, normal, uv, paint);
            }
            for three in [[0, 1, 2], [0, 2, 3]] {
                let [a, b, c] = three.map(|k: usize| quad[k]);
                if area(a, b, c) > SAME * SAME {
                    self.corners.extend(three.map(|k| first + k as u32));
                }
            }
            along += wide;
        }
    }

    fn cap(
        &mut self,
        block: &Block,
        ring: &(Vec<[f32; 2]>, f32),
        holes: &[Vec<[f32; 2]>],
        forwards: bool,
    ) -> Result<(), String> {
        let points = with_holes(&ring.0, holes)?;
        let threes = triangles(&points)?;
        let first = self.places.len() as u32;
        let ahead = if forwards { 1.0 } else { -1.0 };
        for p in &points {
            let uv = [p[0] * ahead, -p[1]];
            self.corner(block, [p[0], p[1], ring.1], [0.0, 0.0, ahead], uv, PLAIN);
        }
        for [a, b, c] in threes {
            let three = if forwards { [a, b, c] } else { [a, c, b] };
            self.corners.extend(three.map(|k| first + k as u32));
        }
        Ok(())
    }

    fn corner(
        &mut self,
        block: &Block,
        place: [f32; 3],
        normal: [f32; 3],
        uv: [f32; 2],
        paint: [u16; 4],
    ) {
        let [x, y, z, middle] = block.place;
        let turned = |v: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|k| x[k] * v[0] + y[k] * v[1] + z[k] * v[2])
        };
        self.places.push(plus(turned(place), middle));
        self.normals.push(unit(turned(normal)));
        self.uvs.push(uv);
        self.paint.push(paint);
    }
}

fn plus(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + b[k])
}

fn minus(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|k| a[k] - b[k])
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    let long = v.iter().map(|k| k * k).sum::<f32>().sqrt();
    if long > 0.0 { v.map(|k| k / long) } else { v }
}

fn area(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let v = cross(minus(b, a), minus(c, a));
    v.iter().map(|k| k * k).sum::<f32>().sqrt()
}

fn length([a, b]: [[f32; 2]; 2]) -> f32 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// How far `c` is to the left of the way from `a` to `b`, times how long that is.
fn left(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn edges(points: &[[f32; 2]]) -> impl Iterator<Item = [[f32; 2]; 2]> + '_ {
    (0..points.len()).map(|i| [points[i], points[(i + 1) % points.len()]])
}

/// Whether an outline is no more than a line or a point. The area of such a one is only rounded.
fn flat(points: &[[f32; 2]]) -> bool {
    let sides = (0..points.len()).map(|i| length([points[i], points[(i + 1) % points.len()]]));
    twice_the_area(points).abs() <= SAME * sides.sum::<f32>()
}

fn twice_the_area(points: &[[f32; 2]]) -> f32 {
    edges(points).map(|[a, b]| a[0] * b[1] - b[0] * a[1]).sum()
}

/// An outline without places that are there twice. It goes round to the left if it is the outer one,
/// and holes to the right.
fn clean(points: &[[f32; 2]], outer: bool) -> Result<Vec<[f32; 2]>, String> {
    if points.len() > MOST_POINTS {
        return Err(format!("an outline has at most {MOST_POINTS} points"));
    }
    if points
        .iter()
        .flatten()
        .any(|v| !v.is_finite() || v.abs() > 1e4)
    {
        return Err("a point of the outline is too far away".to_owned());
    }
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        if out.last().is_none_or(|&last| length([last, p]) > SAME) {
            out.push(p);
        }
    }
    while out.len() > 1 && length([out[0], out[out.len() - 1]]) <= SAME {
        out.pop();
    }
    if out.len() < 3 {
        return Err("an outline needs three points or more".to_owned());
    }
    let all: Vec<_> = edges(&out).collect();
    for (i, a) in all.iter().enumerate() {
        for b in all.iter().skip(i + 2) {
            let next = a[0] == b[1];
            if !next && meets(*a, *b) {
                return Err("the outline crosses itself".to_owned());
            }
        }
    }
    let turns_left = twice_the_area(&out);
    if turns_left.abs() < SAME * SAME {
        return Err("the outline has nothing inside".to_owned());
    }
    if (turns_left > 0.0) != outer {
        out.reverse();
    }
    Ok(out)
}

/// Whether two edges have a place in common.
fn meets([a, b]: [[f32; 2]; 2], [c, d]: [[f32; 2]; 2]) -> bool {
    let sides = [left(a, b, c), left(a, b, d), left(c, d, a), left(c, d, b)];
    if sides[0] * sides[1] < 0.0 && sides[2] * sides[3] < 0.0 {
        return true;
    }
    let on = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| {
        let long = length([a, b]).max(SAME);
        let along = ((p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1])) / long;
        (left(a, b, p) / long).abs() < SAME * 0.5 && along > -SAME && along < long + SAME
    };
    on(a, b, c) || on(a, b, d) || on(c, d, a) || on(c, d, b)
}

/// The outline with an edge in the place of each corner that stands out, and which edges are new.
fn cut_corners(points: &[[f32; 2]], by: f32) -> (Vec<[f32; 2]>, Vec<bool>) {
    let count = points.len();
    let (mut out, mut new) = (Vec::new(), Vec::new());
    for i in 0..count {
        let (before, at, after) = (
            points[(i + count - 1) % count],
            points[i],
            points[(i + 1) % count],
        );
        let towards = |to: [f32; 2]| {
            let share = by / length([at, to]);
            [
                at[0] + (to[0] - at[0]) * share,
                at[1] + (to[1] - at[1]) * share,
            ]
        };
        let turn = left(before, at, after) / (length([before, at]) * length([at, after]));
        // Corners of a round thing stay as they are.
        if turn > 0.5 {
            out.extend([towards(before), towards(after)]);
            new.extend([true, false]);
        } else {
            out.push(at);
            new.push(false);
        }
    }
    (out, new)
}

/// The outline a little smaller, each side as far inside.
fn inset(points: &[[f32; 2]], by: f32) -> Vec<[f32; 2]> {
    let count = points.len();
    let inwards = |a: [f32; 2], b: [f32; 2]| {
        let long = length([a, b]).max(f32::MIN_POSITIVE);
        [-(b[1] - a[1]) / long, (b[0] - a[0]) / long]
    };
    (0..count)
        .map(|i| {
            let (before, at, after) = (
                points[(i + count - 1) % count],
                points[i],
                points[(i + 1) % count],
            );
            let (m, n) = (inwards(before, at), inwards(at, after));
            // Where both lines meet, but not further away than four times.
            let share = by / (1.0 + m[0] * n[0] + m[1] * n[1]).max(0.25);
            [at[0] + (m[0] + n[0]) * share, at[1] + (m[1] + n[1]) * share]
        })
        .collect()
}

/// One outline with a way to each hole and back.
fn with_holes(outline: &[[f32; 2]], holes: &[Vec<[f32; 2]>]) -> Result<Vec<[f32; 2]>, String> {
    let outer: Vec<_> = edges(outline).collect();
    for (number, hole) in holes.iter().enumerate() {
        let crosses = |other: &[[f32; 2]]| edges(hole).any(|a| edges(other).any(|b| meets(a, b)));
        if !holds(outline, hole[0])
            || edges(hole).any(|a| outer.iter().any(|b| meets(a, *b)))
            || holes[..number]
                .iter()
                .any(|other| crosses(other) || holds(other, hole[0]) || holds(hole, other[0]))
        {
            return Err("a hole reaches over the edge or into another one".to_owned());
        }
    }
    let mut points = outline.to_vec();
    let mut left_over: Vec<&Vec<[f32; 2]>> = holes.iter().collect();
    while !left_over.is_empty() {
        let mut best: Option<(f32, usize, usize, usize)> = None;
        for (which, hole) in left_over.iter().enumerate() {
            for (j, &to) in hole.iter().enumerate() {
                for (i, &from) in points.iter().enumerate() {
                    let far = length([from, to]);
                    if best.is_some_and(|(least, ..)| far >= least) {
                        continue;
                    }
                    let touches = |[a, b]: [[f32; 2]; 2]| {
                        let own = [a, b].iter().any(|&p| p == from || p == to);
                        !own && meets([from, to], [a, b])
                    };
                    let free = !edges(&points).any(touches)
                        && !left_over.iter().any(|hole| edges(hole).any(touches));
                    if free && opens(&points, i, to) {
                        best = Some((far, which, i, j));
                    }
                }
            }
        }
        let (_, which, i, j) = best.ok_or("there is no way to one of its holes")?;
        let hole = left_over.remove(which);
        let round = (0..=hole.len()).map(|k| hole[(j + k) % hole.len()]);
        let way: Vec<_> = round.chain([points[i]]).collect();
        points.splice(i + 1..i + 1, way);
    }
    Ok(points)
}

/// Whether the way from a corner to `to` begins on the inside.
fn opens(points: &[[f32; 2]], i: usize, to: [f32; 2]) -> bool {
    let count = points.len();
    let (before, at, after) = (
        points[(i + count - 1) % count],
        points[i],
        points[(i + 1) % count],
    );
    let (first, second) = (left(before, at, to) > 0.0, left(at, after, to) > 0.0);
    if left(before, at, after) >= 0.0 {
        first && second
    } else {
        first || second
    }
}

fn holds(points: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut inside = false;
    for [a, b] in edges(points) {
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
    }
    inside
}

/// Triangles that fill an outline which goes round to the left.
fn triangles(points: &[[f32; 2]]) -> Result<Vec<[usize; 3]>, String> {
    let mut rest: Vec<usize> = (0..points.len()).collect();
    let mut out = Vec::with_capacity(points.len());
    while rest.len() > 3 {
        let count = rest.len();
        let ear = |i: usize| {
            let three = [
                rest[(i + count - 1) % count],
                rest[i],
                rest[(i + 1) % count],
            ];
            let [a, b, c] = three.map(|k| points[k]);
            let large = left(a, b, c);
            if large <= SAME * SAME {
                return None;
            }
            let blocked = rest.iter().any(|&k| {
                let p = points[k];
                // The ways to holes have the same places twice.
                p != a
                    && p != b
                    && p != c
                    && left(a, b, p) >= 0.0
                    && left(b, c, p) >= 0.0
                    && left(c, a, p) >= 0.0
            });
            // Those that are far from thin look best.
            let longest = [[a, b], [b, c], [c, a]]
                .map(length)
                .into_iter()
                .fold(0.0, f32::max);
            (!blocked).then(|| (large / (longest * longest), i, three))
        };
        let best = (0..count)
            .filter_map(ear)
            .max_by(|a, b| a.0.total_cmp(&b.0));
        match best {
            Some((_, i, three)) => {
                out.push(three);
                rest.remove(i);
            }
            None => {
                // Three places on one line have nothing between them.
                let flat = (0..count).find(|&i| {
                    let [a, b, c] = [
                        rest[(i + count - 1) % count],
                        rest[i],
                        rest[(i + 1) % count],
                    ]
                    .map(|k| points[k]);
                    left(a, b, c).abs() <= SAME * SAME
                });
                rest.remove(flat.ok_or("the outline is too tangled to fill")?);
            }
        }
    }
    if let [a, b, c] = rest[..]
        && left(points[a], points[b], points[c]) > SAME * SAME
    {
        out.push([a, b, c]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: [[f32; 3]; 4] = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
    ];

    fn block(outline: &[[f32; 2]], deep: f32) -> Block {
        Block {
            outline: outline.to_vec(),
            holes: Vec::new(),
            sections: Vec::new(),
            deep,
            narrow: 1.0,
            bevel: 0.0,
            round: false,
            look: 0,
            place: HERE,
        }
    }

    fn rect(x: f32, y: f32, wide: f32, high: f32) -> Vec<[f32; 2]> {
        vec![[x, y], [x + wide, y], [x + wide, y + high], [x, y + high]]
    }

    /// What is inside the faces, which says as well that all of them look outwards. All of their
    /// edges have a face on both sides.
    fn volume(block: &Block) -> f64 {
        let mut mesh = Mesh::default();
        mesh.add(block).unwrap();
        let mut volume = 0.0;
        let near = |p: [f32; 3]| p.map(|v| (v * 5000.0).round() as i64);
        let mut sides = std::collections::BTreeMap::new();
        for three in mesh.corners.chunks(3) {
            let [a, b, c] = [0, 1, 2].map(|k| mesh.places[three[k] as usize]);
            let faces = cross(minus(b, a), minus(c, a));
            for k in three {
                let normal = mesh.normals[*k as usize];
                let same: f32 = (0..3).map(|k| normal[k] * faces[k]).sum();
                assert!(same > 0.0, "a normal looks away from its face");
            }
            volume += (0..3).map(|k| f64::from(a[k] * faces[k])).sum::<f64>() / 6.0;
            let round = [near(a), near(b), near(c)];
            for k in 0..3 {
                *sides.entry((round[k], round[(k + 1) % 3])).or_insert(0) += 1;
            }
        }
        for ((a, b), count) in &sides {
            assert_eq!(
                sides.get(&(*b, *a)),
                Some(count),
                "an open edge {a:?} {b:?}"
            );
        }
        volume
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-3 * b.abs().max(1.0), "{a} is not {b}");
    }

    #[test]
    fn shapes_are_closed_and_as_large_as_they_should_be() {
        let wall = block(&rect(-2.0, 0.0, 4.0, 3.0), 0.5);
        close(volume(&wall), 6.0);
        // The way round does not matter.
        let mut other = wall.clone();
        other.outline.reverse();
        close(volume(&other), 6.0);
        let gable = block(&[[-2.0, 0.0], [2.0, 0.0], [0.0, 3.0]], 1.0);
        close(volume(&gable), 6.0);
        let corner = block(
            &[
                [0.0, 0.0],
                [3.0, 0.0],
                [3.0, 1.0],
                [1.0, 1.0],
                [1.0, 3.0],
                [0.0, 3.0],
            ],
            2.0,
        );
        close(volume(&corner), 10.0);
        let mut holes = wall.clone();
        holes.holes = vec![
            rect(-1.5, 1.0, 1.0, 1.0),
            rect(0.5, 1.0, 1.0, 1.0),
            rect(-0.2, 0.2, 0.4, 0.4),
        ];
        close(volume(&holes), 6.0 - 1.0 - 0.08);
        let mut spire = block(&rect(-1.0, -1.0, 2.0, 2.0), 3.0);
        spire.narrow = 0.0;
        close(volume(&spire), 4.0);
        spire.narrow = 0.5;
        close(volume(&spire), 7.0);
    }

    #[test]
    fn a_bevel_takes_a_little_of_all_edges() {
        let mut cube = block(&rect(-0.5, -0.5, 1.0, 1.0), 1.0);
        cube.bevel = 0.05;
        // Twelve edges of half a square each, and what the corners share.
        let least = 1.0 - 12.0 * 0.5 * 0.0025;
        let volume_now = volume(&cube);
        assert!(
            volume_now > least && volume_now < least + 0.001,
            "{volume_now}"
        );
        let mut mesh = Mesh::default();
        mesh.add(&cube).unwrap();
        let worn = mesh.paint.iter().filter(|paint| **paint == WORN).count();
        assert_eq!(worn, 4 * (8 + 8 + 4), "both rims and the four long edges");
        // A door in it, and a bevel that is far too large.
        cube.holes = vec![rect(-0.2, -0.3, 0.4, 0.5)];
        close(volume(&cube), volume_now - 0.2);
        cube.holes.clear();
        cube.bevel = 9.0;
        assert!(volume(&cube) > 0.4);
        cube.bevel = 0.05;
        cube.narrow = 0.0;
        assert!(volume(&cube) > 0.3);
    }

    #[test]
    fn round_things_are_smooth() {
        let ring = |radius: f32, count: usize| -> Vec<[f32; 2]> {
            let turn = |i: usize| i as f32 / count as f32 * std::f32::consts::TAU;
            (0..count)
                .map(|i| [turn(i).cos() * radius, turn(i).sin() * radius])
                .collect()
        };
        let mut post = block(&ring(1.0, 24), 2.0);
        post.round = true;
        post.bevel = 0.05;
        let whole = 24.0 * 0.5 * (std::f64::consts::TAU / 24.0).sin() * 2.0;
        assert!((volume(&post) - whole).abs() < 0.05);
        let mut mesh = Mesh::default();
        mesh.add(&post).unwrap();
        for (place, normal) in mesh.places.iter().zip(&mesh.normals) {
            if normal[2].abs() < 0.01 {
                assert!(normal[0] * place[0] + normal[1] * place[1] > 0.999);
            }
        }
        // A pipe is a round thing with a round hole.
        post.bevel = 0.0;
        post.holes = vec![ring(0.5, 24)];
        close(volume(&post), whole * 0.75);
    }

    #[test]
    fn a_body_goes_through_its_sections() {
        let mut body = block(&[], 0.0);
        body.sections = vec![
            (-2.0, rect(-1.0, -1.0, 2.0, 2.0)),
            (0.0, rect(-1.0, -1.0, 2.0, 2.0)),
            (3.0, rect(0.0, 0.0, 0.0, 0.0)),
        ];
        close(volume(&body), 8.0 + 4.0);
        // The way round does not matter, and an end can be an edge, as the bow of a boat.
        body.sections
            .iter_mut()
            .for_each(|(_, points)| points.reverse());
        body.sections[2].1 = vec![[0.0, 1.0], [0.0, 1.0], [0.0, -1.0], [0.0, -1.0]];
        close(volume(&body), 8.0 + 6.0);
        // What is on a line is flat, however it is rounded.
        body.sections[2].1 = vec![[-1.66, 0.16], [1.66, 0.16], [1.16, 0.16], [-1.16, 0.16]];
        Mesh::default().add(&body).unwrap();
        // Its long edges stay sharp, and a slight bend is smooth.
        body.sections = vec![
            (0.0, rect(-1.0, -1.0, 2.0, 2.0)),
            (1.0, rect(-1.2, -1.0, 2.4, 2.0)),
            (2.0, rect(-1.2, -1.0, 2.4, 2.0)),
        ];
        let mut mesh = Mesh::default();
        mesh.add(&body).unwrap();
        let sides = mesh.places.iter().zip(&mesh.normals);
        let sides: Vec<_> = sides
            .filter(|(p, n)| p[2] == 1.0 && n[0].abs() > 0.5)
            .collect();
        assert_eq!(sides.len(), 8);
        assert!(
            sides
                .iter()
                .all(|(_, n)| (n[2].abs() - 0.0985).abs() < 0.01),
            "{sides:?}"
        );

        let refused = |body: &Block| Mesh::default().add(body).unwrap_err();
        let mut wrong = body.clone();
        wrong.sections[1].1.pop();
        assert!(refused(&wrong).contains("section 2: it has 3 points"));
        wrong = body.clone();
        wrong.sections[2].0 = 0.5;
        assert!(refused(&wrong).contains("section 3: it should be further"));
        wrong = body.clone();
        wrong.sections[1].1.reverse();
        assert!(refused(&wrong).contains("different directions"));
        wrong.sections.truncate(1);
        assert!(refused(&wrong).contains("sections"));
    }

    #[test]
    fn what_cannot_be_is_refused() {
        let refused = |block: &Block| Mesh::default().add(block).unwrap_err();
        let bow = block(&[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]], 1.0);
        assert!(refused(&bow).contains("crosses itself"));
        assert!(refused(&block(&[[0.0, 0.0], [1.0, 0.0]], 1.0)).contains("three points"));
        assert!(refused(&block(&rect(0.0, 0.0, 1.0, 1.0), 0.0)).contains("thick"));
        let mut wall = block(&rect(0.0, 0.0, 2.0, 2.0), 1.0);
        wall.holes = vec![rect(1.5, 0.5, 1.0, 1.0)];
        assert!(refused(&wall).contains("over the edge"));
        wall.holes = vec![rect(0.5, 0.5, 1.0, 1.0), rect(0.7, 0.7, 0.2, 0.2)];
        assert!(refused(&wall).contains("another one"));
    }

    #[test]
    fn the_file_has_a_material_for_each_look() {
        let look = |name: &str, color, glow| Look {
            name: name.to_owned(),
            color,
            roughness: 0.8,
            metal: 0.0,
            glow,
            clear: 0.0,
        };
        let looks = [
            look("stone", None, [0.0; 3]),
            look("unused", None, [0.0; 3]),
            look("lamp", Some([1.0, 0.8, 0.5]), [4.0, 3.0, 1.0]),
        ];
        let wall = block(&rect(0.0, 0.0, 2.0, 2.0), 1.0);
        let mut lamp = wall.clone();
        lamp.look = 2;
        let made = build("Wall", &looks, &[wall.clone(), lamp]).unwrap();
        assert_eq!((made.low, made.high), ([0.0, 0.0, -0.5], [2.0, 2.0, 0.5]));
        assert_eq!(made.triangles, 24);
        let text = String::from_utf8_lossy(&made.glb);
        assert!(
            text.contains("\"stone\"") && text.contains("\"lamp\"") && !text.contains("unused")
        );
        assert!(text.contains("\"emissiveStrength\":4"));
        assert_eq!(
            text.matches("COLOR_0").count(),
            1,
            "only what a ready-made material can wear"
        );
        assert!(build("Wall", &looks, &[]).is_err());
        let mut lost = wall;
        lost.look = 7;
        assert!(
            build("Wall", &looks, &[lost])
                .unwrap_err()
                .starts_with("part 1")
        );
    }
}
