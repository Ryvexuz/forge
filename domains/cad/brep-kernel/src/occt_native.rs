//! Safe Rust wrapper around the OCCT 8.0.2 C-ABI bridge (`broadsword_occt` / `libocct_c_bridge.so`).
//!
//! Foundation locates the SDK. On Linux, the unmodified LGPL-2.1 OCCT shared libraries are
//! preloaded from the SDK's `lib/` and the C-ABI bridge (`libocct_c_bridge.so`) is loaded from
//! `bridges/occt` beside the SDK package (or `FORGE_OCCT_BRIDGE_DIR` as a Forge-relative override).
//! All `unsafe` FFI calls and raw pointer handling are isolated inside the private [`ffi`]
//! submodule; the crate-wide `#![deny(unsafe_code)]` remains active across the public API.

use std::path::{Path, PathBuf};

use foundation::vec::DVec3;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3 as MeshVec3;

use crate::error::CadError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcctVersion {
    pub major: i32,
    pub minor: i32,
    pub maintenance: i32,
    pub full: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcctShapeCounts {
    pub solids: u32,
    pub shells: u32,
    pub faces: u32,
    pub edges: u32,
    pub vertices: u32,
    pub is_closed_solid: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcctMassProps {
    pub volume_mm3: f64,
    pub surface_area_mm2: f64,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepWriteSchema {
    Ap214Is,
    Ap203,
    Ap242Dis,
}

impl StepWriteSchema {
    fn as_cstr(self) -> &'static std::ffi::CStr {
        match self {
            Self::Ap214Is => c"AP214IS",
            Self::Ap203 => c"AP203",
            Self::Ap242Dis => c"AP242DIS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepWriteUnit {
    Mm,
    Meter,
    Inch,
}

impl StepWriteUnit {
    fn as_cstr(self) -> &'static std::ffi::CStr {
        match self {
            Self::Mm => c"MM",
            Self::Meter => c"M",
            Self::Inch => c"INCH",
        }
    }
}

/// Welded tessellation extracted from an OCCT shape via `BRepMesh_IncrementalMesh`.
#[derive(Debug, Clone, PartialEq)]
pub struct OcctTessellation {
    pub vertices: Vec<DVec3>,
    pub normals: Vec<DVec3>,
    pub triangles: Vec<[usize; 3]>,
    pub face_ids: Vec<u32>,
    pub face_count: u32,
}

impl OcctTessellation {
    /// Convert directly into a `mesh_kernel::halfedge::Mesh` using `Mesh::from_triangles`.
    pub fn to_halfedge_mesh(&self) -> Result<Mesh, CadError> {
        let verts: Vec<MeshVec3> = self
            .vertices
            .iter()
            .copied()
            .map(MeshVec3::from_dvec3)
            .collect();
        Mesh::from_triangles(verts, &self.triangles).map_err(|err| {
            CadError::topology(format!(
                "failed to build halfedge Mesh from OCCT tessellation: {err}"
            ))
        })
    }

    /// Computes the signed enclosed volume of the tessellated triangles in mm^3.
    pub fn signed_volume_mm3(&self) -> f64 {
        let mut sum6 = 0.0_f64;
        for &[i0, i1, i2] in &self.triangles {
            let a = self.vertices[i0];
            let b = self.vertices[i1];
            let c = self.vertices[i2];
            sum6 += a.dot(b.cross(c));
        }
        sum6 / 6.0
    }

    /// Encodes this tessellation as a standard binary STL buffer (millimeters).
    pub fn to_binary_stl(&self) -> Vec<u8> {
        let tri_count = self.triangles.len();
        let mut out = Vec::with_capacity(84 + tri_count * 50);
        let mut header = [0_u8; 80];
        let tag = b"Broadsword Forge OCCT Binary STL (mm)";
        header[..tag.len()].copy_from_slice(tag);
        out.extend_from_slice(&header);
        out.extend_from_slice(&(tri_count as u32).to_le_bytes());

        for &[i0, i1, i2] in &self.triangles {
            let a = self.vertices[i0];
            let b = self.vertices[i1];
            let c = self.vertices[i2];
            let raw_n = (b - a).cross(c - a);
            let len = raw_n.length();
            let n = if len > 1e-15 && len.is_finite() {
                raw_n / len
            } else {
                DVec3::new(0.0, 0.0, 1.0)
            };
            for v in [n, a, b, c] {
                out.extend_from_slice(&(v.x as f32).to_le_bytes());
                out.extend_from_slice(&(v.y as f32).to_le_bytes());
                out.extend_from_slice(&(v.z as f32).to_le_bytes());
            }
            out.extend_from_slice(&0_u16.to_le_bytes());
        }
        out
    }
}

/// Right-handed 3D reference plane for planar 2D OCCT sketch profiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcctPlane {
    pub origin: [f64; 3],
    pub normal: [f64; 3],
    pub x_axis: [f64; 3],
}

impl OcctPlane {
    pub fn xy() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            x_axis: [1.0, 0.0, 0.0],
        }
    }

    pub fn xy_at_z(z: f64) -> Self {
        Self {
            origin: [0.0, 0.0, z],
            normal: [0.0, 0.0, 1.0],
            x_axis: [1.0, 0.0, 0.0],
        }
    }

    pub fn xz() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            normal: [0.0, -1.0, 0.0],
            x_axis: [1.0, 0.0, 0.0],
        }
    }

    pub fn yz() -> Self {
        Self {
            origin: [0.0, 0.0, 0.0],
            normal: [1.0, 0.0, 0.0],
            x_axis: [0.0, 1.0, 0.0],
        }
    }

    pub fn new(origin: [f64; 3], normal: [f64; 3], x_axis: [f64; 3]) -> Result<Self, CadError> {
        check_vec3_finite("plane.origin", origin)?;
        check_vec3_finite("plane.normal", normal)?;
        check_vec3_finite("plane.x_axis", x_axis)?;
        let n = DVec3::new(normal[0], normal[1], normal[2]);
        let n_len = n.length();
        if n_len <= 1e-12 {
            return Err(CadError::invalid_settings(
                "plane.normal must have non-zero length",
            ));
        }
        let n_unit = n / n_len;
        let x = DVec3::new(x_axis[0], x_axis[1], x_axis[2]);
        let x_proj = x - n_unit * x.dot(n_unit);
        let x_len = x_proj.length();
        if x_len <= 1e-9 {
            return Err(CadError::invalid_settings(
                "plane.x_axis must not be collinear with plane.normal",
            ));
        }
        let x_unit = x_proj / x_len;
        Ok(Self {
            origin,
            normal: [n_unit.x, n_unit.y, n_unit.z],
            x_axis: [x_unit.x, x_unit.y, x_unit.z],
        })
    }

    pub fn from_origin_normal(origin: [f64; 3], normal: [f64; 3]) -> Result<Self, CadError> {
        check_vec3_finite("plane.origin", origin)?;
        check_vec3_finite("plane.normal", normal)?;
        let n = DVec3::new(normal[0], normal[1], normal[2]);
        let n_len = n.length();
        if n_len <= 1e-12 {
            return Err(CadError::invalid_settings(
                "plane.normal must have non-zero length",
            ));
        }
        let n_unit = n / n_len;
        let candidate = if n_unit.x.abs() < 0.9 {
            DVec3::new(1.0, 0.0, 0.0)
        } else {
            DVec3::new(0.0, 1.0, 0.0)
        };
        let x_proj = candidate - n_unit * candidate.dot(n_unit);
        let x_unit = x_proj / x_proj.length();
        Ok(Self {
            origin,
            normal: [n_unit.x, n_unit.y, n_unit.z],
            x_axis: [x_unit.x, x_unit.y, x_unit.z],
        })
    }
}

/// 2D curve primitive in a sketch plane's `(u, v)` coordinate system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OcctProfileSegment2D {
    Line {
        start: [f64; 2],
        end: [f64; 2],
    },
    Arc3Pt {
        start: [f64; 2],
        mid: [f64; 2],
        end: [f64; 2],
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
}

impl OcctProfileSegment2D {
    /// Builds an `Arc3Pt` segment from center, radius, start angle (rad), and non-zero sweep (rad).
    ///
    /// For full circles (`|sweep_angle_rad| >= 2*PI`), use [`Self::Circle`] instead.
    pub fn arc_center(
        center: [f64; 2],
        radius: f64,
        start_angle_rad: f64,
        sweep_angle_rad: f64,
    ) -> Result<Self, CadError> {
        check_vec2_finite("arc.center", center)?;
        check_pos_finite("arc.radius", radius)?;
        if !start_angle_rad.is_finite() || !sweep_angle_rad.is_finite() {
            return Err(CadError::non_finite("arc angles must be finite"));
        }
        let abs_sweep = sweep_angle_rad.abs();
        if abs_sweep <= 1e-7 || abs_sweep >= 2.0 * std::f64::consts::PI - 1e-7 {
            return Err(CadError::out_of_band(
                "sweep_angle_rad",
                "arc sweep magnitude must be strictly between 0 and 2*PI",
            ));
        }
        let mid_angle = start_angle_rad + 0.5 * sweep_angle_rad;
        let end_angle = start_angle_rad + sweep_angle_rad;
        let pt = |ang: f64| {
            [
                center[0] + radius * ang.cos(),
                center[1] + radius * ang.sin(),
            ]
        };
        Ok(Self::Arc3Pt {
            start: pt(start_angle_rad),
            mid: pt(mid_angle),
            end: pt(end_angle),
        })
    }
}

/// Closed 2D wire loop in a sketch plane.
#[derive(Debug, Clone, PartialEq)]
pub struct OcctProfileLoop2D {
    pub segments: Vec<OcctProfileSegment2D>,
}

impl OcctProfileLoop2D {
    pub fn polygon(points: &[[f64; 2]]) -> Result<Self, CadError> {
        if points.len() < 3 {
            return Err(CadError::invalid_settings(
                "polygon profile requires at least 3 vertices",
            ));
        }
        for &p in points {
            check_vec2_finite("polygon point", p)?;
        }
        let mut segments = Vec::with_capacity(points.len());
        for i in 0..points.len() {
            let start = points[i];
            let end = points[(i + 1) % points.len()];
            segments.push(OcctProfileSegment2D::Line { start, end });
        }
        Ok(Self { segments })
    }

    pub fn rectangle(min: [f64; 2], max: [f64; 2]) -> Result<Self, CadError> {
        check_vec2_finite("rectangle.min", min)?;
        check_vec2_finite("rectangle.max", max)?;
        if max[0] <= min[0] || max[1] <= min[1] {
            return Err(CadError::out_of_band(
                "rectangle",
                "rectangle requires max > min on both axes",
            ));
        }
        Self::polygon(&[
            [min[0], min[1]],
            [max[0], min[1]],
            [max[0], max[1]],
            [min[0], max[1]],
        ])
    }

