//! A plant with fewer leaves and twigs, for where it is too small in the picture to count them.
use super::model::{Geometry, Model, Part, half_box, sphere};
use super::{Vec3, cross, dot, sub};
use scene::gltf::GlbAlphaMode;
use std::collections::HashMap;

/// One of so many pieces that are cut out stays, and is this much larger.
const KEEPS: usize = 3;
const LARGER: f32 = 1.42;
/// With fewer pieces than this every one counts.
const FEW: usize = 24;
/// Solid pieces that are longer than this part of the whole model stay.
const LONG: f32 = 0.2;
/// The others are thinned like leaves when they have more than this part of the surface, as needles do.
/// Otherwise nobody misses them.
const NEEDLES: f32 = 0.25;

type Piece = Vec<[u32; 3]>;

/// Triangles that hang together, by the least of their corners. Corners at the same place are one: where the picture on
/// a trunk has a seam, there are two of them, and yet the trunk is one piece.
fn pieces(indices: &[u32], at: impl Fn(u32) -> Vec3) -> Vec<Piece> {
    fn root(over: &mut [u32], mut at: u32) -> u32 {
        loop {
            let up = over[at as usize];
            if up == at {
                return at;
            }
            let next = over[up as usize];
            over[at as usize] = next;
            at = next;
        }
    }
    let triangles = indices.as_chunks::<3>().0;
    let (Some(first), Some(last)) = (indices.iter().min(), indices.iter().max()) else {
        return Vec::new();
    };
    let mut over: Vec<u32> = (0..=last - first).collect();
    let mut there = HashMap::new();
    for triangle in triangles {
        let roots = triangle.map(|corner| {
            let place = at(corner).map(|v| (v + 0.0).to_bits());
            let same = *there.entry(place).or_insert(corner);
            let roots = [corner, same].map(|corner| root(&mut over, corner - first));
            let least = roots[0].min(roots[1]);
            for corner in roots {
                over[corner as usize] = least;
            }
            least
        });
        let least = roots[0].min(roots[1]).min(roots[2]);
        for corner in roots {
            over[corner as usize] = least;
        }
    }
    // How many each has, and then where it is in the list.
    let mut place = vec![0; over.len()];
    let own: Vec<u32> = (triangles.iter())
        .map(|triangle| root(&mut over, triangle[0] - first))
        .collect();
    for root in &own {
        place[*root as usize] += 1;
    }
    let mut out = Vec::new();
    for place in place.iter_mut().filter(|count| **count > 0) {
        out.push(Piece::with_capacity(*place));
        *place = out.len() - 1;
    }
    for (triangle, root) in triangles.iter().zip(own) {
        out[place[root as usize]].push(*triangle);
    }
    out
}

impl Model {
    /// The same with a third of its leaves or needles, each of them larger, and without its smallest twigs.
    /// `None` when that would leave out hardly anything. What bends keeps the pose of its file.
    ///
    /// It takes every group of triangles that are joined with each other for one piece, which suits
    /// plants and little else.
    #[must_use]
    pub fn lighter(&self) -> Option<Self> {
        if !self.skin.is_empty() || !self.deltas.is_empty() {
            return None;
        }
        let whole = self.bounds().1;
        let mut out = Self {
            positions: Vec::new(),
            frames: Vec::new(),
            looks: Vec::new(),
            indices: Vec::new(),
            parts: Vec::new(),
            ..self.clone()
        };
        for part in &self.parts {
            let shape = &part.geometry;
            let range = shape.first_index as usize..(shape.first_index + shape.indices) as usize;
            let cut = self.materials[part.material].alpha_mode == GlbAlphaMode::Mask;
            let all = self.fewer(
                pieces(&self.indices[range], |i| self.positions[i as usize]),
                cut,
                whole,
            );
            if all.is_empty() {
                continue;
            }
            let geometry = out.take_pieces(self, &all, shape);
            out.parts.push(Part {
                geometry,
                ..part.clone()
            });
        }
        (out.indices.len() * 10 < self.indices.len() * 8 && !out.parts.is_empty()).then_some(out)
    }

