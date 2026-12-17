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
        OcctMassProps, OcctShapeCounts, OcctTessellation, OcctVersion, StepWriteSchema,
        StepWriteUnit, resolve_occt_dirs,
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
}