    pub fn circle(center: [f64; 2], radius: f64) -> Result<Self, CadError> {
        check_vec2_finite("circle.center", center)?;
        check_pos_finite("circle.radius", radius)?;
        Ok(Self {
            segments: vec![OcctProfileSegment2D::Circle { center, radius }],
        })
    }

    pub fn from_segments(segments: Vec<OcctProfileSegment2D>) -> Result<Self, CadError> {
        if segments.is_empty() {
            return Err(CadError::invalid_settings(
                "profile loop requires at least 1 segment",
            ));
        }
        Ok(Self { segments })
    }
}

/// Planar 2D profile consisting of an outer boundary loop and optional inner hole loops.
#[derive(Debug, Clone, PartialEq)]
pub struct OcctProfile2D {
    pub plane: OcctPlane,
    pub outer: OcctProfileLoop2D,
    pub holes: Vec<OcctProfileLoop2D>,
}

impl OcctProfile2D {
    pub fn new(plane: OcctPlane, outer: OcctProfileLoop2D) -> Self {
        Self {
            plane,
            outer,
            holes: Vec::new(),
        }
    }

    pub fn with_holes(
        plane: OcctPlane,
        outer: OcctProfileLoop2D,
        holes: Vec<OcctProfileLoop2D>,
    ) -> Self {
        Self {
            plane,
            outer,
            holes,
        }
    }
}

/// Analytic 3D curve geometry extracted from a B-rep edge.
#[derive(Debug, Clone, PartialEq)]
pub enum OcctEdgeCurve {
    Line {
        start: [f64; 3],
        end: [f64; 3],
    },
    Circle {
        center: [f64; 3],
        normal: [f64; 3],
        x_axis: [f64; 3],
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        is_full: bool,
    },
    Polyline {
        points: Vec<[f64; 3]>,
    },
}

/// Topological and analytic curve metadata for one non-degenerate B-rep edge.
#[derive(Debug, Clone, PartialEq)]
pub struct OcctEdgeInfo {
    /// 0-indexed edge id matching `TopExp::MapShapes(..., TopAbs_EDGE, ...)`.
    /// Pass directly to `fillet_edges_by_indices` / `chamfer_edges_by_indices`.
    pub edge_id: u32,
    pub curve: OcctEdgeCurve,
    pub midpoint: [f64; 3],
    pub length_mm: f64,
    pub is_seam: bool,
    pub adjacent_face_ids: Vec<u32>,
}

/// Analytic surface classification for a B-rep face.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OcctSurfaceKind {
    Plane {
        origin: [f64; 3],
        /// Outward unit normal of the solid.
        normal: [f64; 3],
    },
    Cylinder {
        origin: [f64; 3],
        axis: [f64; 3],
        radius: f64,
        /// True when outward solid normal points inward toward `axis` (bore/hole/concave fillet).
        is_internal: bool,
    },
    Cone {
        origin: [f64; 3],
        axis: [f64; 3],
        semi_angle_rad: f64,
        ref_radius: f64,
        is_internal: bool,
    },
    Sphere {
        center: [f64; 3],
        radius: f64,
        is_internal: bool,
    },
    Torus {
        center: [f64; 3],
        axis: [f64; 3],
        major_radius: f64,
        minor_radius: f64,
        is_internal: bool,
    },
    Other,
}

/// Analytic face inspection record; `face_id` matches [`OcctTessellation::face_ids`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcctFaceInfo {
    pub face_id: u32,
    pub surface: OcctSurfaceKind,
    pub area_mm2: f64,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub u_bounds: [f64; 2],
    pub v_bounds: [f64; 2],
}

impl OcctFaceInfo {
    pub fn u_span(&self) -> f64 {
        (self.u_bounds[1] - self.u_bounds[0]).abs()
    }

    pub fn v_span(&self) -> f64 {
        (self.v_bounds[1] - self.v_bounds[0]).abs()
    }

    pub fn is_full_cylinder_revolution(&self) -> bool {
        matches!(self.surface, OcctSurfaceKind::Cylinder { .. })
            && self.u_span() >= 2.0 * std::f64::consts::PI - 1e-3
    }
}

/// Exact B-rep solid classification for a 3D query point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcctPointState {
    Inside,
    OnBoundary,
    Outside,
}

/// Owned OCCT B-rep shape handle.
///
/// Explicitly `!Send` and `!Sync` because OCCT shape meshing/inspection methods may populate
/// or clean internal face triangulations on the underlying `TopoDS_TShape`.
pub struct OcctShape {
    inner: ffi::ShapePtr,
}

impl std::fmt::Debug for OcctShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcctShape").finish_non_exhaustive()
    }
}

pub struct OcctStepImport {
    pub shape: OcctShape,
    pub file_unit: String,
    pub root_count: usize,
}

impl std::fmt::Debug for OcctStepImport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcctStepImport")
            .field("file_unit", &self.file_unit)
            .field("root_count", &self.root_count)
            .finish()
    }
}

pub fn occt_version() -> Result<OcctVersion, CadError> {
    ffi::version()
}

pub fn occt_last_diagnostics() -> Result<String, CadError> {
    ffi::last_diagnostics()
}

pub fn occt_clear_diagnostics() -> Result<(), CadError> {
    ffi::clear_diagnostics()
}

fn locate_occt_root() -> Result<PathBuf, CadError> {
    foundation::native::resolve_from_manifest_or_cwd(
        foundation::native::NativeLib::Occt,
        option_env!("CARGO_MANIFEST_DIR"),
    )
    .map_err(|e| CadError::invalid_settings(format!("failed to resolve NativeLib::Occt: {e}")))
}

fn resolve_occt_dirs() -> Result<(PathBuf, PathBuf, PathBuf), CadError> {
    let occt_root = locate_occt_root()?;

    let (bin_dir, res_dir) = if occt_root.join("Library").is_dir() {
        let lib_root = occt_root.join("Library");
        (
            lib_root.join("bin"),
            lib_root.join("share").join("opencascade").join("resources"),
        )
    } else {
        (
            occt_root.join("lib"),
            occt_root
                .join("share")
                .join("opencascade")
                .join("resources"),
        )
    };

    if !bin_dir.is_dir() {
        return Err(CadError::invalid_settings(format!(
            "OCCT bin directory does not exist: {}",
            bin_dir.display()
        )));
    }
    if !res_dir.is_dir() {
        return Err(CadError::invalid_settings(format!(
            "OCCT resources directory does not exist: {}",
            res_dir.display()
        )));
    }
    Ok((occt_root, bin_dir, res_dir))
}

/// Resolves the OCCT runtime shared-library directory (`Library/bin` on Windows, `lib` on Linux).
pub fn resolve_occt_bin_dir() -> Result<PathBuf, CadError> {
    let (_root, bin_dir, _res_dir) = resolve_occt_dirs()?;
    Ok(bin_dir)
}

/// Returns the OCCT runtime shared-library directory loaded by the process-wide bridge.
pub fn loaded_bin_dir() -> Result<&'static Path, CadError> {
    ffi::loaded_bin_dir()
}

fn check_pos_finite(name: &str, v: f64) -> Result<(), CadError> {
    if !v.is_finite() {
        return Err(CadError::non_finite(format!("{name} must be finite ({v})")));
    }
    if v <= 0.0 {
        return Err(CadError::out_of_band(
            name,
            format!("{name} must be > 0 ({v})"),
        ));
    }
    Ok(())
}

fn check_vec3_finite(name: &str, v: [f64; 3]) -> Result<(), CadError> {
    if !v.iter().all(|c| c.is_finite()) {
        return Err(CadError::non_finite(format!(
            "{name} contains non-finite coordinate"
        )));
    }
    Ok(())
}

fn check_vec2_finite(name: &str, v: [f64; 2]) -> Result<(), CadError> {
    if !v.iter().all(|c| c.is_finite()) {
        return Err(CadError::non_finite(format!(
            "{name} contains non-finite coordinate"
        )));
    }
    Ok(())
}

impl OcctShape {
    pub fn box_mm(dx: f64, dy: f64, dz: f64) -> Result<Self, CadError> {
        check_pos_finite("dx", dx)?;
        check_pos_finite("dy", dy)?;
        check_pos_finite("dz", dz)?;
        Ok(Self {
            inner: ffi::make_box(dx, dy, dz)?,
        })
    }

    pub fn box_at_mm(origin: [f64; 3], size: [f64; 3]) -> Result<Self, CadError> {
        check_vec3_finite("origin", origin)?;
        check_pos_finite("dx", size[0])?;
        check_pos_finite("dy", size[1])?;
        check_pos_finite("dz", size[2])?;
        Ok(Self {
            inner: ffi::make_box_at(origin, size)?,
        })
    }

    pub fn cylinder_mm(
        origin: [f64; 3],
        axis: [f64; 3],
        radius: f64,
        height: f64,
    ) -> Result<Self, CadError> {
        check_vec3_finite("origin", origin)?;
        check_vec3_finite("axis", axis)?;
        check_pos_finite("radius", radius)?;
        check_pos_finite("height", height)?;
        Ok(Self {
            inner: ffi::make_cylinder(origin, axis, radius, height)?,
        })
    }

    pub fn sphere_mm(center: [f64; 3], radius: f64) -> Result<Self, CadError> {
        check_vec3_finite("center", center)?;
        check_pos_finite("radius", radius)?;
        Ok(Self {
            inner: ffi::make_sphere(center, radius)?,
        })
    }

    /// Linearly extrudes a planar 2D profile (outer boundary + optional holes) along `vector`.
    pub fn prism_profile(profile: &OcctProfile2D, vector: [f64; 3]) -> Result<Self, CadError> {
        check_vec3_finite("prism.vector", vector)?;
        Ok(Self {
            inner: ffi::make_prism(profile, vector)?,
        })
    }

    /// Convenience helper: extrudes a 2D polygon on `plane` along `plane.normal * distance`.
    pub fn prism_polygon(
        plane: &OcctPlane,
        points_2d: &[[f64; 2]],
        distance: f64,
    ) -> Result<Self, CadError> {
        if !distance.is_finite() {
            return Err(CadError::non_finite("prism distance must be finite"));
        }
        if distance.abs() <= 1e-12 {
            return Err(CadError::out_of_band(
                "distance",
                "prism distance must be non-zero",
            ));
        }
        let validated = OcctPlane::new(plane.origin, plane.normal, plane.x_axis)?;
        let outer = OcctProfileLoop2D::polygon(points_2d)?;
        let profile = OcctProfile2D::new(validated, outer);
        let vec = [
            validated.normal[0] * distance,
            validated.normal[1] * distance,
            validated.normal[2] * distance,
        ];
        Self::prism_profile(&profile, vec)
    }

