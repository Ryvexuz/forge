//! Thin dynamic C-ABI wrapper around PROJ 9 (`proj_9.dll` / `libproj.so`).
//!
//! Uses `foundation::native::NativeLocator` (`NativeLib::ProjGdal`) and `foundation::dynlib::DynLib`
//! with explicit `proj_context_set_search_paths` and `proj_context_set_database_path` (zero
//! hardcoded paths), RAII `!Send + !Sync` `ProjContext`, and lifetime-bound `ProjTransform<'ctx>`
//! normalized for GIS `lon/lat` axis order (`proj_normalize_for_visualization`).

use core::cell::OnceCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::ptr::{NonNull, null, null_mut};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use foundation::dynlib::{DynLib, DynLibError};
use foundation::native::{NativeLib, NativeLocator, resolve_from_manifest_or_cwd};
use foundation::vec::{DVec2, DVec3};

use crate::proj::LonLat;

/// Direction of a PROJ coordinate transformation (`PJ_DIRECTION` in `proj.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjDirection {
    Forward = 1,
    Ident = 0,
    Inverse = -1,
}

/// 4D PROJ coordinate (`PJ_COORD` union in `proj.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PjCoord {
    pub v: [f64; 4],
}

impl PjCoord {
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64, t: f64) -> Self {
        Self { v: [x, y, z, t] }
    }

    #[inline]
    pub const fn xy(x: f64, y: f64) -> Self {
        Self {
            v: [x, y, 0.0, 0.0],
        }
    }
}

/// PROJ library version and runtime info from `proj_info()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjInfo {
    pub major: i32,
    pub minor: i32,
    pub patch: i32,
    pub release: String,
    pub version: String,
}

/// Result of an ellipsoidal inverse geodesic calculation (`proj_geod`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjGeodesic {
    /// Geodesic distance in meters.
    pub distance_m: f64,
    /// Forward azimuth at point `a` (degrees clockwise from north).
    pub forward_azimuth_deg: f64,
    /// Reverse azimuth at point `b` (degrees clockwise from north).
    pub reverse_azimuth_deg: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjNativeError {
    Locator(String),
    LibraryLoad {
        path: PathBuf,
        detail: String,
    },
    MissingSymbol {
        symbol: String,
        detail: String,
    },
    InvalidInput(String),
    ContextInit(String),
    ProjCall {
        op: &'static str,
        errno: i32,
        detail: String,
    },
}

impl fmt::Display for ProjNativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locator(msg) => write!(f, "PROJ native locator error: {msg}"),
            Self::LibraryLoad { path, detail } => {
                write!(
                    f,
                    "failed to load PROJ library {}: {detail}",
                    path.display()
                )
            }
            Self::MissingSymbol { symbol, detail } => {
                write!(f, "missing PROJ C-ABI symbol `{symbol}`: {detail}")
            }
            Self::InvalidInput(msg) => write!(f, "invalid PROJ input: {msg}"),
            Self::ContextInit(msg) => write!(f, "PROJ context initialization failed: {msg}"),
            Self::ProjCall { op, errno, detail } => {
                write!(f, "PROJ `{op}` failed (errno={errno}): {detail}")
            }
        }
    }
}

impl std::error::Error for ProjNativeError {}

impl From<DynLibError> for ProjNativeError {
    fn from(err: DynLibError) -> Self {
        match err {
            DynLibError::MissingFile { path } | DynLibError::LoadFailed { path, .. } => {
                Self::LibraryLoad {
                    path,
                    detail: "dynamic load failed".to_string(),
                }
            }
            DynLibError::SymbolNotFound { symbol, detail }
            | DynLibError::InvalidSymbolName { symbol, detail } => {
                Self::MissingSymbol { symbol, detail }
            }
            DynLibError::InvalidPath { path, detail } => Self::LibraryLoad { path, detail },
        }
    }
}

#[repr(C)]
struct PjContext {
    _priv: [u8; 0],
}

#[repr(C)]
struct Pj {
    _priv: [u8; 0],
}

#[repr(C)]
struct PjInfoRaw {
    major: c_int,
    minor: c_int,
    patch: c_int,
    release: *const c_char,
    version: *const c_char,
    searchpath: *const c_char,
    paths: *const *const c_char,
    path_count: usize,
}

const PJ_LOG_NONE: c_int = 0;

