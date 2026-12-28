//! The surface of a road: a strip along a path, with sides that go down into the ground.

use foundation::file_bytes::FileBytes;
use foundation::vec::DVec3;
use live_link::curve::Spot;
use live_link::level_document::{Lies, Road, RoadSurface};
use scene::gltf::{
    GlbDocument, GlbImage, GlbMaterial, GlbPrimitive, GlbSampler, GlbTextureInfo,
    GlbTextureTransform,
};

use super::{Lane, no_points, one_mesh};

/// Metres between two rows of points at most.
const LONGEST: f64 = 4.0;
/// Metres between two points of a road that follows the ground, along and across.
const ON_GROUND: f64 = 1.0;
/// Metres that the middle and the sides are away from where they should be at most.
const OFF: f64 = 0.02;
/// Metres that a road lies above the ground that it follows.
const ABOVE: f64 = 0.03;
/// Metres of it that are always left, also where the ground bulges between two points.
const LEAST_ABOVE: f64 = 0.01;
/// So many times on each side a cell of the road is compared with the ground below it.
const LOOKS: usize = 4;

/// Points of the surface, in rows across the road.
struct Sheet {
    columns: usize,
    spots: Vec<Spot>,
    points: Vec<DVec3>,
}

/// The piece of a road between two places of its path, around `middle`.
pub fn piece(
    lane: &Lane,
    [from, to]: [f64; 2],
    middle: DVec3,
    picture: impl Fn(&str) -> Result<FileBytes, String>,
) -> Result<GlbDocument, String> {
    let road = lane.path.road.as_ref();
    let (Some(road), Some(surface)) = (road, road.and_then(|road| road.surface.as_ref())) else {
        return Err("there is no road".to_owned());
    };
    let (length, closed) = (lane.way.length(), lane.way.is_closed());
    let start = !closed && from <= 0.0;
    let end = !closed && to >= length - 1e-6;
    let (sheet, [before, after]) = Sheet::new(lane, road, [from, to], [start, end])?;
    let normals = sheet.normals();
    let mut out = Out {
        part: no_points(Some(0)),
        middle,
    };

    // The picture fits a road without beginning and end as often as it nearly does.
    let mut along = f64::from(surface.tile[1]);
    if closed {
        along = length / (length / along).round().max(1.0);
    }
    let whole = (from / along).floor();
    let rows = before..sheet.spots.len() - after;
    let v = |row: usize| -(sheet.spots[row].along / along - whole);
    let across = f64::from(surface.tile[0]);
    let u = |row: usize, column: usize| {
        let share = column as f64 / (sheet.columns - 1) as f64;
        match across > 0.0 {
            true => (share - 0.5) * sheet.spots[row].width / across,
            false => share,
        }
    };
    let point = |row: usize, column: usize| sheet.points[row * sheet.columns + column];

    let first = out.count();
    for row in rows.clone() {
        for column in 0..sheet.columns {
            let normal = normals[row * sheet.columns + column];
            out.point(point(row, column), normal, [u(row, column), v(row)]);
        }
    }
    // In metres along the path and from its middle, for materials whose stones turn with the road.
    let metres = |row: usize, column: usize| {
        let share = column as f64 / (sheet.columns - 1) as f64;
        [
            (share - 0.5) * sheet.spots[row].width,
            -sheet.spots[row].along,
        ]
    };
    for row in rows.clone() {
        for column in 0..sheet.columns {
            out.metres(metres(row, column));
        }
    }
    let wide = sheet.columns as u32;
    for row in 0..rows.len() as u32 - 1 {
        for column in 0..wide - 1 {
            let at = first + row * wide + column;
            // Cut the short way, so that the surface stays as even as its points are.
            let of = |corner: u32| {
                let index = (at - first + corner) as usize + rows.start * sheet.columns;
                sheet.points[index]
            };
            let [a, b, c, d] = [0, 1, wide, wide + 1];
            if (of(a) - of(d)).length_sq() < (of(b) - of(c)).length_sq() {
                out.triangles(at, &[[a, b, d], [a, d, c]]);
            } else {
                out.triangles(at, &[[a, b, c], [b, d, c]]);
            }
        }
    }

    let thick = f64::from(surface.thick);
    if thick > 0.0 {
        let down = |row: usize| match road.lies {
            Lies::Free => -sheet.spots[row].up() * thick,
            _ => DVec3::Y * -thick,
        };
        // As much of the picture as the sides are high.
        let deep = |row: usize| match across > 0.0 {
            true => thick / across,
            false => thick / sheet.spots[row].width.max(0.1),
        };
        for (column, side) in [(0, -1.0), (sheet.columns - 1, 1.0)] {
            let first = out.count();
            for row in rows.clone() {
                let normal = sheet.spots[row].right * side;
                let (at, u) = (point(row, column), u(row, column));
                out.point(at, normal, [u, v(row)]);
                out.point(at + down(row), normal, [u + side * deep(row), v(row)]);
                let [x, y] = metres(row, column);
                out.metres([x, y]);
                out.metres([x + side * thick, y]);
            }
            for row in 0..rows.len() as u32 - 1 {
                let cut = match side > 0.0 {
                    true => [[0, 1, 2], [2, 1, 3]],
                    false => [[0, 2, 1], [2, 3, 1]],
                };
                out.triangles(first + row * 2, &cut);
            }
        }
        for (there, row, side) in [(start, rows.start, -1.0), (end, rows.end - 1, 1.0)] {
            if !there {
                continue;
            }
            let first = out.count();
            let normal = sheet.spots[row].forward * side;
            for column in 0..sheet.columns {
                let (at, u) = (point(row, column), u(row, column));
                out.point(at, normal, [u, v(row)]);
                out.point(at + down(row), normal, [u, v(row) - side * thick / along]);
                let [x, y] = metres(row, column);
                out.metres([x, y]);
                out.metres([x, y - side * thick]);
            }
            for column in 0..wide - 1 {
                let cut = match side > 0.0 {
                    true => [[0, 2, 1], [2, 3, 1]],
                    false => [[0, 1, 2], [2, 1, 3]],
                };
                out.triangles(first + column * 2, &cut);
            }
        }
        if road.lies == Lies::Free {
            let first = out.count();
            for row in rows.clone() {
                for column in [0, sheet.columns - 1] {
                    let normal = -sheet.spots[row].up();
                    out.point(
                        point(row, column) + down(row),
                        normal,
                        [u(row, column), v(row)],
                    );
                    out.metres(metres(row, column));
                }
            }
            for row in 0..rows.len() as u32 - 1 {
                out.triangles(first + row * 2, &[[0, 2, 1], [1, 2, 3]]);
            }
        }
    }
    finish(out.part, surface, picture)
}