    /// Revolves a planar 2D profile around the 3D axis `(axis_origin, axis_dir)` by `angle_rad`.
    pub fn revol_profile(
        profile: &OcctProfile2D,
        axis_origin: [f64; 3],
        axis_dir: [f64; 3],
        angle_rad: f64,
    ) -> Result<Self, CadError> {
        check_vec3_finite("revol.axis_origin", axis_origin)?;
        check_vec3_finite("revol.axis_dir", axis_dir)?;
        if !angle_rad.is_finite() {
            return Err(CadError::non_finite("revol angle_rad must be finite"));
        }
        if angle_rad.abs() <= 1e-7 || angle_rad.abs() > 2.0 * std::f64::consts::PI + 1e-6 {
            return Err(CadError::out_of_band(
                "angle_rad",
                "|angle_rad| must be in (0, 2*PI]",
            ));
        }
        Ok(Self {
            inner: ffi::make_revol(profile, axis_origin, axis_dir, angle_rad)?,
        })
    }

    /// Returns a translated copy of this shape.
    pub fn translate(&self, delta: [f64; 3]) -> Result<Self, CadError> {
        check_vec3_finite("delta", delta)?;
        Ok(Self {
            inner: ffi::transform_translate(&self.inner, delta)?,
        })
    }

    /// Returns a rotated copy of this shape around `(axis_origin, axis_dir)` by `angle_rad`.
    pub fn rotate(
        &self,
        axis_origin: [f64; 3],
        axis_dir: [f64; 3],
        angle_rad: f64,
    ) -> Result<Self, CadError> {
        check_vec3_finite("axis_origin", axis_origin)?;
        check_vec3_finite("axis_dir", axis_dir)?;
        if !angle_rad.is_finite() {
            return Err(CadError::non_finite("rotate angle_rad must be finite"));
        }
        Ok(Self {
            inner: ffi::transform_rotate(&self.inner, axis_origin, axis_dir, angle_rad)?,
        })
    }

    pub fn try_clone(&self) -> Result<Self, CadError> {
        Ok(Self {
            inner: ffi::shape_clone(&self.inner)?,
        })
    }

    pub fn is_valid(&self) -> Result<bool, CadError> {
        ffi::shape_is_valid(&self.inner)
    }

    pub fn counts(&self) -> Result<OcctShapeCounts, CadError> {
        ffi::shape_counts(&self.inner)
    }

    pub fn mass_properties(&self) -> Result<OcctMassProps, CadError> {
        let props = ffi::shape_mass_props(&self.inner)?;
        if !props.volume_mm3.is_finite()
            || !props.surface_area_mm2.is_finite()
            || !props.bbox_min.iter().all(|v| v.is_finite())
            || !props.bbox_max.iter().all(|v| v.is_finite())
        {
            return Err(CadError::non_finite(
                "OCCT mass properties returned non-finite value",
            ));
        }
        Ok(props)
    }

    pub fn cut(&self, tool: &Self, run_parallel: bool) -> Result<Self, CadError> {
        Ok(Self {
            inner: ffi::boolean_cut(&self.inner, &tool.inner, run_parallel)?,
        })
    }

    pub fn fuse(&self, tool: &Self, run_parallel: bool) -> Result<Self, CadError> {
        Ok(Self {
            inner: ffi::boolean_fuse(&self.inner, &tool.inner, run_parallel)?,
        })
    }

    pub fn common(&self, tool: &Self, run_parallel: bool) -> Result<Self, CadError> {
        Ok(Self {
            inner: ffi::boolean_common(&self.inner, &tool.inner, run_parallel)?,
        })
    }

    pub fn fillet_all_edges(&self, radius: f64) -> Result<Self, CadError> {
        check_pos_finite("radius", radius)?;
        Ok(Self {
            inner: ffi::fillet_all_edges(&self.inner, radius)?,
        })
    }

    pub fn fillet_edge_by_midpoint(
        &self,
        midpoint: [f64; 3],
        tol: f64,
        radius: f64,
    ) -> Result<Self, CadError> {
        check_vec3_finite("midpoint", midpoint)?;
        check_pos_finite("tol", tol)?;
        check_pos_finite("radius", radius)?;
        Ok(Self {
            inner: ffi::fillet_edge_by_midpoint(&self.inner, midpoint, tol, radius)?,
        })
    }

    pub fn chamfer_edge_by_midpoint(
        &self,
        midpoint: [f64; 3],
        tol: f64,
        distance: f64,
    ) -> Result<Self, CadError> {
        check_vec3_finite("midpoint", midpoint)?;
        check_pos_finite("tol", tol)?;
        check_pos_finite("distance", distance)?;
        Ok(Self {
            inner: ffi::chamfer_edge_by_midpoint(&self.inner, midpoint, tol, distance)?,
        })
    }

    /// Fillets multiple edges simultaneously, each selected uniquely by midpoint within `tol`.
    pub fn fillet_edges_by_midpoints(
        &self,
        midpoints: &[[f64; 3]],
        tol: f64,
        radius: f64,
    ) -> Result<Self, CadError> {
        if midpoints.is_empty() {
            return Err(CadError::invalid_settings("midpoints must not be empty"));
        }
        for &m in midpoints {
            check_vec3_finite("midpoint", m)?;
        }
        check_pos_finite("tol", tol)?;
        check_pos_finite("radius", radius)?;
        Ok(Self {
            inner: ffi::fillet_edges_by_midpoints(&self.inner, midpoints, tol, radius)?,
        })
    }

    /// Chamfers multiple edges simultaneously, each selected uniquely by midpoint within `tol`.
    pub fn chamfer_edges_by_midpoints(
        &self,
        midpoints: &[[f64; 3]],
        tol: f64,
        distance: f64,
    ) -> Result<Self, CadError> {
        if midpoints.is_empty() {
            return Err(CadError::invalid_settings("midpoints must not be empty"));
        }
        for &m in midpoints {
            check_vec3_finite("midpoint", m)?;
        }
        check_pos_finite("tol", tol)?;
        check_pos_finite("distance", distance)?;
        Ok(Self {
            inner: ffi::chamfer_edges_by_midpoints(&self.inner, midpoints, tol, distance)?,
        })
    }

    /// Fillets edges selected by 0-indexed `edge_id`s from [`Self::inspect_edges`].
    pub fn fillet_edges_by_indices(
        &self,
        edge_indices: &[u32],
        radius: f64,
    ) -> Result<Self, CadError> {
        if edge_indices.is_empty() {
            return Err(CadError::invalid_settings("edge_indices must not be empty"));
        }
        check_pos_finite("radius", radius)?;
        Ok(Self {
            inner: ffi::fillet_edges_by_indices(&self.inner, edge_indices, radius)?,
        })
    }

    /// Chamfers edges selected by 0-indexed `edge_id`s from [`Self::inspect_edges`].
    pub fn chamfer_edges_by_indices(
        &self,
        edge_indices: &[u32],
        distance: f64,
    ) -> Result<Self, CadError> {
        if edge_indices.is_empty() {
            return Err(CadError::invalid_settings("edge_indices must not be empty"));
        }
        check_pos_finite("distance", distance)?;
        Ok(Self {
            inner: ffi::chamfer_edges_by_indices(&self.inner, edge_indices, distance)?,
        })
    }

    /// Inspects all non-degenerate B-rep edges, returning analytic lines/circles or sampled polylines.
    pub fn inspect_edges(
        &self,
        curve_sample_deflection: f64,
    ) -> Result<Vec<OcctEdgeInfo>, CadError> {
        check_pos_finite("curve_sample_deflection", curve_sample_deflection)?;
        ffi::inspect_edges(&self.inner, curve_sample_deflection)
    }

    /// Inspects all B-rep faces with analytic surface classification, outward normals, and UV/XYZ bounds.
    pub fn inspect_faces(&self) -> Result<Vec<OcctFaceInfo>, CadError> {
        ffi::inspect_faces(&self.inner)
    }

    /// Classifies a single 3D point against this solid using OCCT's exact `BRepClass3d_SolidClassifier`.
    pub fn classify_point(&self, point: [f64; 3], tol: f64) -> Result<OcctPointState, CadError> {
        let states = self.classify_points(&[point], tol)?;
        states
            .into_iter()
            .next()
            .ok_or_else(|| CadError::topology("point classifier returned empty result"))
    }

    /// Batch-classifies 3D query points against this solid using a single `BRepClass3d_SolidClassifier`.
    pub fn classify_points(
        &self,
        points: &[[f64; 3]],
        tol: f64,
    ) -> Result<Vec<OcctPointState>, CadError> {
        check_pos_finite("tol", tol)?;
        for &p in points {
            check_vec3_finite("point", p)?;
        }
        if points.is_empty() {
            return Ok(Vec::new());
        }
        ffi::classify_points(&self.inner, points, tol)
    }

    pub fn tessellate(
        &self,
        lin_deflection: f64,
        ang_deflection: f64,
        run_parallel: bool,
        weld_tol: f64,
    ) -> Result<OcctTessellation, CadError> {
        check_pos_finite("lin_deflection", lin_deflection)?;
        check_pos_finite("ang_deflection", ang_deflection)?;
        if !weld_tol.is_finite() || weld_tol < 0.0 {
            return Err(CadError::out_of_band(
                "weld_tol",
                "weld_tol must be finite and >= 0",
            ));
        }
        ffi::tessellate(
            &self.inner,
            lin_deflection,
            ang_deflection,
            run_parallel,
            weld_tol,
        )
    }

    pub fn to_halfedge_mesh(
        &self,
        lin_deflection: f64,
        ang_deflection: f64,
        run_parallel: bool,
    ) -> Result<Mesh, CadError> {
        let tess = self.tessellate(lin_deflection, ang_deflection, run_parallel, 1e-7)?;
        tess.to_halfedge_mesh()
    }

    pub fn from_step_bytes(
        bytes: &[u8],
        require_closed_solid: bool,
    ) -> Result<OcctStepImport, CadError> {
        if bytes.is_empty() {
            return Err(CadError::incomplete_artifact("empty STEP buffer"));
        }
        let (shape, file_unit, root_count) = ffi::read_step_bytes(bytes, require_closed_solid)?;
        Ok(OcctStepImport {
            shape: Self { inner: shape },
            file_unit,
            root_count,
        })
    }

    pub fn from_step_file(
        path: &Path,
        require_closed_solid: bool,
    ) -> Result<OcctStepImport, CadError> {
        let (shape, file_unit, root_count) = ffi::read_step_file(path, require_closed_solid)?;
        Ok(OcctStepImport {
            shape: Self { inner: shape },
            file_unit,
            root_count,
        })
    }

    pub fn to_step_bytes(
        &self,
        schema: StepWriteSchema,
        unit: StepWriteUnit,
    ) -> Result<Vec<u8>, CadError> {
        ffi::write_step_bytes(&self.inner, schema, unit)
    }

    pub fn to_step_file(
        &self,
        path: &Path,
        schema: StepWriteSchema,
        unit: StepWriteUnit,
    ) -> Result<(), CadError> {
        ffi::write_step_file(&self.inner, path, schema, unit)
    }
}

