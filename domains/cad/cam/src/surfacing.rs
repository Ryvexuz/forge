//! 3-axis surface finishing over a triangle mesh (for example a tessellated B-rep).
//!
//! # Toolpath generation ([`crate::Operation::Surface3Axis`])
//!
//! * **Drop-cutter.** For a tool axis position `(x, y)` the tool is lowered until it
//!   touches the mesh. For a ball nose of radius `R` the ball centre height is the
//!   maximum over every nearby triangle of the vertex, edge and facet contact heights;
//!   the programmed tool tip is `centre_z - R`. For a flat end mill (used only by the
//!   verifier) the tip height is the maximum surface height under the tool disc.
//! * **Parallel raster.** Zig-zag passes along X. The nominal Y stepover is the
//!   smaller of `CuttingParams::stepover_mm` and the ball-nose scallop stepover
//!   `s = 2 * sqrt(h * (2R - h))` evaluated for the scallop budget `h - tolerance`
//!   (the chordal tolerance is reserved out of the scallop budget). Each pair of
//!   adjacent passes is then checked on slopes and in concave regions: the cusp of
//!   the two ball cross-sections is computed and its distance to the mesh measured.
//!   A pass is inserted half-way while the cusp exceeds the budget. Refinement stops
//!   at a Y spacing of `max(tolerance, 1 µm)`. Below that spacing the residual is rest
//!   material that the ball cannot reach (concave radius smaller than `R` or
//!   near-vertical walls), and waterline finishing should be used there.
//!   Along each pass, drop-cutter samples are spaced at most `sqrt(8 R tol)` (in 3D).
//!   They are bisected until the linear chord is within `tolerance` of the drop-cutter
//!   surface. The convex parts of a ball offset surface have a radius of at least `R`,
//!   so this bounds the chordal gouge to `tolerance`.
//! * **Waterline.** Constant-Z contours of the drop-cutter tip height field. A
//!   drop-cutter grid with spacing `sqrt(8 R tol)` is contoured with marching squares.
//!   Saddles are resolved by an extra drop-cutter sample at the cell centre, and every
//!   crossing is located by bisection on the air side (`tip(x, y) < level`). Levels go
//!   top-down with `dz = min(stepdown, s)`. This bounds the scallop on steep walls;
//!   shallow regions belong to the raster strategy.
//!
//! # Verification ([`simulate_and_verify_surface_gcode`])
//!
//! The RS-274 program is parsed back and every `G00`/`G01` segment is sampled. A
//! ball-nose sample gouges when the tool axis above the tip (the ball centre and the
//! vertical shank of a 3-axis cutter) is closer than `R - gouge_tol` to the mesh (true
//! 3D distance). A flat-end sample gouges when its tip is more than
//! `gouge_tol` below the flat drop-cutter height. A rapid crashes when it penetrates
//! the mesh or cuts into the stock material that is left. The material is tracked as a
//! tool-envelope heightmap that `G01` moves remove. Surface error is the largest
//! `|distance - R|` along `G01` segments whose two endpoints touch the surface.

use std::cell::Cell;
use std::collections::BTreeMap;

use crate::error::CamError;
use crate::gcode::parse_gcode_rs274;
use crate::toolpath::{
    CuttingParams, Operation, StockSpec, ToolMove, ToolProfile, ToolSpec, Toolpath,
};

/// Maximum vertex count accepted for a [`SurfaceMesh`].
pub const MAX_SURFACE_VERTICES: usize = 1_048_576;
/// Maximum triangle count accepted for a [`SurfaceMesh`].
pub const MAX_SURFACE_TRIANGLES: usize = 2_097_152;
const MAX_ABS_COORD_MM: f64 = 1.0e6;
const MAX_INDEX_CELLS_PER_AXIS: usize = 1024;
/// Same limit as the RS-274 exporter (`MAX_GCODE_MOVES`).
const MAX_SURFACE_MOVES: usize = 262_144;
const MAX_RASTER_PASSES: usize = 16_384;
const MAX_RASTER_PROFILE_SAMPLES: usize = 65_536;
/// Cap on stored scallop-profile cells (passes x profile samples, one `Option<f64>`
/// each) for one raster region. Each count above is capped on its own, but their
/// product was not: 16_384 x 65_537 cells x 16 bytes is about 17.2 GB.
///
/// 2^26 cells x 16 bytes = 1 GiB of stored profiles. The base passes stay alive while
/// the refined copy is built, so the peak is about 2 GiB plus the per-level profiles
/// on the refinement stack (one per level, at most ~32 levels). Headroom: the largest
/// existing fixture is 161 passes x 102 samples (~16k cells, the refined dome raster),
/// and a 1 m x 1 m region at 0.25 mm stepover needs 4_001 x 8_001 = 32M base cells.
/// Up to 4_096 samples (a region up to 2_048 stepovers wide) the full
/// `MAX_RASTER_PASSES` stays available; wider regions get
/// `MAX_RASTER_PROFILE_CELLS / samples` passes, refinement included.
const MAX_RASTER_PROFILE_CELLS: usize = 1 << 26;
const MAX_WATERLINE_GRID_NODES: usize = 4_194_304;
const MAX_WATERLINE_LEVELS: usize = 4096;
const MAX_REFINE_DEPTH: u32 = 32;
const MAX_BACKPLOT_SAMPLES: usize = 33_554_432;
const MAX_BACKPLOT_CELLS: usize = 4_194_304;
const MIN_TOLERANCE_MM: f64 = 1e-4;
const CONTOUR_BISECTION_STEPS: usize = 18;
/// Facets steeper than this (unit-normal Z) are handled by their edges and vertices.
const FACET_NZ_MIN: f64 = 1e-6;
/// Distance band above the ball surface in which the verifier measures exact gaps.
const GAP_QUERY_BAND_MM: f64 = 1.0;

/// Indexed triangle mesh describing the target surface (Z up, millimetres).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SurfaceMesh {
    pub vertices: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

impl SurfaceMesh {
    /// Builds a mesh and runs [`SurfaceMesh::validate`] on it.
    pub fn new(vertices: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Result<Self, CamError> {
        let mesh = Self {
            vertices,
            triangles,
        };
        mesh.validate()?;
        Ok(mesh)
    }

    /// Converts an OCCT B-rep tessellation (for example `OcctShape::tessellate`) into a
    /// surface mesh, then validates it. Every face is kept: downward-facing and vertical
    /// facets never raise the drop-cutter height but do take part in gouge checks.
    pub fn from_occt_tessellation(
        tess: &brep_kernel::occt_native::OcctTessellation,
    ) -> Result<Self, CamError> {
        if tess.vertices.len() > MAX_SURFACE_VERTICES {
            return Err(CamError::resource_limit(format!(
                "OCCT tessellation vertex count {} exceeds {MAX_SURFACE_VERTICES}",
                tess.vertices.len()
            )));
        }
        if tess.triangles.len() > MAX_SURFACE_TRIANGLES {
            return Err(CamError::resource_limit(format!(
                "OCCT tessellation triangle count {} exceeds {MAX_SURFACE_TRIANGLES}",
                tess.triangles.len()
            )));
        }
        let vertices = tess.vertices.iter().map(|v| [v.x, v.y, v.z]).collect();
        let mut triangles = Vec::with_capacity(tess.triangles.len());
        for t in &tess.triangles {
            let mut idx = [0_u32; 3];
            for (dst, &src) in idx.iter_mut().zip(t) {
                *dst = u32::try_from(src).map_err(|_| {
                    CamError::invalid_input("SurfaceMesh", "OCCT triangle index exceeds u32")
                })?;
            }
            triangles.push(idx);
        }
        Self::new(vertices, triangles)
    }

    /// Checks that the mesh is non-empty and within the count limits. It also checks
    /// that every coordinate is finite and bounded, every index is in range, no triangle
    /// repeats a vertex, and at least one triangle has a non-zero XY projected area.
    pub fn validate(&self) -> Result<(), CamError> {
        if self.vertices.is_empty() || self.triangles.is_empty() {
            return Err(CamError::invalid_input(
                "SurfaceMesh",
                "mesh needs at least one vertex and one triangle",
            ));
        }
        if self.vertices.len() > MAX_SURFACE_VERTICES {
            return Err(CamError::resource_limit(format!(
                "SurfaceMesh vertex count {} exceeds {MAX_SURFACE_VERTICES}",
                self.vertices.len()
            )));
        }
        if self.triangles.len() > MAX_SURFACE_TRIANGLES {
            return Err(CamError::resource_limit(format!(
                "SurfaceMesh triangle count {} exceeds {MAX_SURFACE_TRIANGLES}",
                self.triangles.len()
            )));
        }
        for (i, v) in self.vertices.iter().enumerate() {
            if v.iter().any(|c| !c.is_finite()) {
                return Err(CamError::non_finite(format!("SurfaceMesh vertex {i}")));
            }
            if v.iter().any(|c| c.abs() > MAX_ABS_COORD_MM) {
                return Err(CamError::invalid_input(
                    "SurfaceMesh",
                    format!("vertex {i} coordinate magnitude exceeds {MAX_ABS_COORD_MM} mm"),
                ));
            }
        }
        let n = self.vertices.len();
        let mut any_area = false;
        for (t, tri) in self.triangles.iter().enumerate() {
            if tri.iter().any(|&i| i as usize >= n) {
                return Err(CamError::invalid_input(
                    "SurfaceMesh",
                    format!("triangle {t} references a vertex index >= {n}"),
                ));
            }
            if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
                return Err(CamError::invalid_input(
                    "SurfaceMesh",
                    format!("triangle {t} repeats a vertex index"),
                ));
            }
            let a = self.vertices[tri[0] as usize];
            let b = self.vertices[tri[1] as usize];
            let c = self.vertices[tri[2] as usize];
            let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if area2.abs() > 1e-12 {
                any_area = true;
            }
        }
        if !any_area {
            return Err(CamError::invalid_input(
                "SurfaceMesh",
                "mesh has no triangle with non-zero XY projected area",
            ));
        }
        Ok(())
    }

    /// Axis-aligned bounds `(min, max)` of the vertices. Returns infinities for an
    /// empty mesh.
    pub fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for v in &self.vertices {
            for k in 0..3 {
                lo[k] = lo[k].min(v[k]);
                hi[k] = hi[k].max(v[k]);
            }
        }
        (lo, hi)
    }
}

/// Toolpath strategy for [`crate::Operation::Surface3Axis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceStrategy {
    /// Zig-zag passes along X with a scallop-bounded Y stepover.
    ParallelRaster,
    /// Constant-Z contour loops from the top down (steep-wall finishing).
    Waterline,
}

/// Ball-nose stepover that leaves a flat-surface scallop of exactly `scallop_height_mm`:
/// `s = 2 * sqrt(h * (2R - h))`. Requires `0 < h < R`.
pub fn ball_nose_stepover_for_scallop(
    tool_radius_mm: f64,
    scallop_height_mm: f64,
) -> Result<f64, CamError> {
    if !tool_radius_mm.is_finite() || !scallop_height_mm.is_finite() {
        return Err(CamError::non_finite("ball_nose_stepover_for_scallop"));
    }
    if tool_radius_mm <= 0.0 || scallop_height_mm <= 0.0 || scallop_height_mm >= tool_radius_mm {
        return Err(CamError::invalid_input(
            "ball_nose_stepover_for_scallop",
            format!(
                "scallop height {scallop_height_mm} must be in (0, tool radius {tool_radius_mm})"
            ),
        ));
    }
    let h = scallop_height_mm;
    Ok(2.0 * (h * (2.0 * tool_radius_mm - h)).sqrt())
}

#[derive(Debug, Clone, Copy)]
struct TriEdge {
    ax: f64,
    ay: f64,
    az: f64,
    dx: f64,
    dy: f64,
    inv_l: f64,
    m: f64,
    k: f64,
    m_over_k: f64,
    max_z: f64,
    valid: bool,
}

#[derive(Debug, Clone, Copy)]
struct Tri {
    p: [[f64; 3]; 3],
    min: [f64; 3],
    max: [f64; 3],
    /// Unit normal oriented with `n.z >= 0`; zero for degenerate triangles.
    n: [f64; 3],
    /// Plane offset `n · p0`.
    d: f64,
    /// `1.0 / n[2]` when `!degenerate && n[2] > FACET_NZ_MIN`, else `0.0`.
    inv_nz: f64,
    /// Precomputed 3D barycentric basis (`v0 = p1 - p0`, `v1 = p2 - p0`).
    v0: [f64; 3],
    v1: [f64; 3],
    d00: f64,
    d01: f64,
    d11: f64,
    inv_denom: f64,
    /// Precomputed XY-projected edge geometry for ball-nose drop-cutter queries.
    edges: [TriEdge; 3],
    degenerate: bool,
}