/// A mesh around `middle`.
struct Out {
    part: GlbPrimitive,
    middle: DVec3,
}

impl Out {
    fn count(&self) -> u32 {
        self.part.positions.len() as u32
    }

    fn point(&mut self, at: DVec3, normal: DVec3, uv: [f64; 2]) {
        self.part.positions.push((at - self.middle).to_f32_array());
        self.part.normals.push(normal.to_f32_array());
        self.part.texcoords.push(uv.map(|v| v as f32));
    }

    /// The second set of coordinates of the next point.
    fn metres(&mut self, at: [f64; 2]) {
        self.part.texcoords_1.push(at.map(|v| v as f32));
    }

    fn triangles(&mut self, first: u32, corners: &[[u32; 3]]) {
        let corners = corners.iter().flatten();
        self.part
            .indices
            .extend(corners.map(|corner| first + corner));
    }
}

fn finish(
    part: GlbPrimitive,
    surface: &RoadSurface,
    picture: impl Fn(&str) -> Result<FileBytes, String>,
) -> Result<GlbDocument, String> {
    let [r, g, b] = surface.color;
    let mut material = GlbMaterial {
        base_color_factor: [r, g, b, 1.0],
        metallic_factor: 0.0,
        roughness_factor: surface.roughness,
        ..GlbMaterial::default()
    };
    let mut images = Vec::new();
    for (name, slot) in [
        (&surface.texture, &mut material.base_color_texture),
        (&surface.normal, &mut material.normal_texture),
    ] {
        let Some(name) = name else { continue };
        *slot = Some(GlbTextureInfo {
            index: images.len(),
            tex_coord: 0,
            transform: GlbTextureTransform::default(),
        });
        images.push(GlbImage {
            name: Some(name.clone()),
            mime_type: None,
            uri: None,
            data: picture(name).map_err(|e| format!("texture `{name}`: {e}"))?,
        });
    }
    let mut document = one_mesh(vec![part], vec![material]);
    document.textures = (0..images.len()).map(Some).collect();
    document.samplers = vec![GlbSampler::default(); images.len()];
    document.images = images;
    Ok(document)
}