#[allow(unsafe_code)]
mod ffi {
    use core::ffi::{CStr, c_char};
    use std::ffi::CString;
    use std::path::{Path, PathBuf};
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use foundation::dynlib::DynLib;
    use foundation::vec::DVec3;

    use super::{
        OcctEdgeCurve, OcctEdgeInfo, OcctFaceInfo, OcctMassProps, OcctPlane, OcctPointState,
        OcctProfile2D, OcctProfileSegment2D, OcctShapeCounts, OcctSurfaceKind, OcctTessellation,
        OcctVersion, StepWriteSchema, StepWriteUnit, resolve_occt_dirs,
    };
    use crate::error::CadError;

    #[repr(C)]
    pub(super) struct BswOcctShape {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct BswOcctMesh {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct BswOcctByteBuf {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct BswOcctEdgeList {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct BswOcctFaceList {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BswOcctSeg2D {
        kind: i32,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BswOcctEdgeRecord {
        edge_id: u32,
        curve_kind: i32,
        is_seam: i32,
        is_full_circle: i32,
        length_mm: f64,
        midpoint: [f64; 3],
        geom: [f64; 12],
        poly_offset: u32,
        poly_len: u32,
        adj_face_offset: u32,
        adj_face_len: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct BswOcctFaceRecord {
        face_id: u32,
        surface_kind: i32,
        is_internal: i32,
        area_mm2: f64,
        bbox_min: [f64; 3],
        bbox_max: [f64; 3],
        u_bounds: [f64; 2],
        v_bounds: [f64; 2],
        geom: [f64; 8],
    }

    #[cfg(windows)]
    const BRIDGE_LIB_NAME: &str = "broadsword_occt.dll";
    #[cfg(target_os = "macos")]
    const BRIDGE_LIB_NAME: &str = "libbroadsword_occt.dylib";
    #[cfg(target_os = "linux")]
    const BRIDGE_LIB_NAME: &str = "libocct_c_bridge.so";
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    const BRIDGE_LIB_NAME: &str = "libbroadsword_occt.so";

    #[cfg(target_os = "linux")]
    const LINUX_PRELOAD_LIBS: &[&str] = &[
        "TKernel",
        "TKMath",
        "TKG2d",
        "TKG3d",
        "TKGeomBase",
        "TKBRep",
        "TKGeomAlgo",
        "TKTopAlgo",
        "TKPrim",
        "TKBO",
        "TKBool",
        "TKShHealing",
        "TKFillet",
        "TKOffset",
        "TKMesh",
        "TKXSBase",
        "TKDE",
        "TKDESTEP",
    ];

    type MakePrismFn = unsafe extern "C" fn(
        *const f64,
        *const BswOcctSeg2D,
        *const u32,
        u32,
        f64,
        f64,
        f64,
    ) -> *mut BswOcctShape;
    type MakeRevolFn = unsafe extern "C" fn(
        *const f64,
        *const BswOcctSeg2D,
        *const u32,
        u32,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
    ) -> *mut BswOcctShape;
    type TransformTranslateFn =
        unsafe extern "C" fn(*const BswOcctShape, f64, f64, f64) -> *mut BswOcctShape;
    type TransformRotateFn = unsafe extern "C" fn(
        *const BswOcctShape,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
    ) -> *mut BswOcctShape;
    type FilletMidpointsFn =
        unsafe extern "C" fn(*const BswOcctShape, *const f64, usize, f64, f64) -> *mut BswOcctShape;
    type FilletIndicesFn =
        unsafe extern "C" fn(*const BswOcctShape, *const u32, usize, f64) -> *mut BswOcctShape;
    type InspectEdgesFn = unsafe extern "C" fn(*const BswOcctShape, f64) -> *mut BswOcctEdgeList;
    type EdgeListCountsFn =
        unsafe extern "C" fn(*const BswOcctEdgeList, *mut u32, *mut u32, *mut u32) -> i32;
    type EdgeListCopyFn = unsafe extern "C" fn(
        *const BswOcctEdgeList,
        *mut BswOcctEdgeRecord,
        *mut f64,
        *mut u32,
    ) -> i32;
    type EdgeListFreeFn = unsafe extern "C" fn(*mut BswOcctEdgeList);
    type InspectFacesFn = unsafe extern "C" fn(*const BswOcctShape) -> *mut BswOcctFaceList;
    type FaceListCountFn = unsafe extern "C" fn(*const BswOcctFaceList, *mut u32) -> i32;
    type FaceListCopyFn =
        unsafe extern "C" fn(*const BswOcctFaceList, *mut BswOcctFaceRecord) -> i32;
    type FaceListFreeFn = unsafe extern "C" fn(*mut BswOcctFaceList);
    type ClassifyPointsFn =
        unsafe extern "C" fn(*const BswOcctShape, *const f64, usize, f64, *mut i32) -> i32;

    struct OcctApi {
        bin_dir: PathBuf,
        _libs: Vec<DynLib>,
        init: unsafe extern "C" fn(*const c_char) -> i32,
        last_error: unsafe extern "C" fn() -> *const c_char,
        last_diagnostics: unsafe extern "C" fn() -> *const c_char,
        clear_diagnostics: unsafe extern "C" fn(),
        version: unsafe extern "C" fn(*mut i32, *mut i32, *mut i32) -> *const c_char,
        shape_free: unsafe extern "C" fn(*mut BswOcctShape),
        shape_clone: unsafe extern "C" fn(*const BswOcctShape) -> *mut BswOcctShape,
        shape_is_valid: unsafe extern "C" fn(*const BswOcctShape) -> i32,
        shape_counts: unsafe extern "C" fn(
            *const BswOcctShape,
            *mut u32,
            *mut u32,
            *mut u32,
            *mut u32,
            *mut u32,
            *mut i32,
        ) -> i32,
        shape_mass_props:
            unsafe extern "C" fn(*const BswOcctShape, *mut f64, *mut f64, *mut f64) -> i32,
        make_box: unsafe extern "C" fn(f64, f64, f64) -> *mut BswOcctShape,
        make_box_at: unsafe extern "C" fn(f64, f64, f64, f64, f64, f64) -> *mut BswOcctShape,
        make_cylinder:
            unsafe extern "C" fn(f64, f64, f64, f64, f64, f64, f64, f64) -> *mut BswOcctShape,
        make_sphere: unsafe extern "C" fn(f64, f64, f64, f64) -> *mut BswOcctShape,
        boolean_cut: unsafe extern "C" fn(
            *const BswOcctShape,
            *const BswOcctShape,
            i32,
        ) -> *mut BswOcctShape,
        boolean_fuse: unsafe extern "C" fn(
            *const BswOcctShape,
            *const BswOcctShape,
            i32,
        ) -> *mut BswOcctShape,
        boolean_common: unsafe extern "C" fn(
            *const BswOcctShape,
            *const BswOcctShape,
            i32,
        ) -> *mut BswOcctShape,
        fillet_all_edges: unsafe extern "C" fn(*const BswOcctShape, f64) -> *mut BswOcctShape,
        fillet_edge_by_midpoint:
            unsafe extern "C" fn(*const BswOcctShape, f64, f64, f64, f64, f64) -> *mut BswOcctShape,
        chamfer_edge_by_midpoint:
            unsafe extern "C" fn(*const BswOcctShape, f64, f64, f64, f64, f64) -> *mut BswOcctShape,
        tessellate:
            unsafe extern "C" fn(*const BswOcctShape, f64, f64, i32, f64) -> *mut BswOcctMesh,
        mesh_counts: unsafe extern "C" fn(*const BswOcctMesh, *mut u32, *mut u32, *mut u32) -> i32,
        mesh_copy_data:
            unsafe extern "C" fn(*const BswOcctMesh, *mut f64, *mut f64, *mut u32, *mut u32) -> i32,
        mesh_free: unsafe extern "C" fn(*mut BswOcctMesh),
        read_step_bytes: unsafe extern "C" fn(
            *const u8,
            usize,
            i32,
            *mut c_char,
            usize,
            *mut i32,
        ) -> *mut BswOcctShape,
        read_step_file: unsafe extern "C" fn(
            *const c_char,
            i32,
            *mut c_char,
            usize,
            *mut i32,
        ) -> *mut BswOcctShape,
        write_step_bytes: unsafe extern "C" fn(
            *const BswOcctShape,
            *const c_char,
            *const c_char,
        ) -> *mut BswOcctByteBuf,
        write_step_file: unsafe extern "C" fn(
            *const BswOcctShape,
            *const c_char,
            *const c_char,
            *const c_char,
        ) -> i32,
        bytes_data: unsafe extern "C" fn(*const BswOcctByteBuf, *mut usize) -> *const u8,
        bytes_free: unsafe extern "C" fn(*mut BswOcctByteBuf),
        make_prism: Option<MakePrismFn>,
        make_revol: Option<MakeRevolFn>,
        transform_translate: Option<TransformTranslateFn>,
        transform_rotate: Option<TransformRotateFn>,
        fillet_edges_by_midpoints: Option<FilletMidpointsFn>,
        chamfer_edges_by_midpoints: Option<FilletMidpointsFn>,
        fillet_edges_by_indices: Option<FilletIndicesFn>,
        chamfer_edges_by_indices: Option<FilletIndicesFn>,
        inspect_edges: Option<InspectEdgesFn>,
        edge_list_counts: Option<EdgeListCountsFn>,
        edge_list_copy: Option<EdgeListCopyFn>,
        edge_list_free: Option<EdgeListFreeFn>,
        inspect_faces: Option<InspectFacesFn>,
        face_list_count: Option<FaceListCountFn>,
        face_list_copy: Option<FaceListCopyFn>,
        face_list_free: Option<FaceListFreeFn>,
        classify_points: Option<ClassifyPointsFn>,
    }

    fn require_symbol<T: Copy>(sym: Option<T>, name: &str) -> Result<T, CadError> {
        sym.ok_or_else(|| {
            CadError::invalid_settings(format!(
                "MissingSymbol `{name}` in `{BRIDGE_LIB_NAME}` (older bridge staged; rebuild with `python3 -I -B domains/cad/brep-kernel/native/build_bridge.py`)"
            ))
        })
    }

    static OCCT_API: OnceLock<Result<OcctApi, String>> = OnceLock::new();

    fn load_api() -> Result<&'static OcctApi, CadError> {
        let res = OCCT_API.get_or_init(|| {
            let (occt_root, bin_dir, res_dir) = resolve_occt_dirs().map_err(|e| e.to_string())?;
            let mut libs = Vec::new();

            #[cfg(target_os = "linux")]
            {
                // Preload the unmodified LGPL-2.1 OCCT shared libraries by SONAME so the sidecar
                // bridge binds exclusively to the selected SDK runtime without hardcoded RPATHs.
                for name in LINUX_PRELOAD_LIBS {
                    let soname = format!("lib{name}.so.8.0");
                    let fallback = format!("lib{name}.so");
                    let missing = bin_dir
                        .join(&soname)
                        .symlink_metadata()
                        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound);
                    let runtime = if missing && bin_dir.join(&fallback).is_file() {
                        fallback.as_str()
                    } else {
                        soname.as_str()
                    };
                    libs.push(DynLib::open_in_dir(&bin_dir, runtime).map_err(|e| {
                        format!(
                            "failed to preload `{runtime}` from `{}`: {e}",
                            bin_dir.display()
                        )
                    })?);
                }

                let bridge_dir = foundation::native::resolve_bridge_dir(
                    &occt_root,
                    "occt",
                    Some("FORGE_OCCT_BRIDGE_DIR"),
                    option_env!("CARGO_MANIFEST_DIR"),
                )
                .map_err(|e| e.to_string())?;
                libs.push(DynLib::open_in_dir(&bridge_dir, BRIDGE_LIB_NAME).map_err(|e| {
                    format!(
                        "failed to load `{BRIDGE_LIB_NAME}` from `{}` (run `python3 -I -B domains/cad/brep-kernel/native/build_bridge.py`): {e}",
                        bridge_dir.display()
                    )
                })?);
            }

            #[cfg(not(target_os = "linux"))]
            {
                let _ = &occt_root;
                libs.push(DynLib::open_in_dir(&bin_dir, BRIDGE_LIB_NAME).map_err(|e| {
                    format!(
                        "failed to load `{BRIDGE_LIB_NAME}` from `{}` (run `python -I domains/cad/brep-kernel/native/build_bridge.py`): {e}",
                        bin_dir.display()
                    )
                })?);
            }

            let lib = libs
                .last()
                .ok_or_else(|| "OCCT bridge library not loaded".to_string())?;

            // SAFETY: Each symbol name and function-pointer signature matches `occt_c_bridge.cpp`.
            let api = unsafe {
                OcctApi {
                    bin_dir,
                    init: lib.symbol(c"bsw_occt_init").map_err(|e| e.to_string())?,
                    last_error: lib.symbol(c"bsw_occt_last_error").map_err(|e| e.to_string())?,
                    last_diagnostics: lib
                        .symbol(c"bsw_occt_last_diagnostics")
                        .map_err(|e| e.to_string())?,
                    clear_diagnostics: lib
                        .symbol(c"bsw_occt_clear_diagnostics")
                        .map_err(|e| e.to_string())?,
                    version: lib.symbol(c"bsw_occt_version").map_err(|e| e.to_string())?,
                    shape_free: lib.symbol(c"bsw_occt_shape_free").map_err(|e| e.to_string())?,
                    shape_clone: lib.symbol(c"bsw_occt_shape_clone").map_err(|e| e.to_string())?,
                    shape_is_valid: lib
                        .symbol(c"bsw_occt_shape_is_valid")
                        .map_err(|e| e.to_string())?,
                    shape_counts: lib
                        .symbol(c"bsw_occt_shape_counts")
                        .map_err(|e| e.to_string())?,
                    shape_mass_props: lib
                        .symbol(c"bsw_occt_shape_mass_props")
                        .map_err(|e| e.to_string())?,
                    make_box: lib.symbol(c"bsw_occt_make_box").map_err(|e| e.to_string())?,
                    make_box_at: lib.symbol(c"bsw_occt_make_box_at").map_err(|e| e.to_string())?,
                    make_cylinder: lib
                        .symbol(c"bsw_occt_make_cylinder")
                        .map_err(|e| e.to_string())?,
                    make_sphere: lib.symbol(c"bsw_occt_make_sphere").map_err(|e| e.to_string())?,
                    boolean_cut: lib.symbol(c"bsw_occt_boolean_cut").map_err(|e| e.to_string())?,
                    boolean_fuse: lib
                        .symbol(c"bsw_occt_boolean_fuse")
                        .map_err(|e| e.to_string())?,
                    boolean_common: lib
                        .symbol(c"bsw_occt_boolean_common")
                        .map_err(|e| e.to_string())?,
                    fillet_all_edges: lib
                        .symbol(c"bsw_occt_fillet_all_edges")
                        .map_err(|e| e.to_string())?,
                    fillet_edge_by_midpoint: lib
                        .symbol(c"bsw_occt_fillet_edge_by_midpoint")
                        .map_err(|e| e.to_string())?,
                    chamfer_edge_by_midpoint: lib
                        .symbol(c"bsw_occt_chamfer_edge_by_midpoint")
                        .map_err(|e| e.to_string())?,
                    tessellate: lib.symbol(c"bsw_occt_tessellate").map_err(|e| e.to_string())?,
                    mesh_counts: lib.symbol(c"bsw_occt_mesh_counts").map_err(|e| e.to_string())?,
                    mesh_copy_data: lib
                        .symbol(c"bsw_occt_mesh_copy_data")
                        .map_err(|e| e.to_string())?,
                    mesh_free: lib.symbol(c"bsw_occt_mesh_free").map_err(|e| e.to_string())?,
                    read_step_bytes: lib
                        .symbol(c"bsw_occt_read_step_bytes")
                        .map_err(|e| e.to_string())?,
                    read_step_file: lib
                        .symbol(c"bsw_occt_read_step_file")
                        .map_err(|e| e.to_string())?,
                    write_step_bytes: lib
                        .symbol(c"bsw_occt_write_step_bytes")
                        .map_err(|e| e.to_string())?,
                    write_step_file: lib
                        .symbol(c"bsw_occt_write_step_file")
                        .map_err(|e| e.to_string())?,
                    bytes_data: lib.symbol(c"bsw_occt_bytes_data").map_err(|e| e.to_string())?,
                    bytes_free: lib.symbol(c"bsw_occt_bytes_free").map_err(|e| e.to_string())?,
                    make_prism: lib.symbol(c"bsw_occt_make_prism").ok(),
                    make_revol: lib.symbol(c"bsw_occt_make_revol").ok(),
                    transform_translate: lib.symbol(c"bsw_occt_transform_translate").ok(),
                    transform_rotate: lib.symbol(c"bsw_occt_transform_rotate").ok(),
                    fillet_edges_by_midpoints: lib
                        .symbol(c"bsw_occt_fillet_edges_by_midpoints")
                        .ok(),
                    chamfer_edges_by_midpoints: lib
                        .symbol(c"bsw_occt_chamfer_edges_by_midpoints")
                        .ok(),
                    fillet_edges_by_indices: lib.symbol(c"bsw_occt_fillet_edges_by_indices").ok(),
                    chamfer_edges_by_indices: lib.symbol(c"bsw_occt_chamfer_edges_by_indices").ok(),
                    inspect_edges: lib.symbol(c"bsw_occt_inspect_edges").ok(),
                    edge_list_counts: lib.symbol(c"bsw_occt_edge_list_counts").ok(),
                    edge_list_copy: lib.symbol(c"bsw_occt_edge_list_copy").ok(),
                    edge_list_free: lib.symbol(c"bsw_occt_edge_list_free").ok(),
                    inspect_faces: lib.symbol(c"bsw_occt_inspect_faces").ok(),
                    face_list_count: lib.symbol(c"bsw_occt_face_list_count").ok(),
                    face_list_copy: lib.symbol(c"bsw_occt_face_list_copy").ok(),
                    face_list_free: lib.symbol(c"bsw_occt_face_list_free").ok(),
                    classify_points: lib.symbol(c"bsw_occt_classify_points").ok(),
                    _libs: libs,
                }
            };

            let res_str = res_dir
                .to_str()
                .ok_or_else(|| "OCCT resource path is not valid UTF-8".to_string())?;
            let c_res = CString::new(res_str)
                .map_err(|_| "OCCT resource path contains interior NUL".to_string())?;
            // SAFETY: `c_res` is a valid NUL-terminated UTF-8 string; `bsw_occt_init` is guarded by std::call_once.
            let rc = unsafe { (api.init)(c_res.as_ptr()) };
            if rc != 0 {
                return Err(read_last_error(&api, "bsw_occt_init failed"));
            }
            Ok(api)
        });

