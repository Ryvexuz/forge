//! What the renderer used before ours: simpler versions and pieces of several sizes with the functions of meshoptimizer,
//! kept to compare with. The pieces go about it like Arseny Kapoulkine's `clusterlod`: neighbouring ones are taken
//! together, their common triangles halved while the edge around them stays, and the rest cut into pieces again.
use adaptive_geom::{Bound, PIECE_TRIANGLES, Piece, Pieces, Surface};
use meshopt::{
    PositionDataAdapter, RadiusDataAdapter, SimplifyOptions, VertexDataAdapter,
    build_meshlets_flex, compute_sphere_bounds, generate_position_remap,
    optimize_vertex_cache_in_place, partition_clusters_with_positions, simplify_sloppy_with_locks,
    simplify_with_attributes_and_locks, spatial_sort_triangles, typed_to_bytes,
};
use std::collections::HashMap;

/// How much it counts when normals turn, or colours change. The simplifier takes the difference between two for a distance and
/// multiplies it by how long the place is where that happens. So the wrong light on something small counts for
/// little, and on a large plate for much.
const TURN: f32 = 0.5;
/// What else a vertex has is a distance already, and must not be multiplied by the length of the place. That
/// is about as long as this many times what may stray, or as an edge if that is longer.
const PLACE: f32 = 16.0;

/// Pieces have no fewer, where there are enough.
const LEAST: usize = PIECE_TRIANGLES / 3;
/// How many are taken together, more or less.
const TOGETHER: usize = 16;
/// How many triangles are cut into pieces in one go. At the edges between those, pieces are not as
/// round as elsewhere.
const AT_ONCE: usize = 100_000;
/// Pieces that keep more percent of their triangles than this are not made coarser.
const STUCK: usize = 85;
/// Nor are those that would lose more of their surface than leaves this part of it, which leaves and needles do.
const LEFT: f32 = 0.75;
/// A normal that is off by its own length counts as straying by so many edges of the triangles there.
/// That keeps the light on them. Where edges are smaller than what may stray, nothing keeps them.
const TURN_IN_PIECES: f32 = 10.0;
/// What had to be simplified without regard to anything but where it is looks worse than it strays.
const SLOPPY: f32 = 2.0;

/// The smallest sphere around spheres, or nearly.
fn around(spheres: &[[f32; 4]]) -> ([f32; 3], f32) {
    let data = typed_to_bytes(spheres);
    let (count, stride) = (spheres.len(), size_of::<[f32; 4]>());
    let center = compute_sphere_bounds(
        PositionDataAdapter {
            data,
            position_count: count,
            position_stride: stride,
            position_offset: 0,
        },
        Some(RadiusDataAdapter {
            data,
            radius_count: count,
            radius_stride: stride,
            radius_offset: 12,
        }),
    )
    .center;
    let reach = |[x, y, z, r]: &[f32; 4]| gap(center, [*x, *y, *z]) + r;
    // A little more, for those who calculate less precisely.
    (
        center,
        spheres.iter().map(reach).fold(0.0, f32::max) * 1.000_01,
    )
}

fn gap(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt()
}

/// Triangles that will be a piece once it is known what becomes of them.
struct Cluster {
    indices: Vec<u32>,
    center: [f32; 3],
    radius: f32,
    own: Bound,
}

/// What does not change while pieces are made.
struct Maker<'a> {
    of: &'a Surface<'a>,
    attributes: Vec<f32>,
    /// How many of those a vertex has.
    width: usize,
    /// How long one unit of the pictures is on the surface.
    slid: f32,
    /// For each vertex the first that is in the same place.
    places: Vec<u32>,
}