impl Sheet {
    /// The points between two places of the path, and a row more on each side that is no end of the
    /// road. With those, neighbours have the same heights and normals where they meet. Also says
    /// how many such rows there are.
    fn new(
        lane: &Lane,
        road: &Road,
        [from, to]: [f64; 2],
        ends: [bool; 2],
    ) -> Result<(Self, [usize; 2]), String> {
        let follows = road.lies == Lies::Follow;
        let longest = if follows { ON_GROUND } else { LONGEST };
        let spots = |from: f64, to: f64| lane.way.spots(from, to, longest, OFF);
        let mut all = Vec::new();
        // The pieces before and after this one have their points where they are without it.
        let (more, length) = (to - from, lane.way.length());
        if !ends[0] {
            let from = if from > 0.0 { from } else { length };
            let mut before = spots(from - more, from);
            before.pop();
            all.extend(before.pop());
        }
        let first = all.len();
        all.extend(spots(from, to));
        let inner = all.len();
        if !ends[1] {
            let to = if to < length - 1e-6 { to } else { 0.0 };
            all.extend(spots(to, to + more).into_iter().nth(1));
        }
        let widest = (lane.path.points.iter())
            .filter_map(|point| point.width)
            .fold(lane.path.width, f32::max);
        let columns = match follows {
            true => (f64::from(widest) / ON_GROUND).ceil().max(2.0) as usize + 1,
            false => 2,
        };
        let across = |spot: &Spot, column: usize| {
            let share = column as f64 / (columns - 1) as f64 - 0.5;
            spot.at + spot.right * (spot.width * share)
        };
        let points = all
            .iter()
            .flat_map(|spot| (0..columns).map(|c| across(spot, c)));
        let mut sheet = Self {
            columns,
            points: points.collect(),
            spots: all,
        };
        if follows {
            sheet.follow(lane)?;
        }
        let after = sheet.spots.len() - inner;
        Ok((sheet, [first, after]))
    }

    /// Lays the points on the ground, and lifts them where the ground would look out between them.
    fn follow(&mut self, lane: &Lane) -> Result<(), String> {
        for point in &mut self.points {
            point.y = lane.relief.height(point.x, point.z)? + ABOVE;
        }
        let columns = self.columns;
        let mut lift = vec![0.0_f64; self.points.len()];
        for row in 0..self.spots.len() - 1 {
            for column in 0..columns - 1 {
                let first = row * columns + column;
                let corners = [first, first + 1, first + columns, first + columns + 1];
                let [a, b, c, d] = corners.map(|corner| self.points[corner]);
                let mut most = 0.0_f64;
                for i in 0..=LOOKS {
                    for j in 0..=LOOKS {
                        let [u, v] = [i, j].map(|n| n as f64 / LOOKS as f64);
                        let at = a.lerp(b, u).lerp(c.lerp(d, u), v);
                        // However it is cut into triangles, it is no lower than this.
                        let cut = [
                            if u + v <= 1.0 {
                                a + (b - a) * u + (c - a) * v
                            } else {
                                d + (c - d) * (1.0 - u) + (b - d) * (1.0 - v)
                            },
                            if u >= v {
                                a + (b - a) * u + (d - b) * v
                            } else {
                                a + (c - a) * v + (d - c) * u
                            },
                        ];
                        let low = cut[0].y.min(cut[1].y);
                        let ground = lane.relief.height(at.x, at.z)?;
                        most = most.max(ground + LEAST_ABOVE - low);
                    }
                }
                for corner in corners {
                    lift[corner] = lift[corner].max(most);
                }
            }
        }
        for (point, lift) in self.points.iter_mut().zip(lift) {
            point.y += lift;
        }
        Ok(())
    }

    fn normals(&self) -> Vec<DVec3> {
        let columns = self.columns;
        let rows = self.spots.len();
        let normal = |index: usize| {
            let (row, column) = (index / columns, index % columns);
            let spot = &self.spots[row];
            if columns == 2 {
                return spot.up();
            }
            let at = |row: usize, column: usize| self.points[row * columns + column];
            let across = at(row, (column + 1).min(columns - 1)) - at(row, column.saturating_sub(1));
            let along = at((row + 1).min(rows - 1), column) - at(row.saturating_sub(1), column);
            let up = across.cross(along).try_normalize(1e-9);
            up.unwrap_or(spot.up())
        };
        (0..self.points.len()).map(normal).collect()
    }
}