/// Spatial index over a [`SurfaceMesh`] for drop-cutter and distance queries.
///
/// Each triangle is binned into the uniform XY grid cell that contains its centroid,
/// stored contiguously per cell, and each query widens its window by the largest
/// triangle reach, so no triangle is visited twice.
#[derive(Debug, Clone)]
pub struct SurfaceIndex {
    tris: Vec<Tri>,
    min: [f64; 3],
    max: [f64; 3],
    inv_cell: f64,
    nx: usize,
    ny: usize,
    cell_start: Vec<u32>,
    reach: [f64; 2],
}

impl SurfaceIndex {
    /// Validates `mesh` and builds the index.
    pub fn new(mesh: &SurfaceMesh) -> Result<Self, CamError> {
        mesh.validate()?;
        let (min, max) = mesh.bounds();
        let mut raw_tris = Vec::with_capacity(mesh.triangles.len());
        for t in &mesh.triangles {
            let p = [
                mesh.vertices[t[0] as usize],
                mesh.vertices[t[1] as usize],
                mesh.vertices[t[2] as usize],
            ];
            let mut lo = p[0];
            let mut hi = p[0];
            for v in &p[1..] {
                for k in 0..3 {
                    lo[k] = lo[k].min(v[k]);
                    hi[k] = hi[k].max(v[k]);
                }
            }
            let v0 = sub(p[1], p[0]);
            let v1 = sub(p[2], p[0]);
            let nrm = cross(v0, v1);
            let len = norm(nrm);
            let scale = norm(v0).max(norm(v1)).max(1e-300);
            let degenerate = len <= 1e-12 * scale * scale;
            let mut n = if degenerate {
                [0.0; 3]
            } else {
                [nrm[0] / len, nrm[1] / len, nrm[2] / len]
            };
            if n[2] < 0.0 {
                n = [-n[0], -n[1], -n[2]];
            }
            let inv_nz = if !degenerate && n[2] > FACET_NZ_MIN {
                1.0 / n[2]
            } else {
                0.0
            };
            let d00 = dot(v0, v0);
            let d01 = dot(v0, v1);
            let d11 = dot(v1, v1);
            let denom = d00 * d11 - d01 * d01;
            let inv_denom = if denom > 1e-300 { 1.0 / denom } else { 0.0 };

            let make_edge = |a: [f64; 3], b: [f64; 3]| -> TriEdge {
                let ux = b[0] - a[0];
                let uy = b[1] - a[1];
                let uz = b[2] - a[2];
                let l = ux.hypot(uy);
                if l < 1e-12 {
                    TriEdge {
                        ax: a[0],
                        ay: a[1],
                        az: a[2],
                        dx: 0.0,
                        dy: 0.0,
                        inv_l: 0.0,
                        m: 0.0,
                        k: 0.0,
                        m_over_k: 0.0,
                        max_z: a[2].max(b[2]),
                        valid: false,
                    }
                } else {
                    let inv_l = 1.0 / l;
                    let m = uz * inv_l;
                    let k = (1.0 + m * m).sqrt();
                    TriEdge {
                        ax: a[0],
                        ay: a[1],
                        az: a[2],
                        dx: ux * inv_l,
                        dy: uy * inv_l,
                        inv_l,
                        m,
                        k,
                        m_over_k: m / k,
                        max_z: a[2].max(b[2]),
                        valid: true,
                    }
                }
            };
            let edges = [
                make_edge(p[0], p[1]),
                make_edge(p[1], p[2]),
                make_edge(p[2], p[0]),
            ];

            raw_tris.push(Tri {
                p,
                min: lo,
                max: hi,
                n,
                d: dot(n, p[0]),
                inv_nz,
                v0,
                v1,
                d00,
                d01,
                d11,
                inv_denom,
                edges,
                degenerate,
            });
        }

        let ext_x = (max[0] - min[0]).max(1e-9);
        let ext_y = (max[1] - min[1]).max(1e-9);
        let per_axis = MAX_INDEX_CELLS_PER_AXIS as f64;
        let cell = ((ext_x * ext_y / raw_tris.len() as f64).sqrt() * 1.5)
            .max(ext_x.max(ext_y) / per_axis)
            .max(1e-6);
        let inv_cell = 1.0 / cell;
        let nx = ((ext_x / cell).ceil() as usize).clamp(1, MAX_INDEX_CELLS_PER_AXIS);
        let ny = ((ext_y / cell).ceil() as usize).clamp(1, MAX_INDEX_CELLS_PER_AXIS);

        let mut cell_of_tri = Vec::with_capacity(raw_tris.len());
        let mut counts = vec![0u32; nx * ny + 1];
        let mut reach = [0.0_f64; 2];
        let cell_coord = |v: f64, lo: f64, n: usize| -> usize {
            let f = ((v - lo) * inv_cell).floor();
            if f <= 0.0 { 0 } else { (f as usize).min(n - 1) }
        };
        for t in &raw_tris {
            let cx = (t.p[0][0] + t.p[1][0] + t.p[2][0]) * (1.0 / 3.0);
            let cy = (t.p[0][1] + t.p[1][1] + t.p[2][1]) * (1.0 / 3.0);
            reach[0] = reach[0].max(cx - t.min[0]).max(t.max[0] - cx);
            reach[1] = reach[1].max(cy - t.min[1]).max(t.max[1] - cy);
            let c = cell_coord(cy, min[1], ny) * nx + cell_coord(cx, min[0], nx);
            cell_of_tri.push(c);
            counts[c + 1] += 1;
        }
        for i in 1..counts.len() {
            counts[i] += counts[i - 1];
        }
        let mut fill = counts.clone();
        let mut tris = vec![raw_tris[0]; raw_tris.len()];
        for (tri, &c) in raw_tris.into_iter().zip(&cell_of_tri) {
            tris[fill[c] as usize] = tri;
            fill[c] += 1;
        }
        Ok(Self {
            tris,
            min,
            max,
            inv_cell,
            nx,
            ny,
            cell_start: counts,
            reach: [reach[0] + 1e-9, reach[1] + 1e-9],
        })
    }