struct ProjApi {
    _lib: DynLib,
    layout: ProjGdalLayout,
    proj_info: unsafe extern "C" fn() -> PjInfoRaw,
    proj_context_create: unsafe extern "C" fn() -> *mut PjContext,
    proj_context_destroy: unsafe extern "C" fn(*mut PjContext) -> *mut PjContext,
    proj_context_set_search_paths:
        unsafe extern "C" fn(*mut PjContext, c_int, *const *const c_char),
    proj_context_set_database_path: unsafe extern "C" fn(
        *mut PjContext,
        *const c_char,
        *const *const c_char,
        *const *const c_char,
    ) -> c_int,
    proj_context_get_database_path: unsafe extern "C" fn(*mut PjContext) -> *const c_char,
    proj_log_level: unsafe extern "C" fn(*mut PjContext, c_int) -> c_int,
    proj_create: unsafe extern "C" fn(*mut PjContext, *const c_char) -> *mut Pj,
    proj_create_crs_to_crs:
        unsafe extern "C" fn(*mut PjContext, *const c_char, *const c_char, *mut c_void) -> *mut Pj,
    proj_normalize_for_visualization: unsafe extern "C" fn(*mut PjContext, *const Pj) -> *mut Pj,
    proj_destroy: unsafe extern "C" fn(*mut Pj) -> *mut Pj,
    proj_trans: unsafe extern "C" fn(*mut Pj, c_int, PjCoord) -> PjCoord,
    proj_trans_array: unsafe extern "C" fn(*mut Pj, c_int, usize, *mut PjCoord) -> c_int,
    proj_trans_generic: unsafe extern "C" fn(
        *mut Pj,
        c_int,
        *mut f64,
        usize,
        usize,
        *mut f64,
        usize,
        usize,
        *mut f64,
        usize,
        usize,
        *mut f64,
        usize,
        usize,
    ) -> usize,
    proj_geod: unsafe extern "C" fn(*const Pj, PjCoord, PjCoord) -> PjCoord,
    proj_context_errno: unsafe extern "C" fn(*mut PjContext) -> c_int,
    proj_errno: unsafe extern "C" fn(*const Pj) -> c_int,
    proj_errno_reset: unsafe extern "C" fn(*const Pj) -> c_int,
    proj_errno_string: unsafe extern "C" fn(c_int) -> *const c_char,
    proj_context_errno_string: unsafe extern "C" fn(*mut PjContext, c_int) -> *const c_char,
}

static GLOBAL_PROJ: OnceLock<Arc<ProjApi>> = OnceLock::new();

/// Dynamically loaded handle to PROJ 9 (`proj_9.dll` / `libproj.so`).
#[derive(Clone)]
pub struct ProjLibrary {
    api: Arc<ProjApi>,
}

impl ProjLibrary {
    /// Returns the process-wide cached PROJ library resolved via `NativeLocator`.
    pub fn global() -> Result<Self, ProjNativeError> {
        if let Some(api) = GLOBAL_PROJ.get() {
            return Ok(Self {
                api: Arc::clone(api),
            });
        }
        let root = discover_proj_gdal_root().map_err(ProjNativeError::Locator)?;
        let loaded = Self::load_from_dir(&root)?;
        let _ = GLOBAL_PROJ.set(Arc::clone(&loaded.api));
        Ok(Self {
            api: Arc::clone(
                GLOBAL_PROJ
                    .get()
                    .ok_or_else(|| ProjNativeError::ContextInit("OnceLock init failed".into()))?,
            ),
        })
    }

    /// Resolves `NativeLib::ProjGdal` from an explicit `NativeLocator` and loads PROJ.
    pub fn load_from_locator(locator: &NativeLocator) -> Result<Self, ProjNativeError> {
        let root = locator
            .resolve(NativeLib::ProjGdal)
            .map_err(|e| ProjNativeError::Locator(e.to_string()))?;
        Self::load_from_dir(&root)
    }

    /// Loads PROJ from a `proj-gdal-*` package root directory.
    pub fn load_from_dir(root_dir: &Path) -> Result<Self, ProjNativeError> {
        let layout = resolve_layout(root_dir).map_err(ProjNativeError::Locator)?;
        let lib = DynLib::open_in_dir(&layout.lib_dir, layout.proj_lib_name).map_err(|e| {
            ProjNativeError::LibraryLoad {
                path: layout.lib_dir.join(layout.proj_lib_name),
                detail: e.to_string(),
            }
        })?;

        // SAFETY: Every symbol name and C-ABI signature matches `Library/include/proj.h`.
        let api = unsafe {
            ProjApi {
                proj_info: lib.symbol(c"proj_info")?,
                proj_context_create: lib.symbol(c"proj_context_create")?,
                proj_context_destroy: lib.symbol(c"proj_context_destroy")?,
                proj_context_set_search_paths: lib.symbol(c"proj_context_set_search_paths")?,
                proj_context_set_database_path: lib.symbol(c"proj_context_set_database_path")?,
                proj_context_get_database_path: lib.symbol(c"proj_context_get_database_path")?,
                proj_log_level: lib.symbol(c"proj_log_level")?,
                proj_create: lib.symbol(c"proj_create")?,
                proj_create_crs_to_crs: lib.symbol(c"proj_create_crs_to_crs")?,
                proj_normalize_for_visualization: lib
                    .symbol(c"proj_normalize_for_visualization")?,
                proj_destroy: lib.symbol(c"proj_destroy")?,
                proj_trans: lib.symbol(c"proj_trans")?,
                proj_trans_array: lib.symbol(c"proj_trans_array")?,
                proj_trans_generic: lib.symbol(c"proj_trans_generic")?,
                proj_geod: lib.symbol(c"proj_geod")?,
                proj_context_errno: lib.symbol(c"proj_context_errno")?,
                proj_errno: lib.symbol(c"proj_errno")?,
                proj_errno_reset: lib.symbol(c"proj_errno_reset")?,
                proj_errno_string: lib.symbol(c"proj_errno_string")?,
                proj_context_errno_string: lib.symbol(c"proj_context_errno_string")?,
                _lib: lib,
                layout,
            }
        };

        Ok(Self { api: Arc::new(api) })
    }

