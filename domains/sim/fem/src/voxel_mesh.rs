//! Conforming tetrahedral meshes of closed triangle surfaces by voxel fill.
//!
//! [`voxel_tet_mesh`] lays a regular grid over the surface's bounding box, keeps every cell
//! whose centre is inside the surface, and splits each kept cell into five tetrahedra with
//! the same alternating-parity diagonals as [`TetMesh::structured_box`]. Neighbouring cells
//! therefore always agree on the diagonal of their shared face.
//!
//! # Accuracy
//!
//! The mesh boundary is **stair-stepped**: it follows grid planes, not the input surface.
//! - The enclosed volume differs from the surface's; [`VoxelMeshReport`] states by how much.
//!   The error shrinks with the cell size overall but fluctuates from one grid to the next, so
//!   a slightly finer grid can be slightly worse.
//! - **Surface stress is approximate.** The steps' re-entrant corners are artificial stress
//!   raisers whose peak values grow, rather than converge, as the grid is refined. Do not read
//!   peak surface or notch stress off a voxel mesh. Displacements, reactions and stress a few
//!   cells below the surface are much less affected.
//! - Features thinner than a cell can vanish, thicken or break apart. Check the volume error
//!   and [`VoxelMeshReport::connected_components`].
//!
//! Cells are fitted to the bounding box on each axis, so flat faces on the bounding box (all
//! faces of an axis-aligned box, for example) are reproduced to rounding.

use crate::mesh::{MeshError, TetMesh, Vec3, tet_det6};
use std::collections::HashMap;
use std::fmt;

/// Largest accepted number of grid cells, filled or not.
pub const MAX_GRID_CELLS: usize = 1 << 24;
/// Largest accepted number of filled voxels (each becomes five tetrahedra).
pub const MAX_FILLED_VOXELS: usize = 500_000;
/// Warning carried by every [`VoxelMeshReport`].
pub const SURFACE_STRESS_NOTE: &str = "voxel mesh boundary is stair-stepped: surface stress is \
     approximate and peak values at the steps do not converge with refinement";

/// Tolerance, in cells, within which a surface crossing counts as passing through a cell
/// centre. Absorbs interpolation rounding so coincident sheets fall on the same side.
const CENTER_TOL: f64 = 1e-9;

/// Requested grid resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VoxelResolution {
    /// Largest allowed cell edge, in the surface's length unit. Each axis uses the fewest
    /// equal cells no longer than this that span the bounding box.
    CellSize(f64),
    /// Number of cells along the longest bounding-box axis; other axes use cells of at most
    /// the same length.
    CellsAlongLongestAxis(usize),
}

/// Reasons [`voxel_tet_mesh`] refuses its input.
#[derive(Debug, Clone, PartialEq)]
pub enum VoxelMeshError {
    /// No vertices or no triangles.
    EmptySurface,
    /// A vertex coordinate is NaN or infinite.
    NonFiniteVertex { vertex: usize },
    /// A triangle references a vertex index `>= vertices.len()`.
    IndexOutOfRange { triangle: usize, vertex: usize },
    /// The surface has a hole or a dangling sheet: this edge has an unpaired triangle.
    OpenSurface { edge: [usize; 2] },
    /// The triangles at this edge do not pair up with opposite winding.
    InconsistentOrientation { edge: [usize; 2] },
    /// The surface encloses no (or a non-finite) volume.
    ZeroVolume,
    /// Parts of the surface overlap, or a nested shell is wound the wrong way, so its signed
    /// volume is not the volume of the region it bounds.
    OverlappingSurface,
    /// The cell size is not finite and positive, or the cell count is zero.
    InvalidResolution,
    /// The grid would exceed [`MAX_GRID_CELLS`].
    TooManyCells { cells: f64 },
    /// More than [`MAX_FILLED_VOXELS`] voxels would be filled.
    TooManyVoxels { voxels: usize },
    /// No cell centre is inside the surface: the grid is too coarse.
    NoInteriorVoxels,
    /// The generated mesh failed validation, e.g. because cells are too small for the
    /// floating-point resolution of the coordinates.
    Mesh(MeshError),
}