    /// What stays of the pieces of a part, and how much larger each gets.
    fn fewer(&self, all: Vec<Piece>, cut: bool, whole: f32) -> Vec<(Piece, f32)> {
        if all.len() < FEW {
            return all.into_iter().map(|piece| (piece, 1.0)).collect();
        }
        let long = |piece: &Piece| {
            let corners = piece.iter().flatten();
            let (_, radius) = sphere(corners.map(|i| self.positions[*i as usize]));
            !cut && radius * 2.0 > LONG * whole
        };
        let area = |piece: &Piece| {
            let twice = piece.iter().map(|triangle| {
                let [a, b, c] = triangle.map(|i| self.positions[i as usize]);
                let across = cross(sub(b, a), sub(c, a));
                dot(across, across).sqrt()
            });
            twice.sum::<f32>()
        };
        let (stay, small): (Vec<Piece>, Vec<Piece>) = all.into_iter().partition(long);
        let areas = [&stay, &small].map(|pieces| pieces.iter().map(area).sum::<f32>());
        let mut out: Vec<_> = stay.into_iter().map(|piece| (piece, 1.0)).collect();
        if cut || areas[1] > NEEDLES * (areas[0] + areas[1]) {
            // Neighbours in the list are most often neighbours in the plant.
            out.extend(small.into_iter().step_by(KEEPS).map(|p| (p, LARGER)));
        }
        out
    }

    fn take_pieces(&mut self, from: &Self, pieces: &[(Piece, f32)], shape: &Geometry) -> Geometry {
        let (first_index, first_vertex) = (self.indices.len(), self.positions.len());
        // Where each corner went, with the piece that it was for.
        let mut known = vec![(0, 0); from.positions.len()];
        for (at, (piece, larger)) in (1_u32..).zip(pieces) {
            let corners = piece.iter().flatten().map(|i| from.positions[*i as usize]);
            let (middle, _) = sphere(corners);
            for index in piece.iter().flatten() {
                let i = *index as usize;
                if known[i].0 != at {
                    known[i] = (at, self.positions.len() as u32);
                    let away = sub(from.positions[i], middle);
                    let at: Vec3 = std::array::from_fn(|k| middle[k] + away[k] * larger);
                    self.positions.push(at);
                    self.frames.push(from.frames[i]);
                    self.looks.push(from.looks[i]);
                }
                self.indices.push(known[i].1);
            }
        }
        let points = || self.positions[first_vertex..].iter().copied();
        let (center, radius) = sphere(points());
        Geometry {
            first_index: first_index as u32,
            indices: (self.indices.len() - first_index) as u32,
            first_vertex: first_vertex as u32,
            vertices: (self.positions.len() - first_vertex) as u32,
            targets: 0,
            deltas: 0,
            center,
            radius,
            half: half_box(points(), center),
            reach: Vec::new(),
            joints: Vec::new(),
            seams: Vec::new(),
            tangents: shape.tangents,
            twins: shape.twins,
            ends: shape.ends,
        }
    }

    /// How many triangles are drawn for it. One that shows from both sides counts as two.
    #[must_use]
    pub fn triangles(&self) -> u32 {
        self.parts
            .iter()
            .map(|part| part.geometry.indices / 3 * (1 + u32::from(part.geometry.twins)))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangles_that_share_corners_are_one_piece() {
        let indices = [
            0, 1, 2, 10, 11, 12, 2, 3, 0, 12, 13, 10, 20, 21, 22, 3, 4, 5,
        ];
        let found = pieces(&indices, |i| [i as f32, 0.0, 0.0]);
        let sizes: Vec<usize> = found.iter().map(Vec::len).collect();
        assert_eq!(sizes, [3, 2, 1]);
        assert_eq!(found[0], [[0, 1, 2], [2, 3, 0], [3, 4, 5]]);
        // 22 is where 11 is, with another place in the picture.
        let found = pieces(&indices, |i| {
            [if i == 22 { 11.0 } else { i as f32 }, 0.0, 0.0]
        });
        let sizes: Vec<usize> = found.iter().map(Vec::len).collect();
        assert_eq!(sizes, [3, 3]);
    }
}