    /// Queries global PROJ library metadata via `proj_info()`.
    pub fn info(&self) -> ProjInfo {
        // SAFETY: `proj_info` takes no arguments and returns static C strings inside `PJ_INFO`.
        let raw = unsafe { (self.api.proj_info)() };
        ProjInfo {
            major: raw.major,
            minor: raw.minor,
            patch: raw.patch,
            release: cstr_lossy(raw.release),
            version: cstr_lossy(raw.version),
        }
    }

    /// Creates a new thread-affine `ProjContext` (`!Send + !Sync`).
    pub fn create_context(&self) -> Result<ProjContext, ProjNativeError> {
        ProjContext::from_library(self)
    }
}

/// Thread-affine RAII wrapper over `PJ_CONTEXT*` (`!Send + !Sync`).
///
/// Each thread doing concurrent PROJ work must create its own `ProjContext`.
pub struct ProjContext {
    raw: NonNull<PjContext>,
    api: Arc<ProjApi>,
    wgs84_pj: OnceCell<NonNull<Pj>>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl ProjContext {
    /// Creates a `ProjContext` from the process-wide `ProjLibrary::global()`.
    pub fn new() -> Result<Self, ProjNativeError> {
        let lib = ProjLibrary::global()?;
        Self::from_library(&lib)
    }

    /// Creates a `ProjContext` from an explicit `ProjLibrary`.
    pub fn from_library(lib: &ProjLibrary) -> Result<Self, ProjNativeError> {
        let api = Arc::clone(&lib.api);
        // SAFETY: `proj_context_create` allocates a new `PJ_CONTEXT*`.
        let ptr = unsafe { (api.proj_context_create)() };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            ProjNativeError::ContextInit("proj_context_create returned null".to_string())
        })?;

        let ctx = Self {
            raw,
            api,
            wgs84_pj: OnceCell::new(),
            _not_send_sync: PhantomData,
        };

        // Suppress noisy stderr warnings on negative tests; errors are checked via `proj_context_errno`.
        // SAFETY: `ctx.raw` is a valid `PJ_CONTEXT*`.
        unsafe {
            (ctx.api.proj_log_level)(ctx.raw.as_ptr(), PJ_LOG_NONE);
        }

        let search_dir_c =
            path_to_cstring(&ctx.api.layout.proj_data_dir).map_err(ProjNativeError::ContextInit)?;
        let search_ptrs = [search_dir_c.as_ptr()];
        // SAFETY: `ctx.raw` is valid and `search_ptrs` points to 1 valid NUL-terminated path.
        unsafe {
            (ctx.api.proj_context_set_search_paths)(ctx.raw.as_ptr(), 1, search_ptrs.as_ptr());
        }

        let db_path_c =
            path_to_cstring(&ctx.api.layout.proj_db_path).map_err(ProjNativeError::ContextInit)?;
        // SAFETY: `ctx.raw` is valid and `db_path_c` is NUL-terminated; auxDbPaths/options are null.
        let ok = unsafe {
            (ctx.api.proj_context_set_database_path)(
                ctx.raw.as_ptr(),
                db_path_c.as_ptr(),
                null(),
                null(),
            )
        };
        if ok == 0 {
            let err = ctx.last_errno();
            let detail = ctx.errno_string(err);
            return Err(ProjNativeError::ContextInit(format!(
                "proj_context_set_database_path({}) failed (errno={err}): {detail}",
                ctx.api.layout.proj_db_path.display()
            )));
        }