impl fmt::Display for VoxelMeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySurface => write!(f, "surface has no vertices or no triangles"),
            Self::NonFiniteVertex { vertex } => {
                write!(f, "surface vertex {vertex} has a non-finite coordinate")
            }
            Self::IndexOutOfRange { triangle, vertex } => {
                write!(
                    f,
                    "triangle {triangle} references out-of-range vertex {vertex}"
                )
            }
            Self::OpenSurface { edge } => write!(
                f,
                "surface is not closed: edge {edge:?} has an unpaired triangle"
            ),
            Self::InconsistentOrientation { edge } => write!(
                f,
                "surface triangles at edge {edge:?} are not consistently oriented"
            ),
            Self::ZeroVolume => write!(f, "surface encloses no finite volume"),
            Self::OverlappingSurface => write!(
                f,
                "surface overlaps itself or has a nested shell with the wrong orientation"
            ),
            Self::InvalidResolution => {
                write!(
                    f,
                    "cell size must be finite and positive, cell count at least 1"
                )
            }
            Self::TooManyCells { cells } => write!(
                f,
                "grid of {cells:.3e} cells exceeds the limit of {MAX_GRID_CELLS}"
            ),
            Self::TooManyVoxels { voxels } => write!(
                f,
                "{voxels} filled voxels exceed the limit of {MAX_FILLED_VOXELS}"
            ),
            Self::NoInteriorVoxels => write!(
                f,
                "no voxel centre is inside the surface: use a finer resolution"
            ),
            Self::Mesh(e) => write!(f, "generated mesh is invalid: {e}"),
        }
    }
}

impl std::error::Error for VoxelMeshError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mesh(e) => Some(e),
            _ => None,
        }
    }
}

/// What was generated and how far it is from the input. Lengths and volumes are in the
/// input's length unit.
#[derive(Debug, Clone, PartialEq)]
pub struct VoxelMeshReport {
    /// Volume enclosed by the input triangles (divergence theorem), positive.
    pub surface_volume: f64,
    /// Volume of the filled voxels, and so of the tetrahedral mesh.
    pub voxel_volume: f64,
    /// `|voxel_volume - surface_volume|`.
    pub absolute_volume_error: f64,
    /// `absolute_volume_error / surface_volume`.
    pub relative_volume_error: f64,
    /// Number of filled voxels, including `repaired_voxels`.
    pub voxel_count: usize,
    /// Voxels whose centre is outside the surface, filled because their neighbours touched
    /// only along an edge or at a corner (a spurious hinge). Included in the volume error.
    pub repaired_voxels: usize,
    /// Face-connected bodies in the mesh. Each one needs its own supports in a static solve.
    pub connected_components: usize,
    /// Grid cells per axis.
    pub grid: [usize; 3],
    /// Cell edge lengths per axis, after fitting to the bounding box.
    pub cell_size: Vec3,
    /// Always `true`: see [`SURFACE_STRESS_NOTE`] and the module documentation.
    pub surface_stress_approximate: bool,
    /// Human-readable form of the flag above, [`SURFACE_STRESS_NOTE`].
    pub note: &'static str,
}

/// Result of [`voxel_tet_mesh`].
#[derive(Debug, Clone, PartialEq)]
pub struct VoxelTetMesh {
    /// Conforming mesh that passes [`TetMesh::validate`].
    pub mesh: TetMesh,
    pub report: VoxelMeshReport,
}

