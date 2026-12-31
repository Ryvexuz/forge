//! Surfaces as graphics cards like them: triangles and vertices in a good order, cut into small pieces with bounds, and
//! with fewer triangles. For models with pictures and materials there is [`crate::Surface`] and [`crate::simpler`].
//!
//! What the bounds of a piece say follows `meshletutils.cpp` by Arseny Kapoulkine in meshoptimizer (MIT).
use crate::cut::{AT_ONCE, Kind, along, around_points, first_there, pieces};
use crate::order::{Hand, outside_first, triangles, vertices};
use crate::quant::{FxHashMap, compute_aabb, cross3, dot3, sub3};
use crate::simpler::{Known, Until, Whole};

const NONE: u32 = u32::MAX;
/// How many more vertices a card may have to take so that what is hidden is drawn last.
const MORE: f32 = 1.05;

/// How often vertices have to be worked out when a card has the 16 that came last at hand.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VertexCacheMetrics {
    pub vertices_transformed: u32,
    /// For each triangle, and for each vertex.
    pub acmr: f32,
    pub atvr: f32,
}

/// A surface with fewer triangles.
#[derive(Clone, Debug, PartialEq)]
pub struct SimplifyOutput {
    pub indices: Vec<[u32; 3]>,
    /// How far it strays, in parts of the longest side of the box around the surface.
    pub relative_error: f32,
}

/// One of the pieces in a [`MeshletBatch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshletDescriptor {
    pub vertex_offset: u32,
    pub triangle_offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
    /// A sphere around it.
    pub center: [f32; 3],
    pub radius: f32,
    /// Where its triangles look, more or less. All look away from somebody for whom `dot(center - eye, cone_axis) >=
    /// cone_cutoff * length(center - eye) + radius`. If they look in too many ways this is none and one.
    pub cone_axis: [f32; 3],
    pub cone_cutoff: f32,
}

/// Neighbouring triangles in small pieces, each with a list of the vertices that it needs.
#[derive(Clone, Debug, Default)]
pub struct MeshletBatch {
    pub descriptors: Vec<MeshletDescriptor>,
    pub vertex_indices: Vec<u32>,
    /// Numbers in the list of the piece.
    pub triangle_indices: Vec<[u8; 3]>,
}

/// How much a card has to do for triangles in this order.
///
/// # Panics
/// If an index has no vertex, as all of these.
pub fn analyze_acmr(indices: &[[u32; 3]], vertex_count: usize) -> VertexCacheMetrics {
    if indices.is_empty() {
        return VertexCacheMetrics::default();
    }
    let mut hand = Hand::new(vertex_count);
    let taken: u32 = indices.iter().map(|t| hand.take(*t)).sum();
    VertexCacheMetrics {
        vertices_transformed: taken,
        acmr: taken as f32 / indices.len() as f32,
        atvr: taken as f32 / hand.met() as f32,
    }
}

/// The same triangles in an order in which few vertices have to be worked out again.
pub fn optimize_mesh_vertex_cache(indices: &[[u32; 3]], vertex_count: usize) -> Vec<[u32; 3]> {
    triangles(indices, vertex_count)
}

/// The same triangles in an order in which more of what is hidden comes last. They have to come from
/// [`optimize_mesh_vertex_cache`], and at most `threshold` times as many vertices have to be worked out, more or less.
pub fn optimize_mesh_overdraw(
    vcache_indices: &[[u32; 3]],
    positions: &[[f32; 3]],
    threshold: f32,
) -> Vec<[u32; 3]> {
    outside_first(vcache_indices, positions, threshold)
}

/// Optimized positions, normals, colors and triangle indices, in that order.
pub type OptimizedMesh = (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[u32; 3]>);