    /// Axis-aligned bounds `(min, max)` of the indexed mesh.
    pub fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        (self.min, self.max)
    }

    /// Drop-cutter: the lowest tool-tip Z at axis position `(x, y)` where `tool` touches
    /// but does not penetrate the mesh. Returns `None` when no triangle lies under the
    /// tool footprint.
    pub fn drop_cutter_tip_z(&self, tool: &ToolSpec, x: f64, y: f64) -> Option<f64> {
        let r = tool.radius_mm();
        match tool.profile {
            ToolProfile::BallNose => self.ball_center_z(r, x, y).map(|c| c - r),
            ToolProfile::FlatEndMill => self.flat_tip_z(r, x, y),
        }
    }

    /// Samples [`SurfaceIndex::drop_cutter_tip_z`] over a row-major grid of `ys.len()`
    /// rows by `xs.len()` columns, parallelized across rows using
    /// [`default_surfacing_workers`].
    ///
    /// Element `j * xs.len() + i` holds the drop-cutter tip Z at `(xs[i], ys[j])`.
    /// Returns an empty vector when either `xs` or `ys` is empty.
    pub fn sample_drop_cutter_grid(
        &self,
        tool: &ToolSpec,
        xs: &[f64],
        ys: &[f64],
    ) -> Vec<Option<f64>> {
        self.sample_drop_cutter_grid_with_workers(tool, xs, ys, default_surfacing_workers())
    }

    /// Samples [`SurfaceIndex::drop_cutter_tip_z`] over a row-major grid of `ys.len()`
    /// rows by `xs.len()` columns using at most `workers.max(1)` worker threads (never more
    /// than [`MAX_SURFACING_WORKERS`]) in the shared pool.
    ///
    /// Element `j * xs.len() + i` holds the drop-cutter tip Z at `(xs[i], ys[j])`.
    /// Output is bit-for-bit identical for any `workers` value (`0` is treated as `1`).
    /// Returns an empty vector when either `xs` or `ys` is empty.
    pub fn sample_drop_cutter_grid_with_workers(
        &self,
        tool: &ToolSpec,
        xs: &[f64],
        ys: &[f64],
        workers: usize,
    ) -> Vec<Option<f64>> {
        sample_grid_by_rows(xs.len(), ys.len(), workers, |i, j| {
            self.drop_cutter_tip_z(tool, xs[i], ys[j])
        })
    }

    /// Shortest Euclidean distance from `p` to the mesh, if it is `<= max_dist`.
    pub fn distance_to_point(&self, p: [f64; 3], max_dist: f64) -> Option<f64> {
        let mut best2 = max_dist * max_dist;
        let mut found = false;
        let mut visit = |t: &Tri| {
            if bbox_dist2(p, t.min, t.max) > best2 {
                return;
            }
            let q = closest_point_on_triangle(p, t);
            let d2 = norm2(sub(p, q));
            if d2 <= best2 {
                best2 = d2;
                found = true;
            }
        };
        // Seed with the triangles under the point so the wide pass prunes early.
        self.for_each_candidate(p[0], p[0], p[1], p[1], &mut visit);
        self.for_each_candidate(
            p[0] - max_dist,
            p[0] + max_dist,
            p[1] - max_dist,
            p[1] + max_dist,
            &mut visit,
        );
        found.then(|| best2.sqrt())
    }

    /// Shortest distance from the mesh to the upward vertical ray that starts at `c` (the
    /// axis of a 3-axis cutter above its ball centre), if it is `<= max_dist`. A ball
    /// nose with its shank penetrates the mesh exactly when this is below the radius.
    fn distance_to_tool_axis(&self, c: [f64; 3], max_dist: f64) -> Option<f64> {
        let mut best = max_dist;
        let mut found = false;
        self.for_each_candidate(
            c[0] - max_dist,
            c[0] + max_dist,
            c[1] - max_dist,
            c[1] + max_dist,
            |t| {
                // Ray points above the triangle's top are farther from it than the point
                // at that height, so the ray can be cut there.
                let top = [c[0], c[1], c[2].max(t.max[2])];
                let lo = [t.min[0], t.min[1], t.min[2]];
                let hi = [t.max[0], t.max[1], t.max[2]];
                let dxy = (lo[0] - c[0]).max(0.0).max(c[0] - hi[0]);
                let dyy = (lo[1] - c[1]).max(0.0).max(c[1] - hi[1]);
                let dz = (lo[2] - top[2]).max(0.0).max(c[2] - hi[2]);
                if dxy * dxy + dyy * dyy + dz * dz > best * best {
                    return;
                }
                let d = vertical_segment_triangle_distance(c, top[2], t);
                if d <= best {
                    best = d;
                    found = true;
                }
            },
        );
        found.then_some(best)
    }

    #[inline]
    fn cell_ix(&self, x: f64) -> usize {
        let f = ((x - self.min[0]) * self.inv_cell).floor();
        if f <= 0.0 {
            0
        } else {
            (f as usize).min(self.nx - 1)
        }
    }

    #[inline]
    fn cell_iy(&self, y: f64) -> usize {
        let f = ((y - self.min[1]) * self.inv_cell).floor();
        if f <= 0.0 {
            0
        } else {
            (f as usize).min(self.ny - 1)
        }
    }

    /// Calls `f` for every triangle whose XY bounding box overlaps the query window.
    #[inline]
    fn for_each_candidate(
        &self,
        xmin: f64,
        xmax: f64,
        ymin: f64,
        ymax: f64,
        mut f: impl FnMut(&Tri),
    ) {
        if xmax < self.min[0] - self.reach[0]
            || xmin > self.max[0] + self.reach[0]
            || ymax < self.min[1] - self.reach[1]
            || ymin > self.max[1] + self.reach[1]
        {
            return;
        }
        let ix0 = self.cell_ix(xmin - self.reach[0]);
        let ix1 = self.cell_ix(xmax + self.reach[0]);
        let iy0 = self.cell_iy(ymin - self.reach[1]);
        let iy1 = self.cell_iy(ymax + self.reach[1]);
        for iy in iy0..=iy1 {
            let row = iy * self.nx;
            let s = self.cell_start[row + ix0] as usize;
            let e = self.cell_start[row + ix1 + 1] as usize;
            for t in &self.tris[s..e] {
                if t.max[0] < xmin || t.min[0] > xmax || t.max[1] < ymin || t.min[1] > ymax {
                    continue;
                }
                f(t);
            }
        }
    }

    /// Ball-nose drop-cutter: lowest ball-centre Z at `(x, y)` with no penetration.
    fn ball_center_z(&self, r: f64, x: f64, y: f64) -> Option<f64> {
        let xmin = x - r;
        let xmax = x + r;
        let ymin = y - r;
        let ymax = y + r;
        if xmax < self.min[0] - self.reach[0]
            || xmin > self.max[0] + self.reach[0]
            || ymax < self.min[1] - self.reach[1]
            || ymin > self.max[1] + self.reach[1]
        {
            return None;
        }
        let r2 = r * r;
        let mut best = f64::NEG_INFINITY;
        let mut visit = |t: &Tri| {
            // Upper bound on any contact without calling sqrt on pruned triangles.
            let dx = (t.min[0] - x).max(0.0).max(x - t.max[0]);
            let dy = (t.min[1] - y).max(0.0).max(y - t.max[1]);
            let dmin2 = dx * dx + dy * dy;
            if dmin2 > r2 {
                return;
            }
            if best > t.max[2] {
                let need = best - t.max[2];
                if r2 - dmin2 <= need * need {
                    return;
                }
            }
            // Facet contact first: usually raises `best` highest and prunes edges/vertices.
            if t.inv_nz > 0.0 {
                let cz = (t.d + r - t.n[0] * x - t.n[1] * y) * t.inv_nz;
                if cz > best {
                    let contact = [x - r * t.n[0], y - r * t.n[1], cz - r * t.n[2]];
                    if point_in_triangle_3d(contact, t) {
                        best = cz;
                    }
                }
            }
            for v in &t.p {
                let vdx = x - v[0];
                let vdy = y - v[1];
                let d2 = vdx * vdx + vdy * vdy;
                if d2 <= r2 {
                    let rem = r2 - d2;
                    if best <= v[2] {
                        best = v[2] + rem.sqrt();
                    } else {
                        let need = best - v[2];
                        if rem > need * need {
                            best = v[2] + rem.sqrt();
                        }
                    }
                }
            }
            for e in &t.edges {
                if !e.valid || e.max_z + r <= best {
                    continue;
                }
                let px = x - e.ax;
                let py = y - e.ay;
                let perp = px * e.dy - py * e.dx;
                let rr = r2 - perp * perp;
                if rr < 0.0 {
                    continue;
                }
                let s = px * e.dx + py * e.dy;
                let rp = rr.sqrt();
                let cz = e.az + e.m * s + rp * e.k;
                if cz <= best {
                    continue;
                }
                let param = (s + rp * e.m_over_k) * e.inv_l;
                if (0.0..=1.0).contains(&param) {
                    best = cz;
                }
            }
        };

        let ix0 = self.cell_ix(xmin - self.reach[0]);
        let ix1 = self.cell_ix(xmax + self.reach[0]);
        let iy0 = self.cell_iy(ymin - self.reach[1]);
        let iy1 = self.cell_iy(ymax + self.reach[1]);

        // Seed with the centre cell under (x, y) so the outer sweep prunes early,
        // then skip that cell in the outer sweep so no triangle is tested twice.
        let cx = self.cell_ix(x);
        let cy = self.cell_iy(y);
        let c_idx = cy * self.nx + cx;
        let cs = self.cell_start[c_idx] as usize;
        let ce = self.cell_start[c_idx + 1] as usize;
        for t in &self.tris[cs..ce] {
            if t.max[0] < xmin || t.min[0] > xmax || t.max[1] < ymin || t.min[1] > ymax {
                continue;
            }
            visit(t);
        }

        for iy in iy0..=iy1 {
            let row = iy * self.nx;
            if iy == cy {
                if ix0 < cx {
                    let s = self.cell_start[row + ix0] as usize;
                    let e = self.cell_start[row + cx] as usize;
                    for t in &self.tris[s..e] {
                        if t.max[0] < xmin || t.min[0] > xmax || t.max[1] < ymin || t.min[1] > ymax
                        {
                            continue;
                        }
                        visit(t);
                    }
                }
                if cx < ix1 {
                    let s = self.cell_start[row + cx + 1] as usize;
                    let e = self.cell_start[row + ix1 + 1] as usize;
                    for t in &self.tris[s..e] {
                        if t.max[0] < xmin || t.min[0] > xmax || t.max[1] < ymin || t.min[1] > ymax
                        {
                            continue;
                        }
                        visit(t);
                    }
                }
            } else {
                let s = self.cell_start[row + ix0] as usize;
                let e = self.cell_start[row + ix1 + 1] as usize;
                for t in &self.tris[s..e] {
                    if t.max[0] < xmin || t.min[0] > xmax || t.max[1] < ymin || t.min[1] > ymax {
                        continue;
                    }
                    visit(t);
                }
            }
        }
        best.is_finite().then_some(best)
    }

    /// Flat-end drop-cutter: highest surface point under the tool disc.
    fn flat_tip_z(&self, r: f64, x: f64, y: f64) -> Option<f64> {
        let r2 = r * r;
        let mut best = f64::NEG_INFINITY;
        self.for_each_candidate(x - r, x + r, y - r, y + r, |t| {
            let dx = (t.min[0] - x).max(0.0).max(x - t.max[0]);
            let dy = (t.min[1] - y).max(0.0).max(y - t.max[1]);
            if t.max[2] <= best || dx * dx + dy * dy > r2 {
                return;
            }
            for v in &t.p {
                let dx = x - v[0];
                let dy = y - v[1];
                if dx * dx + dy * dy <= r2 {
                    best = best.max(v[2]);
                }
            }
            for k in 0..3 {
                let a = t.p[k];
                let b = t.p[(k + 1) % 3];
                let ux = b[0] - a[0];
                let uy = b[1] - a[1];
                let qa = ux * ux + uy * uy;
                if qa < 1e-24 {
                    continue;
                }
                let wx = a[0] - x;
                let wy = a[1] - y;
                let qb = 2.0 * (wx * ux + wy * uy);
                let qc = wx * wx + wy * wy - r2;
                let disc = qb * qb - 4.0 * qa * qc;
                if disc < 0.0 {
                    continue;
                }
                let sq = disc.sqrt();
                let t0 = ((-qb - sq) / (2.0 * qa)).max(0.0);
                let t1 = ((-qb + sq) / (2.0 * qa)).min(1.0);
                if t0 > t1 {
                    continue;
                }
                let uz = b[2] - a[2];
                best = best.max(a[2] + t0 * uz).max(a[2] + t1 * uz);
            }
            if !t.degenerate && t.n[2] > FACET_NZ_MIN {
                let gx = -t.n[0] / t.n[2];
                let gy = -t.n[1] / t.n[2];
                let gl = gx.hypot(gy);
                let (qx, qy) = if gl < 1e-12 {
                    (x, y)
                } else {
                    (x + r * gx / gl, y + r * gy / gl)
                };
                if point_in_triangle_xy(qx, qy, t) {
                    let z = (t.d - t.n[0] * qx - t.n[1] * qy) / t.n[2];
                    best = best.max(z.min(t.max[2]));
                }
            }
        });
        best.is_finite().then_some(best)
    }
}

#[inline]
fn point_in_triangle_3d(p: [f64; 3], t: &Tri) -> bool {
    if t.inv_denom == 0.0 {
        return false;
    }
    let v2 = sub(p, t.p[0]);
    let d20 = dot(v2, t.v0);
    let d21 = dot(v2, t.v1);
    let v = (t.d11 * d20 - t.d01 * d21) * t.inv_denom;
    let w = (t.d00 * d21 - t.d01 * d20) * t.inv_denom;
    let eps = 1e-12;
    v >= -eps && w >= -eps && v + w <= 1.0 + eps
}

fn point_in_triangle_xy(x: f64, y: f64, t: &Tri) -> bool {
    let c = |a: [f64; 3], b: [f64; 3]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
    let d0 = c(t.p[0], t.p[1]);
    let d1 = c(t.p[1], t.p[2]);
    let d2 = c(t.p[2], t.p[0]);
    // Relative to the triangle's XY extent (the cross products scale with length²).
    let ext = (t.max[0] - t.min[0]).max(t.max[1] - t.min[1]);
    let eps = 1e-12 * ext * ext;
    (d0 >= -eps && d1 >= -eps && d2 >= -eps) || (d0 <= eps && d1 <= eps && d2 <= eps)
}

/// Distance from triangle `t` to the vertical segment from `c` up to height `top`. The
/// minimum is at a crossing, at a segment end, or between the segment and an edge.
fn vertical_segment_triangle_distance(c: [f64; 3], top: f64, t: &Tri) -> f64 {
    if !t.degenerate && t.n[2] > FACET_NZ_MIN && point_in_triangle_xy(c[0], c[1], t) {
        let z = (t.d - t.n[0] * c[0] - t.n[1] * c[1]) / t.n[2];
        if (c[2]..=top).contains(&z) {
            return 0.0;
        }
    }
    let e = [c[0], c[1], top];
    let mut best2 = norm2(sub(c, closest_point_on_triangle(c, t)))
        .min(norm2(sub(e, closest_point_on_triangle(e, t))));
    for k in 0..3 {
        best2 = best2.min(segment_segment_dist2(c, e, t.p[k], t.p[(k + 1) % 3]));
    }
    best2.sqrt()
}

/// Squared distance between segments `p1-q1` and `p2-q2` (Ericson, Real-Time Collision
/// Detection, 5.1.9).
fn segment_segment_dist2(p1: [f64; 3], q1: [f64; 3], p2: [f64; 3], q2: [f64; 3]) -> f64 {
    let d1 = sub(q1, p1);
    let d2 = sub(q2, p2);
    let r = sub(p1, p2);
    let a = dot(d1, d1);
    let e = dot(d2, d2);
    let f = dot(d2, r);
    let eps = 1e-300;
    let (s, t) = if a <= eps && e <= eps {
        (0.0, 0.0)
    } else if a <= eps {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = dot(d1, r);
        if e <= eps {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            let mut s = if denom > 0.0 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s, t)
        }
    };
    norm2(sub(add(p1, scale(d1, s)), add(p2, scale(d2, t))))
}

fn closest_point_on_segment(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    if l2 <= 1e-300 {
        return a;
    }
    let t = (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0);
    add(a, scale(ab, t))
}

/// Closest point on a triangle (Ericson, Real-Time Collision Detection, 5.1.5).
fn closest_point_on_triangle(p: [f64; 3], t: &Tri) -> [f64; 3] {
    let [a, b, c] = t.p;
    if t.degenerate {
        let mut best = closest_point_on_segment(p, a, b);
        for q in [
            closest_point_on_segment(p, b, c),
            closest_point_on_segment(p, c, a),
        ] {
            if norm2(sub(p, q)) < norm2(sub(p, best)) {
                best = q;
            }
        }
        return best;
    }
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(a, scale(ab, d1 / (d1 - d3)));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(a, scale(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return add(b, scale(sub(c, b), w));
    }
    let inv = 1.0 / (va + vb + vc);
    add(add(a, scale(ab, vb * inv)), scale(ac, vc * inv))
}

fn bbox_dist2(p: [f64; 3], lo: [f64; 3], hi: [f64; 3]) -> f64 {
    let mut d2 = 0.0;
    for k in 0..3 {
        let d = (lo[k] - p[k]).max(0.0).max(p[k] - hi[k]);
        d2 += d * d;
    }
    d2
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm2(a: [f64; 3]) -> f64 {
    dot(a, a)
}

fn norm(a: [f64; 3]) -> f64 {
    norm2(a).sqrt()
}

// ---------------------------------------------------------------------------
// Parallel row-sampling helpers
// ---------------------------------------------------------------------------

/// Upper bound on the threads that sample one drop-cutter grid or raster, whatever
/// worker count the caller asks for.
pub const MAX_SURFACING_WORKERS: usize = 16;

/// Default worker thread count used for parallel drop-cutter grid sampling.
pub fn default_surfacing_workers() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, MAX_SURFACING_WORKERS)
}