/// Fills a closed triangle surface with a conforming, positively oriented tetrahedral mesh.
///
/// Vertices with identical coordinates are treated as one, so unindexed (STL-style) triangles
/// work, and triangles that then repeat a vertex are ignored. Every edge must be used equally
/// often in both directions. The surface may be wound outward or inward as a whole, and may
/// have several shells; cavity shells must be wound opposite to the shell around them.
///
/// A cell is filled when its centre is inside the surface. A centre exactly on the surface is
/// assigned by a fixed half-open rule, so abutting solids neither both claim it nor both miss
/// it. Voxels meeting only along an edge or at a corner are then joined by filling
/// neighbours, counted in [`VoxelMeshReport::repaired_voxels`].
///
/// The boundary is stair-stepped, so surface stress computed on the mesh is approximate; see
/// the [module documentation](self).
///
/// # Errors
///
/// See [`VoxelMeshError`]. Open, inconsistently oriented and overlapping surfaces are refused.
pub fn voxel_tet_mesh(
    vertices: &[Vec3],
    triangles: &[[usize; 3]],
    resolution: VoxelResolution,
) -> Result<VoxelTetMesh, VoxelMeshError> {
    let surface = closed_triangles(vertices, triangles)?;
    let (lo, hi) = bounds(&surface);
    let signed_volume = signed_volume(&surface, (lo + hi) * 0.5);
    let surface_volume = signed_volume.abs();
    if !surface_volume.is_finite() || surface_volume <= 0.0 {
        return Err(VoxelMeshError::ZeroVolume);
    }

    let grid = Grid::fit(lo, hi, resolution)?;
    let mut filled = grid.fill(&surface, signed_volume < 0.0)?;
    let sampled = filled.iter().filter(|&&f| f).count();
    if sampled == 0 {
        return Err(VoxelMeshError::NoInteriorVoxels);
    }
    if sampled > MAX_FILLED_VOXELS {
        return Err(VoxelMeshError::TooManyVoxels { voxels: sampled });
    }
    let repaired_voxels = grid.join_edge_and_corner_contacts(&mut filled);
    let voxel_count = sampled + repaired_voxels;
    if voxel_count > MAX_FILLED_VOXELS {
        return Err(VoxelMeshError::TooManyVoxels {
            voxels: voxel_count,
        });
    }

    let mesh = grid.tetrahedralize(&filled, voxel_count)?;
    let cell = grid.cell;
    let voxel_volume = voxel_count as f64 * (cell.x * cell.y * cell.z);
    let absolute_volume_error = (voxel_volume - surface_volume).abs();
    Ok(VoxelTetMesh {
        mesh,
        report: VoxelMeshReport {
            surface_volume,
            voxel_volume,
            absolute_volume_error,
            relative_volume_error: absolute_volume_error / surface_volume,
            voxel_count,
            repaired_voxels,
            connected_components: grid.count_components(&filled),
            grid: grid.n,
            cell_size: cell,
            surface_stress_approximate: true,
            note: SURFACE_STRESS_NOTE,
        },
    })
}

/// Checks the surface and returns its non-degenerate triangles as corner positions.
fn closed_triangles(
    vertices: &[Vec3],
    triangles: &[[usize; 3]],
) -> Result<Vec<[Vec3; 3]>, VoxelMeshError> {
    if vertices.is_empty() || triangles.is_empty() {
        return Err(VoxelMeshError::EmptySurface);
    }
    if let Some(vertex) = vertices.iter().position(|p| !p.is_finite()) {
        return Err(VoxelMeshError::NonFiniteVertex { vertex });
    }
    // First vertex at each position. Adding zero maps -0.0 to 0.0.
    let mut first_at = HashMap::with_capacity(vertices.len());
    let weld: Vec<usize> = vertices
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let key = [p.x, p.y, p.z].map(|c| (c + 0.0).to_bits());
            *first_at.entry(key).or_insert(i)
        })
        .collect();

    let mut kept = Vec::with_capacity(triangles.len());
    for (triangle, t) in triangles.iter().enumerate() {
        if let Some(&vertex) = t.iter().find(|&&v| v >= vertices.len()) {
            return Err(VoxelMeshError::IndexOutOfRange { triangle, vertex });
        }
        let [a, b, c] = t.map(|v| weld[v]);
        if a != b && b != c && c != a {
            kept.push([a, b, c]);
        }
    }

    // Uses of each undirected edge in the (ascending, descending) direction.
    let mut edges: HashMap<[usize; 2], (usize, usize)> = HashMap::with_capacity(2 * kept.len());
    let directed = |[a, b, c]: [usize; 3]| [(a, b), (b, c), (c, a)];
    for (u, v) in kept.iter().copied().flat_map(directed) {
        let uses = edges.entry([u.min(v), u.max(v)]).or_default();
        if u < v {
            uses.0 += 1;
        } else {
            uses.1 += 1;
        }
    }
    // Scan in triangle order so the reported edge is deterministic. A hole outranks a flip.
    let mut flipped = None;
    for (u, v) in kept.iter().copied().flat_map(directed) {
        let edge = [u.min(v), u.max(v)];
        let (up, down) = edges[&edge];
        if !(up + down).is_multiple_of(2) {
            return Err(VoxelMeshError::OpenSurface { edge });
        }
        if up != down {
            flipped = flipped.or(Some(edge));
        }
    }
    if let Some(edge) = flipped {
        return Err(VoxelMeshError::InconsistentOrientation { edge });
    }
    if kept.is_empty() {
        return Err(VoxelMeshError::ZeroVolume);
    }
    Ok(kept.iter().map(|t| t.map(|v| vertices[v])).collect())
}

