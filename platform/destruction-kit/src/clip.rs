//! A solid as flat faces, each given by the edges round it, and cutting one by
//! a plane. A face keeps its holes without being split into triangles, so
//! cutting again and again does not fill it with slivers.

use foundation::vec::DVec3;
use std::collections::HashMap;

/// Where a face came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    /// Part of this triangle of the original surface.
    Surface(u32),
    /// Made by the cut with this number. The pieces on both sides share it.
    Cut(u32),
}

#[derive(Debug, Clone)]
pub(crate) struct Face {
    pub tag: Tag,
    /// Unit vector out of the solid.
    pub normal: DVec3,
    /// Directed edges, counter-clockwise round the face seen from outside.
    pub edges: Vec<[u32; 2]>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Solid {
    pub points: Vec<DVec3>,
    pub faces: Vec<Face>,
}

/// Keeps what has `normal · p <= offset`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plane {
    pub normal: DVec3,
    pub offset: f64,
}

pub(crate) enum Cut {
    Untouched,
    Gone,
    Part(Solid),
}

impl Solid {
    pub(crate) fn bounds(&self) -> (DVec3, DVec3) {
        let first = self.points.first().copied().unwrap_or(DVec3::ZERO);
        self.points
            .iter()
            .fold((first, first), |(low, high), &p| (low.min(p), high.max(p)))
    }

    /// Cuts off what is beyond `plane` and closes the cut with faces tagged
    /// `tag`. No point is left within `tolerance` of the plane: the plane is
    /// shifted by a few tolerances where one would be, which spares every
    /// later step the cases of touching and coinciding.
    pub(crate) fn clip(&self, plane: Plane, tag: Tag, tolerance: f64) -> Cut {
        let heights: Vec<f64> = self
            .points
            .iter()
            .map(|p| plane.normal.dot(*p) - plane.offset)
            .collect();
        // The same way in space whichever side of the plane is being kept, so
        // that the two sides of one cut still meet exactly.
        let lead = plane.normal.to_array().into_iter().find(|v| v.abs() > 1e-6);
        let way = if lead.unwrap_or(1.0) < 0.0 { -1.0 } else { 1.0 };
        let mut shift = 0.0;
        let mut tries = 0_u32;
        while heights.iter().any(|h| (h - shift).abs() <= tolerance) {
            tries += 1;
            let step = f64::from(tries.div_ceil(2)) * 3.0 * tolerance;
            shift = way * if tries % 2 == 1 { step } else { -step };
        }
        let beyond: Vec<bool> = heights.iter().map(|&h| h > shift).collect();
        if !beyond.iter().any(|&b| b) {
            return Cut::Untouched;
        }
        if beyond.iter().all(|&b| b) {
            return Cut::Gone;
        }

        let mut points = self.points.clone();
        let mut crossings: HashMap<(u32, u32), u32> = HashMap::new();
        let mut cross = |a: u32, b: u32, points: &mut Vec<DVec3>| {
            let (low, high) = (a.min(b), a.max(b));
            *crossings.entry((low, high)).or_insert_with(|| {
                let (h0, h1) = (
                    heights[low as usize] - shift,
                    heights[high as usize] - shift,
                );
                let (p0, p1) = (points[low as usize], points[high as usize]);
                points.push(p0 + (p1 - p0) * (h0 / (h0 - h1)));
                points.len() as u32 - 1
            })
        };
        let mut faces = Vec::with_capacity(self.faces.len());
        let mut cap: Vec<[u32; 2]> = Vec::new();
        for face in &self.faces {
            let mut edges = Vec::with_capacity(face.edges.len() + 2);
            // Where the outline leaves what is kept, and where it comes back.
            let (mut exits, mut entries) = (Vec::new(), Vec::new());
            for &[a, b] in &face.edges {
                match (beyond[a as usize], beyond[b as usize]) {
                    (false, false) => edges.push([a, b]),
                    (true, true) => {}
                    (false, true) => {
                        let x = cross(a, b, &mut points);
                        edges.push([a, x]);
                        exits.push(x);
                    }
                    (true, false) => {
                        let x = cross(a, b, &mut points);
                        edges.push([x, b]);
                        entries.push(x);
                    }
                }
            }
            if !exits.is_empty() {
                // Along the line where the two planes meet, the face is kept
                // from each exit to the next entry.
                let along = face.normal.cross(plane.normal);
                let order = |list: &mut Vec<u32>| {
                    list.sort_by(|&a, &b| {
                        along
                            .dot(points[a as usize])
                            .total_cmp(&along.dot(points[b as usize]))
                            .then(a.cmp(&b))
                    });
                };
                order(&mut exits);
                order(&mut entries);
                for (&from, &to) in exits.iter().zip(&entries) {
                    edges.push([from, to]);
                    cap.push([to, from]);
                }
            }
            if !edges.is_empty() {
                faces.push(Face {
                    tag: face.tag,
                    normal: face.normal,
                    edges,
                });
            }
        }
        if !cap.is_empty() {
            faces.push(Face {
                tag,
                normal: plane.normal,
                edges: cap,
            });
        }
        let mut part = Solid { points, faces };
        part.compact();
        Cut::Part(part)
    }

    /// The part within all the planes, or `None` if nothing is left.
    pub(crate) fn within(&self, planes: &[(Plane, Tag)], tolerance: f64) -> Option<Solid> {
        let mut part: Option<Solid> = None;
        for &(plane, tag) in planes {
            match part.as_ref().unwrap_or(self).clip(plane, tag, tolerance) {
                Cut::Untouched => {}
                Cut::Gone => return None,
                Cut::Part(next) => part = Some(next),
            }
        }
        Some(part.unwrap_or_else(|| self.clone()))
    }

    /// Drops the points no face uses.
    pub(crate) fn compact(&mut self) {
        let mut moved = vec![u32::MAX; self.points.len()];
        let mut points = Vec::new();
        for face in &mut self.faces {
            for edge in &mut face.edges {
                for v in edge {
                    let old = *v as usize;
                    if moved[old] == u32::MAX {
                        moved[old] = points.len() as u32;
                        points.push(self.points[old]);
                    }
                    *v = moved[old];
                }
            }
        }
        self.points = points;
    }
}