/// Threads actually used to sample `rows` rows when `requested` workers are asked for:
/// at least one, and no more than `rows` or [`MAX_SURFACING_WORKERS`].
pub fn effective_surfacing_workers(requested: usize, rows: usize) -> usize {
    requested.min(MAX_SURFACING_WORKERS).min(rows).max(1)
}

fn fill_grid_chunk<T, F>(nx: usize, y_start: usize, chunk: &mut [T], eval: &F)
where
    F: Fn(usize, usize) -> T,
{
    for (dy, row) in chunk.chunks_exact_mut(nx).enumerate() {
        let j = y_start + dy;
        for (i, cell) in row.iter_mut().enumerate() {
            *cell = eval(i, j);
        }
    }
}

/// Samples an `nx x ny` row-major grid (`index = j * nx + i`) in
/// [`effective_surfacing_workers`] bands of rows.
///
/// Output is bit-for-bit identical regardless of `workers` (`0` is treated as `1`).
fn sample_grid_by_rows<T, F>(nx: usize, ny: usize, workers: usize, eval: F) -> Vec<T>
where
    T: Copy + Default + Send,
    F: Fn(usize, usize) -> T + Sync,
{
    if nx == 0 || ny == 0 {
        return Vec::new();
    }
    let total = nx
        .checked_mul(ny)
        .expect("drop-cutter grid cell count overflow");
    let mut grid = vec![T::default(); total];
    let effective_workers = effective_surfacing_workers(workers, ny);
    if effective_workers <= 1 {
        fill_grid_chunk(nx, 0, &mut grid, &eval);
        return grid;
    }

    let rows_per_chunk = ny.div_ceil(effective_workers);
    let eval_ref = &eval;
    threads::scope(|scope| {
        let mut chunks = grid.chunks_mut(rows_per_chunk * nx).enumerate();
        let first = chunks.next();
        for (chunk_idx, chunk) in chunks {
            let y_start = chunk_idx * rows_per_chunk;
            scope.spawn(move || fill_grid_chunk(nx, y_start, chunk, eval_ref));
        }
        if let Some((chunk_idx, chunk)) = first {
            let y_start = chunk_idx * rows_per_chunk;
            fill_grid_chunk(nx, y_start, chunk, eval_ref);
        }
    });
    grid
}

fn fill_raster_pass_chunk(index: &SurfaceIndex, r: f64, xs: &[f64], chunk: &mut [Pass]) {
    for (y, row) in chunk.iter_mut() {
        *row = xs.iter().map(|&x| index.ball_center_z(r, x, *y)).collect();
    }
}

// ---------------------------------------------------------------------------
// Toolpath generation
// ---------------------------------------------------------------------------

struct SurfacePlan<'a> {
    index: &'a SurfaceIndex,
    r: f64,
    tol: f64,
    /// Maximum 3D chord length between drop-cutter samples.
    l_max: f64,
    /// Smallest XY step that refinement may create.
    min_step: f64,
    /// Largest cusp-to-surface distance accepted between adjacent raster passes.
    cusp_target: f64,
    /// Maximum number of worker threads for row-parallel drop-cutter sampling.
    workers: usize,
    /// Toolpath points that generation may still create. Every point pushed by
    /// `polyline`/`refine`/`refine_contour` is charged before it is stored, and contour
    /// extraction checks its segment count against it, so the whole operation stores at
    /// most this many points and every refinement recursion makes at most
    /// `2 * budget + 1` calls.
    budget: Cell<usize>,
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    x: f64,
    y: f64,
    /// Tool-tip Z, or `None` where no mesh lies under the tool.
    z: Option<f64>,
}

impl SurfacePlan<'_> {
    /// Takes `n` points from the budget or fails closed.
    fn charge(&self, n: usize) -> Result<(), CamError> {
        let left = self.budget.get();
        if n > left {
            return Err(CamError::resource_limit(format!(
                "surface toolpath exceeds {MAX_SURFACE_MOVES} points"
            )));
        }
        self.budget.set(left - n);
        Ok(())
    }

    fn center_z(&self, x: f64, y: f64) -> Option<f64> {
        self.index.ball_center_z(self.r, x, y)
    }

    fn sample(&self, x: f64, y: f64) -> Sample {
        Sample {
            x,
            y,
            z: self.center_z(x, y).map(|c| c - self.r),
        }
    }

    /// Drop-cutter samples along the XY segment `a -> b`, both ends included.
    fn polyline(&self, a: [f64; 2], b: [f64; 2]) -> Result<Vec<Sample>, CamError> {
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        let nf = (len / self.l_max).ceil().max(1.0);
        if nf + 1.0 > self.budget.get() as f64 {
            return Err(CamError::resource_limit(format!(
                "surface toolpath exceeds {MAX_SURFACE_MOVES} points"
            )));
        }
        let n = nf as usize;
        let mut out = Vec::with_capacity(n + 1);
        let mut prev = self.sample(a[0], a[1]);
        self.charge(1)?;
        out.push(prev);
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let q = if i == n {
                self.sample(b[0], b[1])
            } else {
                self.sample(a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]))
            };
            self.refine(prev, q, 0, &mut out)?;
            self.charge(1)?;
            out.push(q);
            prev = q;
        }
        Ok(out)
    }

    /// Pushes the refinement samples strictly between `p` and `q`, in order.
    fn refine(
        &self,
        p: Sample,
        q: Sample,
        depth: u32,
        out: &mut Vec<Sample>,
    ) -> Result<(), CamError> {
        let lxy = (q.x - p.x).hypot(q.y - p.y);
        if depth >= MAX_REFINE_DEPTH || lxy <= self.min_step {
            return Ok(());
        }
        let m = self.sample(0.5 * (p.x + q.x), 0.5 * (p.y + q.y));
        let split = match (p.z, q.z, m.z) {
            (Some(pz), Some(qz), Some(mz)) => {
                (mz - 0.5 * (pz + qz)).abs() > self.tol || lxy.hypot(qz - pz) > self.l_max
            }
            (None, None, None) => false,
            // Locate the edge of a gap in mesh coverage.
            _ => true,
        };
        if split {
            self.refine(p, m, depth + 1, out)?;
            self.charge(1)?;
            out.push(m);
            self.refine(m, q, depth + 1, out)?;
        }
        Ok(())
    }

    /// Distance from the lower cusp of two ball cross-sections (in the plane `X = x`) to
    /// the mesh: the scallop left between passes at `ya` and `yb`.
    fn cusp_height(&self, x: f64, ya: f64, za: f64, yb: f64, zb: f64) -> f64 {
        let dy = yb - ya;
        let dz = zb - za;
        let d = dy.hypot(dz);
        if d >= 2.0 * self.r {
            return f64::INFINITY;
        }
        if d <= 1e-12 {
            return 0.0;
        }
        let half = (self.r * self.r - 0.25 * d * d).sqrt();
        let qy = 0.5 * (ya + yb) + half * dz / d;
        let qz = 0.5 * (za + zb) - half * dy / d;
        self.index
            .distance_to_point([x, qy, qz], 2.0 * self.r)
            .unwrap_or(0.0)
    }

    /// Cusp height per profile position between passes `a` and `b` (0 where either
    /// pass has no surface under the tool).
    fn cusps(
        &self,
        xs: &[f64],
        a: &(f64, Vec<Option<f64>>),
        b: &(f64, Vec<Option<f64>>),
    ) -> Vec<f64> {
        xs.iter()
            .enumerate()
            .map(|(j, &x)| match (a.1[j], b.1[j]) {
                (Some(za), Some(zb)) => self.cusp_height(x, a.0, za, b.0, zb),
                _ => 0.0,
            })
            .collect()
    }
}

type Region = [f64; 4];

fn raster_runs(
    plan: &SurfacePlan<'_>,
    region: Region,
    stepover: f64,
) -> Result<Vec<Vec<[f64; 3]>>, CamError> {
    raster_runs_capped(plan, region, stepover, MAX_RASTER_PROFILE_CELLS)
}

/// [`raster_runs`] with the stored scallop-profile cells capped at `cell_cap`.
fn raster_runs_capped(
    plan: &SurfacePlan<'_>,
    region: Region,
    stepover: f64,
    cell_cap: usize,
) -> Result<Vec<Vec<[f64; 3]>>, CamError> {
    let [x0, x1, y0, y1] = region;
    let span = y1 - y0;
    let n0 = (span / stepover).ceil().max(1.0);
    if n0 + 1.0 > MAX_RASTER_PASSES as f64 {
        return Err(CamError::resource_limit(format!(
            "surface raster needs {n0} passes (limit {MAX_RASTER_PASSES})"
        )));
    }
    let n0 = n0 as usize;
    let nxs = ((x1 - x0) / (0.5 * stepover)).ceil().max(1.0);
    if nxs + 1.0 > MAX_RASTER_PROFILE_SAMPLES as f64 {
        return Err(CamError::resource_limit(format!(
            "surface raster scallop profile needs {nxs} samples (limit {MAX_RASTER_PROFILE_SAMPLES})"
        )));
    }
    let nxs = nxs as usize;
    let pass_limit = raster_pass_limit(n0 + 1, nxs + 1, cell_cap)?;
    raster_runs_within(plan, region, n0, nxs, pass_limit)
}

/// Passes allowed (base plus refinement) when every pass stores `samples` profile
/// values and the region may store at most `cell_cap` of them. Fails closed, before
/// any profile is sampled or allocated, when the `base_passes` alone exceed it.
fn raster_pass_limit(
    base_passes: usize,
    samples: usize,
    cell_cap: usize,
) -> Result<usize, CamError> {
    let pass_limit = MAX_RASTER_PASSES.min(cell_cap / samples.max(1));
    if base_passes > pass_limit {
        return Err(CamError::resource_limit(format!(
            "surface raster scallop profiles need {base_passes} passes x {samples} samples = {} cells (limit {cell_cap})",
            base_passes.saturating_mul(samples)
        )));
    }
    Ok(pass_limit)
}