fn bounds(surface: &[[Vec3; 3]]) -> (Vec3, Vec3) {
    let first = surface[0][0];
    surface
        .iter()
        .flatten()
        .fold((first, first), |(lo, hi), p| {
            (
                Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z)),
                Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z)),
            )
        })
}

/// Divergence-theorem volume, positive for outward winding. `about` only affects rounding.
fn signed_volume(surface: &[[Vec3; 3]], about: Vec3) -> f64 {
    surface
        .iter()
        .map(|&[a, b, c]| (a - about).dot((b - about).cross(c - about)))
        .sum::<f64>()
        / 6.0
}

/// Regular grid spanning the surface's bounding box.
struct Grid {
    origin: Vec3,
    cell: Vec3,
    n: [usize; 3],
}

impl Grid {
    fn fit(lo: Vec3, hi: Vec3, resolution: VoxelResolution) -> Result<Self, VoxelMeshError> {
        let extent = hi - lo;
        let ext = [extent.x, extent.y, extent.z];
        let max_cell = match resolution {
            VoxelResolution::CellSize(h) => h,
            VoxelResolution::CellsAlongLongestAxis(0) => {
                return Err(VoxelMeshError::InvalidResolution);
            }
            VoxelResolution::CellsAlongLongestAxis(n) => {
                ext.iter().fold(0.0_f64, |a, &b| a.max(b)) / n as f64
            }
        };
        if !max_cell.is_finite() || max_cell <= 0.0 {
            return Err(VoxelMeshError::InvalidResolution);
        }
        let counts = ext.map(|e| {
            // Do not add a cell because of rounding in an exact multiple.
            let r = e / max_cell;
            let nearest = r.round();
            let whole = if (r - nearest).abs() <= 1e-9 * nearest {
                nearest
            } else {
                r.ceil()
            };
            whole.max(1.0)
        });
        let cells = counts[0] * counts[1] * counts[2];
        // Every count is at least 1, so this also bounds each axis before the casts.
        if !cells.is_finite() || cells > MAX_GRID_CELLS as f64 {
            return Err(VoxelMeshError::TooManyCells { cells });
        }
        Ok(Self {
            origin: lo,
            cell: Vec3::new(ext[0] / counts[0], ext[1] / counts[1], ext[2] / counts[2]),
            n: counts.map(|c| c as usize),
        })
    }

    fn cell_index(&self, i: usize, j: usize, k: usize) -> usize {
        (k * self.n[1] + j) * self.n[0] + i
    }

    /// Flags the cells whose centre is inside the surface, by the winding number along +x.
    ///
    /// Rows of cell centres are lines of constant (y, z). A triangle crosses such a line when
    /// the line lies between the triangle's two edges that span its z. Whether an edge spans
    /// z, and on which side of the line it passes, depends only on the edge's end points and
    /// not on the triangle. Triangles sharing an edge thus always agree, and the signed
    /// crossings of a closed surface sum to zero on every line: rays through vertices or
    /// along edges cannot leak.
    fn fill(&self, surface: &[[Vec3; 3]], inward: bool) -> Result<Vec<bool>, VoxelMeshError> {
        let [nx, ny, nz] = self.n;
        let centers = |lo: f64, h: f64, n: usize| -> Vec<f64> {
            (0..n).map(|i| lo + (i as f64 + 0.5) * h).collect()
        };
        let xs = centers(self.origin.x, self.cell.x, nx);
        let ys = centers(self.origin.y, self.cell.y, ny);
        let zs = centers(self.origin.z, self.cell.z, nz);
        let (tol_x, tol_y) = (CENTER_TOL * self.cell.x, CENTER_TOL * self.cell.y);

        // crossings[cell]: signed crossings between this centre and the next one along +x.
        let mut crossings = vec![0_i32; nx * ny * nz];
        for t in surface {
            let z_min = t[0].z.min(t[1].z).min(t[2].z);
            let z_max = t[0].z.max(t[1].z).max(t[2].z);
            let k0 = zs.partition_point(|&z| z < z_min);
            let k1 = zs.partition_point(|&z| z < z_max);
            for (k, &z) in zs.iter().enumerate().take(k1).skip(k0) {
                // The half-open z test selects exactly one rising and one falling edge.
                let (mut rising, mut falling) = (None, None);
                for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                    if a.z <= z && z < b.z {
                        rising = Some(edge_at(a, b, z));
                    } else if b.z <= z && z < a.z {
                        falling = Some(edge_at(b, a, z));
                    }
                }
                let (Some(up), Some(down)) = (rising, falling) else {
                    continue;
                };
                // The normal's x component is positive when the rising edge has larger y.
                let (left, right, sign) = if up.0 > down.0 {
                    (down, up, 1)
                } else {
                    (up, down, -1)
                };
                let j0 = ys.partition_point(|&y| y + tol_y < left.0);
                let j1 = ys.partition_point(|&y| y + tol_y < right.0);
                for (j, &y) in ys.iter().enumerate().take(j1).skip(j0) {
                    let s = ((y - left.0) / (right.0 - left.0)).clamp(0.0, 1.0);
                    let x = left.1 + s * (right.1 - left.1);
                    let before = xs.partition_point(|&c| c + tol_x < x);
                    if before > 0 {
                        crossings[self.cell_index(before - 1, j, k)] += sign;
                    }
                }
            }
        }