/// Triangles in a good order for all of the above, and vertices in the order in which those need them. Those that no
/// triangle needs are gone. Normals and colors stay as they are if there is not one for each position.
pub fn optimize_mesh_pipeline(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    colors: &[[f32; 3]],
    indices: &[[u32; 3]],
) -> OptimizedMesh {
    if indices.is_empty() || positions.is_empty() {
        return (
            positions.to_vec(),
            normals.to_vec(),
            colors.to_vec(),
            indices.to_vec(),
        );
    }
    let mut indices = outside_first(&triangles(indices, positions.len()), positions, MORE);
    let was = vertices(&mut indices, positions.len());
    let of = |all: &[[f32; 3]]| {
        if all.len() == positions.len() {
            was.iter().map(|i| all[*i as usize]).collect()
        } else {
            all.to_vec()
        }
    };
    (of(positions), of(normals), of(colors), indices)
}

/// At most about `target_tris` of the triangles, or as few as can be while nothing strays further than `target_error` parts
/// of the longest side of the box around them. With `lock_border` vertices stay where the surface ends.
pub fn simplify_qem(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    target_tris: usize,
    target_error: f32,
    lock_border: bool,
) -> SimplifyOutput {
    let locked = if lock_border {
        ends(positions, indices)
    } else {
        Vec::new()
    };
    simplify_qem_with_locks(positions, indices, &locked, target_tris, target_error)
}

/// The same, while all vertices stay for which `locked_vertices` says so.
///
/// # Panics
/// If an index has no vertex, or if there are locks but not one for each vertex.
pub fn simplify_qem_with_locks(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    locked_vertices: &[bool],
    target_tris: usize,
    target_error: f32,
) -> SimplifyOutput {
    let (low, high) = compute_aabb(positions);
    let side = sub3(high, low).into_iter().fold(0.0, f32::max);
    if indices.is_empty() || side <= 0.0 {
        return SimplifyOutput {
            indices: indices.to_vec(),
            relative_error: 0.0,
        };
    }
    let whole = Whole {
        indices: indices.as_flattened(),
        positions,
        lit: &[],
        light: 0,
        slid: &[],
        far: 0,
        parts: &[],
        held: locked_vertices,
        moving: false,
    };
    let until = Until {
        triangles: target_tris,
        error: target_error * side,
    };
    let made = whole.piece(Known::default(), until);
    SimplifyOutput {
        indices: made.made.indices.as_chunks::<3>().0.to_vec(),
        relative_error: made.shows / side,
    }
}

/// Which vertices are where the surface ends: at an edge that no other triangle has the other way round.
fn ends(positions: &[[f32; 3]], indices: &[[u32; 3]]) -> Vec<bool> {
    let places = first_there(positions);
    let edges = || {
        let own = indices.iter().map(|t| t.map(|i| places[i as usize]));
        own.flat_map(|[a, b, c]| [(a, b), (b, c), (c, a)])
    };
    let mut known: FxHashMap<(u32, u32), ()> = FxHashMap::default();
    known.extend(edges().map(|edge| (edge, ())));
    let mut end = vec![false; positions.len()];
    for (a, b) in edges() {
        if !known.contains_key(&(b, a)) {
            end[a as usize] = true;
            end[b as usize] = true;
        }
    }
    places.iter().map(|p| end[*p as usize]).collect()
}