        res.as_ref()
            .map_err(|msg| CadError::invalid_settings(msg.clone()))
    }

    fn read_last_error(api: &OcctApi, fallback: &str) -> String {
        // SAFETY: `bsw_occt_last_error` returns a thread-local NUL-terminated string.
        let ptr = unsafe { (api.last_error)() };
        if ptr.is_null() {
            return fallback.to_string();
        }
        // SAFETY: `ptr` is non-null and NUL-terminated for the current thread until next bridge call.
        let msg = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        if msg.is_empty() {
            fallback.to_string()
        } else {
            msg
        }
    }

    fn path_to_cstring(path: &Path) -> Result<CString, CadError> {
        let s = path
            .to_str()
            .ok_or_else(|| CadError::unsafe_path(path.display().to_string(), "non-UTF-8 path"))?;
        CString::new(s).map_err(|_| {
            CadError::unsafe_path(path.display().to_string(), "path contains interior NUL")
        })
    }

    pub(super) struct ShapePtr {
        raw: NonNull<BswOcctShape>,
        api: &'static OcctApi,
    }

    impl ShapePtr {
        fn from_raw(
            api: &'static OcctApi,
            ptr: *mut BswOcctShape,
            op: &str,
            err_fn: impl FnOnce(String) -> CadError,
        ) -> Result<Self, CadError> {
            match NonNull::new(ptr) {
                Some(raw) => Ok(Self { raw, api }),
                None => Err(err_fn(read_last_error(api, op))),
            }
        }
    }

    impl Drop for ShapePtr {
        fn drop(&mut self) {
            // SAFETY: `self.raw` was allocated by `occt_c_bridge` and has not yet been freed.
            unsafe {
                (self.api.shape_free)(self.raw.as_ptr());
            }
        }
    }

    struct MeshPtr {
        raw: NonNull<BswOcctMesh>,
        api: &'static OcctApi,
    }

    impl Drop for MeshPtr {
        fn drop(&mut self) {
            // SAFETY: `self.raw` was allocated by `bsw_occt_tessellate` and is owned uniquely here.
            unsafe {
                (self.api.mesh_free)(self.raw.as_ptr());
            }
        }
    }

    struct ByteBufPtr {
        raw: NonNull<BswOcctByteBuf>,
        api: &'static OcctApi,
    }

    impl Drop for ByteBufPtr {
        fn drop(&mut self) {
            // SAFETY: `self.raw` was allocated by `bsw_occt_write_step_bytes` and is owned uniquely here.
            unsafe {
                (self.api.bytes_free)(self.raw.as_ptr());
            }
        }
    }

    struct EdgeListPtr {
        raw: NonNull<BswOcctEdgeList>,
        free_fn: unsafe extern "C" fn(*mut BswOcctEdgeList),
    }

    impl Drop for EdgeListPtr {
        fn drop(&mut self) {
            // SAFETY: `self.raw` was allocated by `bsw_occt_inspect_edges` and is owned uniquely here.
            unsafe {
                (self.free_fn)(self.raw.as_ptr());
            }
        }
    }