        Ok(ctx)
    }

    /// Creates a `ProjContext` loading PROJ directly from `root_dir`.
    pub fn from_dir(root_dir: &Path) -> Result<Self, ProjNativeError> {
        let lib = ProjLibrary::load_from_dir(root_dir)?;
        Self::from_library(&lib)
    }

    /// Returns the active PROJ SQLite database path configured on this context.
    pub fn database_path(&self) -> Option<String> {
        // SAFETY: `self.raw` is a valid `PJ_CONTEXT*`.
        let ptr = unsafe { (self.api.proj_context_get_database_path)(self.raw.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(cstr_lossy(ptr))
        }
    }

    /// Returns the last PROJ context error code (`proj_context_errno`).
    pub fn last_errno(&self) -> i32 {
        // SAFETY: `self.raw` is a valid `PJ_CONTEXT*`.
        unsafe { (self.api.proj_context_errno)(self.raw.as_ptr()) }
    }

    /// Formats a PROJ errno using `proj_context_errno_string` (falling back to `proj_errno_string`).
    pub fn errno_string(&self, errno: i32) -> String {
        // SAFETY: `self.raw` is a valid `PJ_CONTEXT*`.
        let ptr = unsafe { (self.api.proj_context_errno_string)(self.raw.as_ptr(), errno) };
        if !ptr.is_null() {
            return cstr_lossy(ptr);
        }
        // SAFETY: `proj_errno_string` returns a static C string or null.
        let fallback = unsafe { (self.api.proj_errno_string)(errno) };
        if !fallback.is_null() {
            cstr_lossy(fallback)
        } else {
            format!("unknown PROJ error {errno}")
        }
    }

    /// Builds an owned, GIS `lon/lat` normalized transformation consuming this `ProjContext`.
    pub fn into_transform(
        self,
        source_crs: &str,
        target_crs: &str,
    ) -> Result<OwnedProjTransform, ProjNativeError> {
        let raw = self.create_raw_normalized_transform(source_crs, target_crs)?;
        Ok(OwnedProjTransform { raw, ctx: self })
    }

    fn create_raw_normalized_transform(
        &self,
        source_crs: &str,
        target_crs: &str,
    ) -> Result<NonNull<Pj>, ProjNativeError> {
        let src_c = to_cstring("source_crs", source_crs)?;
        let dst_c = to_cstring("target_crs", target_crs)?;

        // SAFETY: `self.raw` and both C strings are valid for the duration of the call.
        let raw_pj = unsafe {
            (self.api.proj_create_crs_to_crs)(
                self.raw.as_ptr(),
                src_c.as_ptr(),
                dst_c.as_ptr(),
                null_mut(),
            )
        };
        if raw_pj.is_null() {
            let errno = self.last_errno();
            return Err(ProjNativeError::ProjCall {
                op: "proj_create_crs_to_crs",
                errno,
                detail: format!("{source_crs} -> {target_crs}: {}", self.errno_string(errno)),
            });
        }

        // Normalize to traditional GIS axis order (lon/easting first, lat/northing second),
        // then destroy the intermediate `raw_pj`.
        // SAFETY: `self.raw` and `raw_pj` are non-null valid handles; `raw_pj` is always destroyed.
        let norm_pj = unsafe {
            let p = (self.api.proj_normalize_for_visualization)(self.raw.as_ptr(), raw_pj);
            let _ = (self.api.proj_destroy)(raw_pj);
            p
        };

        NonNull::new(norm_pj).ok_or_else(|| {
            let errno = self.last_errno();
            ProjNativeError::ProjCall {
                op: "proj_normalize_for_visualization",
                errno,
                detail: format!("{source_crs} -> {target_crs}: {}", self.errno_string(errno)),
            }
        })
    }

    /// Builds a GIS `lon/lat` normalized transformation between `source_crs` and `target_crs`.
    ///
    /// Accepts EPSG codes (e.g. `"EPSG:4326"`, `"EPSG:32618"`), WKT, PROJ strings, or CRS names.
    pub fn create_transform(
        &self,
        source_crs: &str,
        target_crs: &str,
    ) -> Result<ProjTransform<'_>, ProjNativeError> {
        let raw = self.create_raw_normalized_transform(source_crs, target_crs)?;
        Ok(ProjTransform { raw, ctx: self })
    }

    /// Computes WGS84 ellipsoidal inverse geodesic distance and azimuths via `proj_geod`.
    pub fn geodesic_wgs84(&self, a: LonLat, b: LonLat) -> Result<ProjGeodesic, ProjNativeError> {
        if !a.lon_deg.is_finite()
            || !a.lat_deg.is_finite()
            || !b.lon_deg.is_finite()
            || !b.lat_deg.is_finite()
        {
            return Err(ProjNativeError::InvalidInput(
                "geodesic coordinates must be finite".to_string(),
            ));
        }

        let pj = self.wgs84_pj()?;
        let coord_a = PjCoord::xy(a.lon_deg.to_radians(), a.lat_deg.to_radians());
        let coord_b = PjCoord::xy(b.lon_deg.to_radians(), b.lat_deg.to_radians());
        // SAFETY: `pj` is a valid WGS84 `PJ*` owned by `self`; inputs are radians `(lon, lat)`.
        let out = unsafe { (self.api.proj_geod)(pj.as_ptr(), coord_a, coord_b) };
        if !out.v[0].is_finite() {
            return Err(ProjNativeError::ProjCall {
                op: "proj_geod",
                errno: self.last_errno(),
                detail: "proj_geod returned non-finite distance".to_string(),
            });
        }
        Ok(ProjGeodesic {
            distance_m: out.v[0],
            forward_azimuth_deg: out.v[1],
            reverse_azimuth_deg: out.v[2],
        })
    }

    fn wgs84_pj(&self) -> Result<NonNull<Pj>, ProjNativeError> {
        if let Some(pj) = self.wgs84_pj.get() {
            return Ok(*pj);
        }
        // SAFETY: `self.raw` is a valid `PJ_CONTEXT*`; `"EPSG:4326"` is NUL-terminated.
        let ptr = unsafe { (self.api.proj_create)(self.raw.as_ptr(), c"EPSG:4326".as_ptr()) };
        let pj = NonNull::new(ptr).ok_or_else(|| {
            let errno = self.last_errno();
            ProjNativeError::ProjCall {
                op: "proj_create",
                errno,
                detail: self.errno_string(errno),
            }
        })?;
        let _ = self.wgs84_pj.set(pj);
        Ok(pj)
    }
}

impl Drop for ProjContext {
    fn drop(&mut self) {
        if let Some(pj) = self.wgs84_pj.take() {
            // SAFETY: `pj` was created with `proj_create` on `self.raw` and not yet destroyed.
            unsafe {
                let _ = (self.api.proj_destroy)(pj.as_ptr());
            }
        }
        // SAFETY: `self.raw` was created with `proj_context_create` and is destroyed once.
        unsafe {
            let _ = (self.api.proj_context_destroy)(self.raw.as_ptr());
        }
    }
}