        let outward = if inward { -1 } else { 1 };
        let mut filled = vec![false; crossings.len()];
        for (row, out) in crossings.chunks(nx).zip(filled.chunks_mut(nx)) {
            let mut winding = 0;
            for (c, f) in row.iter().zip(out).rev() {
                winding += c * outward;
                *f = match winding {
                    0 => false,
                    1 => true,
                    _ => return Err(VoxelMeshError::OverlappingSurface),
                };
            }
        }
        Ok(filled)
    }

    /// Occupancy of the eight cells around grid node `(i, j, k)`, bit `dx + 2 dy + 4 dz` for
    /// cell `(i - 1 + dx, ..)`, and which of those cells are in the grid.
    fn around_node(&self, filled: &[bool], node: [usize; 3]) -> (u8, u8) {
        let (mut occupied, mut in_grid) = (0, 0);
        for bit in 0..8 {
            if let Some(cell) = self.cell_at_node(node, bit) {
                in_grid |= 1 << bit;
                if filled[self.cell_index(cell[0], cell[1], cell[2])] {
                    occupied |= 1 << bit;
                }
            }
        }
        (occupied, in_grid)
    }

    fn cell_at_node(&self, node: [usize; 3], bit: usize) -> Option<[usize; 3]> {
        let mut cell = [0; 3];
        for axis in 0..3 {
            cell[axis] = (node[axis] + (bit >> axis & 1)).checked_sub(1)?;
            if cell[axis] >= self.n[axis] {
                return None;
            }
        }
        Some(cell)
    }

    /// Fills cells until the voxel solid has a manifold boundary; returns how many.
    ///
    /// The boundary is a disc around a node exactly when the filled cells and the empty cells
    /// at that node are each face-connected. This rules out bodies joined only by an edge or
    /// a corner, which the solver would treat as a hinge or ball joint. Filling every in-grid
    /// cell at a node always satisfies the rule, so a repair exists, and cells are only ever
    /// added, so the loop ends.
    fn join_edge_and_corner_contacts(&self, filled: &mut [bool]) -> usize {
        let [nx, ny, nz] = self.n;
        let mut added = 0;
        let mut pending = Vec::new();
        for k in 0..=nz {
            for j in 0..=ny {
                for i in 0..=nx {
                    pending.push([i, j, k]);
                    while let Some(node) = pending.pop() {
                        let (occupied, in_grid) = self.around_node(filled, node);
                        if is_manifold_node(occupied) {
                            continue;
                        }
                        let fill = (1..=u8::MAX)
                            .filter(|m| m & occupied == 0 && m & !in_grid == 0)
                            .filter(|m| is_manifold_node(occupied | m))
                            .min_by_key(|m| m.count_ones())
                            .unwrap_or(in_grid & !occupied);
                        for bit in (0..8).filter(|b| fill >> b & 1 == 1) {
                            if let Some([ci, cj, ck]) = self.cell_at_node(node, bit) {
                                filled[self.cell_index(ci, cj, ck)] = true;
                                added += 1;
                                pending.extend(
                                    (0..8).map(|c| {
                                        [ci + (c & 1), cj + (c >> 1 & 1), ck + (c >> 2 & 1)]
                                    }),
                                );
                            }
                        }
                    }
                }
            }
        }
        added
    }

    fn count_components(&self, filled: &[bool]) -> usize {
        let [nx, ny, nz] = self.n;
        let mut todo = filled.to_vec();
        let mut stack = Vec::new();
        let mut components = 0;
        for start in 0..todo.len() {
            if !std::mem::take(&mut todo[start]) {
                continue;
            }
            components += 1;
            stack.push(start);
            while let Some(c) = stack.pop() {
                let (i, j, k) = (c % nx, c / nx % ny, c / (nx * ny));
                for (inside, next) in [
                    (i > 0, c.wrapping_sub(1)),
                    (i + 1 < nx, c + 1),
                    (j > 0, c.wrapping_sub(nx)),
                    (j + 1 < ny, c + nx),
                    (k > 0, c.wrapping_sub(nx * ny)),
                    (k + 1 < nz, c + nx * ny),
                ] {
                    if inside && std::mem::take(&mut todo[next]) {
                        stack.push(next);
                    }
                }
            }
        }
        components
    }

    /// Splits each filled cell into five tets, sharing corner nodes between cells. Nodes are
    /// numbered x fastest, then y, then z, like [`TetMesh::structured_box`].
    fn tetrahedralize(
        &self,
        filled: &[bool],
        voxel_count: usize,
    ) -> Result<TetMesh, VoxelMeshError> {
        const UNUSED: usize = usize::MAX;
        let [nx, ny, nz] = self.n;
        let corner = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;
        let mut node_of = vec![UNUSED; (nx + 1) * (ny + 1) * (nz + 1)];
        let mut nodes = Vec::new();
        for k in 0..=nz {
            for j in 0..=ny {
                for i in 0..=nx {
                    if self.around_node(filled, [i, j, k]).0 != 0 {
                        node_of[corner(i, j, k)] = nodes.len();
                        nodes.push(Vec3::new(
                            self.origin.x + i as f64 * self.cell.x,
                            self.origin.y + j as f64 * self.cell.y,
                            self.origin.z + k as f64 * self.cell.z,
                        ));
                    }
                }
            }
        }

        // Corners are numbered dx + 2 dy + 4 dz. The two splits are mirror images, so cells of
        // opposite parity put the same diagonal on the face between them.
        const EVEN: [[usize; 4]; 5] = [
            [0, 1, 3, 5],
            [0, 3, 2, 6],
            [0, 4, 5, 6],
            [7, 3, 5, 6],
            [0, 3, 5, 6],
        ];
        const ODD: [[usize; 4]; 5] = [
            [1, 3, 2, 7],
            [0, 1, 2, 4],
            [1, 5, 7, 4],
            [2, 7, 6, 4],
            [1, 2, 7, 4],
        ];
        let mut tets = Vec::with_capacity(5 * voxel_count);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    if !filled[self.cell_index(i, j, k)] {
                        continue;
                    }
                    let split = if (i + j + k).is_multiple_of(2) {
                        EVEN
                    } else {
                        ODD
                    };
                    for local in split {
                        let mut t = local
                            .map(|c| node_of[corner(i + (c & 1), j + (c >> 1 & 1), k + (c >> 2))]);
                        if tet_det6(&nodes, t) < 0.0 {
                            t.swap(2, 3);
                        }
                        tets.push(t);
                    }
                }
            }
        }
        TetMesh::from_validated(nodes, tets).map_err(VoxelMeshError::Mesh)
    }
}

/// `(y, x)` where the edge from `lo` up to `hi` (`lo.z < hi.z`) meets the plane at `z`.
fn edge_at(lo: Vec3, hi: Vec3, z: f64) -> (f64, f64) {
    let s = (z - lo.z) / (hi.z - lo.z);
    (lo.y + s * (hi.y - lo.y), lo.x + s * (hi.x - lo.x))
}

/// Whether both the filled and the empty cells of a 2x2x2 block are face-connected.
fn is_manifold_node(occupied: u8) -> bool {
    let connected = |set: u8| {
        let mut reached = set & set.wrapping_neg();
        loop {
            // Neighbours along x, y and z differ in bit 0, 1 and 2 of the cell number.
            let grown = (reached
                | (reached & 0x55) << 1
                | (reached & 0xAA) >> 1
                | (reached & 0x33) << 2
                | (reached & 0xCC) >> 2
                | reached << 4
                | reached >> 4)
                & set;
            if grown == reached {
                return reached == set;
            }
            reached = grown;
        }
    };
    connected(occupied) && connected(!occupied)
}