/// Cuts triangles into pieces with at most so many vertices, up to 256, and triangles. With a `cone_weight` of up to one those
/// of a piece look in much the same way, so that more of them can be left out from behind, but there are more pieces.
///
/// # Panics
/// If an index has no vertex.
pub fn build_meshlets(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    max_vertices: usize,
    max_triangles: usize,
    cone_weight: f32,
) -> MeshletBatch {
    if indices.is_empty() {
        return MeshletBatch::default();
    }
    let triangles = max_triangles.clamp(1, 512);
    let kind = Kind {
        triangles,
        least: triangles,
        vertices: max_vertices.clamp(3, 256),
        corner: NEW,
        turn: cone_weight,
    };
    let at = |t: &[u32; 3]| t.map(|i| positions[i as usize]);
    let part = |own: &[[u32; 3]]| {
        // Only the vertices of this part have numbers.
        let mut local = own.to_vec();
        let was = vertices(&mut local, positions.len());
        // What lies on both sides of a seam or a hard edge is next to each other too.
        let points: Vec<[f32; 3]> = was.iter().map(|i| positions[*i as usize]).collect();
        let places = first_there(&points);
        let corners = local.iter().map(|t| t.map(|i| places[i as usize]));
        let corners = (corners.collect(), was.len());
        let vertices = Some((local.clone(), was.len()));
        let (piece, count) = pieces(corners, vertices, |t| at(&own[t]), kind);
        batch(positions, &local, &was, &piece, count)
    };
    if indices.len() <= AT_ONCE {
        return part(indices);
    }
    let middle = |t: &[u32; 3]| {
        let [a, b, c] = at(t);
        std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0)
    };
    let order = along(&indices.iter().map(middle).collect::<Vec<_>>());
    let parts: Vec<&[u32]> = order.chunks(AT_ONCE).collect();
    let made = threads::each(parts.len(), |i| {
        part(
            &parts[i]
                .iter()
                .map(|t| indices[*t as usize])
                .collect::<Vec<_>>(),
        )
    });
    let mut out = MeshletBatch::default();
    for made in made {
        let (v, t) = (out.vertex_indices.len(), out.triangle_indices.len());
        out.descriptors
            .extend(made.descriptors.into_iter().map(|d| MeshletDescriptor {
                vertex_offset: d.vertex_offset + v as u32,
                triangle_offset: d.triangle_offset + t as u32,
                ..d
            }));
        out.vertex_indices.extend(made.vertex_indices);
        out.triangle_indices.extend(made.triangle_indices);
    }
    out
}

/// What a new vertex costs a piece, see [`Kind`].
const NEW: f32 = 2.0;

/// Triangles of which each has the number of its piece. `was` says which vertex each of theirs is.
fn batch(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    was: &[u32],
    piece: &[u32],
    count: usize,
) -> MeshletBatch {
    let owners = (0..).zip(piece).map(|(t, piece)| (*piece, t));
    let (start, all) = crate::cut::sorted(count, owners);
    let mut out = MeshletBatch::default();
    out.triangle_indices.reserve(indices.len());
    // The piece that each vertex was last seen in, and its number there.
    let mut seen = vec![(NONE, 0_u8); was.len()];
    let (mut points, mut ways) = (Vec::new(), Vec::new());
    for (piece, own) in (0..).zip(start.windows(2)) {
        let (vertex_offset, triangle_offset) =
            (out.vertex_indices.len(), out.triangle_indices.len());
        points.clear();
        ways.clear();
        for t in &all[own[0] as usize..own[1] as usize] {
            let corners = indices[*t as usize];
            let local = corners.map(|i| {
                let seen = &mut seen[i as usize];
                if seen.0 != piece {
                    *seen = (piece, points.len() as u8);
                    out.vertex_indices.push(was[i as usize]);
                    points.push(positions[was[i as usize] as usize]);
                }
                seen.1
            });
            out.triangle_indices.push(local);
            let [a, b, c] = local.map(|i| points[usize::from(i)]);
            let n = cross3(sub3(b, a), sub3(c, a));
            let twice = dot3(n, n).sqrt();
            // Nobody sees one without surface.
            if twice > 0.0 {
                ways.push(n.map(|v| v / twice));
            }
        }
        let (center, radius) = around_points(&points);
        let (cone_axis, cone_cutoff) = cone(&ways);
        out.descriptors.push(MeshletDescriptor {
            vertex_offset: vertex_offset as u32,
            triangle_offset: triangle_offset as u32,
            vertex_count: points.len() as u32,
            triangle_count: own[1] - own[0],
            center,
            radius,
            cone_axis,
            cone_cutoff,
        });
    }
    out
}

/// A way in the middle of others, and the sine of the largest angle between it and those. None and one if that is nearly a
/// right one.
fn cone(ways: &[[f32; 3]]) -> ([f32; 3], f32) {
    let (middle, _) = around_points(ways);
    let long = dot3(middle, middle).sqrt();
    if long > 0.0 {
        let axis = middle.map(|v| v / long);
        let least = ways.iter().map(|way| dot3(*way, axis)).fold(1.0, f32::min);
        if least > 0.1 {
            return (axis, (1.0 - least * least).sqrt());
        }
    }
    ([0.0; 3], 1.0)
}