/// Lifetime-bound RAII wrapper over a normalized `PJ*` coordinate transformation (`!Send + !Sync`).
pub struct ProjTransform<'ctx> {
    raw: NonNull<Pj>,
    ctx: &'ctx ProjContext,
}

impl<'ctx> ProjTransform<'ctx> {
    /// Transforms a single 2D coordinate `(x, y)` in forward or inverse direction.
    pub fn transform_2d(
        &self,
        x: f64,
        y: f64,
        direction: ProjDirection,
    ) -> Result<(f64, f64), ProjNativeError> {
        let out = self.transform_coord(PjCoord::xy(x, y), direction)?;
        Ok((out.v[0], out.v[1]))
    }

    /// Forward-transforms a WGS84/geographic `LonLat` point `(lon_deg, lat_deg)`.
    pub fn forward_lonlat(&self, p: LonLat) -> Result<(f64, f64), ProjNativeError> {
        self.transform_2d(p.lon_deg, p.lat_deg, ProjDirection::Forward)
    }

    /// Inverse-transforms `(x, y)` back into geographic `(lon_deg, lat_deg)`.
    pub fn inverse_to_lonlat(&self, x: f64, y: f64) -> Result<LonLat, ProjNativeError> {
        let (lon, lat) = self.transform_2d(x, y, ProjDirection::Inverse)?;
        Ok(LonLat::new(lon, lat))
    }

    /// Transforms a 3D `foundation::vec::DVec3` coordinate (`x, y, z`).
    pub fn transform_3d(
        &self,
        p: DVec3,
        direction: ProjDirection,
    ) -> Result<DVec3, ProjNativeError> {
        let out = self.transform_coord(PjCoord::new(p.x, p.y, p.z, 0.0), direction)?;
        Ok(DVec3::new(out.v[0], out.v[1], out.v[2]))
    }

    /// Transforms a single 4D `PjCoord` via `proj_trans`.
    pub fn transform_coord(
        &self,
        coord: PjCoord,
        direction: ProjDirection,
    ) -> Result<PjCoord, ProjNativeError> {
        // SAFETY: `self.raw` is a valid `PJ*`.
        unsafe {
            let _ = (self.ctx.api.proj_errno_reset)(self.raw.as_ptr());
        }
        // SAFETY: `self.raw` is a valid `PJ*` bound to `&'ctx ProjContext`.
        let out =
            unsafe { (self.ctx.api.proj_trans)(self.raw.as_ptr(), direction as c_int, coord) };
        // SAFETY: Reads error status on `self.raw` immediately after `proj_trans`.
        let errno = unsafe { (self.ctx.api.proj_errno)(self.raw.as_ptr()) };
        if errno != 0 {
            return Err(ProjNativeError::ProjCall {
                op: "proj_trans",
                errno,
                detail: self.ctx.errno_string(errno),
            });
        }
        if !out.v[0].is_finite() || !out.v[1].is_finite() {
            return Err(ProjNativeError::ProjCall {
                op: "proj_trans",
                errno,
                detail: format!(
                    "coordinate ({}, {}) mapped outside projection domain",
                    coord.v[0], coord.v[1]
                ),
            });
        }
        Ok(out)
    }