    struct FaceListPtr {
        raw: NonNull<BswOcctFaceList>,
        free_fn: unsafe extern "C" fn(*mut BswOcctFaceList),
    }

    impl Drop for FaceListPtr {
        fn drop(&mut self) {
            // SAFETY: `self.raw` was allocated by `bsw_occt_inspect_faces` and is owned uniquely here.
            unsafe {
                (self.free_fn)(self.raw.as_ptr());
            }
        }
    }

    struct EncodedProfile {
        plane_9: [f64; 9],
        segs: Vec<BswOcctSeg2D>,
        counts: Vec<u32>,
    }

    fn encode_profile(profile: &OcctProfile2D) -> Result<EncodedProfile, CadError> {
        let p = OcctPlane::new(
            profile.plane.origin,
            profile.plane.normal,
            profile.plane.x_axis,
        )?;
        let plane_9 = [
            p.origin[0],
            p.origin[1],
            p.origin[2],
            p.normal[0],
            p.normal[1],
            p.normal[2],
            p.x_axis[0],
            p.x_axis[1],
            p.x_axis[2],
        ];

        let mut segs = Vec::new();
        let mut counts = Vec::with_capacity(1 + profile.holes.len());
        let loops = std::iter::once(&profile.outer).chain(profile.holes.iter());
        for lp in loops {
            if lp.segments.is_empty() {
                return Err(CadError::invalid_settings(
                    "profile loop must contain at least one segment",
                ));
            }
            let count = u32::try_from(lp.segments.len())
                .map_err(|_| CadError::resource_limit("profile loop segment count overflow"))?;
            counts.push(count);
            for &seg in &lp.segments {
                let raw = match seg {
                    OcctProfileSegment2D::Line { start, end } => BswOcctSeg2D {
                        kind: 0,
                        x0: start[0],
                        y0: start[1],
                        x1: end[0],
                        y1: end[1],
                        x2: 0.0,
                        y2: 0.0,
                    },
                    OcctProfileSegment2D::Arc3Pt { start, mid, end } => BswOcctSeg2D {
                        kind: 1,
                        x0: start[0],
                        y0: start[1],
                        x1: mid[0],
                        y1: mid[1],
                        x2: end[0],
                        y2: end[1],
                    },
                    OcctProfileSegment2D::Circle { center, radius } => BswOcctSeg2D {
                        kind: 2,
                        x0: center[0],
                        y0: center[1],
                        x1: radius,
                        y1: 0.0,
                        x2: 0.0,
                        y2: 0.0,
                    },
                };
                segs.push(raw);
            }
        }
        Ok(EncodedProfile {
            plane_9,
            segs,
            counts,
        })
    }

    pub(super) fn loaded_bin_dir() -> Result<&'static Path, CadError> {
        Ok(load_api()?.bin_dir.as_path())
    }

    pub(super) fn version() -> Result<OcctVersion, CadError> {
        let api = load_api()?;
        let (mut major, mut minor, mut maintenance) = (0_i32, 0_i32, 0_i32);
        // SAFETY: Output pointers are valid stack locals; returned string has static storage duration.
        let ptr = unsafe { (api.version)(&mut major, &mut minor, &mut maintenance) };
        let full = if ptr.is_null() {
            format!("{major}.{minor}.{maintenance}")
        } else {
            // SAFETY: Static C string returned by `OCC_VERSION_COMPLETE`.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        };
        Ok(OcctVersion {
            major,
            minor,
            maintenance,
            full,
        })
    }

    pub(super) fn last_diagnostics() -> Result<String, CadError> {
        let api = load_api()?;
        // SAFETY: `bsw_occt_last_diagnostics` returns a thread-local NUL-terminated string.
        let ptr = unsafe { (api.last_diagnostics)() };
        if ptr.is_null() {
            return Ok(String::new());
        }
        // SAFETY: `ptr` is NUL-terminated and valid on this thread.
        Ok(unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned())
    }

    pub(super) fn clear_diagnostics() -> Result<(), CadError> {
        let api = load_api()?;
        // SAFETY: Thread-local clear function takes no pointers.
        unsafe {
            (api.clear_diagnostics)();
        }
        Ok(())
    }

    pub(super) fn make_box(dx: f64, dy: f64, dz: f64) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        // SAFETY: Pure value arguments; returns owned `BswOcctShape*` or null with error set.
        let ptr = unsafe { (api.make_box)(dx, dy, dz) };
        ShapePtr::from_raw(api, ptr, "bsw_occt_make_box failed", CadError::topology)
    }

    pub(super) fn make_box_at(origin: [f64; 3], size: [f64; 3]) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        // SAFETY: Pure value arguments; returns owned `BswOcctShape*` or null with error set.
        let ptr = unsafe {
            (api.make_box_at)(origin[0], origin[1], origin[2], size[0], size[1], size[2])
        };
        ShapePtr::from_raw(api, ptr, "bsw_occt_make_box_at failed", CadError::topology)
    }

    pub(super) fn make_cylinder(
        origin: [f64; 3],
        axis: [f64; 3],
        radius: f64,
        height: f64,
    ) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        // SAFETY: Pure value arguments; returns owned `BswOcctShape*` or null with error set.
        let ptr = unsafe {
            (api.make_cylinder)(
                origin[0], origin[1], origin[2], axis[0], axis[1], axis[2], radius, height,
            )
        };
        ShapePtr::from_raw(
            api,
            ptr,
            "bsw_occt_make_cylinder failed",
            CadError::topology,
        )
    }

    pub(super) fn make_sphere(center: [f64; 3], radius: f64) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        // SAFETY: Pure value arguments; returns owned `BswOcctShape*` or null with error set.
        let ptr = unsafe { (api.make_sphere)(center[0], center[1], center[2], radius) };
        ShapePtr::from_raw(api, ptr, "bsw_occt_make_sphere failed", CadError::topology)
    }

    pub(super) fn shape_clone(shape: &ShapePtr) -> Result<ShapePtr, CadError> {
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe { (shape.api.shape_clone)(shape.raw.as_ptr()) };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_shape_clone failed",
            CadError::topology,
        )
    }