impl Maker<'_> {
    /// Cuts triangles into clusters. Without `own` they are those of the surface itself.
    fn cut(&self, indices: &[u32], own: Option<Bound>) -> Vec<Cluster> {
        // Only the vertices that are used, because the rest would be looked at too.
        let part = Local::new(self, indices);
        let most = PIECE_TRIANGLES;
        let cut = build_meshlets_flex(&part.indices, &part.vertices(), most, LEAST, most, 0.0, 2.0);
        let cluster = |piece: meshopt::Meshlet| {
            let vertices = piece.vertices.iter().map(|v| part.all[*v as usize]);
            let vertices: Vec<u32> = vertices.collect();
            let points = vertices.iter().map(|v| {
                let [x, y, z] = self.of.positions[*v as usize];
                [x, y, z, 0.0]
            });
            let (center, radius) = around(&points.collect::<Vec<_>>());
            let own = own.unwrap_or(Bound {
                center,
                radius,
                error: 0.0,
            });
            Cluster {
                indices: (piece.triangles.iter())
                    .map(|i| vertices[usize::from(*i)])
                    .collect(),
                center,
                radius,
                own,
            }
        };
        cut.iter().map(cluster).collect()
    }

    /// The pieces of the surface itself. Those of large ones are made in several places at once.
    fn first(&self) -> Vec<Cluster> {
        let all = self.of.indices;
        if all.len() <= 3 * AT_ONCE {
            return self.cut(all, None);
        }
        let sorted = spatial_sort_triangles(all, &adapter(self.of.positions));
        let parts: Vec<&[u32]> = sorted.chunks(3 * AT_ONCE).collect();
        let cut = threads::each(parts.len(), |i| self.cut(parts[i], None));
        cut.into_iter().flatten().collect()
    }

    /// Neighbours that are made coarser together.
    fn groups(&self, clusters: Vec<Cluster>) -> Vec<Vec<Cluster>> {
        if clusters.len() <= TOGETHER {
            return vec![clusters];
        }
        let place = |i: &u32| self.places[*i as usize];
        let indices: Vec<u32> = (clusters.iter())
            .flat_map(|c| c.indices.iter().map(place))
            .collect();
        let counts: Vec<u32> = clusters.iter().map(|c| c.indices.len() as u32).collect();
        let mut group = vec![0; clusters.len()];
        let vertices = adapter(self.of.positions);
        let count =
            partition_clusters_with_positions(&mut group, &indices, &counts, &vertices, TOGETHER);
        let mut out: Vec<Vec<Cluster>> = (0..count).map(|_| Vec::new()).collect();
        for (cluster, group) in clusters.into_iter().zip(group) {
            out[group as usize].push(cluster);
        }
        out
    }

    /// Whether each place is in more than one of them, by its first vertex.
    fn shared(&self, groups: &[Vec<Cluster>]) -> Vec<bool> {
        const NONE: u32 = u32::MAX;
        let mut seen = vec![NONE; self.places.len()];
        let mut shared = vec![false; self.places.len()];
        for (at, group) in (0..).zip(groups) {
            for i in group.iter().flat_map(|c| &c.indices) {
                let place = self.places[*i as usize] as usize;
                shared[place] |= seen[place] != NONE && seen[place] != at;
                seen[place] = at;
            }
        }
        shared
    }

    /// Half as many triangles for the same surface, and how far they stray from it. `None` when it
    /// cannot be done.
    fn halve(&self, group: &[Cluster], shared: &[bool]) -> Option<(Vec<u32>, f32)> {
        let all: Vec<u32> = group.iter().flat_map(|c| &c.indices).copied().collect();
        let part = Local::new(self, &all);
        let own = Surface {
            indices: &part.indices,
            positions: &part.positions,
            ..*self.of
        };
        let (extent, edge) = (own.extent().max(f32::MIN_POSITIVE), own.edge());
        let mut weights = vec![TURN_IN_PIECES * edge / extent; 3];
        weights.extend([self.slid / extent; 2]);
        weights.resize(5 + self.of.more(), 1.0 / extent);
        weights.resize(self.width, TURN_IN_PIECES * edge / extent);
        let attributes = (part.all.iter())
            .flat_map(|v| &self.attributes[*v as usize * self.width..][..self.width]);
        let attributes: Vec<f32> = attributes.copied().collect();
        let held: Vec<bool> = (part.all.iter())
            .map(|v| {
                let v = *v as usize;
                shared[self.places[v] as usize] || self.of.held.get(v).is_some_and(|held| *held)
            })
            .collect();
        let goal = all.len() / 6 * 3;
        let vertices = part.vertices();
        let mut error = 0.0;
        let mut out = simplify_with_attributes_and_locks(
            &part.indices,
            &vertices,
            &attributes,
            &weights,
            self.width * size_of::<f32>(),
            &held,
            goal,
            f32::MAX,
            SimplifyOptions::ErrorAbsolute
                | SimplifyOptions::ErrorClamped
                | SimplifyOptions::Permissive,
            Some(&mut error),
        );
        if out.len() > goal {
            out = simplify_sloppy_with_locks(
                &out,
                &vertices,
                &held,
                goal,
                f32::MAX,
                Some(&mut error),
            );
            error *= extent * SLOPPY;
        }
        if out.len() * 100 > all.len() * STUCK || own.left(&out) < LEFT {
            return None;
        }
        if out.is_empty() {
            // Something has to stand for it.
            out.extend(&part.indices[..3]);
        }
        let out = out.iter().map(|i| part.all[*i as usize]).collect();
        // Nobody sees edges that are smaller than what may stray.
        Some((out, error.min(edge)))
    }

    /// What becomes of a group: how far that strays, and the pieces that it is cut into.
    fn coarser(&self, group: &[Cluster], shared: &[bool]) -> (Bound, Vec<Cluster>) {
        let sphere = |c: &Cluster| {
            let [x, y, z] = c.own.center;
            [x, y, z, c.own.radius]
        };
        let (center, radius) = around(&group.iter().map(sphere).collect::<Vec<_>>());
        let halved = self.halve(group, shared).filter(|_| group.len() > 1);
        let before = group.iter().map(|c| c.own.error).fold(0.0, f32::max);
        let next = Bound {
            center,
            radius,
            error: halved
                .as_ref()
                .map_or(f32::MAX, |(_, error)| error.max(before)),
        };
        let clusters = halved.map(|(indices, _)| self.cut(&indices, Some(next)));
        (next, clusters.unwrap_or_default())
    }
}