/// Raster passes for `region` with `n0` base intervals, `nxs` profile intervals and at
/// most `pass_limit` stored passes (checked by [`raster_pass_limit`]).
fn raster_runs_within(
    plan: &SurfacePlan<'_>,
    region: Region,
    n0: usize,
    nxs: usize,
    pass_limit: usize,
) -> Result<Vec<Vec<[f64; 3]>>, CamError> {
    let [x0, x1, y0, y1] = region;
    let span = y1 - y0;
    let xs: Vec<f64> = (0..=nxs)
        .map(|i| x0 + (x1 - x0) * i as f64 / nxs as f64)
        .collect();
    let profile =
        |y: f64| -> Vec<Option<f64>> { xs.iter().map(|&x| plan.center_z(x, y)).collect() };

    let mut passes: Vec<Pass> = (0..=n0)
        .map(|k| {
            let y = if k == n0 {
                y1
            } else {
                y0 + span * k as f64 / n0 as f64
            };
            (y, Vec::new())
        })
        .collect();
    let index = plan.index;
    let r = plan.r;
    let xs_ref = &xs;
    let effective_workers = effective_surfacing_workers(plan.workers, passes.len());
    if effective_workers <= 1 {
        fill_raster_pass_chunk(index, r, xs_ref, &mut passes);
    } else {
        let rows_per_chunk = passes.len().div_ceil(effective_workers);
        threads::scope(|scope| {
            let mut chunks = passes.chunks_mut(rows_per_chunk);
            let first = chunks.next();
            for chunk in chunks {
                scope.spawn(move || fill_raster_pass_chunk(index, r, xs_ref, chunk));
            }
            if let Some(chunk) = first {
                fill_raster_pass_chunk(index, r, xs_ref, chunk);
            }
        });
    }

    // Scallop-driven refinement for slopes and concave regions.
    let mut refined: Vec<(f64, Vec<Option<f64>>)> = Vec::with_capacity(passes.len());
    let ignore = vec![false; xs.len()];
    let mut budget = pass_limit - passes.len();
    for k in 0..passes.len() {
        if k > 0 {
            refine_pair(
                plan,
                &xs,
                &profile,
                &passes[k - 1],
                &passes[k],
                &ignore,
                pass_limit,
                &mut budget,
                &mut refined,
            )?;
        }
        refined.push(passes[k].clone());
    }
    let passes = refined;

    let mut seq: Vec<Sample> = Vec::new();
    let poly_workers = effective_surfacing_workers(plan.workers, passes.len());
    if poly_workers <= 1 || passes.len() < 4 {
        for k in 0..passes.len() {
            let y = passes[k].0;
            let (xa, xb) = if k % 2 == 0 { (x0, x1) } else { (x1, x0) };
            if k > 0 {
                // Surface-following stepover link along Y at the pass end.
                let link = plan.polyline([xa, passes[k - 1].0], [xa, y])?;
                seq.extend_from_slice(&link[1..link.len() - 1]);
            }
            seq.extend(plan.polyline([xa, y], [xb, y])?);
        }
    } else {
        let initial_budget = plan.budget.get();
        let ys_only: Vec<f64> = passes.iter().map(|p| p.0).collect();
        type PassPolyline = Result<(Vec<Sample>, Vec<Sample>), CamError>;
        let mut results: Vec<PassPolyline> =
            (0..passes.len()).map(|_| Ok((Vec::new(), Vec::new()))).collect();
        let chunk_size = passes.len().div_ceil(poly_workers);
        let ys_ref = &ys_only;
        let index = plan.index;
        let r = plan.r;
        let tol = plan.tol;
        let l_max = plan.l_max;
        let min_step = plan.min_step;
        let cusp_target = plan.cusp_target;
        let workers = plan.workers;
        threads::scope(|scope| {
            for (chunk_idx, chunk) in results.chunks_mut(chunk_size).enumerate() {
                let start_k = chunk_idx * chunk_size;
                scope.spawn(move || {
                    let local_plan = SurfacePlan {
                        index,
                        r,
                        tol,
                        l_max,
                        min_step,
                        cusp_target,
                        workers,
                        budget: Cell::new(initial_budget),
                    };
                    for (off, slot) in chunk.iter_mut().enumerate() {
                        let k = start_k + off;
                        let y = ys_ref[k];
                        let (xa, xb) = if k.is_multiple_of(2) { (x0, x1) } else { (x1, x0) };
                        let link = if k > 0 {
                            match local_plan.polyline([xa, ys_ref[k - 1]], [xa, y]) {
                                Ok(v) => v,
                                Err(e) => {
                                    *slot = Err(e);
                                    continue;
                                }
                            }
                        } else {
                            Vec::new()
                        };
                        match local_plan.polyline([xa, y], [xb, y]) {
                            Ok(pass_line) => *slot = Ok((link, pass_line)),
                            Err(e) => *slot = Err(e),
                        }
                    }
                });
            }
        });
        for (k, res) in results.into_iter().enumerate() {
            let (link, pass_line) = res?;
            if k > 0 {
                plan.charge(link.len())?;
                seq.extend_from_slice(&link[1..link.len() - 1]);
            }
            plan.charge(pass_line.len())?;
            seq.extend(pass_line);
        }
    }
    Ok(split_runs(&seq))
}

type Pass = (f64, Vec<Option<f64>>);

/// Inserts passes strictly between `a` and `b` (in Y order into `out`) until every
/// scallop cusp is within `plan.cusp_target`. A profile position where halving the
/// spacing does not reduce the cusp by at least 10% is rest material that the ball
/// cannot reach (a concave radius smaller than the ball, or a near-vertical wall).
/// Refinement stops at such positions instead of spending passes on them.
#[allow(clippy::too_many_arguments)]
fn refine_pair(
    plan: &SurfacePlan<'_>,
    xs: &[f64],
    profile: &dyn Fn(f64) -> Vec<Option<f64>>,
    a: &Pass,
    b: &Pass,
    ignore: &[bool],
    pass_limit: usize,
    budget: &mut usize,
    out: &mut Vec<Pass>,
) -> Result<(), CamError> {
    let min_dy = plan.tol.max(1e-3);
    if b.0 - a.0 <= min_dy {
        return Ok(());
    }
    let c_ab = plan.cusps(xs, a, b);
    let failing: Vec<usize> = (0..xs.len())
        .filter(|&j| !ignore[j] && c_ab[j] > plan.cusp_target)
        .collect();
    if failing.is_empty() {
        return Ok(());
    }
    let ym = 0.5 * (a.0 + b.0);
    let m: Pass = (ym, profile(ym));
    let c_am = plan.cusps(xs, a, &m);
    let c_mb = plan.cusps(xs, &m, b);
    let mut child_ignore = ignore.to_vec();
    let mut reducible = false;
    for j in failing {
        let after = c_am[j].max(c_mb[j]);
        if c_ab[j].is_infinite() || after <= 0.9 * c_ab[j] {
            reducible = true;
        } else {
            child_ignore[j] = true;
        }
    }
    if !reducible {
        return Ok(());
    }
    if *budget == 0 {
        return Err(CamError::resource_limit(format!(
            "surface raster scallop refinement exceeds {pass_limit} passes"
        )));
    }
    *budget -= 1;
    refine_pair(
        plan,
        xs,
        profile,
        a,
        &m,
        &child_ignore,
        pass_limit,
        budget,
        out,
    )?;
    out.push(m.clone());
    refine_pair(
        plan,
        xs,
        profile,
        &m,
        b,
        &child_ignore,
        pass_limit,
        budget,
        out,
    )
}

fn split_runs(seq: &[Sample]) -> Vec<Vec<[f64; 3]>> {
    let mut runs = Vec::new();
    let mut cur: Vec<[f64; 3]> = Vec::new();
    for s in seq {
        match s.z {
            Some(z) => {
                let p = [s.x, s.y, z];
                if cur.last().is_none_or(|l| norm2(sub(*l, p)) > 1e-18) {
                    cur.push(p);
                }
            }
            None => {
                if !cur.is_empty() {
                    runs.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}

fn waterline_runs(
    plan: &SurfacePlan<'_>,
    region: Region,
    dz: f64,
) -> Result<Vec<Vec<[f64; 3]>>, CamError> {
    let [x0, x1, y0, y1] = region;
    let nxf = ((x1 - x0) / plan.l_max).ceil().max(1.0) + 1.0;
    let nyf = ((y1 - y0) / plan.l_max).ceil().max(1.0) + 1.0;
    if nxf * nyf > MAX_WATERLINE_GRID_NODES as f64 {
        return Err(CamError::resource_limit(format!(
            "waterline drop-cutter grid {nxf}x{nyf} exceeds {MAX_WATERLINE_GRID_NODES} nodes"
        )));
    }
    let (nx, ny) = (nxf as usize, nyf as usize);
    let gx = (x1 - x0) / (nx - 1) as f64;
    let gy = (y1 - y0) / (ny - 1) as f64;
    let node = |i: usize, j: usize| [x0 + gx * i as f64, y0 + gy * j as f64];
    let index = plan.index;
    let r = plan.r;
    let grid = sample_grid_by_rows(nx, ny, plan.workers, |i, j| {
        let [x, y] = node(i, j);
        index.ball_center_z(r, x, y).map(|c| c - r)
    });
    let mut zmin = f64::INFINITY;
    let mut zmax = f64::NEG_INFINITY;
    for &z in &grid {
        if let Some(z) = z {
            zmin = zmin.min(z);
            zmax = zmax.max(z);
        }
    }
    if !zmax.is_finite() {
        return Ok(Vec::new());
    }

    let mut runs = Vec::new();
    for k in 1.. {
        let level = zmax - dz * k as f64;
        if level <= zmin + plan.tol {
            break;
        }
        if k > MAX_WATERLINE_LEVELS {
            return Err(CamError::resource_limit(format!(
                "waterline needs more than {MAX_WATERLINE_LEVELS} Z levels"
            )));
        }
        for chain in contour_level(plan, &grid, nx, ny, &node, level)? {
            if chain.len() < 2 {
                continue;
            }
            // Rapid and plunge moves around the run.
            plan.charge(2)?;
            let chain = refine_contour(plan, level, &chain)?;
            runs.push(chain.into_iter().map(|[x, y]| [x, y, level]).collect());
        }
    }
    Ok(runs)
}

/// Inserts true contour points wherever a chord midpoint lies more than `plan.tol`
/// (horizontally) from the `tip == level` contour. This catches the kinks that mesh
/// creases put into the level set between grid crossings.
fn refine_contour(
    plan: &SurfacePlan<'_>,
    level: f64,
    chain: &[[f64; 2]],
) -> Result<Vec<[f64; 2]>, CamError> {
    let mut out = Vec::with_capacity(chain.len());
    plan.charge(1)?;
    out.push(chain[0]);
    for w in chain.windows(2) {
        refine_contour_segment(plan, level, w[0], w[1], 0, &mut out)?;
        plan.charge(1)?;
        out.push(w[1]);
    }
    Ok(out)
}

/// Children must be shorter than this fraction of their parent, so the segment length
/// shrinks geometrically and the recursion depth stays logarithmic.
const CONTOUR_SPLIT_CONTRACTION: f64 = 0.9;

fn refine_contour_segment(
    plan: &SurfacePlan<'_>,
    level: f64,
    p: [f64; 2],
    q: [f64; 2],
    depth: u32,
    out: &mut Vec<[f64; 2]>,
) -> Result<(), CamError> {
    let d = [q[0] - p[0], q[1] - p[1]];
    let len = d[0].hypot(d[1]);
    if depth >= MAX_REFINE_DEPTH || len <= plan.min_step {
        return Ok(());
    }
    let inside = |pt: [f64; 2]| plan.sample(pt[0], pt[1]).z.is_some_and(|z| z >= level);
    let m = [0.5 * (p[0] + q[0]), 0.5 * (p[1] + q[1])];
    let n = [-d[1] / len, d[0] / len];
    let m_in = inside(m);
    let mut other = None;
    'search: for k in [0.125, 0.25, 0.5, 1.0] {
        for sgn in [1.0, -1.0] {
            let t = sgn * k * len;
            let pt = [m[0] + t * n[0], m[1] + t * n[1]];
            if inside(pt) != m_in {
                other = Some(pt);
                break 'search;
            }
        }
    }
    let Some(o) = other else {
        return Ok(());
    };
    let (mut lo, mut hi) = if m_in { (m, o) } else { (o, m) };
    for _ in 0..CONTOUR_BISECTION_STEPS {
        let mid = [0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1])];
        if inside(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // Air-side contour point.
    let c = hi;
    if (c[0] - m[0]).hypot(c[1] - m[1]) <= plan.tol {
        return Ok(());
    }
    let child = (c[0] - p[0])
        .hypot(c[1] - p[1])
        .max((c[0] - q[0]).hypot(c[1] - q[1]));
    if child >= CONTOUR_SPLIT_CONTRACTION * len {
        // A far-off contour point (a parallel contour or a tight feature) would not
        // shorten the chord; leave the chord to the gouge verifier rather than recurse.
        return Ok(());
    }
    refine_contour_segment(plan, level, p, c, depth + 1, out)?;
    plan.charge(1)?;
    out.push(c);
    refine_contour_segment(plan, level, c, q, depth + 1, out)
}

/// Marching-squares contour of `tip >= level` on the drop-cutter grid. Returns XY
/// polylines; closed loops repeat their first point at the end.
fn contour_level(
    plan: &SurfacePlan<'_>,
    grid: &[Option<f64>],
    nx: usize,
    ny: usize,
    node: &dyn Fn(usize, usize) -> [f64; 2],
    level: f64,
) -> Result<Vec<Vec<[f64; 2]>>, CamError> {
    let inside_at = |x: f64, y: f64| plan.sample(x, y).z.is_some_and(|z| z >= level);
    let inside = |i: usize, j: usize| grid[j * nx + i].is_some_and(|z| z >= level);
    // Edge keys: horizontal (i,j)-(i+1,j) -> 2*(j*nx+i); vertical (i,j)-(i,j+1) -> +1.
    let hkey = |i: usize, j: usize| 2 * (j * nx + i) as u64;
    let vkey = |i: usize, j: usize| 2 * (j * nx + i) as u64 + 1;

    let mut points: BTreeMap<u64, [f64; 2]> = BTreeMap::new();
    let mut segs: Vec<(u64, u64)> = Vec::new();
    let mut crossing = |key: u64, a: [f64; 2], a_in: bool, b: [f64; 2]| {
        points.entry(key).or_insert_with(|| {
            // Bisection; keep the air-side end so the tool at `level` stays clear.
            let (mut lo, mut hi) = if a_in { (a, b) } else { (b, a) };
            for _ in 0..CONTOUR_BISECTION_STEPS {
                let m = [0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1])];
                if inside_at(m[0], m[1]) {
                    lo = m;
                } else {
                    hi = m;
                }
            }
            hi
        });
    };

    for j in 0..ny - 1 {
        for i in 0..nx - 1 {
            let corners = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)];
            let c = corners.map(|(a, b)| inside(a, b));
            if c.iter().all(|&v| v == c[0]) {
                continue;
            }
            let keys = [hkey(i, j), vkey(i + 1, j), hkey(i, j + 1), vkey(i, j)];
            for e in 0..4 {
                let (ca, cb) = (corners[e], corners[(e + 1) % 4]);
                if c[e] != c[(e + 1) % 4] {
                    crossing(keys[e], node(ca.0, ca.1), c[e], node(cb.0, cb.1));
                }
            }
            // Each segment becomes a chain point and every crossing point ends at least
            // one segment, so this bounds both stores by the remaining point budget.
            if segs.len() + 4 > plan.budget.get() {
                return Err(CamError::resource_limit(format!(
                    "waterline contour exceeds {MAX_SURFACE_MOVES} points"
                )));
            }
            let crossing_edges: Vec<usize> = (0..4).filter(|&e| c[e] != c[(e + 1) % 4]).collect();
            if crossing_edges.len() == 2 {
                segs.push((keys[crossing_edges[0]], keys[crossing_edges[1]]));
            } else {
                // Saddle: resolve with a drop-cutter sample at the cell centre.
                let [ax, ay] = node(i, j);
                let [bx, by] = node(i + 1, j + 1);
                let centre_in = inside_at(0.5 * (ax + bx), 0.5 * (ay + by));
                for k in 0..4 {
                    if c[k] != centre_in {
                        segs.push((keys[(k + 3) % 4], keys[k]));
                    }
                }
            }
        }
    }

    let mut adj: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (s, &(a, b)) in segs.iter().enumerate() {
        adj.entry(a).or_default().push(s);
        adj.entry(b).or_default().push(s);
    }
    let mut used = vec![false; segs.len()];
    let walk = |start: u64, used: &mut Vec<bool>| -> Vec<[f64; 2]> {
        let mut pts = vec![points[&start]];
        let mut cur = start;
        while let Some(&s) = adj[&cur].iter().find(|&&s| !used[s]) {
            used[s] = true;
            cur = if segs[s].0 == cur {
                segs[s].1
            } else {
                segs[s].0
            };
            pts.push(points[&cur]);
        }
        pts
    };
    let mut chains = Vec::new();
    let open_starts: Vec<u64> = adj
        .iter()
        .filter(|(_, l)| l.len() == 1)
        .map(|(&k, _)| k)
        .collect();
    for k in open_starts {
        if !used[adj[&k][0]] {
            chains.push(walk(k, &mut used));
        }
    }
    for s in 0..segs.len() {
        if !used[s] {
            chains.push(walk(segs[s].0, &mut used));
        }
    }
    Ok(chains)
}