    pub(super) fn shape_is_valid(shape: &ShapePtr) -> Result<bool, CadError> {
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let rc = unsafe { (shape.api.shape_is_valid)(shape.raw.as_ptr()) };
        match rc {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_shape_is_valid failed",
            ))),
        }
    }

    pub(super) fn shape_counts(shape: &ShapePtr) -> Result<OcctShapeCounts, CadError> {
        let (mut solids, mut shells, mut faces, mut edges, mut vertices, mut closed) =
            (0_u32, 0_u32, 0_u32, 0_u32, 0_u32, 0_i32);
        // SAFETY: All output pointers are valid stack locals and `shape.raw` is valid.
        let rc = unsafe {
            (shape.api.shape_counts)(
                shape.raw.as_ptr(),
                &mut solids,
                &mut shells,
                &mut faces,
                &mut edges,
                &mut vertices,
                &mut closed,
            )
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_shape_counts failed",
            )));
        }
        Ok(OcctShapeCounts {
            solids,
            shells,
            faces,
            edges,
            vertices,
            is_closed_solid: closed != 0,
        })
    }

    pub(super) fn shape_mass_props(shape: &ShapePtr) -> Result<OcctMassProps, CadError> {
        let mut vol = 0.0_f64;
        let mut area = 0.0_f64;
        let mut bbox = [0.0_f64; 6];
        // SAFETY: Output pointers point to valid stack locals of expected length.
        let rc = unsafe {
            (shape.api.shape_mass_props)(shape.raw.as_ptr(), &mut vol, &mut area, bbox.as_mut_ptr())
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_shape_mass_props failed",
            )));
        }
        Ok(OcctMassProps {
            volume_mm3: vol,
            surface_area_mm2: area,
            bbox_min: [bbox[0], bbox[1], bbox[2]],
            bbox_max: [bbox[3], bbox[4], bbox[5]],
        })
    }

    pub(super) fn boolean_cut(
        a: &ShapePtr,
        b: &ShapePtr,
        run_parallel: bool,
    ) -> Result<ShapePtr, CadError> {
        // SAFETY: Both `a.raw` and `b.raw` are valid owned `BswOcctShape*`.
        let ptr =
            unsafe { (a.api.boolean_cut)(a.raw.as_ptr(), b.raw.as_ptr(), i32::from(run_parallel)) };
        ShapePtr::from_raw(
            a.api,
            ptr,
            "bsw_occt_boolean_cut failed",
            CadError::topology,
        )
    }

    pub(super) fn boolean_fuse(
        a: &ShapePtr,
        b: &ShapePtr,
        run_parallel: bool,
    ) -> Result<ShapePtr, CadError> {
        // SAFETY: Both `a.raw` and `b.raw` are valid owned `BswOcctShape*`.
        let ptr = unsafe {
            (a.api.boolean_fuse)(a.raw.as_ptr(), b.raw.as_ptr(), i32::from(run_parallel))
        };
        ShapePtr::from_raw(
            a.api,
            ptr,
            "bsw_occt_boolean_fuse failed",
            CadError::topology,
        )
    }

    pub(super) fn boolean_common(
        a: &ShapePtr,
        b: &ShapePtr,
        run_parallel: bool,
    ) -> Result<ShapePtr, CadError> {
        // SAFETY: Both `a.raw` and `b.raw` are valid owned `BswOcctShape*`.
        let ptr = unsafe {
            (a.api.boolean_common)(a.raw.as_ptr(), b.raw.as_ptr(), i32::from(run_parallel))
        };
        ShapePtr::from_raw(
            a.api,
            ptr,
            "bsw_occt_boolean_common failed",
            CadError::topology,
        )
    }

    pub(super) fn fillet_all_edges(shape: &ShapePtr, radius: f64) -> Result<ShapePtr, CadError> {
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe { (shape.api.fillet_all_edges)(shape.raw.as_ptr(), radius) };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_fillet_all_edges failed",
            CadError::fillet,
        )
    }

    pub(super) fn fillet_edge_by_midpoint(
        shape: &ShapePtr,
        midpoint: [f64; 3],
        tol: f64,
        radius: f64,
    ) -> Result<ShapePtr, CadError> {
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe {
            (shape.api.fillet_edge_by_midpoint)(
                shape.raw.as_ptr(),
                midpoint[0],
                midpoint[1],
                midpoint[2],
                tol,
                radius,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_fillet_edge_by_midpoint failed",
            CadError::fillet,
        )
    }

    pub(super) fn chamfer_edge_by_midpoint(
        shape: &ShapePtr,
        midpoint: [f64; 3],
        tol: f64,
        distance: f64,
    ) -> Result<ShapePtr, CadError> {
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe {
            (shape.api.chamfer_edge_by_midpoint)(
                shape.raw.as_ptr(),
                midpoint[0],
                midpoint[1],
                midpoint[2],
                tol,
                distance,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_chamfer_edge_by_midpoint failed",
            CadError::fillet,
        )
    }

    pub(super) fn tessellate(
        shape: &ShapePtr,
        lin_deflection: f64,
        ang_deflection: f64,
        run_parallel: bool,
        weld_tol: f64,
    ) -> Result<OcctTessellation, CadError> {
        // SAFETY: `shape.raw` is valid and `!Sync` ensures exclusive `&self` thread access.
        let raw_mesh = unsafe {
            (shape.api.tessellate)(
                shape.raw.as_ptr(),
                lin_deflection,
                ang_deflection,
                i32::from(run_parallel),
                weld_tol,
            )
        };
        let mesh = MeshPtr {
            raw: NonNull::new(raw_mesh).ok_or_else(|| {
                CadError::topology(read_last_error(shape.api, "tessellate failed"))
            })?,
            api: shape.api,
        };

        let (mut n_verts, mut n_tris, mut n_faces) = (0_u32, 0_u32, 0_u32);
        // SAFETY: `mesh.raw` is valid and output pointers are valid stack locals.
        let rc = unsafe {
            (mesh.api.mesh_counts)(mesh.raw.as_ptr(), &mut n_verts, &mut n_tris, &mut n_faces)
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                mesh.api,
                "bsw_occt_mesh_counts failed",
            )));
        }

        let nv = n_verts as usize;
        let nt = n_tris as usize;
        let mut raw_verts = vec![
            0.0_f64;
            nv.checked_mul(3).ok_or_else(|| CadError::resource_limit(
                "vertex count overflow"
            ))?
        ];
        let mut raw_norms = vec![0.0_f64; nv * 3];
        let mut raw_idx = vec![
            0_u32;
            nt.checked_mul(3).ok_or_else(|| CadError::resource_limit(
                "triangle count overflow"
            ))?
        ];
        let mut face_ids = vec![0_u32; nt];

        // SAFETY: Buffers are allocated to exact sizes reported by `bsw_occt_mesh_counts`.
        let copy_rc = unsafe {
            (mesh.api.mesh_copy_data)(
                mesh.raw.as_ptr(),
                raw_verts.as_mut_ptr(),
                raw_norms.as_mut_ptr(),
                raw_idx.as_mut_ptr(),
                face_ids.as_mut_ptr(),
            )
        };
        if copy_rc != 0 {
            return Err(CadError::topology(read_last_error(
                mesh.api,
                "bsw_occt_mesh_copy_data failed",
            )));
        }

        let mut vertices = Vec::with_capacity(nv);
        let mut normals = Vec::with_capacity(nv);
        for i in 0..nv {
            let b = i * 3;
            let (x, y, z) = (raw_verts[b], raw_verts[b + 1], raw_verts[b + 2]);
            let (nx, ny, nz) = (raw_norms[b], raw_norms[b + 1], raw_norms[b + 2]);
            if !x.is_finite()
                || !y.is_finite()
                || !z.is_finite()
                || !nx.is_finite()
                || !ny.is_finite()
                || !nz.is_finite()
            {
                return Err(CadError::non_finite(
                    "non-finite vertex or normal from OCCT tessellation",
                ));
            }
            vertices.push(DVec3::new(x, y, z));
            normals.push(DVec3::new(nx, ny, nz));
        }

        let mut triangles = Vec::with_capacity(nt);
        for t in 0..nt {
            let b = t * 3;
            triangles.push([
                raw_idx[b] as usize,
                raw_idx[b + 1] as usize,
                raw_idx[b + 2] as usize,
            ]);
        }

        Ok(OcctTessellation {
            vertices,
            normals,
            triangles,
            face_ids,
            face_count: n_faces,
        })
    }

    pub(super) fn read_step_bytes(
        bytes: &[u8],
        require_closed_solid: bool,
    ) -> Result<(ShapePtr, String, usize), CadError> {
        let api = load_api()?;
        let mut unit_buf = [0 as c_char; 64];
        let mut roots = 0_i32;
        // SAFETY: `bytes` slice is valid for `bytes.len()` bytes; `unit_buf` is 64 bytes.
        let ptr = unsafe {
            (api.read_step_bytes)(
                bytes.as_ptr(),
                bytes.len(),
                i32::from(require_closed_solid),
                unit_buf.as_mut_ptr(),
                unit_buf.len(),
                &mut roots,
            )
        };
        let shape = ShapePtr::from_raw(
            api,
            ptr,
            "bsw_occt_read_step_bytes failed",
            CadError::topology,
        )?;
        // SAFETY: `finish_step_reader` NUL-terminates `unit_buf`.
        let unit = unsafe { CStr::from_ptr(unit_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        Ok((shape, unit, roots.max(0) as usize))
    }

    pub(super) fn read_step_file(
        path: &Path,
        require_closed_solid: bool,
    ) -> Result<(ShapePtr, String, usize), CadError> {
        let api = load_api()?;
        let c_path = path_to_cstring(path)?;
        let mut unit_buf = [0 as c_char; 64];
        let mut roots = 0_i32;
        // SAFETY: `c_path` is NUL-terminated; `unit_buf` is 64 bytes.
        let ptr = unsafe {
            (api.read_step_file)(
                c_path.as_ptr(),
                i32::from(require_closed_solid),
                unit_buf.as_mut_ptr(),
                unit_buf.len(),
                &mut roots,
            )
        };
        let shape = ShapePtr::from_raw(
            api,
            ptr,
            "bsw_occt_read_step_file failed",
            CadError::topology,
        )?;
        // SAFETY: `finish_step_reader` NUL-terminates `unit_buf`.
        let unit = unsafe { CStr::from_ptr(unit_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        Ok((shape, unit, roots.max(0) as usize))
    }

    pub(super) fn write_step_bytes(
        shape: &ShapePtr,
        schema: StepWriteSchema,
        unit: StepWriteUnit,
    ) -> Result<Vec<u8>, CadError> {
        // SAFETY: `shape.raw` and static schema/unit CStr pointers are valid.
        let raw_buf = unsafe {
            (shape.api.write_step_bytes)(
                shape.raw.as_ptr(),
                schema.as_cstr().as_ptr(),
                unit.as_cstr().as_ptr(),
            )
        };
        let buf = ByteBufPtr {
            raw: NonNull::new(raw_buf).ok_or_else(|| {
                CadError::topology(read_last_error(
                    shape.api,
                    "bsw_occt_write_step_bytes failed",
                ))
            })?,
            api: shape.api,
        };
        let mut len = 0_usize;
        // SAFETY: `buf.raw` is valid and `len` is a valid stack local.
        let data_ptr = unsafe { (buf.api.bytes_data)(buf.raw.as_ptr(), &mut len) };
        if data_ptr.is_null() || len == 0 {
            return Err(CadError::incomplete_artifact(
                "STEP writer returned empty buffer",
            ));
        }
        // SAFETY: `data_ptr` points to `len` initialized bytes owned by `buf` until `buf` drops.
        let slice = unsafe { std::slice::from_raw_parts(data_ptr, len) };
        Ok(slice.to_vec())
    }

    pub(super) fn write_step_file(
        shape: &ShapePtr,
        path: &Path,
        schema: StepWriteSchema,
        unit: StepWriteUnit,
    ) -> Result<(), CadError> {
        let c_path = path_to_cstring(path)?;
        // SAFETY: `shape.raw`, `c_path`, and schema/unit pointers are valid.
        let rc = unsafe {
            (shape.api.write_step_file)(
                shape.raw.as_ptr(),
                c_path.as_ptr(),
                schema.as_cstr().as_ptr(),
                unit.as_cstr().as_ptr(),
            )
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_write_step_file failed",
            )));
        }
        Ok(())
    }

    pub(super) fn make_prism(
        profile: &OcctProfile2D,
        vector: [f64; 3],
    ) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        let sym = require_symbol(api.make_prism, "bsw_occt_make_prism")?;
        let enc = encode_profile(profile)?;
        let loop_count = u32::try_from(enc.counts.len())
            .map_err(|_| CadError::resource_limit("profile loop count overflow"))?;
        // SAFETY: `enc` buffers remain valid for the duration of the FFI call.
        let ptr = unsafe {
            sym(
                enc.plane_9.as_ptr(),
                enc.segs.as_ptr(),
                enc.counts.as_ptr(),
                loop_count,
                vector[0],
                vector[1],
                vector[2],
            )
        };
        ShapePtr::from_raw(api, ptr, "bsw_occt_make_prism failed", CadError::topology)
    }

    pub(super) fn make_revol(
        profile: &OcctProfile2D,
        axis_origin: [f64; 3],
        axis_dir: [f64; 3],
        angle_rad: f64,
    ) -> Result<ShapePtr, CadError> {
        let api = load_api()?;
        let sym = require_symbol(api.make_revol, "bsw_occt_make_revol")?;
        let enc = encode_profile(profile)?;
        let loop_count = u32::try_from(enc.counts.len())
            .map_err(|_| CadError::resource_limit("profile loop count overflow"))?;
        // SAFETY: `enc` buffers remain valid for the duration of the FFI call.
        let ptr = unsafe {
            sym(
                enc.plane_9.as_ptr(),
                enc.segs.as_ptr(),
                enc.counts.as_ptr(),
                loop_count,
                axis_origin[0],
                axis_origin[1],
                axis_origin[2],
                axis_dir[0],
                axis_dir[1],
                axis_dir[2],
                angle_rad,
            )
        };
        ShapePtr::from_raw(api, ptr, "bsw_occt_make_revol failed", CadError::topology)
    }

    pub(super) fn transform_translate(
        shape: &ShapePtr,
        delta: [f64; 3],
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(
            shape.api.transform_translate,
            "bsw_occt_transform_translate",
        )?;
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe { sym(shape.raw.as_ptr(), delta[0], delta[1], delta[2]) };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_transform_translate failed",
            CadError::topology,
        )
    }

    pub(super) fn transform_rotate(
        shape: &ShapePtr,
        axis_origin: [f64; 3],
        axis_dir: [f64; 3],
        angle_rad: f64,
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(shape.api.transform_rotate, "bsw_occt_transform_rotate")?;
        // SAFETY: `shape.raw` is a valid non-null `BswOcctShape*`.
        let ptr = unsafe {
            sym(
                shape.raw.as_ptr(),
                axis_origin[0],
                axis_origin[1],
                axis_origin[2],
                axis_dir[0],
                axis_dir[1],
                axis_dir[2],
                angle_rad,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_transform_rotate failed",
            CadError::topology,
        )
    }

    pub(super) fn fillet_edges_by_midpoints(
        shape: &ShapePtr,
        midpoints: &[[f64; 3]],
        tol: f64,
        radius: f64,
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(
            shape.api.fillet_edges_by_midpoints,
            "bsw_occt_fillet_edges_by_midpoints",
        )?;
        let mut flat = Vec::with_capacity(midpoints.len() * 3);
        for &m in midpoints {
            flat.extend_from_slice(&m);
        }
        // SAFETY: `shape.raw` is valid and `flat` contains `3 * midpoints.len()` finite doubles.
        let ptr = unsafe {
            sym(
                shape.raw.as_ptr(),
                flat.as_ptr(),
                midpoints.len(),
                tol,
                radius,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_fillet_edges_by_midpoints failed",
            CadError::fillet,
        )
    }

    pub(super) fn chamfer_edges_by_midpoints(
        shape: &ShapePtr,
        midpoints: &[[f64; 3]],
        tol: f64,
        distance: f64,
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(
            shape.api.chamfer_edges_by_midpoints,
            "bsw_occt_chamfer_edges_by_midpoints",
        )?;
        let mut flat = Vec::with_capacity(midpoints.len() * 3);
        for &m in midpoints {
            flat.extend_from_slice(&m);
        }
        // SAFETY: `shape.raw` is valid and `flat` contains `3 * midpoints.len()` finite doubles.
        let ptr = unsafe {
            sym(
                shape.raw.as_ptr(),
                flat.as_ptr(),
                midpoints.len(),
                tol,
                distance,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_chamfer_edges_by_midpoints failed",
            CadError::fillet,
        )
    }

    pub(super) fn fillet_edges_by_indices(
        shape: &ShapePtr,
        edge_indices: &[u32],
        radius: f64,
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(
            shape.api.fillet_edges_by_indices,
            "bsw_occt_fillet_edges_by_indices",
        )?;
        // SAFETY: `shape.raw` is valid and `edge_indices` is a valid slice of `u32`.
        let ptr = unsafe {
            sym(
                shape.raw.as_ptr(),
                edge_indices.as_ptr(),
                edge_indices.len(),
                radius,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_fillet_edges_by_indices failed",
            CadError::fillet,
        )
    }

    pub(super) fn chamfer_edges_by_indices(
        shape: &ShapePtr,
        edge_indices: &[u32],
        distance: f64,
    ) -> Result<ShapePtr, CadError> {
        let sym = require_symbol(
            shape.api.chamfer_edges_by_indices,
            "bsw_occt_chamfer_edges_by_indices",
        )?;
        // SAFETY: `shape.raw` is valid and `edge_indices` is a valid slice of `u32`.
        let ptr = unsafe {
            sym(
                shape.raw.as_ptr(),
                edge_indices.as_ptr(),
                edge_indices.len(),
                distance,
            )
        };
        ShapePtr::from_raw(
            shape.api,
            ptr,
            "bsw_occt_chamfer_edges_by_indices failed",
            CadError::fillet,
        )
    }

    pub(super) fn inspect_edges(
        shape: &ShapePtr,
        deflection: f64,
    ) -> Result<Vec<OcctEdgeInfo>, CadError> {
        let inspect_fn = require_symbol(shape.api.inspect_edges, "bsw_occt_inspect_edges")?;
        let counts_fn = require_symbol(shape.api.edge_list_counts, "bsw_occt_edge_list_counts")?;
        let copy_fn = require_symbol(shape.api.edge_list_copy, "bsw_occt_edge_list_copy")?;
        let free_fn = require_symbol(shape.api.edge_list_free, "bsw_occt_edge_list_free")?;

        // SAFETY: `shape.raw` is valid.
        let raw_list = unsafe { inspect_fn(shape.raw.as_ptr(), deflection) };
        let list = EdgeListPtr {
            raw: NonNull::new(raw_list).ok_or_else(|| {
                CadError::topology(read_last_error(shape.api, "bsw_occt_inspect_edges failed"))
            })?,
            free_fn,
        };

        let (mut n_edges, mut n_poly_pts, mut n_adj_faces) = (0_u32, 0_u32, 0_u32);
        // SAFETY: `list.raw` is valid and output pointers are stack locals.
        let rc = unsafe {
            counts_fn(
                list.raw.as_ptr(),
                &mut n_edges,
                &mut n_poly_pts,
                &mut n_adj_faces,
            )
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_edge_list_counts failed",
            )));
        }

        let ne = n_edges as usize;
        let np = n_poly_pts as usize;
        let na = n_adj_faces as usize;
        let mut raw_edges = vec![BswOcctEdgeRecord::default(); ne];
        let mut raw_poly = vec![
            0.0_f64;
            np.checked_mul(3).ok_or_else(|| CadError::resource_limit(
                "edge polyline count overflow"
            ))?
        ];
        let mut raw_adj = vec![0_u32; na];

        // SAFETY: Output buffers match exact counts from `bsw_occt_edge_list_counts`.
        let copy_rc = unsafe {
            copy_fn(
                list.raw.as_ptr(),
                raw_edges.as_mut_ptr(),
                raw_poly.as_mut_ptr(),
                raw_adj.as_mut_ptr(),
            )
        };
        if copy_rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_edge_list_copy failed",
            )));
        }

        let mut out = Vec::with_capacity(ne);
        for rec in raw_edges {
            let curve = match rec.curve_kind {
                0 => OcctEdgeCurve::Line {
                    start: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    end: [rec.geom[3], rec.geom[4], rec.geom[5]],
                },
                1 => OcctEdgeCurve::Circle {
                    center: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    normal: [rec.geom[3], rec.geom[4], rec.geom[5]],
                    x_axis: [rec.geom[6], rec.geom[7], rec.geom[8]],
                    radius: rec.geom[9],
                    start_angle: rec.geom[10],
                    end_angle: rec.geom[11],
                    is_full: rec.is_full_circle != 0,
                },
                _ => {
                    let start = rec.poly_offset as usize;
                    let len = rec.poly_len as usize;
                    let mut pts = Vec::with_capacity(len);
                    for k in 0..len {
                        let base = (start + k) * 3;
                        if base + 2 < raw_poly.len() {
                            pts.push([raw_poly[base], raw_poly[base + 1], raw_poly[base + 2]]);
                        }
                    }
                    OcctEdgeCurve::Polyline { points: pts }
                }
            };
            let adj_start = rec.adj_face_offset as usize;
            let adj_end = (adj_start + rec.adj_face_len as usize).min(raw_adj.len());
            out.push(OcctEdgeInfo {
                edge_id: rec.edge_id,
                curve,
                midpoint: rec.midpoint,
                length_mm: rec.length_mm,
                is_seam: rec.is_seam != 0,
                adjacent_face_ids: raw_adj[adj_start..adj_end].to_vec(),
            });
        }
        Ok(out)
    }

    pub(super) fn inspect_faces(shape: &ShapePtr) -> Result<Vec<OcctFaceInfo>, CadError> {
        let inspect_fn = require_symbol(shape.api.inspect_faces, "bsw_occt_inspect_faces")?;
        let count_fn = require_symbol(shape.api.face_list_count, "bsw_occt_face_list_count")?;
        let copy_fn = require_symbol(shape.api.face_list_copy, "bsw_occt_face_list_copy")?;
        let free_fn = require_symbol(shape.api.face_list_free, "bsw_occt_face_list_free")?;

        // SAFETY: `shape.raw` is valid.
        let raw_list = unsafe { inspect_fn(shape.raw.as_ptr()) };
        let list = FaceListPtr {
            raw: NonNull::new(raw_list).ok_or_else(|| {
                CadError::topology(read_last_error(shape.api, "bsw_occt_inspect_faces failed"))
            })?,
            free_fn,
        };

        let mut n_faces = 0_u32;
        // SAFETY: `list.raw` is valid and `n_faces` is a stack local.
        let rc = unsafe { count_fn(list.raw.as_ptr(), &mut n_faces) };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_face_list_count failed",
            )));
        }

        let nf = n_faces as usize;
        let mut raw_faces = vec![BswOcctFaceRecord::default(); nf];
        // SAFETY: `raw_faces` has exact length `n_faces`.
        let copy_rc = unsafe { copy_fn(list.raw.as_ptr(), raw_faces.as_mut_ptr()) };
        if copy_rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_face_list_copy failed",
            )));
        }

        let mut out = Vec::with_capacity(nf);
        for rec in raw_faces {
            let is_internal = rec.is_internal != 0;
            let surface = match rec.surface_kind {
                0 => OcctSurfaceKind::Plane {
                    origin: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    normal: [rec.geom[3], rec.geom[4], rec.geom[5]],
                },
                1 => OcctSurfaceKind::Cylinder {
                    origin: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    axis: [rec.geom[3], rec.geom[4], rec.geom[5]],
                    radius: rec.geom[6],
                    is_internal,
                },
                2 => OcctSurfaceKind::Cone {
                    origin: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    axis: [rec.geom[3], rec.geom[4], rec.geom[5]],
                    semi_angle_rad: rec.geom[6],
                    ref_radius: rec.geom[7],
                    is_internal,
                },
                3 => OcctSurfaceKind::Sphere {
                    center: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    radius: rec.geom[3],
                    is_internal,
                },
                4 => OcctSurfaceKind::Torus {
                    center: [rec.geom[0], rec.geom[1], rec.geom[2]],
                    axis: [rec.geom[3], rec.geom[4], rec.geom[5]],
                    major_radius: rec.geom[6],
                    minor_radius: rec.geom[7],
                    is_internal,
                },
                _ => OcctSurfaceKind::Other,
            };
            out.push(OcctFaceInfo {
                face_id: rec.face_id,
                surface,
                area_mm2: rec.area_mm2,
                bbox_min: rec.bbox_min,
                bbox_max: rec.bbox_max,
                u_bounds: rec.u_bounds,
                v_bounds: rec.v_bounds,
            });
        }
        Ok(out)
    }

    pub(super) fn classify_points(
        shape: &ShapePtr,
        points: &[[f64; 3]],
        tol: f64,
    ) -> Result<Vec<OcctPointState>, CadError> {
        let sym = require_symbol(shape.api.classify_points, "bsw_occt_classify_points")?;
        let mut flat = Vec::with_capacity(points.len() * 3);
        for &p in points {
            flat.extend_from_slice(&p);
        }
        let mut raw_states = vec![0_i32; points.len()];
        // SAFETY: `shape.raw` is valid; `flat` has `3 * points.len()` elements; `raw_states` has `points.len()`.
        let rc = unsafe {
            sym(
                shape.raw.as_ptr(),
                flat.as_ptr(),
                points.len(),
                tol,
                raw_states.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(CadError::topology(read_last_error(
                shape.api,
                "bsw_occt_classify_points failed",
            )));
        }
        Ok(raw_states
            .into_iter()
            .map(|s| match s {
                1 => OcctPointState::Inside,
                2 => OcctPointState::OnBoundary,
                _ => OcctPointState::Outside,
            })
            .collect())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn optional_bridge_symbol_returns_missing_symbol_error_when_absent() {
            let err = require_symbol::<fn()>(None, "bsw_occt_make_prism").unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("MissingSymbol") && msg.contains("bsw_occt_make_prism"),
                "unexpected missing-symbol error: {msg}"
            );

            fn dummy() {}
            let resolved = require_symbol(Some(dummy as fn()), "bsw_occt_make_prism").unwrap();
            resolved();
        }
    }
}