fn adapter(positions: &[[f32; 3]]) -> VertexDataAdapter<'_> {
    VertexDataAdapter::new(typed_to_bytes(positions), 12, 0).expect("positions follow each other")
}

/// Some triangles with only the vertices that they use.
struct Local {
    indices: Vec<u32>,
    positions: Vec<[f32; 3]>,
    /// Which each of them is among all.
    all: Vec<u32>,
}

impl Local {
    fn new(of: &Maker, indices: &[u32]) -> Self {
        let mut all = Vec::new();
        let mut new = |i: u32| {
            all.push(i);
            all.len() as u32 - 1
        };
        let indices = if indices.len() > of.places.len() {
            let mut known = vec![u32::MAX; of.places.len()];
            let local = indices.iter().map(|i| {
                let known = &mut known[*i as usize];
                if *known == u32::MAX {
                    *known = new(*i);
                }
                *known
            });
            local.collect()
        } else {
            let mut known = HashMap::with_capacity(indices.len() / 4);
            let local = indices
                .iter()
                .map(|i| *known.entry(*i).or_insert_with(|| new(*i)));
            local.collect()
        };
        Self {
            indices,
            positions: all.iter().map(|i| of.of.positions[*i as usize]).collect(),
            all,
        }
    }

    fn vertices(&self) -> VertexDataAdapter<'_> {
        adapter(&self.positions)
    }
}

fn add(out: &mut Pieces, group: &[Cluster], next: Bound) {
    for cluster in group {
        out.all.push(Piece {
            center: cluster.center,
            radius: cluster.radius,
            own: cluster.own,
            next,
            first: out.indices.len() as u32,
            count: cluster.indices.len() as u32,
        });
        out.indices.extend(&cluster.indices);
    }
}

/// Twice the area of a triangle.
fn double_area([a, b, c]: [[f32; 3]; 3]) -> f64 {
    let (e, f): ([f32; 3], [f32; 3]) = (
        std::array::from_fn(|k| b[k] - a[k]),
        std::array::from_fn(|k| c[k] - a[k]),
    );
    let across = [
        e[1] * f[2] - e[2] * f[1],
        e[2] * f[0] - e[0] * f[2],
        e[0] * f[1] - e[1] * f[0],
    ];
    f64::from(across.iter().map(|v| v * v).sum::<f32>().sqrt())
}

/// As ours, by meshoptimizer.
pub trait Theirs {
    fn coarser(&self, error: f32) -> Vec<u32>;
    fn pieces(&self) -> Pieces;
}

trait Known {
    fn check(&self);
    fn more(&self) -> usize;
    fn width(&self) -> usize;
    fn attributes(&self) -> Vec<f32>;
    fn edge(&self) -> f32;
}