    /// Transforms a slice of `PjCoord` in place via `proj_trans_array`.
    pub fn transform_coords(
        &self,
        coords: &mut [PjCoord],
        direction: ProjDirection,
    ) -> Result<(), ProjNativeError> {
        if coords.is_empty() {
            return Ok(());
        }
        // SAFETY: `self.raw` is a valid `PJ*` and `coords` is a contiguous mutable slice.
        let rc = unsafe {
            let _ = (self.ctx.api.proj_errno_reset)(self.raw.as_ptr());
            (self.ctx.api.proj_trans_array)(
                self.raw.as_ptr(),
                direction as c_int,
                coords.len(),
                coords.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(ProjNativeError::ProjCall {
                op: "proj_trans_array",
                errno: rc,
                detail: self.ctx.errno_string(rc),
            });
        }
        for (idx, c) in coords.iter().enumerate() {
            if !c.v[0].is_finite() || !c.v[1].is_finite() {
                return Err(ProjNativeError::ProjCall {
                    op: "proj_trans_array",
                    errno: 0,
                    detail: format!("non-finite transformed coordinate at index {idx}"),
                });
            }
        }
        Ok(())
    }

    /// Transforms a slice of `DVec2` in place with zero copy via `proj_trans_generic`.
    pub fn transform_dvec2_batch(
        &self,
        points: &mut [DVec2],
        direction: ProjDirection,
    ) -> Result<(), ProjNativeError> {
        if points.is_empty() {
            return Ok(());
        }
        let n = points.len();
        let stride = core::mem::size_of::<DVec2>();
        let base_ptr = points.as_mut_ptr();
        // SAFETY: `DVec2` is `#[repr(C)]` `{ x: f64, y: f64 }`; `x_ptr` and `y_ptr` point to
        // distinct fields of each element spaced by `stride = size_of::<DVec2>()`.
        let done = unsafe {
            let _ = (self.ctx.api.proj_errno_reset)(self.raw.as_ptr());
            let x_ptr = core::ptr::addr_of_mut!((*base_ptr).x);
            let y_ptr = core::ptr::addr_of_mut!((*base_ptr).y);
            (self.ctx.api.proj_trans_generic)(
                self.raw.as_ptr(),
                direction as c_int,
                x_ptr,
                stride,
                n,
                y_ptr,
                stride,
                n,
                null_mut(),
                0,
                0,
                null_mut(),
                0,
                0,
            )
        };
        // SAFETY: Reads error status on `self.raw` immediately after `proj_trans_generic`.
        let errno = unsafe { (self.ctx.api.proj_errno)(self.raw.as_ptr()) };
        if done != n || errno != 0 {
            return Err(ProjNativeError::ProjCall {
                op: "proj_trans_generic",
                errno,
                detail: format!(
                    "transformed {done}/{n} coordinates: {}",
                    self.ctx.errno_string(errno)
                ),
            });
        }
        for (idx, p) in points.iter().enumerate() {
            if !p.is_finite() {
                return Err(ProjNativeError::ProjCall {
                    op: "proj_trans_generic",
                    errno: 0,
                    detail: format!("non-finite transformed coordinate at index {idx}"),
                });
            }
        }
        Ok(())
    }

    /// Transforms a slice of `(x, y)` pairs in batch via `proj_trans_array`.
    pub fn transform_batch(
        &self,
        points: &[(f64, f64)],
        direction: ProjDirection,
    ) -> Result<Vec<(f64, f64)>, ProjNativeError> {
        let mut buf: Vec<PjCoord> = points.iter().map(|&(x, y)| PjCoord::xy(x, y)).collect();
        self.transform_coords(&mut buf, direction)?;
        Ok(buf.into_iter().map(|c| (c.v[0], c.v[1])).collect())
    }
}

impl Drop for ProjTransform<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `proj_normalize_for_visualization` and not yet freed.
        unsafe {
            let _ = (self.ctx.api.proj_destroy)(self.raw.as_ptr());
        }
    }
}

/// Owned RAII wrapper pairing a `ProjContext` with a normalized `PJ*` transform (`!Send + !Sync`).
pub struct OwnedProjTransform {
    raw: NonNull<Pj>,
    ctx: ProjContext,
}

impl OwnedProjTransform {
    /// Creates an owned transform from `source_crs` to `target_crs` using `ProjLibrary::global()`.
    pub fn new(source_crs: &str, target_crs: &str) -> Result<Self, ProjNativeError> {
        ProjContext::new()?.into_transform(source_crs, target_crs)
    }

    #[inline]
    fn as_borrowed(&self) -> core::mem::ManuallyDrop<ProjTransform<'_>> {
        core::mem::ManuallyDrop::new(ProjTransform {
            raw: self.raw,
            ctx: &self.ctx,
        })
    }

    /// Transforms a single 2D coordinate `(x, y)` in forward or inverse direction.
    pub fn transform_2d(
        &self,
        x: f64,
        y: f64,
        direction: ProjDirection,
    ) -> Result<(f64, f64), ProjNativeError> {
        self.as_borrowed().transform_2d(x, y, direction)
    }

    /// Forward-transforms a WGS84/geographic `LonLat` point `(lon_deg, lat_deg)`.
    pub fn forward_lonlat(&self, p: LonLat) -> Result<(f64, f64), ProjNativeError> {
        self.as_borrowed().forward_lonlat(p)
    }

    /// Inverse-transforms `(x, y)` back into geographic `(lon_deg, lat_deg)`.
    pub fn inverse_to_lonlat(&self, x: f64, y: f64) -> Result<LonLat, ProjNativeError> {
        self.as_borrowed().inverse_to_lonlat(x, y)
    }

    /// Transforms a 3D `foundation::vec::DVec3` coordinate (`x, y, z`).
    pub fn transform_3d(
        &self,
        p: DVec3,
        direction: ProjDirection,
    ) -> Result<DVec3, ProjNativeError> {
        self.as_borrowed().transform_3d(p, direction)
    }

    /// Transforms a single 4D `PjCoord` via `proj_trans`.
    pub fn transform_coord(
        &self,
        coord: PjCoord,
        direction: ProjDirection,
    ) -> Result<PjCoord, ProjNativeError> {
        self.as_borrowed().transform_coord(coord, direction)
    }

    /// Transforms a slice of `PjCoord` in place via `proj_trans_array`.
    pub fn transform_coords(
        &self,
        coords: &mut [PjCoord],
        direction: ProjDirection,
    ) -> Result<(), ProjNativeError> {
        self.as_borrowed().transform_coords(coords, direction)
    }

    /// Transforms a slice of `DVec2` in place with zero copy via `proj_trans_generic`.
    pub fn transform_dvec2_batch(
        &self,
        points: &mut [DVec2],
        direction: ProjDirection,
    ) -> Result<(), ProjNativeError> {
        self.as_borrowed().transform_dvec2_batch(points, direction)
    }

    /// Transforms a slice of `(x, y)` pairs in batch via `proj_trans_array`.
    pub fn transform_batch(
        &self,
        points: &[(f64, f64)],
        direction: ProjDirection,
    ) -> Result<Vec<(f64, f64)>, ProjNativeError> {
        self.as_borrowed().transform_batch(points, direction)
    }
}