/// Generates a 3-axis surface finishing [`Toolpath`] using an explicit worker
/// thread count (`workers.max(1)`) for row-parallel drop-cutter grid sampling.
///
/// Output is bit-for-bit identical to [`crate::generate_toolpath`] for a single
/// [`Operation::Surface3Axis`] operation regardless of `workers` (`0` is treated as `1`).
#[allow(clippy::too_many_arguments)]
pub fn generate_surface_toolpath_with_workers(
    stock: &StockSpec,
    tool: &ToolSpec,
    params: &CuttingParams,
    mesh: &SurfaceMesh,
    strategy: SurfaceStrategy,
    scallop_height_mm: f64,
    tolerance_mm: f64,
    workers: usize,
) -> Result<Toolpath, CamError> {
    params.validate(tool, stock)?;
    let mut moves = Vec::new();
    moves.push(ToolMove::SpindleOn {
        rpm: params.spindle_rpm,
    });
    moves.push(ToolMove::Rapid {
        x: 0.0,
        y: 0.0,
        z: params.safe_z_mm,
    });
    emit_surface_operation_with_workers(
        &mut moves,
        stock,
        tool,
        params,
        mesh,
        strategy,
        scallop_height_mm,
        tolerance_mm,
        workers,
    )?;
    moves.push(ToolMove::SpindleOff);
    moves.push(ToolMove::ProgramEnd);
    Ok(Toolpath {
        tool: tool.clone(),
        stock: stock.clone(),
        safe_z_mm: params.safe_z_mm,
        operations: vec![Operation::Surface3Axis {
            mesh: mesh.clone(),
            strategy,
            scallop_height_mm,
            tolerance_mm,
        }],
        moves,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_surface_operation(
    moves: &mut Vec<ToolMove>,
    stock: &StockSpec,
    tool: &ToolSpec,
    params: &CuttingParams,
    mesh: &SurfaceMesh,
    strategy: SurfaceStrategy,
    scallop_height_mm: f64,
    tolerance_mm: f64,
) -> Result<(), CamError> {
    emit_surface_operation_with_workers(
        moves,
        stock,
        tool,
        params,
        mesh,
        strategy,
        scallop_height_mm,
        tolerance_mm,
        default_surfacing_workers(),
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_surface_operation_with_workers(
    moves: &mut Vec<ToolMove>,
    stock: &StockSpec,
    tool: &ToolSpec,
    params: &CuttingParams,
    mesh: &SurfaceMesh,
    strategy: SurfaceStrategy,
    scallop_height_mm: f64,
    tolerance_mm: f64,
    workers: usize,
) -> Result<(), CamError> {
    const CTX: &str = "Operation::Surface3Axis";
    if tool.profile != ToolProfile::BallNose {
        return Err(CamError::invalid_input(
            CTX,
            "requires a ToolProfile::BallNose tool (the scallop bound and radius offset are \
             defined for ball-nose cutters)",
        ));
    }
    if !scallop_height_mm.is_finite() || !tolerance_mm.is_finite() {
        return Err(CamError::non_finite(CTX));
    }
    let r = tool.radius_mm();
    if scallop_height_mm <= 0.0 || scallop_height_mm >= r {
        return Err(CamError::invalid_input(
            CTX,
            format!("scallop_height_mm={scallop_height_mm} must be in (0, tool radius {r})"),
        ));
    }
    if tolerance_mm < MIN_TOLERANCE_MM || tolerance_mm >= scallop_height_mm {
        return Err(CamError::invalid_input(
            CTX,
            format!(
                "tolerance_mm={tolerance_mm} must be in [{MIN_TOLERANCE_MM}, scallop_height_mm={scallop_height_mm})"
            ),
        ));
    }
    let index = SurfaceIndex::new(mesh)?;
    let (mmin, mmax) = index.bounds();
    if mmin[2] < stock.bottom_z || mmax[2] > stock.top_z {
        return Err(CamError::invalid_input(
            CTX,
            format!(
                "mesh Z [{}, {}] outside stock Z [{}, {}]",
                mmin[2], mmax[2], stock.bottom_z, stock.top_z
            ),
        ));
    }
    let region = [
        mmin[0].max(stock.min_x),
        mmax[0].min(stock.max_x),
        mmin[1].max(stock.min_y),
        mmax[1].min(stock.max_y),
    ];
    if region[1] - region[0] <= 1e-9 || region[3] - region[2] <= 1e-9 {
        return Err(CamError::invalid_input(
            CTX,
            "mesh XY bounds do not overlap the stock XY bounds",
        ));
    }
    let s_scallop = ball_nose_stepover_for_scallop(r, scallop_height_mm - tolerance_mm)?;
    let plan = SurfacePlan {
        index: &index,
        r,
        tol: tolerance_mm,
        l_max: (8.0 * r * tolerance_mm).sqrt(),
        min_step: 0.25 * tolerance_mm,
        cusp_target: scallop_height_mm - tolerance_mm,
        workers: workers.max(1),
        budget: Cell::new(MAX_SURFACE_MOVES.saturating_sub(moves.len() + 2)),
    };
    let runs = match strategy {
        SurfaceStrategy::ParallelRaster => {
            raster_runs(&plan, region, params.stepover_mm.min(s_scallop))?
        }
        SurfaceStrategy::Waterline => {
            waterline_runs(&plan, region, params.stepdown_mm.min(s_scallop))?
        }
    };
    if runs.is_empty() {
        return Err(CamError::impossible_tool(
            "surface operation produced no toolpath inside the stock",
        ));
    }

    let min_tip = runs
        .iter()
        .flatten()
        .map(|p| p[2])
        .fold(f64::INFINITY, f64::min);
    if min_tip < stock.bottom_z {
        return Err(CamError::impossible_tool(format!(
            "surface toolpath tip Z {min_tip} is below stock bottom {}",
            stock.bottom_z
        )));
    }
    if stock.top_z - min_tip > tool.flute_length_mm {
        return Err(CamError::invalid_input(
            CTX,
            format!(
                "cut depth {} exceeds tool flute_length_mm {}",
                stock.top_z - min_tip,
                tool.flute_length_mm
            ),
        ));
    }
    let needed: usize = runs.iter().map(|r| r.len() + 2).sum();
    if moves.len() + needed + 2 > MAX_SURFACE_MOVES {
        return Err(CamError::resource_limit(format!(
            "surface toolpath needs {} moves (limit {MAX_SURFACE_MOVES})",
            moves.len() + needed + 2
        )));
    }

    for run in &runs {
        let [sx, sy, sz] = run[0];
        moves.push(ToolMove::Rapid {
            x: sx,
            y: sy,
            z: params.safe_z_mm,
        });
        moves.push(ToolMove::Linear {
            x: sx,
            y: sy,
            z: sz,
            feed: params.feed_z_mm_min,
        });
        for p in &run[1..] {
            moves.push(ToolMove::Linear {
                x: p[0],
                y: p[1],
                z: p[2],
                feed: params.feed_xy_mm_min,
            });
        }
        let [ex, ey, _] = run[run.len() - 1];
        moves.push(ToolMove::Rapid {
            x: ex,
            y: ey,
            z: params.safe_z_mm,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Settings for [`simulate_and_verify_surface_gcode`].
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceBackplotConfig {
    /// Cell size of the stock-material heightmap used for rapid-crash checks.
    pub cell_mm: f64,
    /// Maximum spacing of the samples along every move.
    pub sample_step_mm: f64,
    /// Penetration of the target surface allowed before a gouge is reported.
    pub gouge_tol_mm: f64,
    /// Largest accepted surface error along contact moves.
    pub max_surface_error_mm: f64,
}

impl Default for SurfaceBackplotConfig {
    fn default() -> Self {
        Self {
            cell_mm: 0.25,
            sample_step_mm: 0.05,
            gouge_tol_mm: 0.01,
            max_surface_error_mm: 0.02,
        }
    }
}

/// Measurements from [`analyze_surface_gcode`].
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceBackplotReport {
    pub rapid_move_count: usize,
    pub cut_move_count: usize,
    /// `G01` moves that start and end in surface contact (`|gap| <= max_surface_error`).
    pub contact_move_count: usize,
    pub samples_checked: usize,
    /// `G01` moves that penetrate the surface by more than `gouge_tol_mm`.
    pub gouge_count: usize,
    /// `G00` moves that penetrate the surface or cut remaining stock material.
    pub rapid_crash_count: usize,
    /// Deepest penetration of the target surface over all samples (0 if none).
    pub max_gouge_mm: f64,
    /// Largest `|gap|` along contact moves (ball: `|dist(axis above centre, mesh) - R|`; flat end:
    /// `|tip_z - drop_cutter_z|`).
    pub max_surface_error_mm: f64,
    /// Sample at which `max_surface_error_mm` was measured.
    pub max_surface_error_at: Option<[f64; 3]>,
    pub min_tip_z_mm: f64,
    pub first_gouge: Option<[f64; 3]>,
    pub first_rapid_crash: Option<[f64; 3]>,
}

/// Samples every move of an RS-274 program against the target surface mesh and the
/// stock, and reports gouges, rapid crashes and surface error without failing on them.
/// Use [`simulate_and_verify_surface_gcode`] to fail closed.
pub fn analyze_surface_gcode(
    gcode_text: &str,
    stock: &StockSpec,
    tool: &ToolSpec,
    mesh: &SurfaceMesh,
    cfg: &SurfaceBackplotConfig,
) -> Result<SurfaceBackplotReport, CamError> {
    const CTX: &str = "analyze_surface_gcode";
    if !cfg.cell_mm.is_finite()
        || !cfg.sample_step_mm.is_finite()
        || !cfg.gouge_tol_mm.is_finite()
        || !cfg.max_surface_error_mm.is_finite()
    {
        return Err(CamError::non_finite("SurfaceBackplotConfig"));
    }
    if cfg.cell_mm <= 0.0
        || cfg.sample_step_mm <= 0.0
        || cfg.gouge_tol_mm <= 0.0
        || cfg.max_surface_error_mm <= 0.0
    {
        return Err(CamError::invalid_input(
            "SurfaceBackplotConfig",
            "cell_mm, sample_step_mm, gouge_tol_mm and max_surface_error_mm must be > 0",
        ));
    }
    if !stock.min_x.is_finite()
        || !stock.max_x.is_finite()
        || !stock.min_y.is_finite()
        || !stock.max_y.is_finite()
        || !stock.top_z.is_finite()
        || !stock.bottom_z.is_finite()
        || stock.max_x <= stock.min_x
        || stock.max_y <= stock.min_y
        || stock.top_z <= stock.bottom_z
    {
        return Err(CamError::invalid_input("StockSpec", "invalid stock bounds"));
    }
    if tool.tool_number == 0
        || !tool.diameter_mm.is_finite()
        || tool.diameter_mm <= 0.0
        || !tool.flute_length_mm.is_finite()
        || tool.flute_length_mm <= 0.0
    {
        return Err(CamError::invalid_input(
            "ToolSpec",
            "invalid tool specification",
        ));
    }
    // Every tool footprint must cover a heightmap cell centre, or rapids into uncut
    // stock could slip between centres.
    if cfg.cell_mm > std::f64::consts::SQRT_2 * tool.radius_mm() {
        return Err(CamError::invalid_input(
            "SurfaceBackplotConfig",
            format!(
                "cell_mm={} must be <= sqrt(2) * tool radius {} so every tool footprint \
                 covers a material cell centre",
                cfg.cell_mm,
                tool.radius_mm()
            ),
        ));
    }
    let index = SurfaceIndex::new(mesh)?;
    let program = parse_gcode_rs274(gcode_text)?;

    let width = stock.max_x - stock.min_x;
    let height = stock.max_y - stock.min_y;
    let nxf = (width / cfg.cell_mm).ceil().max(1.0);
    let nyf = (height / cfg.cell_mm).ceil().max(1.0);
    if nxf * nyf > MAX_BACKPLOT_CELLS as f64 {
        return Err(CamError::resource_limit(format!(
            "surface backplot grid {nxf}x{nyf} exceeds {MAX_BACKPLOT_CELLS} cells"
        )));
    }
    let (nx, ny) = (nxf as usize, nyf as usize);
    let mut material = MaterialMap {
        grid: MaterialGrid {
            min_x: stock.min_x,
            min_y: stock.min_y,
            dx: width / nx as f64,
            dy: height / ny as f64,
            nx,
            ny,
        },
        top_z: stock.top_z,
        h: vec![stock.top_z; nx * ny],
    };

    let r = tool.radius_mm();
    let band = GAP_QUERY_BAND_MM.max(4.0 * cfg.max_surface_error_mm);
    let signed_gap = |p: [f64; 3]| -> f64 {
        match tool.profile {
            // Ball plus the vertical shank above its centre (a 3-axis cutter).
            ToolProfile::BallNose => index
                .distance_to_tool_axis([p[0], p[1], p[2] + r], r + band)
                .map_or(f64::INFINITY, |d| d - r),
            ToolProfile::FlatEndMill => index
                .flat_tip_z(r, p[0], p[1])
                .map_or(f64::INFINITY, |z| p[2] - z),
        }
    };

    let mut rep = SurfaceBackplotReport {
        rapid_move_count: 0,
        cut_move_count: 0,
        contact_move_count: 0,
        samples_checked: 0,
        gouge_count: 0,
        rapid_crash_count: 0,
        max_gouge_mm: 0.0,
        max_surface_error_mm: 0.0,
        max_surface_error_at: None,
        min_tip_z_mm: f64::INFINITY,
        first_gouge: None,
        first_rapid_crash: None,
    };
    let mut cur: Option<([f64; 3], f64)> = None;
    for (idx, mv) in program.moves.iter().enumerate() {
        let (target, rapid) = match *mv {
            ToolMove::Rapid { x, y, z } => ([x, y, z], true),
            ToolMove::Linear { x, y, z, .. } => ([x, y, z], false),
            ToolMove::SpindleOn { .. }
            | ToolMove::SpindleOff
            | ToolMove::ProgramEnd
            | ToolMove::CycleCancel => continue,
            ToolMove::ArcCw { .. }
            | ToolMove::ArcCcw { .. }
            | ToolMove::DrillStandard { .. }
            | ToolMove::DrillPeck { .. } => {
                return Err(CamError::invalid_input(
                    CTX,
                    format!(
                        "move {idx}: arcs and canned cycles are not supported by 3-axis surface verification"
                    ),
                ));
            }
        };
        if rapid {
            rep.rapid_move_count += 1;
        } else {
            rep.cut_move_count += 1;
        }
        let (start, start_gap) = cur.unwrap_or((target, f64::INFINITY));
        let len = norm(sub(target, start));
        let n = (len / cfg.sample_step_mm).ceil().max(1.0);
        if rep.samples_checked as f64 + n > MAX_BACKPLOT_SAMPLES as f64 {
            return Err(CamError::resource_limit(format!(
                "surface backplot exceeds {MAX_BACKPLOT_SAMPLES} samples"
            )));
        }
        let n = n as usize;
        rep.samples_checked += n;
        let mut seg_err = start_gap.abs();
        let mut seg_err_at = start;
        let mut end_gap = f64::INFINITY;
        let mut flagged = false;
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let p = add(start, scale(sub(target, start), t));
            rep.min_tip_z_mm = rep.min_tip_z_mm.min(p[2]);
            let gap = signed_gap(p);
            end_gap = gap;
            if gap.abs() > seg_err {
                seg_err = gap.abs();
                seg_err_at = p;
            }
            let penetration = -gap;
            if penetration > rep.max_gouge_mm {
                rep.max_gouge_mm = penetration;
            }
            if rapid {
                let crash = penetration > cfg.gouge_tol_mm
                    || material.rapid_hits(p, r, tool.profile, cfg.gouge_tol_mm);
                if crash && !flagged {
                    flagged = true;
                    rep.rapid_crash_count += 1;
                    rep.first_rapid_crash.get_or_insert(p);
                }
            } else {
                if penetration > cfg.gouge_tol_mm && !flagged {
                    flagged = true;
                    rep.gouge_count += 1;
                    rep.first_gouge.get_or_insert(p);
                }
                material.cut(p, r, tool.profile);
            }
        }
        let contact = |g: f64| g.abs() <= cfg.max_surface_error_mm;
        if !rapid && cur.is_some() && contact(start_gap) && contact(end_gap) {
            rep.contact_move_count += 1;
            if seg_err > rep.max_surface_error_mm {
                rep.max_surface_error_mm = seg_err;
                rep.max_surface_error_at = Some(seg_err_at);
            }
        }
        cur = Some((target, end_gap));
    }
    if rep.cut_move_count == 0 {
        return Err(CamError::VerificationFailed {
            detail: "program contains no cutting moves".to_string(),
        });
    }
    Ok(rep)
}

/// Fail-closed 3-axis verification: runs [`analyze_surface_gcode`] and returns an error
/// on any gouge, rapid crash, missing surface contact or surface error above
/// `cfg.max_surface_error_mm`.
pub fn simulate_and_verify_surface_gcode(
    gcode_text: &str,
    stock: &StockSpec,
    tool: &ToolSpec,
    mesh: &SurfaceMesh,
    cfg: &SurfaceBackplotConfig,
) -> Result<SurfaceBackplotReport, CamError> {
    let rep = analyze_surface_gcode(gcode_text, stock, tool, mesh, cfg)?;
    if rep.gouge_count > 0 {
        let [x, y, z] = rep.first_gouge.unwrap_or_default();
        return Err(CamError::GougeDetected {
            x,
            y,
            z,
            excess_mm: rep.max_gouge_mm,
            detail: format!(
                "{} cutting move(s) penetrate the target surface by more than {} mm",
                rep.gouge_count, cfg.gouge_tol_mm
            ),
        });
    }
    if rep.rapid_crash_count > 0 {
        let [x, y, z] = rep.first_rapid_crash.unwrap_or_default();
        return Err(CamError::RapidCrashDetected {
            x,
            y,
            z,
            detail: format!(
                "{} rapid move(s) hit the surface or remaining stock",
                rep.rapid_crash_count
            ),
        });
    }
    if rep.contact_move_count == 0 {
        return Err(CamError::VerificationFailed {
            detail: "no cutting move follows the target surface".to_string(),
        });
    }
    if rep.max_surface_error_mm > cfg.max_surface_error_mm {
        return Err(CamError::VerificationFailed {
            detail: format!(
                "surface error {:.5} mm exceeds {:.5} mm",
                rep.max_surface_error_mm, cfg.max_surface_error_mm
            ),
        });
    }
    Ok(rep)
}

/// Cell layout of the stock-material heightmap.
struct MaterialGrid {
    min_x: f64,
    min_y: f64,
    dx: f64,
    dy: f64,
    nx: usize,
    ny: usize,
}

impl MaterialGrid {
    /// Visits every cell centre under the tool footprint with the envelope bottom Z.
    fn footprint(&self, p: [f64; 3], r: f64, profile: ToolProfile, mut f: impl FnMut(usize, f64)) {
        let span = |v: f64, lo: f64, d: f64, n: usize| -> Option<(usize, usize)> {
            let a = ((v - r - lo) / d - 0.5).ceil().max(0.0);
            let b = ((v + r - lo) / d - 0.5).floor();
            (b >= 0.0 && a <= b && a < n as f64).then(|| (a as usize, (b as usize).min(n - 1)))
        };
        let (Some((ix0, ix1)), Some((iy0, iy1))) = (
            span(p[0], self.min_x, self.dx, self.nx),
            span(p[1], self.min_y, self.dy, self.ny),
        ) else {
            return;
        };
        let r2 = r * r;
        for iy in iy0..=iy1 {
            let cy = self.min_y + (iy as f64 + 0.5) * self.dy - p[1];
            for ix in ix0..=ix1 {
                let cx = self.min_x + (ix as f64 + 0.5) * self.dx - p[0];
                let rho2 = cx * cx + cy * cy;
                if rho2 > r2 {
                    continue;
                }
                let env = match profile {
                    ToolProfile::BallNose => p[2] + r - (r2 - rho2).sqrt(),
                    ToolProfile::FlatEndMill => p[2],
                };
                f(iy * self.nx + ix, env);
            }
        }
    }
}

/// Remaining stock top surface as a heightmap of tool-envelope cuts.
struct MaterialMap {
    grid: MaterialGrid,
    top_z: f64,
    h: Vec<f64>,
}

impl MaterialMap {
    fn cut(&mut self, p: [f64; 3], r: f64, profile: ToolProfile) {
        if p[2] >= self.top_z {
            return;
        }
        let h = &mut self.h;
        self.grid.footprint(p, r, profile, |c, env| {
            if env < h[c] {
                h[c] = env;
            }
        });
    }

    fn rapid_hits(&self, p: [f64; 3], r: f64, profile: ToolProfile, tol: f64) -> bool {
        if p[2] >= self.top_z {
            return false;
        }
        let mut hit = false;
        self.grid.footprint(p, r, profile, |c, env| {
            if env < self.h[c] - tol {
                hit = true;
            }
        });
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_sampling_never_spawns_more_than_the_thread_cap() {
        let rows = MAX_SURFACING_WORKERS * 8;
        let ids = std::sync::Mutex::new(std::collections::HashSet::new());
        // Twice as many threads as are allowed would like to help, and each row leaves them time to.
        let pool = threads::Pool::new(MAX_SURFACING_WORKERS * 2);
        let grid = pool.run(|| {
            sample_grid_by_rows(1, rows, usize::MAX, |_, j| {
                ids.lock().unwrap().insert(std::thread::current().id());
                std::thread::sleep(std::time::Duration::from_millis(1));
                j
            })
        });
        assert_eq!(grid, (0..rows).collect::<Vec<_>>());
        let used = ids.into_inner().unwrap().len();
        assert!((2..=MAX_SURFACING_WORKERS).contains(&used), "{used}");
    }

    /// Mesh extruded from a 1D height profile `(u, z)`: `u` runs along X (or along Y
    /// when `along_y`), and the other axis spans `[w0, w1]`.
    fn extruded(profile: &[(f64, f64)], w0: f64, w1: f64, along_y: bool) -> SurfaceMesh {
        let mut vertices = Vec::new();
        for &(u, z) in profile {
            for w in [w0, w1] {
                vertices.push(if along_y { [w, u, z] } else { [u, w, z] });
            }
        }
        let triangles = (0..profile.len() as u32 - 1)
            .flat_map(|i| {
                let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
                [[a, c, d], [a, d, b]]
            })
            .collect();
        SurfaceMesh::new(vertices, triangles).unwrap()
    }

    /// Hostile comb: `walls` 5 mm tall, 0.1 mm thick walls every 7 mm along X.
    fn comb(walls: usize) -> SurfaceMesh {
        let mut p = vec![(0.0, 0.0)];
        for i in 0..walls {
            let x = 3.5 + 7.0 * i as f64;
            p.extend([
                (x - 0.1, 0.0),
                (x - 0.05, 5.0),
                (x + 0.05, 5.0),
                (x + 0.1, 0.0),
            ]);
        }
        p.push((7.0 * walls as f64, 0.0));
        extruded(&p, -5.0, 5.0, false)
    }

    fn plan(index: &SurfaceIndex, r: f64, tol: f64, budget: usize) -> SurfacePlan<'_> {
        SurfacePlan {
            index,
            r,
            tol,
            l_max: (8.0 * r * tol).sqrt(),
            min_step: 0.25 * tol,
            cusp_target: tol,
            workers: default_surfacing_workers(),
            budget: Cell::new(budget),
        }
    }

    #[test]
    fn raster_refinement_fails_closed_inside_the_point_budget() {
        let idx = SurfaceIndex::new(&comb(10)).unwrap();
        // The 70 mm pass needs 22 base samples, so the up-front check passes; each wall
        // edge is a drop-cutter jump that refinement bisects down to `min_step`.
        let open = plan(&idx, 3.0, 0.5, MAX_SURFACE_MOVES);
        let full = open.polyline([0.0, 0.0], [70.0, 0.0]).unwrap();
        assert!(full.len() > 64, "comb needs {} points", full.len());
        assert_eq!(MAX_SURFACE_MOVES - open.budget.get(), full.len());

        let tight = plan(&idx, 3.0, 0.5, 64);
        assert!(matches!(
            tight.polyline([0.0, 0.0], [70.0, 0.0]),
            Err(CamError::ResourceLimit { .. })
        ));
        assert_eq!(
            tight.budget.get(),
            0,
            "fails at the first point over budget"
        );
        // The up-front check refuses a pass whose base samples alone exceed the budget,
        // before any allocation or drop-cutter query.
        let small = plan(&idx, 3.0, 0.5, 8);
        assert!(matches!(
            small.polyline([0.0, 0.0], [70.0, 0.0]),
            Err(CamError::ResourceLimit { .. })
        ));
        assert_eq!(small.budget.get(), 8);
    }

    #[test]
    fn waterline_contours_fail_closed_inside_the_point_budget() {
        let idx = SurfaceIndex::new(&comb(10)).unwrap();
        let region = [0.0, 70.0, -5.0, 5.0];
        let open = plan(&idx, 3.0, 0.5, MAX_SURFACE_MOVES);
        let runs = waterline_runs(&open, region, 1.0).unwrap();
        let charged: usize = runs.iter().map(|r| r.len() + 2).sum();
        assert_eq!(MAX_SURFACE_MOVES - open.budget.get(), charged);
        assert!(charged > 40, "comb waterline needs {charged} points");
        // A budget below one level's marching-squares segment count stops extraction.
        let tight = plan(&idx, 3.0, 0.5, 6);
        assert!(matches!(
            waterline_runs(&tight, region, 1.0),
            Err(CamError::ResourceLimit { .. })
        ));
        // Contour refinement also stops at the budget.
        let mid = plan(&idx, 3.0, 0.5, charged - 1);
        assert!(matches!(
            waterline_runs(&mid, region, 1.0),
            Err(CamError::ResourceLimit { .. })
        ));
    }

    /// Floor at z = 0 with a 5 mm ridge (2 mm wide, running along X) centred at `yc`.
    fn ridge(yc: f64) -> SurfaceMesh {
        extruded(
            &[
                (-20.0, 0.0),
                (yc - 1.01, 0.0),
                (yc - 1.0, 5.0),
                (yc + 1.0, 5.0),
                (yc + 1.01, 0.0),
                (30.0, 0.0),
            ],
            -20.0,
            30.0,
            true,
        )
    }

    #[test]
    fn contour_refinement_only_recurses_on_contracting_splits() {
        // Chord (0,0)-(10,0) at level 2 with r = 0.5: the tip >= level region is the
        // ridge widened by the ball radius.
        let (p, q, level) = ([0.0, 0.0], [10.0, 0.0], 2.0);
        // Far ridge: the nearest contour point found off the midpoint is ~8.5 mm away,
        // so a split would make children ~9.9 mm long (>= 0.9 * 10). No recursion.
        let idx = SurfaceIndex::new(&ridge(10.0)).unwrap();
        let pl = plan(&idx, 0.5, 0.01, 1000);
        let mut out = Vec::new();
        refine_contour_segment(&pl, level, p, q, 0, &mut out).unwrap();
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(pl.budget.get(), 1000);

        // Near ridge: the contour point ~3.5 mm off the midpoint gives children of
        // ~6.1 mm, so refinement inserts it (and recurses on shorter chords).
        let idx = SurfaceIndex::new(&ridge(5.0)).unwrap();
        let pl = plan(&idx, 0.5, 0.01, 1000);
        let mut out = Vec::new();
        refine_contour_segment(&pl, level, p, q, 0, &mut out).unwrap();
        assert!(!out.is_empty());
        assert_eq!(1000 - pl.budget.get(), out.len());
        let mut prev = p;
        for &c in out.iter().chain([&q]) {
            assert!((c[0] - prev[0]).hypot(c[1] - prev[1]) < 10.0);
            prev = c;
        }
    }

    // Counts the bytes each thread allocates, so a test can check that a call fails
    // closed before it allocates anything sized by its input.
    struct CountingAlloc;

    thread_local! {
        static THREAD_ALLOCATED: Cell<usize> = const { Cell::new(0) };
    }

    fn count_allocation(bytes: usize) {
        let _ = THREAD_ALLOCATED.try_with(|c| c.set(c.get().saturating_add(bytes)));
    }

    // SAFETY: every call is forwarded unchanged to the system allocator; only a
    // thread-local counter is added.
    unsafe impl std::alloc::GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            count_allocation(layout.size());
            // SAFETY: the caller upholds the `GlobalAlloc::alloc` contract on `layout`.
            unsafe { std::alloc::System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
            count_allocation(layout.size());
            // SAFETY: the caller upholds the `GlobalAlloc::alloc_zeroed` contract.
            unsafe { std::alloc::System.alloc_zeroed(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            // SAFETY: the caller upholds the `GlobalAlloc::dealloc` contract.
            unsafe { std::alloc::System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(
            &self,
            ptr: *mut u8,
            layout: std::alloc::Layout,
            new_size: usize,
        ) -> *mut u8 {
            count_allocation(new_size);
            // SAFETY: the caller upholds the `GlobalAlloc::realloc` contract.
            unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    fn thread_allocated() -> usize {
        THREAD_ALLOCATED.with(Cell::get)
    }

    #[test]
    fn raster_profile_cell_cap_arithmetic() {
        // 2^26 cells of `Option<f64>` is 1 GiB of stored profiles.
        assert_eq!(std::mem::size_of::<Option<f64>>(), 16);
        assert_eq!(
            MAX_RASTER_PROFILE_CELLS * std::mem::size_of::<Option<f64>>(),
            1 << 30
        );
        let cap = MAX_RASTER_PROFILE_CELLS;
        // Up to 4_096 samples the per-count pass limit still governs.
        assert_eq!(raster_pass_limit(1, 4096, cap).unwrap(), MAX_RASTER_PASSES);
        assert_eq!(
            raster_pass_limit(MAX_RASTER_PASSES, 4096, cap).unwrap(),
            MAX_RASTER_PASSES
        );
        // 8_191 x 8_193 = 67_108_863 cells is one under the cap; 8_192 passes is over.
        assert_eq!(8191 * 8193, cap - 1);
        assert_eq!(raster_pass_limit(8191, 8193, cap).unwrap(), 8191);
        assert!(matches!(
            raster_pass_limit(8192, 8193, cap),
            Err(CamError::ResourceLimit { .. })
        ));
        // The old worst case (both counts at their limits) is rejected; the widest
        // profile still gets floor(2^26 / 65_537) = 1_023 passes.
        assert!(matches!(
            raster_pass_limit(MAX_RASTER_PASSES, MAX_RASTER_PROFILE_SAMPLES + 1, cap),
            Err(CamError::ResourceLimit { .. })
        ));
        assert_eq!(
            raster_pass_limit(1, MAX_RASTER_PROFILE_SAMPLES + 1, cap).unwrap(),
            1023
        );
    }

    #[test]
    fn raster_over_the_cell_cap_fails_before_allocating_profiles() {
        let idx = SurfaceIndex::new(&comb(1)).unwrap();
        let pl = plan(&idx, 3.0, 0.5, MAX_SURFACE_MOVES);
        // Stepover 1 mm: 8_191 intervals (8_192 passes) along Y and 8_192 intervals
        // (8_193 samples) along X. Each count is under its own limit; the product
        // (67_117_056 cells, ~1 GiB) is over the cap.
        let region = [0.0, 4096.0, 0.0, 8191.0];
        let before = thread_allocated();
        let err = raster_runs(&pl, region, 1.0).unwrap_err();
        let allocated = thread_allocated() - before;
        assert!(
            matches!(&err, CamError::ResourceLimit { context }
                if context.contains("8192 passes x 8193 samples = 67117056 cells")),
            "{err}"
        );
        // Only the error message: one profile (8_193 x 16 bytes) or the sample X
        // positions (8_193 x 8 bytes) would be far larger.
        assert!(
            allocated < 1024,
            "allocated {allocated} bytes before failing"
        );
        assert_eq!(pl.budget.get(), MAX_SURFACE_MOVES);
    }

    #[test]
    fn raster_cell_cap_bounds_base_and_refined_passes() {
        // A ridge along Y, so the scallop refinement inserts passes on its flanks.
        let mesh = extruded(&[(0.0, 0.0), (10.0, 4.0), (20.0, 0.0)], 0.0, 10.0, true);
        let idx = SurfaceIndex::new(&mesh).unwrap();
        let region = [0.0, 10.0, 0.0, 20.0];
        let stepover = 3.0;
        // ceil(20 / 3) = 7 intervals (8 base passes); ceil(10 / 1.5) = 7 intervals
        // (8 samples per profile).
        let (base, samples) = (8, 8);
        let run = |cap: usize| {
            let pl = plan(&idx, 3.0, 0.05, MAX_SURFACE_MOVES);
            raster_runs_capped(&pl, region, stepover, cap)
        };
        let uncapped = run(MAX_RASTER_PROFILE_CELLS).unwrap();
        assert_eq!(
            raster_runs(&plan(&idx, 3.0, 0.05, MAX_SURFACE_MOVES), region, stepover).unwrap(),
            uncapped
        );

        // Just under the base passes: rejected up front.
        let err = run(base * samples - 1).unwrap_err();
        assert!(
            matches!(&err, CamError::ResourceLimit { context }
                if context.contains("8 passes x 8 samples = 64 cells (limit 63)")),
            "{err}"
        );

        // The smallest cap that fits the refined passes reproduces the uncapped
        // toolpath exactly; one cell less makes refinement fail closed.
        let refined = (base..=MAX_RASTER_PASSES)
            .find(|&p| run(p * samples).is_ok())
            .unwrap();
        assert!(refined > base, "the ridge needs scallop refinement");
        assert_eq!(run(refined * samples).unwrap(), uncapped);
        let err = run(refined * samples - 1).unwrap_err();
        assert!(
            matches!(&err, CamError::ResourceLimit { context }
                if context.contains(&format!("refinement exceeds {} passes", refined - 1))),
            "{err}"
        );
    }
}