impl Known for Surface<'_> {
    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    fn check(&self) {
        let count = self.positions.len();
        assert!(self.normals.len() == count && self.uvs.len() == count);
        assert!(self.colors.is_empty() || self.colors.len() == count);
        let more = self.more();
        assert!(self.more.len() == more * count && more <= 16);
        assert!(self.held.is_empty() || self.held.len() == count);
        assert!(self.indices.iter().all(|i| (*i as usize) < count));
    }

    /// How many numbers more each vertex has.
    fn more(&self) -> usize {
        self.more.len() / self.positions.len().max(1)
    }

    /// How many [`Surface::attributes`] a vertex has.
    fn width(&self) -> usize {
        5 + self.more() + if self.colors.is_empty() { 0 } else { 4 }
    }

    /// Normals, places in pictures, the rest and colours, for one vertex after the other.
    fn attributes(&self) -> Vec<f32> {
        let more = self.more();
        let mut attributes = Vec::with_capacity(self.positions.len() * self.width());
        for (i, ([x, y, z], [u, v])) in self.normals.iter().zip(self.uvs).enumerate() {
            attributes.extend([x, y, z, u, v]);
            attributes.extend(&self.more[i * more..][..more]);
            attributes.extend(self.colors.get(i).into_iter().flatten());
        }
        attributes
    }

    /// How long the edges of its triangles are, more or less.
    fn edge(&self) -> f32 {
        let area: f64 = (self.indices.as_chunks::<3>().0.iter())
            .map(|t| double_area(t.map(|i| self.positions[i as usize])))
            .sum();
        (area / (self.indices.len() / 3).max(1) as f64).sqrt() as f32
    }
}

impl Theirs for Surface<'_> {
    /// Triangles that are nowhere further than about `error` from these, in the units of the
    /// positions. What is painted on them moves no further than that either, and light falls on
    /// them alike. There may be as many as before.
    ///
    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    fn coarser(&self, error: f32) -> Vec<u32> {
        self.check();
        let count = self.positions.len();
        let extent = self.extent();
        if self.indices.len() < 6 || extent <= 0.0 || !extent.is_finite() || error <= 0.0 {
            return self.indices.to_vec();
        }
        let place = self.edge().max(PLACE * error);
        let slid = self.length_of_uv() / place;
        let mut weights = vec![TURN, TURN, TURN, slid, slid];
        weights.resize(5 + self.more(), 1.0 / place);
        weights.resize(self.width(), TURN);
        let attributes = self.attributes();
        let none;
        let held = if self.held.is_empty() {
            none = vec![false; count];
            &none
        } else {
            self.held
        };
        let adapter = VertexDataAdapter::new(typed_to_bytes(self.positions), 12, 0)
            .expect("positions follow each other");
        let mut out = simplify_with_attributes_and_locks(
            self.indices,
            &adapter,
            &attributes,
            &weights,
            weights.len() * size_of::<f32>(),
            held,
            0,
            error,
            SimplifyOptions::ErrorAbsolute | SimplifyOptions::Permissive | SimplifyOptions::Prune,
            None,
        );
        optimize_vertex_cache_in_place(&mut out, count);
        out
    }

    /// Cuts it into pieces and makes coarser ones.
    ///
    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    fn pieces(&self) -> Pieces {
        self.check();
        let extent = self.extent();
        if self.indices.len() < 3 || extent <= 0.0 || !extent.is_finite() {
            return Pieces::default();
        }
        let attributes = self.attributes();
        let maker = Maker {
            width: attributes.len() / self.positions.len(),
            attributes,
            slid: self.length_of_uv(),
            places: generate_position_remap(&adapter(self.positions)),
            of: self,
        };
        let mut out = Pieces::default();
        let mut clusters = maker.first();
        while !clusters.is_empty() {
            let groups = maker.groups(clusters);
            let shared = maker.shared(&groups);
            let coarser = threads::each(groups.len(), |i| maker.coarser(&groups[i], &shared));
            clusters = Vec::new();
            for (group, (next, made)) in groups.iter().zip(coarser) {
                add(&mut out, group, next);
                clusters.extend(made);
            }
            // The first round has all of the surface itself.
            if out.finest == 0 {
                out.finest = out.indices.len();
            }
        }
        out
    }
}