impl Drop for OwnedProjTransform {
    fn drop(&mut self) {
        // SAFETY: `self.raw` belongs to `self.ctx` and is destroyed before `self.ctx` drops.
        unsafe {
            let _ = (self.ctx.api.proj_destroy)(self.raw.as_ptr());
        }
    }
}

fn to_cstring(label: &str, value: &str) -> Result<CString, ProjNativeError> {
    if value.is_empty() {
        return Err(ProjNativeError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    CString::new(value)
        .map_err(|_| ProjNativeError::InvalidInput(format!("{label} contains interior NUL byte")))
}

fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller passes a valid NUL-terminated C string pointer.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Resolved layout of the staged PROJ + GDAL distribution (`shared/native/proj-gdal-3.13.3`).
#[derive(Debug, Clone)]
pub(crate) struct ProjGdalLayout {
    pub lib_dir: PathBuf,
    pub proj_lib_name: &'static str,
    pub gdal_lib_name: &'static str,
    pub proj_data_dir: PathBuf,
    pub proj_db_path: PathBuf,
    pub gdal_data_dir: PathBuf,
}

#[cfg(windows)]
const PROJ_LIB_CANDIDATES: &[&str] = &["proj_9.dll", "proj.dll"];
#[cfg(target_os = "linux")]
const PROJ_LIB_CANDIDATES: &[&str] = &["libproj.so.25", "libproj.so"];
#[cfg(target_os = "macos")]
const PROJ_LIB_CANDIDATES: &[&str] = &["libproj.dylib", "libproj.25.dylib"];

#[cfg(windows)]
const GDAL_LIB_CANDIDATES: &[&str] = &["gdal.dll", "gdal313.dll"];
#[cfg(target_os = "linux")]
const GDAL_LIB_CANDIDATES: &[&str] = &["libgdal.so.39", "libgdal.so", "libgdal.so.38"];
#[cfg(target_os = "macos")]
const GDAL_LIB_CANDIDATES: &[&str] = &["libgdal.dylib"];

const LIB_SUBDIRS: &[&str] = &["Library/bin", "bin", "lib", "Library/lib"];
const PROJ_SHARE_SUBDIRS: &[&str] = &["Library/share/proj", "share/proj"];
const GDAL_SHARE_SUBDIRS: &[&str] = &["Library/share/gdal", "share/gdal"];

/// Discover the `NativeLib::ProjGdal` root directory via `foundation::native`.
pub(crate) fn discover_proj_gdal_root() -> Result<PathBuf, String> {
    resolve_from_manifest_or_cwd(NativeLib::ProjGdal, option_env!("CARGO_MANIFEST_DIR"))
        .map_err(|e| e.to_string())
}

/// Resolve the PROJ/GDAL libraries and data directories inside `root_dir`.
pub(crate) fn resolve_layout(root_dir: &Path) -> Result<ProjGdalLayout, String> {
    if root_dir.as_os_str().is_empty() || !root_dir.is_dir() {
        return Err(format!(
            "PROJ/GDAL native root directory does not exist: {}",
            root_dir.display()
        ));
    }

    let canon_root = std::fs::canonicalize(root_dir).map_err(|e| {
        format!(
            "failed to canonicalize PROJ/GDAL root {}: {e}",
            root_dir.display()
        )
    })?;
    let (lib_dir, proj_lib_name, gdal_lib_name) = find_lib_dir(root_dir)?;
    let canon_lib_dir = ensure_confined(&canon_root, &lib_dir, "PROJ/GDAL library directory")?;
    ensure_confined(
        &canon_lib_dir,
        &lib_dir.join(proj_lib_name),
        "PROJ shared library",
    )?;
    ensure_confined(
        &canon_lib_dir,
        &lib_dir.join(gdal_lib_name),
        "GDAL shared library",
    )?;

    let proj_data_dir = find_proj_data_dir(root_dir)?;
    let proj_db_path = proj_data_dir.join("proj.db");
    ensure_confined(&canon_root, &proj_data_dir, "PROJ data directory")?;
    ensure_confined(&canon_root, &proj_db_path, "PROJ database")?;

    let gdal_data_dir = find_gdal_data_dir(root_dir)?;
    ensure_confined(&canon_root, &gdal_data_dir, "GDAL data directory")?;

    Ok(ProjGdalLayout {
        lib_dir,
        proj_lib_name,
        gdal_lib_name,
        proj_data_dir,
        proj_db_path,
        gdal_data_dir,
    })
}

fn ensure_confined(canon_root: &Path, candidate: &Path, label: &str) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(candidate).map_err(|e| {
        format!(
            "failed to canonicalize {label} {}: {e}",
            candidate.display()
        )
    })?;
    if !canon.starts_with(canon_root) {
        return Err(format!(
            "{label} {} resolves outside PROJ/GDAL root {}",
            candidate.display(),
            canon_root.display()
        ));
    }
    Ok(canon)
}

fn find_lib_dir(root_dir: &Path) -> Result<(PathBuf, &'static str, &'static str), String> {
    for sub in LIB_SUBDIRS {
        let dir = root_dir.join(sub);
        if !dir.is_dir() {
            continue;
        }
        let proj_name = PROJ_LIB_CANDIDATES
            .iter()
            .copied()
            .find(|name| dir.join(name).is_file());
        let gdal_name = GDAL_LIB_CANDIDATES
            .iter()
            .copied()
            .find(|name| dir.join(name).is_file());
        if let (Some(proj), Some(gdal)) = (proj_name, gdal_name) {
            return Ok((dir, proj, gdal));
        }
    }
    Err(format!(
        "could not find PROJ ({PROJ_LIB_CANDIDATES:?}) and GDAL ({GDAL_LIB_CANDIDATES:?}) shared libraries under {}",
        root_dir.display()
    ))
}

fn find_proj_data_dir(root_dir: &Path) -> Result<PathBuf, String> {
    for sub in PROJ_SHARE_SUBDIRS {
        let dir = root_dir.join(sub);
        if dir.join("proj.db").is_file() {
            return Ok(dir);
        }
    }
    Err(format!(
        "could not find proj.db in {PROJ_SHARE_SUBDIRS:?} under {}",
        root_dir.display()
    ))
}

fn find_gdal_data_dir(root_dir: &Path) -> Result<PathBuf, String> {
    for sub in GDAL_SHARE_SUBDIRS {
        let dir = root_dir.join(sub);
        if dir.is_dir() {
            return Ok(dir);
        }
    }
    Err(format!(
        "could not find GDAL data directory in {GDAL_SHARE_SUBDIRS:?} under {}",
        root_dir.display()
    ))
}

pub(crate) fn path_to_cstring(path: &Path) -> Result<CString, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))?;
    CString::new(s).map_err(|_| format!("path contains interior NUL: {}", path.display()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "broadsword_giscore_proj_{tag}_{}_{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolve_layout_accepts_gdal_3_13_soname_libgdal_so_39() {
        let tmp = TempDir::new("gdal39");
        let root = &tmp.0;
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::create_dir_all(root.join("share/proj")).unwrap();
        std::fs::create_dir_all(root.join("share/gdal")).unwrap();
        std::fs::write(root.join("lib/libproj.so.25"), b"fake-proj").unwrap();
        std::fs::write(root.join("lib/libgdal.so.39"), b"fake-gdal-313").unwrap();
        std::fs::write(root.join("share/proj/proj.db"), b"fake-db").unwrap();

        let layout = resolve_layout(root).expect("GDAL 3.13.3 libgdal.so.39 must resolve");
        assert_eq!(layout.lib_dir, root.join("lib"));
        assert_eq!(layout.proj_lib_name, "libproj.so.25");
        assert_eq!(layout.gdal_lib_name, "libgdal.so.39");
        assert_eq!(layout.proj_db_path, root.join("share/proj/proj.db"));
        assert_eq!(layout.gdal_data_dir, root.join("share/gdal"));

        // Negative control: unsupported older SONAME (libgdal.so.37) alone must fail cleanly.
        std::fs::remove_file(root.join("lib/libgdal.so.39")).unwrap();
        std::fs::write(root.join("lib/libgdal.so.37"), b"old-gdal").unwrap();
        let err = resolve_layout(root).expect_err("unsupported libgdal.so.37 must fail");
        assert!(
            err.contains("libgdal.so.39"),
            "error should list libgdal.so.39: {err}"
        );
    }

    #[test]
    fn resolve_layout_allows_in_dir_soname_symlinks_and_rejects_escape() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("soname_confinement");
        let root = tmp.0.join("proj-gdal-9.9.0-3.13.3-linux-x86_64");
        let outside = tmp.0.join("outside");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::create_dir_all(root.join("share/proj")).unwrap();
        std::fs::create_dir_all(root.join("share/gdal")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(root.join("lib/libproj.so.25.9.9.0"), b"proj").unwrap();
        std::fs::write(root.join("lib/libgdal.so.39.3.13.3"), b"gdal").unwrap();
        symlink("libproj.so.25.9.9.0", root.join("lib/libproj.so.25")).unwrap();
        symlink("libgdal.so.39.3.13.3", root.join("lib/libgdal.so.39")).unwrap();
        std::fs::write(root.join("share/proj/proj.db"), b"db").unwrap();

        let layout = resolve_layout(&root).expect("in-dir SONAME symlinks must resolve");
        assert_eq!(layout.proj_lib_name, "libproj.so.25");
        assert_eq!(layout.gdal_lib_name, "libgdal.so.39");

        // Replace libgdal.so.39 with a symlink escaping root_dir -> must fail closed.
        let evil = outside.join("evil.so");
        std::fs::write(&evil, b"evil").unwrap();
        std::fs::remove_file(root.join("lib/libgdal.so.39")).unwrap();
        symlink(&evil, root.join("lib/libgdal.so.39")).unwrap();
        let err = resolve_layout(&root).expect_err("escaping GDAL symlink must be rejected");
        assert!(err.contains("resolves outside"), "unexpected error: {err}");
    }
}
