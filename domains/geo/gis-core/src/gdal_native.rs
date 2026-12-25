//! Thin dynamic C-ABI wrapper around GDAL/OGR 3.13 (`gdal.dll` / `libgdal.so`) and `DemGrid` bridge.
//!
//! Performs process-wide `OnceLock` initialization via `foundation::native::NativeLocator`
//! (`NativeLib::ProjGdal`) and `foundation::dynlib::DynLib`, sets `PROJ_DATA` and `GDAL_DATA`
//! via `CPLSetConfigOption`, registers a non-aborting `CPLSetErrorHandler`, and calls
//! `GDALAllRegister()`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_uint, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ptr::{NonNull, null, null_mut};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use foundation::dynlib::{DynLib, DynLibError};
use foundation::vec::DVec3;

use crate::proj_native::{
    ProjGdalLayout, ProjLibrary, discover_proj_gdal_root, path_to_cstring, resolve_layout,
};
use crate::raster::DemGrid;

/// GDAL pixel data type (`GDALDataType` in `gdal.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GdalDataType {
    Unknown = 0,
    UInt8 = 1,
    UInt16 = 2,
    Int16 = 3,
    UInt32 = 4,
    Int32 = 5,
    Float32 = 6,
    Float64 = 7,
    Int8 = 14,
}

impl GdalDataType {
    fn from_raw(raw: c_int) -> Self {
        match raw {
            1 => Self::UInt8,
            2 => Self::UInt16,
            3 => Self::Int16,
            4 => Self::UInt32,
            5 => Self::Int32,
            6 => Self::Float32,
            7 => Self::Float64,
            14 => Self::Int8,
            _ => Self::Unknown,
        }
    }
}

/// OGR geometry type (`OGRwkbGeometryType` in `ogr_core.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OgrWkbGeometryType {
    Unknown = 0,
    Point = 1,
    LineString = 2,
    Polygon = 3,
    MultiPoint = 4,
    MultiLineString = 5,
    MultiPolygon = 6,
    GeometryCollection = 7,
    None = 100,
    LinearRing = 101,
    Point25D = 0x8000_0001u32 as i32 as isize,
    LineString25D = 0x8000_0002u32 as i32 as isize,
    Polygon25D = 0x8000_0003u32 as i32 as isize,
}

impl OgrWkbGeometryType {
    fn from_raw(raw: c_int) -> Self {
        match raw {
            1 => Self::Point,
            2 => Self::LineString,
            3 => Self::Polygon,
            4 => Self::MultiPoint,
            5 => Self::MultiLineString,
            6 => Self::MultiPolygon,
            7 => Self::GeometryCollection,
            100 => Self::None,
            101 => Self::LinearRing,
            x if x == (0x8000_0001u32 as i32) => Self::Point25D,
            x if x == (0x8000_0002u32 as i32) => Self::LineString25D,
            x if x == (0x8000_0003u32 as i32) => Self::Polygon25D,
            _ => Self::Unknown,
        }
    }
}

/// OGR attribute field type (`OGRFieldType` in `ogr_core.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OgrFieldType {
    Integer = 0,
    IntegerList = 1,
    Real = 2,
    RealList = 3,
    String = 4,
    StringList = 5,
    Binary = 8,
    Date = 9,
    Time = 10,
    DateTime = 11,
    Integer64 = 12,
}

/// Raster dimensions and pixel data type for `GdalRuntime::create_raster`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RasterSpec {
    pub width: i32,
    pub height: i32,
    pub bands: i32,
    pub data_type: GdalDataType,
}

/// Bitflags for `GDALOpenEx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GdalOpenFlags(pub u32);

impl GdalOpenFlags {
    pub const READONLY: Self = Self(0x00);
    pub const UPDATE: Self = Self(0x01);
    pub const RASTER: Self = Self(0x02);
    pub const VECTOR: Self = Self(0x04);
    pub const VERBOSE_ERROR: Self = Self(0x40);
    pub const RASTER_READONLY: Self = Self(0x02);
    pub const VECTOR_READONLY: Self = Self(0x04);
    pub const VECTOR_UPDATE: Self = Self(0x01 | 0x04);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GdalNativeError {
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
    GdalCall {
        op: &'static str,
        code: i32,
        detail: String,
    },
}

impl fmt::Display for GdalNativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locator(msg) => write!(f, "GDAL native locator error: {msg}"),
            Self::LibraryLoad { path, detail } => {
                write!(
                    f,
                    "failed to load GDAL library {}: {detail}",
                    path.display()
                )
            }
            Self::MissingSymbol { symbol, detail } => {
                write!(f, "missing GDAL C-ABI symbol `{symbol}`: {detail}")
            }
            Self::InvalidInput(msg) => write!(f, "invalid GDAL input: {msg}"),
            Self::GdalCall { op, code, detail } => {
                write!(f, "GDAL `{op}` failed (code={code}): {detail}")
            }
        }
    }
}

impl std::error::Error for GdalNativeError {}

impl From<DynLibError> for GdalNativeError {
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

const CE_NONE: c_int = 0;
const CE_FAILURE: c_int = 3;
const GF_READ: c_int = 0;
const GF_WRITE: c_int = 1;
const OGRERR_NONE: c_int = 0;
const OAMS_TRADITIONAL_GIS_ORDER: c_int = 0;

type CplErrorHandler = unsafe extern "C" fn(c_int, c_int, *const c_char);
type GdalGetRasterScaleFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> f64;
type GdalSetRasterScaleFn = unsafe extern "C" fn(*mut c_void, f64) -> c_int;
type GdalGetRasterOffsetFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> f64;
type GdalSetRasterOffsetFn = unsafe extern "C" fn(*mut c_void, f64) -> c_int;
type GdalGetRasterUnitTypeFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type GdalSetRasterUnitTypeFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type GdalProgressFunc = unsafe extern "C" fn(f64, *const c_char, *mut c_void) -> c_int;
type GdalContourGenerateFn = unsafe extern "C" fn(
    *mut c_void,
    f64,
    f64,
    c_int,
    *mut f64,
    c_int,
    f64,
    *mut c_void,
    c_int,
    c_int,
    Option<GdalProgressFunc>,
    *mut c_void,
) -> c_int;

thread_local! {
    static CAPTURED_CPL_ERROR: RefCell<Option<(c_int, c_int, String)>> = const { RefCell::new(None) };
}

unsafe extern "C" fn non_aborting_error_handler(
    err_class: c_int,
    err_no: c_int,
    msg: *const c_char,
) {
    let text = cstr_lossy(msg);
    CAPTURED_CPL_ERROR.with(|slot| {
        *slot.borrow_mut() = Some((err_class, err_no, text));
    });
}

struct GdalApi {
    lib: &'static DynLib,
    root_dir: PathBuf,
    layout: ProjGdalLayout,

    // CPL config, memory, and error handling
    cpl_set_config_option: unsafe extern "C" fn(*const c_char, *const c_char),
    cpl_get_config_option: unsafe extern "C" fn(*const c_char, *const c_char) -> *const c_char,
    cpl_set_error_handler: unsafe extern "C" fn(Option<CplErrorHandler>) -> Option<CplErrorHandler>,
    cpl_error_reset: unsafe extern "C" fn(),
    cpl_get_last_error_no: unsafe extern "C" fn() -> c_int,
    cpl_get_last_error_type: unsafe extern "C" fn() -> c_int,
    cpl_get_last_error_msg: unsafe extern "C" fn() -> *const c_char,
    vsi_free: unsafe extern "C" fn(*mut c_void),
    csl_destroy: unsafe extern "C" fn(*mut *mut c_char),

    // GDAL driver & dataset lifecycle
    gdal_all_register: unsafe extern "C" fn(),
    gdal_version_info: unsafe extern "C" fn(*const c_char) -> *const c_char,
    gdal_get_driver_by_name: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    gdal_create: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        c_int,
        c_int,
        c_int,
        *const *const c_char,
    ) -> *mut c_void,
    gdal_open_ex: unsafe extern "C" fn(
        *const c_char,
        c_uint,
        *const *const c_char,
        *const *const c_char,
        *const *const c_char,
    ) -> *mut c_void,
    gdal_get_file_list: unsafe extern "C" fn(*mut c_void) -> *mut *mut c_char,
    gdal_close: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_flush_cache: unsafe extern "C" fn(*mut c_void) -> c_int,

    // Raster metadata & IO
    gdal_get_raster_x_size: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_get_raster_y_size: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_get_raster_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_get_raster_band: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    gdal_get_projection_ref: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    gdal_set_projection: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    gdal_get_spatial_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gdal_set_spatial_ref: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    gdal_get_geo_transform: unsafe extern "C" fn(*mut c_void, *mut f64) -> c_int,
    gdal_set_geo_transform: unsafe extern "C" fn(*mut c_void, *const f64) -> c_int,

    gdal_get_raster_data_type: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_get_raster_band_x_size: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_get_raster_band_y_size: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_raster_io: unsafe extern "C" fn(
        *mut c_void,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        *mut c_void,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
    ) -> c_int,
    gdal_get_raster_nodata_value: unsafe extern "C" fn(*mut c_void, *mut c_int) -> f64,
    gdal_set_raster_nodata_value: unsafe extern "C" fn(*mut c_void, f64) -> c_int,

    // GDALWarp utility
    gdal_warp_app_options_new: unsafe extern "C" fn(*mut *mut c_char, *mut c_void) -> *mut c_void,
    gdal_warp_app_options_free: unsafe extern "C" fn(*mut c_void),
    gdal_warp_app_options_set_quiet: unsafe extern "C" fn(*mut c_void, c_int),
    gdal_warp: unsafe extern "C" fn(
        *const c_char,
        *mut c_void,
        c_int,
        *mut *mut c_void,
        *const c_void,
        *mut c_int,
    ) -> *mut c_void,

    // OSR spatial reference & coordinate transformation
    osr_new_spatial_reference: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    osr_clone: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    osr_destroy_spatial_reference: unsafe extern "C" fn(*mut c_void),
    osr_import_from_epsg: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    osr_import_from_wkt: unsafe extern "C" fn(*mut c_void, *mut *mut c_char) -> c_int,
    osr_set_from_user_input: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    osr_export_to_wkt: unsafe extern "C" fn(*mut c_void, *mut *mut c_char) -> c_int,
    osr_set_axis_mapping_strategy: unsafe extern "C" fn(*mut c_void, c_int),
    osr_get_authority_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    osr_get_authority_code: unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    osr_is_geographic: unsafe extern "C" fn(*mut c_void) -> c_int,
    osr_is_projected: unsafe extern "C" fn(*mut c_void) -> c_int,
    osr_is_same: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    oct_new_coordinate_transformation:
        unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void,
    oct_destroy_coordinate_transformation: unsafe extern "C" fn(*mut c_void),

    // OGR dataset layers, fields, features, geometries
    gdal_dataset_get_layer_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    gdal_dataset_get_layer: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    gdal_dataset_get_layer_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    gdal_dataset_create_layer: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_void,
        c_int,
        *const *const c_char,
    ) -> *mut c_void,

    ogr_l_get_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    ogr_l_get_geom_type: unsafe extern "C" fn(*mut c_void) -> c_int,
    ogr_l_get_spatial_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    ogr_l_get_feature_count: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    ogr_l_reset_reading: unsafe extern "C" fn(*mut c_void),
    ogr_l_get_next_feature: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    ogr_l_get_layer_defn: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    ogr_l_create_field: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int,
    ogr_l_create_feature: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,

    ogr_fld_create: unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void,
    ogr_fld_destroy: unsafe extern "C" fn(*mut c_void),
    ogr_fld_get_name_ref: unsafe extern "C" fn(*mut c_void) -> *const c_char,

    ogr_f_create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    ogr_f_destroy: unsafe extern "C" fn(*mut c_void),
    ogr_f_get_fid: unsafe extern "C" fn(*mut c_void) -> i64,
    ogr_f_set_geometry: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    ogr_f_get_geometry_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    ogr_f_get_field_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    ogr_f_get_field_defn_ref: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    ogr_f_get_field_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    ogr_f_is_field_set_and_not_null: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    ogr_f_get_field_as_integer: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    ogr_f_get_field_as_integer64: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    ogr_f_get_field_as_double: unsafe extern "C" fn(*mut c_void, c_int) -> f64,
    ogr_f_get_field_as_string: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char,
    ogr_f_set_field_integer: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    ogr_f_set_field_integer64: unsafe extern "C" fn(*mut c_void, c_int, i64),
    ogr_f_set_field_double: unsafe extern "C" fn(*mut c_void, c_int, f64),
    ogr_f_set_field_string: unsafe extern "C" fn(*mut c_void, c_int, *const c_char),

    ogr_g_create_geometry: unsafe extern "C" fn(c_int) -> *mut c_void,
    ogr_g_destroy_geometry: unsafe extern "C" fn(*mut c_void),
    ogr_g_add_point_2d: unsafe extern "C" fn(*mut c_void, f64, f64) -> c_int,
    ogr_g_add_point: unsafe extern "C" fn(*mut c_void, f64, f64, f64) -> c_int,
    ogr_g_add_geometry_directly: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    ogr_g_get_geometry_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    ogr_g_get_geometry_ref: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    ogr_g_get_point_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    ogr_g_get_x: unsafe extern "C" fn(*mut c_void, c_int) -> f64,
    ogr_g_get_y: unsafe extern "C" fn(*mut c_void, c_int) -> f64,
    ogr_g_get_z: unsafe extern "C" fn(*mut c_void, c_int) -> f64,
    ogr_g_get_geometry_type: unsafe extern "C" fn(*mut c_void) -> c_int,
    ogr_g_get_geometry_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    ogr_g_export_to_wkt: unsafe extern "C" fn(*mut c_void, *mut *mut c_char) -> c_int,
    ogr_g_transform: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,

    // Lazily resolved opt-in raster band calibration metadata symbols
    gdal_get_raster_scale: OnceLock<GdalGetRasterScaleFn>,
    gdal_set_raster_scale: OnceLock<GdalSetRasterScaleFn>,
    gdal_get_raster_offset: OnceLock<GdalGetRasterOffsetFn>,
    gdal_set_raster_offset: OnceLock<GdalSetRasterOffsetFn>,
    gdal_get_raster_unit_type: OnceLock<GdalGetRasterUnitTypeFn>,
    gdal_set_raster_unit_type: OnceLock<GdalSetRasterUnitTypeFn>,

    // Lazily resolved opt-in contour generation symbol (`gdal_alg.h`)
    gdal_contour_generate: OnceLock<GdalContourGenerateFn>,
}

impl GdalApi {
    /// Resolves and caches an opt-in GDAL C-ABI symbol lazily on first use.
    ///
    /// # Safety
    /// `name` must match the exported GDAL C-ABI symbol whose signature and calling convention
    /// match `T`.
    unsafe fn resolve_lazy_symbol<T: Copy>(
        &self,
        slot: &OnceLock<T>,
        name: &CStr,
    ) -> Result<T, GdalNativeError> {
        if let Some(&sym) = slot.get() {
            return Ok(sym);
        }
        // SAFETY: Precondition upheld by caller for the exact symbol `name` and type `T`.
        let sym = unsafe { self.lib.symbol::<T>(name)? };
        let _ = slot.set(sym);
        Ok(sym)
    }

    fn get_raster_scale_fn(&self) -> Result<GdalGetRasterScaleFn, GdalNativeError> {
        // SAFETY: Matches `double CPL_DLL CPL_STDCALL GDALGetRasterScale(GDALRasterBandH, int *pbSuccess)` in `gdal.h`.
        unsafe { self.resolve_lazy_symbol(&self.gdal_get_raster_scale, c"GDALGetRasterScale") }
    }

    fn set_raster_scale_fn(&self) -> Result<GdalSetRasterScaleFn, GdalNativeError> {
        // SAFETY: Matches `CPLErr CPL_DLL CPL_STDCALL GDALSetRasterScale(GDALRasterBandH, double)` in `gdal.h`.
        unsafe { self.resolve_lazy_symbol(&self.gdal_set_raster_scale, c"GDALSetRasterScale") }
    }

    fn get_raster_offset_fn(&self) -> Result<GdalGetRasterOffsetFn, GdalNativeError> {
        // SAFETY: Matches `double CPL_DLL CPL_STDCALL GDALGetRasterOffset(GDALRasterBandH, int *pbSuccess)` in `gdal.h`.
        unsafe { self.resolve_lazy_symbol(&self.gdal_get_raster_offset, c"GDALGetRasterOffset") }
    }

    fn set_raster_offset_fn(&self) -> Result<GdalSetRasterOffsetFn, GdalNativeError> {
        // SAFETY: Matches `CPLErr CPL_DLL CPL_STDCALL GDALSetRasterOffset(GDALRasterBandH, double)` in `gdal.h`.
        unsafe { self.resolve_lazy_symbol(&self.gdal_set_raster_offset, c"GDALSetRasterOffset") }
    }

    fn get_raster_unit_type_fn(&self) -> Result<GdalGetRasterUnitTypeFn, GdalNativeError> {
        // SAFETY: Matches `const char CPL_DLL *CPL_STDCALL GDALGetRasterUnitType(GDALRasterBandH)` in `gdal.h`.
        unsafe {
            self.resolve_lazy_symbol(&self.gdal_get_raster_unit_type, c"GDALGetRasterUnitType")
        }
    }

    fn set_raster_unit_type_fn(&self) -> Result<GdalSetRasterUnitTypeFn, GdalNativeError> {
        // SAFETY: Matches `CPLErr CPL_DLL CPL_STDCALL GDALSetRasterUnitType(GDALRasterBandH, const char *)` in `gdal.h`.
        unsafe {
            self.resolve_lazy_symbol(&self.gdal_set_raster_unit_type, c"GDALSetRasterUnitType")
        }
    }

    fn contour_generate_fn(&self) -> Result<GdalContourGenerateFn, GdalNativeError> {
        // SAFETY: Matches the 12-argument `CPLErr CPL_DLL GDALContourGenerate(...)` signature
        // in `gdal_alg.h` lines 317-321.
        unsafe { self.resolve_lazy_symbol(&self.gdal_contour_generate, c"GDALContourGenerate") }
    }
}

static INIT_LOCK: Mutex<()> = Mutex::new(());
static GLOBAL_GDAL: OnceLock<GdalApi> = OnceLock::new();

/// Process-wide GDAL runtime handle initialized once via `OnceLock`.
#[derive(Clone, Copy)]
pub struct GdalRuntime {
    api: &'static GdalApi,
}

impl GdalRuntime {
    /// Initializes (on first call) and returns the process-wide GDAL runtime.
    pub fn global() -> Result<Self, GdalNativeError> {
        if let Some(api) = GLOBAL_GDAL.get() {
            return Ok(Self { api });
        }
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(api) = GLOBAL_GDAL.get() {
            return Ok(Self { api });
        }
        let api = init_gdal_api()?;
        let _ = GLOBAL_GDAL.set(api);
        let api = GLOBAL_GDAL
            .get()
            .ok_or_else(|| GdalNativeError::InvalidInput("OnceLock init failed".into()))?;
        Ok(Self { api })
    }

    /// Returns GDAL version string (`GDALVersionInfo("RELEASE_NAME")`).
    pub fn version_name(&self) -> String {
        // SAFETY: `self.api` is initialized and `"RELEASE_NAME"` is NUL-terminated.
        let ptr = unsafe { (self.api.gdal_version_info)(c"RELEASE_NAME".as_ptr()) };
        cstr_lossy(ptr)
    }

    /// Returns the active `PROJ_DATA` / `GDAL_DATA` config values set on GDAL.
    pub fn configured_data_dirs(&self) -> (String, String) {
        // SAFETY: Both option keys are valid NUL-terminated ASCII strings.
        unsafe {
            let proj = (self.api.cpl_get_config_option)(c"PROJ_DATA".as_ptr(), null());
            let gdal = (self.api.cpl_get_config_option)(c"GDAL_DATA".as_ptr(), null());
            (cstr_lossy(proj), cstr_lossy(gdal))
        }
    }

    /// Returns the resolved staged PROJ/GDAL share paths used during init.
    pub fn proj_and_gdal_paths(&self) -> (&Path, &Path) {
        (
            &self.api.layout.proj_data_dir,
            &self.api.layout.gdal_data_dir,
        )
    }

    /// Returns the resolved staged PROJ/GDAL package root directory used during init.
    pub fn native_root_dir(&self) -> &Path {
        &self.api.root_dir
    }

    /// Returns the resolved staged PROJ/GDAL library directory used during init.
    pub fn lib_dir(&self) -> &Path {
        &self.api.layout.lib_dir
    }

    /// Locates a staged GDAL/PROJ CLI executable (e.g. `"gdalinfo"`) inside the active native root.
    ///
    /// Searches `bin` and `Library/bin` under [`Self::native_root_dir`] (appending `.exe` on
    /// Windows when omitted) and verifies the resolved file stays confined within the staged root.
    pub fn find_staged_tool(&self, tool_name: &str) -> Option<PathBuf> {
        if tool_name.is_empty()
            || tool_name.contains('/')
            || tool_name.contains('\\')
            || tool_name.contains('\0')
            || tool_name == "."
            || tool_name == ".."
        {
            return None;
        }
        let canon_root = std::fs::canonicalize(&self.api.root_dir).ok()?;
        #[cfg(windows)]
        let file_name = if Path::new(tool_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            tool_name.to_string()
        } else {
            format!("{tool_name}.exe")
        };
        #[cfg(not(windows))]
        let file_name = tool_name.to_string();

        for sub in ["bin", "Library/bin"] {
            let candidate = self.api.root_dir.join(sub).join(&file_name);
            if candidate.is_file()
                && let Ok(canon) = std::fs::canonicalize(&candidate)
                && canon.starts_with(&canon_root)
            {
                return Some(candidate);
            }
        }
        None
    }

    /// Opens an existing raster or vector dataset via `GDALOpenEx`.
    pub fn open(&self, path: &Path, flags: GdalOpenFlags) -> Result<GdalDataset, GdalNativeError> {
        let path_c = path_to_cstring(path).map_err(GdalNativeError::InvalidInput)?;
        clear_cpl_errors(self.api);
        // SAFETY: `path_c` is NUL-terminated; optional arrays are null.
        let ptr =
            unsafe { (self.api.gdal_open_ex)(path_c.as_ptr(), flags.0, null(), null(), null()) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALOpenEx",
                format!("failed to open {}", path.display()),
            )
        })?;
        Ok(GdalDataset {
            raw,
            api: self.api,
            _not_sync: PhantomData,
        })
    }

    /// Creates a new raster dataset via `GDALGetDriverByName` + `GDALCreate`.
    pub fn create_raster(
        &self,
        driver: &str,
        path: &Path,
        spec: RasterSpec,
        options: &[&str],
    ) -> Result<GdalDataset, GdalNativeError> {
        if spec.width <= 0 || spec.height <= 0 || spec.bands <= 0 {
            return Err(GdalNativeError::InvalidInput(format!(
                "raster dimensions must be positive (got {}x{}x{})",
                spec.width, spec.height, spec.bands
            )));
        }
        self.create_dataset_raw(driver, path, spec, options)
    }

    /// Creates a new vector dataset (e.g. `"GPKG"`, `"GeoJSON"`) via `GDALCreate`.
    pub fn create_vector(
        &self,
        driver: &str,
        path: &Path,
        options: &[&str],
    ) -> Result<GdalDataset, GdalNativeError> {
        self.create_dataset_raw(
            driver,
            path,
            RasterSpec {
                width: 0,
                height: 0,
                bands: 0,
                data_type: GdalDataType::Unknown,
            },
            options,
        )
    }

    fn create_dataset_raw(
        &self,
        driver: &str,
        path: &Path,
        spec: RasterSpec,
        options: &[&str],
    ) -> Result<GdalDataset, GdalNativeError> {
        let driver_c = to_cstring("driver", driver)?;
        let path_c = path_to_cstring(path).map_err(GdalNativeError::InvalidInput)?;
        let opt_list = CStringList::from_slice(options)?;

        clear_cpl_errors(self.api);
        // SAFETY: `driver_c` is NUL-terminated and GDAL drivers are registered.
        let h_driver = unsafe { (self.api.gdal_get_driver_by_name)(driver_c.as_ptr()) };
        if h_driver.is_null() {
            return Err(GdalNativeError::GdalCall {
                op: "GDALGetDriverByName",
                code: 0,
                detail: format!("GDAL driver `{driver}` not found"),
            });
        }

        // SAFETY: `h_driver` is valid, `path_c` is NUL-terminated, `opt_list` is NULL-terminated.
        let ptr = unsafe {
            (self.api.gdal_create)(
                h_driver,
                path_c.as_ptr(),
                spec.width,
                spec.height,
                spec.bands,
                spec.data_type as c_int,
                opt_list.as_const_ptr(),
            )
        };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALCreate",
                format!("failed to create {} with driver `{driver}`", path.display()),
            )
        })?;
        Ok(GdalDataset {
            raw,
            api: self.api,
            _not_sync: PhantomData,
        })
    }

    /// Creates a spatial reference from an EPSG code, normalized to GIS `lon/lat` order.
    pub fn srs_from_epsg(&self, epsg: i32) -> Result<GdalSpatialRef, GdalNativeError> {
        let srs = new_srs(self.api)?;
        clear_cpl_errors(self.api);
        // SAFETY: `srs.raw` is a valid `OGRSpatialReferenceH`.
        let rc = unsafe { (self.api.osr_import_from_epsg)(srs.raw.as_ptr(), epsg) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OSRImportFromEPSG",
                format!("EPSG:{epsg} (ogre_err={rc})"),
            ));
        }
        // SAFETY: Enforces traditional GIS axis order (`lon/easting, lat/northing`).
        unsafe {
            (self.api.osr_set_axis_mapping_strategy)(srs.raw.as_ptr(), OAMS_TRADITIONAL_GIS_ORDER);
        }
        Ok(srs)
    }

    /// Creates a spatial reference from WKT, normalized to GIS `lon/lat` order.
    pub fn srs_from_wkt(&self, wkt: &str) -> Result<GdalSpatialRef, GdalNativeError> {
        let srs = new_srs(self.api)?;
        let wkt_c = to_cstring("wkt", wkt)?;
        let mut ptr = wkt_c.as_ptr().cast_mut();
        clear_cpl_errors(self.api);
        // SAFETY: `OSRImportFromWkt` advances a local `char*` copy without freeing it.
        let rc = unsafe { (self.api.osr_import_from_wkt)(srs.raw.as_ptr(), &mut ptr) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OSRImportFromWkt",
                format!("invalid WKT (ogr_err={rc})"),
            ));
        }
        // SAFETY: Enforces traditional GIS axis order.
        unsafe {
            (self.api.osr_set_axis_mapping_strategy)(srs.raw.as_ptr(), OAMS_TRADITIONAL_GIS_ORDER);
        }
        Ok(srs)
    }

    /// Creates a spatial reference from user input (`"EPSG:4326"`, PROJ string, WKT, etc.).
    pub fn srs_from_user_input(&self, input: &str) -> Result<GdalSpatialRef, GdalNativeError> {
        let srs = new_srs(self.api)?;
        let input_c = to_cstring("srs_input", input)?;
        clear_cpl_errors(self.api);
        // SAFETY: `srs.raw` and `input_c` are valid.
        let rc = unsafe { (self.api.osr_set_from_user_input)(srs.raw.as_ptr(), input_c.as_ptr()) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OSRSetFromUserInput",
                format!("invalid SRS `{input}` (ogr_err={rc})"),
            ));
        }
        // SAFETY: Enforces traditional GIS axis order.
        unsafe {
            (self.api.osr_set_axis_mapping_strategy)(srs.raw.as_ptr(), OAMS_TRADITIONAL_GIS_ORDER);
        }
        Ok(srs)
    }

    /// Creates an OGR coordinate transformation between `source` and `target` spatial refs.
    pub fn create_coord_transform(
        &self,
        source: &GdalSpatialRef,
        target: &GdalSpatialRef,
    ) -> Result<GdalCoordTransform, GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: Both `OGRSpatialReferenceH` handles are valid.
        let ptr = unsafe {
            (self.api.oct_new_coordinate_transformation)(source.raw.as_ptr(), target.raw.as_ptr())
        };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "OCTNewCoordinateTransformation",
                "failed to create OGR coordinate transformation".to_string(),
            )
        })?;
        Ok(GdalCoordTransform {
            raw,
            api: self.api,
            _not_sync: PhantomData,
        })
    }

    /// Creates a new owned `OGRGeometry` of `geom_type`.
    pub fn create_geometry(
        &self,
        geom_type: OgrWkbGeometryType,
    ) -> Result<GdalGeometry, GdalNativeError> {
        // SAFETY: `self.api` is initialized and `geom_type as c_int` is a valid `OGRwkbGeometryType` discriminant.
        let ptr = unsafe { (self.api.ogr_g_create_geometry)(geom_type as c_int) };
        let raw = NonNull::new(ptr).ok_or_else(|| GdalNativeError::GdalCall {
            op: "OGR_G_CreateGeometry",
            code: 0,
            detail: format!("failed to create geometry type {geom_type:?}"),
        })?;
        Ok(GdalGeometry {
            raw,
            api: self.api,
            _not_sync: PhantomData,
        })
    }
}

fn init_gdal_api() -> Result<GdalApi, GdalNativeError> {
    // Ensure PROJ DLL is already loaded before GDAL resolves transitive dependencies.
    let _ = ProjLibrary::global().map_err(|e| GdalNativeError::Locator(e.to_string()))?;

    let root = discover_proj_gdal_root().map_err(GdalNativeError::Locator)?;
    let layout = resolve_layout(&root).map_err(GdalNativeError::Locator)?;
    let lib = DynLib::open_in_dir(&layout.lib_dir, layout.gdal_lib_name)
        .map_err(|e| GdalNativeError::LibraryLoad {
            path: layout.lib_dir.join(layout.gdal_lib_name),
            detail: e.to_string(),
        })?
        .leak();

    // SAFETY: Every symbol name, signature, and `extern "C"` calling convention matches
    // `Library/include/{cpl_conv,cpl_error,cpl_vsi,gdal,gdal_utils,ogr_api,ogr_srs_api}.h`.
    let api = unsafe {
        GdalApi {
            lib,
            root_dir: root,
            layout,
            cpl_set_config_option: lib.symbol(c"CPLSetConfigOption")?,
            cpl_get_config_option: lib.symbol(c"CPLGetConfigOption")?,
            cpl_set_error_handler: lib.symbol(c"CPLSetErrorHandler")?,
            cpl_error_reset: lib.symbol(c"CPLErrorReset")?,
            cpl_get_last_error_no: lib.symbol(c"CPLGetLastErrorNo")?,
            cpl_get_last_error_type: lib.symbol(c"CPLGetLastErrorType")?,
            cpl_get_last_error_msg: lib.symbol(c"CPLGetLastErrorMsg")?,
            vsi_free: lib.symbol(c"VSIFree")?,
            csl_destroy: lib.symbol(c"CSLDestroy")?,

            gdal_all_register: lib.symbol(c"GDALAllRegister")?,
            gdal_version_info: lib.symbol(c"GDALVersionInfo")?,
            gdal_get_driver_by_name: lib.symbol(c"GDALGetDriverByName")?,
            gdal_create: lib.symbol(c"GDALCreate")?,
            gdal_open_ex: lib.symbol(c"GDALOpenEx")?,
            gdal_close: lib.symbol(c"GDALClose")?,
            gdal_get_file_list: lib.symbol(c"GDALGetFileList")?,
            gdal_flush_cache: lib.symbol(c"GDALFlushCache")?,

            gdal_get_raster_x_size: lib.symbol(c"GDALGetRasterXSize")?,
            gdal_get_raster_y_size: lib.symbol(c"GDALGetRasterYSize")?,
            gdal_get_raster_count: lib.symbol(c"GDALGetRasterCount")?,
            gdal_get_raster_band: lib.symbol(c"GDALGetRasterBand")?,
            gdal_get_projection_ref: lib.symbol(c"GDALGetProjectionRef")?,
            gdal_set_projection: lib.symbol(c"GDALSetProjection")?,
            gdal_get_spatial_ref: lib.symbol(c"GDALGetSpatialRef")?,
            gdal_set_spatial_ref: lib.symbol(c"GDALSetSpatialRef")?,
            gdal_get_geo_transform: lib.symbol(c"GDALGetGeoTransform")?,
            gdal_set_geo_transform: lib.symbol(c"GDALSetGeoTransform")?,

            gdal_get_raster_data_type: lib.symbol(c"GDALGetRasterDataType")?,
            gdal_get_raster_band_x_size: lib.symbol(c"GDALGetRasterBandXSize")?,
            gdal_get_raster_band_y_size: lib.symbol(c"GDALGetRasterBandYSize")?,
            gdal_raster_io: lib.symbol(c"GDALRasterIO")?,
            gdal_get_raster_nodata_value: lib.symbol(c"GDALGetRasterNoDataValue")?,
            gdal_set_raster_nodata_value: lib.symbol(c"GDALSetRasterNoDataValue")?,

            gdal_warp_app_options_new: lib.symbol(c"GDALWarpAppOptionsNew")?,
            gdal_warp_app_options_free: lib.symbol(c"GDALWarpAppOptionsFree")?,
            gdal_warp_app_options_set_quiet: lib.symbol(c"GDALWarpAppOptionsSetQuiet")?,
            gdal_warp: lib.symbol(c"GDALWarp")?,

            osr_new_spatial_reference: lib.symbol(c"OSRNewSpatialReference")?,
            osr_clone: lib.symbol(c"OSRClone")?,
            osr_destroy_spatial_reference: lib.symbol(c"OSRDestroySpatialReference")?,
            osr_import_from_epsg: lib.symbol(c"OSRImportFromEPSG")?,
            osr_import_from_wkt: lib.symbol(c"OSRImportFromWkt")?,
            osr_set_from_user_input: lib.symbol(c"OSRSetFromUserInput")?,
            osr_export_to_wkt: lib.symbol(c"OSRExportToWkt")?,
            osr_set_axis_mapping_strategy: lib.symbol(c"OSRSetAxisMappingStrategy")?,
            osr_get_authority_name: lib.symbol(c"OSRGetAuthorityName")?,
            osr_get_authority_code: lib.symbol(c"OSRGetAuthorityCode")?,
            osr_is_geographic: lib.symbol(c"OSRIsGeographic")?,
            osr_is_projected: lib.symbol(c"OSRIsProjected")?,
            osr_is_same: lib.symbol(c"OSRIsSame")?,
            oct_new_coordinate_transformation: lib.symbol(c"OCTNewCoordinateTransformation")?,
            oct_destroy_coordinate_transformation: lib
                .symbol(c"OCTDestroyCoordinateTransformation")?,

            gdal_dataset_get_layer_count: lib.symbol(c"GDALDatasetGetLayerCount")?,
            gdal_dataset_get_layer: lib.symbol(c"GDALDatasetGetLayer")?,
            gdal_dataset_get_layer_by_name: lib.symbol(c"GDALDatasetGetLayerByName")?,
            gdal_dataset_create_layer: lib.symbol(c"GDALDatasetCreateLayer")?,

            ogr_l_get_name: lib.symbol(c"OGR_L_GetName")?,
            ogr_l_get_geom_type: lib.symbol(c"OGR_L_GetGeomType")?,
            ogr_l_get_spatial_ref: lib.symbol(c"OGR_L_GetSpatialRef")?,
            ogr_l_get_feature_count: lib.symbol(c"OGR_L_GetFeatureCount")?,
            ogr_l_reset_reading: lib.symbol(c"OGR_L_ResetReading")?,
            ogr_l_get_next_feature: lib.symbol(c"OGR_L_GetNextFeature")?,
            ogr_l_get_layer_defn: lib.symbol(c"OGR_L_GetLayerDefn")?,
            ogr_l_create_field: lib.symbol(c"OGR_L_CreateField")?,
            ogr_l_create_feature: lib.symbol(c"OGR_L_CreateFeature")?,

            ogr_fld_create: lib.symbol(c"OGR_Fld_Create")?,
            ogr_fld_destroy: lib.symbol(c"OGR_Fld_Destroy")?,
            ogr_fld_get_name_ref: lib.symbol(c"OGR_Fld_GetNameRef")?,

            ogr_f_create: lib.symbol(c"OGR_F_Create")?,
            ogr_f_destroy: lib.symbol(c"OGR_F_Destroy")?,
            ogr_f_get_fid: lib.symbol(c"OGR_F_GetFID")?,
            ogr_f_set_geometry: lib.symbol(c"OGR_F_SetGeometry")?,
            ogr_f_get_geometry_ref: lib.symbol(c"OGR_F_GetGeometryRef")?,
            ogr_f_get_field_count: lib.symbol(c"OGR_F_GetFieldCount")?,
            ogr_f_get_field_defn_ref: lib.symbol(c"OGR_F_GetFieldDefnRef")?,
            ogr_f_get_field_index: lib.symbol(c"OGR_F_GetFieldIndex")?,
            ogr_f_is_field_set_and_not_null: lib.symbol(c"OGR_F_IsFieldSetAndNotNull")?,
            ogr_f_get_field_as_integer: lib.symbol(c"OGR_F_GetFieldAsInteger")?,
            ogr_f_get_field_as_integer64: lib.symbol(c"OGR_F_GetFieldAsInteger64")?,
            ogr_f_get_field_as_double: lib.symbol(c"OGR_F_GetFieldAsDouble")?,
            ogr_f_get_field_as_string: lib.symbol(c"OGR_F_GetFieldAsString")?,
            ogr_f_set_field_integer: lib.symbol(c"OGR_F_SetFieldInteger")?,
            ogr_f_set_field_integer64: lib.symbol(c"OGR_F_SetFieldInteger64")?,
            ogr_f_set_field_double: lib.symbol(c"OGR_F_SetFieldDouble")?,
            ogr_f_set_field_string: lib.symbol(c"OGR_F_SetFieldString")?,

            ogr_g_create_geometry: lib.symbol(c"OGR_G_CreateGeometry")?,
            ogr_g_destroy_geometry: lib.symbol(c"OGR_G_DestroyGeometry")?,
            ogr_g_add_point_2d: lib.symbol(c"OGR_G_AddPoint_2D")?,
            ogr_g_add_point: lib.symbol(c"OGR_G_AddPoint")?,
            ogr_g_add_geometry_directly: lib.symbol(c"OGR_G_AddGeometryDirectly")?,
            ogr_g_get_geometry_count: lib.symbol(c"OGR_G_GetGeometryCount")?,
            ogr_g_get_geometry_ref: lib.symbol(c"OGR_G_GetGeometryRef")?,
            ogr_g_get_point_count: lib.symbol(c"OGR_G_GetPointCount")?,
            ogr_g_get_x: lib.symbol(c"OGR_G_GetX")?,
            ogr_g_get_y: lib.symbol(c"OGR_G_GetY")?,
            ogr_g_get_z: lib.symbol(c"OGR_G_GetZ")?,
            ogr_g_get_geometry_type: lib.symbol(c"OGR_G_GetGeometryType")?,
            ogr_g_get_geometry_name: lib.symbol(c"OGR_G_GetGeometryName")?,
            ogr_g_export_to_wkt: lib.symbol(c"OGR_G_ExportToWkt")?,
            ogr_g_transform: lib.symbol(c"OGR_G_Transform")?,

            gdal_get_raster_scale: OnceLock::new(),
            gdal_set_raster_scale: OnceLock::new(),
            gdal_get_raster_offset: OnceLock::new(),
            gdal_set_raster_offset: OnceLock::new(),
            gdal_get_raster_unit_type: OnceLock::new(),
            gdal_set_raster_unit_type: OnceLock::new(),
            gdal_contour_generate: OnceLock::new(),
        }
    };

    let proj_data_c =
        path_to_cstring(&api.layout.proj_data_dir).map_err(GdalNativeError::InvalidInput)?;
    let gdal_data_c =
        path_to_cstring(&api.layout.gdal_data_dir).map_err(GdalNativeError::InvalidInput)?;

    // SAFETY: Registers process-wide non-aborting error handler, sets PROJ_DATA/GDAL_DATA,
    // and registers all built-in GDAL/OGR drivers once under `INIT_LOCK`.
    unsafe {
        let _ = (api.cpl_set_error_handler)(Some(non_aborting_error_handler));
        (api.cpl_set_config_option)(c"PROJ_DATA".as_ptr(), proj_data_c.as_ptr());
        (api.cpl_set_config_option)(c"GDAL_DATA".as_ptr(), gdal_data_c.as_ptr());
        (api.gdal_all_register)();
    }

    Ok(api)
}

/// Owned RAII handle to a `GDALDatasetH` (`!Sync`).
pub struct GdalDataset {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _not_sync: PhantomData<*mut ()>,
}

impl GdalDataset {
    /// Returns `(width, height)` in pixels.
    pub fn raster_size(&self) -> (i32, i32) {
        // SAFETY: `self.raw` is a valid `GDALDatasetH`.
        unsafe {
            (
                (self.api.gdal_get_raster_x_size)(self.raw.as_ptr()),
                (self.api.gdal_get_raster_y_size)(self.raw.as_ptr()),
            )
        }
    }

    /// Every file the dataset is read from: the one that was opened and any
    /// companion such as a world file, `.aux.xml` or overview.
    pub fn file_list(&self) -> Result<Vec<PathBuf>, GdalNativeError> {
        // SAFETY: `self.raw` is a valid `GDALDatasetH`. The result is null or
        // a null-terminated string list that the caller owns.
        let list = unsafe { (self.api.gdal_get_file_list)(self.raw.as_ptr()) };
        let mut files = Vec::new();
        let mut valid = true;
        let mut next = list;
        // SAFETY: the list ends with a null entry, and every other entry is a
        // NUL-terminated string that lives until `CSLDestroy`.
        unsafe {
            while !next.is_null() && !(*next).is_null() {
                match std::ffi::CStr::from_ptr(*next).to_str() {
                    Ok(name) => files.push(PathBuf::from(name)),
                    Err(_) => valid = false,
                }
                next = next.add(1);
            }
            (self.api.csl_destroy)(list);
        }
        if valid {
            Ok(files)
        } else {
            Err(GdalNativeError::InvalidInput(
                "dataset file name is not valid UTF-8".into(),
            ))
        }
    }

    /// Returns the number of raster bands in this dataset.
    pub fn raster_count(&self) -> i32 {
        // SAFETY: `self.raw` is a valid `GDALDatasetH`.
        unsafe { (self.api.gdal_get_raster_count)(self.raw.as_ptr()) }
    }

    /// Returns a borrowed `GdalRasterBand<'_>` for 1-based `band_index` (never closed separately).
    pub fn band(&self, band_index: i32) -> Result<GdalRasterBand<'_>, GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is valid; returned band handle is owned by the dataset.
        let ptr = unsafe { (self.api.gdal_get_raster_band)(self.raw.as_ptr(), band_index) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALGetRasterBand",
                format!("band {band_index} out of range"),
            )
        })?;
        Ok(GdalRasterBand {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    /// Reads the 6-element affine geotransform `[origin_x, px_w, rot_x, origin_y, rot_y, px_h]`.
    pub fn geo_transform(&self) -> Result<[f64; 6], GdalNativeError> {
        let mut gt = [0.0_f64; 6];
        clear_cpl_errors(self.api);
        // SAFETY: `gt` has space for 6 `f64` values.
        let rc = unsafe { (self.api.gdal_get_geo_transform)(self.raw.as_ptr(), gt.as_mut_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALGetGeoTransform",
                "dataset has no geotransform".to_string(),
            ));
        }
        Ok(gt)
    }

    /// Sets the 6-element affine geotransform on this dataset.
    pub fn set_geo_transform(&mut self, gt: &[f64; 6]) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `gt` points to 6 `f64` values.
        let rc = unsafe { (self.api.gdal_set_geo_transform)(self.raw.as_ptr(), gt.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetGeoTransform",
                "failed to set geotransform".to_string(),
            ));
        }
        Ok(())
    }

    /// Returns the dataset's WKT projection string (`GDALGetProjectionRef`).
    pub fn projection_wkt(&self) -> String {
        // SAFETY: `self.raw` is valid and `GDALGetProjectionRef` returns dataset-owned string.
        let ptr = unsafe { (self.api.gdal_get_projection_ref)(self.raw.as_ptr()) };
        cstr_lossy(ptr)
    }

    /// Sets the dataset projection from a WKT string (`GDALSetProjection`).
    pub fn set_projection_wkt(&mut self, wkt: &str) -> Result<(), GdalNativeError> {
        let wkt_c = to_cstring("wkt", wkt)?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` and `wkt_c` are valid.
        let rc = unsafe { (self.api.gdal_set_projection)(self.raw.as_ptr(), wkt_c.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetProjection",
                "failed to set projection WKT".to_string(),
            ));
        }
        Ok(())
    }

    /// Returns a cloned owned `GdalSpatialRef` from `GDALGetSpatialRef`, if present.
    pub fn spatial_ref(&self) -> Option<GdalSpatialRef> {
        // SAFETY: `GDALGetSpatialRef` returns a borrowed handle owned by the dataset.
        let borrowed = unsafe { (self.api.gdal_get_spatial_ref)(self.raw.as_ptr()) };
        clone_srs(self.api, borrowed)
    }

    /// Assigns `srs` to this dataset via `GDALSetSpatialRef`.
    pub fn set_spatial_ref(&mut self, srs: &GdalSpatialRef) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: Both `self.raw` and `srs.raw` are valid handles.
        let rc = unsafe { (self.api.gdal_set_spatial_ref)(self.raw.as_ptr(), srs.raw.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetSpatialRef",
                "failed to set spatial ref".to_string(),
            ));
        }
        Ok(())
    }

    /// Flushes cached blocks/headers to disk (`GDALFlushCache`).
    pub fn flush_cache(&mut self) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALDatasetH`.
        let rc = unsafe { (self.api.gdal_flush_cache)(self.raw.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALFlushCache",
                "failed to flush cache".to_string(),
            ));
        }
        Ok(())
    }

    /// Reprojects/warps this dataset to `dest_path` using `GDALWarp` CLI-style options.
    pub fn warp_to_file(
        &self,
        dest_path: &Path,
        args: &[&str],
    ) -> Result<GdalDataset, GdalNativeError> {
        let dest_c = path_to_cstring(dest_path).map_err(GdalNativeError::InvalidInput)?;
        let argv = CStringList::from_slice(args)?;

        clear_cpl_errors(self.api);
        // SAFETY: `argv` is a valid NULL-terminated array of NUL-terminated C strings.
        let opts_ptr =
            unsafe { (self.api.gdal_warp_app_options_new)(argv.as_mut_ptr(), null_mut()) };
        let opts_raw = NonNull::new(opts_ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALWarpAppOptionsNew",
                "failed to parse GDALWarp options".to_string(),
            )
        })?;
        let _opts_guard = WarpOptionsGuard {
            raw: opts_raw,
            api: self.api,
        };
        // SAFETY: `opts_raw` is valid.
        unsafe {
            (self.api.gdal_warp_app_options_set_quiet)(opts_raw.as_ptr(), 1);
        }

        let mut src_handle = self.raw.as_ptr();
        let mut usage_error: c_int = 0;
        // SAFETY: `dest_c`, `src_handle`, `opts_raw`, and `usage_error` are valid.
        let warped_ptr = unsafe {
            (self.api.gdal_warp)(
                dest_c.as_ptr(),
                null_mut(),
                1,
                &mut src_handle,
                opts_raw.as_ptr(),
                &mut usage_error,
            )
        };
        let raw = NonNull::new(warped_ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALWarp",
                format!(
                    "warp to {} failed (usage_error={usage_error})",
                    dest_path.display()
                ),
            )
        })?;
        Ok(GdalDataset {
            raw,
            api: self.api,
            _not_sync: PhantomData,
        })
    }

    /// Writes `dem` into `band_index` (1-based) along with its geotransform and `NODATA` value.
    pub fn write_dem_grid(
        &mut self,
        band_index: i32,
        dem: &DemGrid,
    ) -> Result<(), GdalNativeError> {
        let expected = dem
            .ncols
            .checked_mul(dem.nrows)
            .ok_or_else(|| GdalNativeError::InvalidInput("DEM dimensions overflow".into()))?;
        if dem.data.len() != expected {
            return Err(GdalNativeError::InvalidInput(format!(
                "DEM data length {} != {}x{}",
                dem.data.len(),
                dem.ncols,
                dem.nrows
            )));
        }
        let gt = dem_grid_geo_transform(dem);
        self.set_geo_transform(&gt)?;
        let mut band = self.band(band_index)?;
        band.set_nodata_value(dem.nodata)?;
        let w = i32::try_from(dem.ncols)
            .map_err(|_| GdalNativeError::InvalidInput("DEM ncols exceeds i32".into()))?;
        let h = i32::try_from(dem.nrows)
            .map_err(|_| GdalNativeError::InvalidInput("DEM nrows exceeds i32".into()))?;
        band.write_f64(0, 0, w, h, &dem.data)?;
        Ok(())
    }

    /// Returns the number of OGR vector layers in this dataset.
    pub fn layer_count(&self) -> i32 {
        // SAFETY: `self.raw` is a valid `GDALDatasetH`.
        unsafe { (self.api.gdal_dataset_get_layer_count)(self.raw.as_ptr()) }
    }

    /// Returns a borrowed OGR vector layer by 0-based index.
    pub fn layer(&self, index: i32) -> Result<GdalLayer<'_>, GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is valid; returned layer is owned by dataset.
        let ptr = unsafe { (self.api.gdal_dataset_get_layer)(self.raw.as_ptr(), index) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALDatasetGetLayer",
                format!("layer index {index} out of range"),
            )
        })?;
        Ok(GdalLayer {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    /// Returns a borrowed OGR vector layer by name.
    pub fn layer_by_name(&self, name: &str) -> Result<GdalLayer<'_>, GdalNativeError> {
        let name_c = to_cstring("layer_name", name)?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` and `name_c` are valid.
        let ptr = unsafe {
            (self.api.gdal_dataset_get_layer_by_name)(self.raw.as_ptr(), name_c.as_ptr())
        };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALDatasetGetLayerByName",
                format!("layer `{name}` not found"),
            )
        })?;
        Ok(GdalLayer {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    /// Creates a new OGR vector layer inside this dataset.
    pub fn create_layer(
        &mut self,
        name: &str,
        srs: Option<&GdalSpatialRef>,
        geom_type: OgrWkbGeometryType,
        options: &[&str],
    ) -> Result<GdalLayer<'_>, GdalNativeError> {
        let name_c = to_cstring("layer_name", name)?;
        let opt_list = CStringList::from_slice(options)?;
        let srs_ptr = srs.map_or(null_mut(), |s| s.raw.as_ptr());
        clear_cpl_errors(self.api);
        // SAFETY: All pointers are valid; returned layer is owned by dataset.
        let ptr = unsafe {
            (self.api.gdal_dataset_create_layer)(
                self.raw.as_ptr(),
                name_c.as_ptr(),
                srs_ptr,
                geom_type as c_int,
                opt_list.as_const_ptr(),
            )
        };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "GDALDatasetCreateLayer",
                format!("failed to create layer `{name}`"),
            )
        })?;
        Ok(GdalLayer {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    /// Explicitly closes and flushes the dataset, returning any GDAL close error.
    pub fn close(self) -> Result<(), GdalNativeError> {
        let me = ManuallyDrop::new(self);
        clear_cpl_errors(me.api);
        // SAFETY: `me.raw` is valid and `ManuallyDrop` prevents `Drop::drop` double-close.
        let rc = unsafe { (me.api.gdal_close)(me.raw.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                me.api,
                "GDALClose",
                "failed to close dataset cleanly".to_string(),
            ));
        }
        Ok(())
    }
}

impl Drop for GdalDataset {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was opened/created via GDAL and has not been closed yet.
        unsafe {
            let _ = (self.api.gdal_close)(self.raw.as_ptr());
        }
    }
}

struct WarpOptionsGuard {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
}

impl Drop for WarpOptionsGuard {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was allocated by `GDALWarpAppOptionsNew`.
        unsafe {
            (self.api.gdal_warp_app_options_free)(self.raw.as_ptr());
        }
    }
}

/// Borrowed raster band handle (`GDALRasterBandH`), never closed separately from its `GdalDataset`.
pub struct GdalRasterBand<'ds> {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _ds: PhantomData<&'ds GdalDataset>,
}

impl<'ds> GdalRasterBand<'ds> {
    pub fn x_size(&self) -> i32 {
        // SAFETY: `self.raw` is a valid borrowed `GDALRasterBandH` tied to `&'ds GdalDataset`.
        unsafe { (self.api.gdal_get_raster_band_x_size)(self.raw.as_ptr()) }
    }

    pub fn y_size(&self) -> i32 {
        // SAFETY: `self.raw` is a valid borrowed `GDALRasterBandH` tied to `&'ds GdalDataset`.
        unsafe { (self.api.gdal_get_raster_band_y_size)(self.raw.as_ptr()) }
    }

    pub fn data_type(&self) -> GdalDataType {
        // SAFETY: `self.raw` is a valid borrowed `GDALRasterBandH` tied to `&'ds GdalDataset`.
        GdalDataType::from_raw(unsafe { (self.api.gdal_get_raster_data_type)(self.raw.as_ptr()) })
    }

    pub fn nodata_value(&self) -> Option<f64> {
        let mut has_nodata: c_int = 0;
        // SAFETY: `has_nodata` is a valid out-parameter.
        let v =
            unsafe { (self.api.gdal_get_raster_nodata_value)(self.raw.as_ptr(), &mut has_nodata) };
        if has_nodata != 0 { Some(v) } else { None }
    }

    pub fn set_nodata_value(&mut self, nodata: f64) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALRasterBandH`.
        let rc = unsafe { (self.api.gdal_set_raster_nodata_value)(self.raw.as_ptr(), nodata) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetRasterNoDataValue",
                format!("failed to set nodata {nodata}"),
            ));
        }
        Ok(())
    }

    /// Reads the band's explicit raster value scale (`GDALGetRasterScale`), resolving the symbol lazily.
    ///
    /// Returns `Ok(None)` when the band has no explicit scale (`pbSuccess == 0`), or `Ok(Some(v))`
    /// when a scale value is stored (`pbSuccess != 0`).
    pub fn scale(&self) -> Result<Option<f64>, GdalNativeError> {
        let get_scale = self.api.get_raster_scale_fn()?;
        let mut has_scale: c_int = 0;
        // SAFETY: `self.raw` is a valid `GDALRasterBandH` and `has_scale` is a valid out-parameter.
        let v = unsafe { get_scale(self.raw.as_ptr(), &mut has_scale) };
        Ok((has_scale != 0).then_some(v))
    }

    /// Sets the band's raster value scale (`GDALSetRasterScale`), resolving the symbol lazily.
    pub fn set_scale(&mut self, scale: f64) -> Result<(), GdalNativeError> {
        let set_scale = self.api.set_raster_scale_fn()?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALRasterBandH`.
        let rc = unsafe { set_scale(self.raw.as_ptr(), scale) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetRasterScale",
                format!("failed to set scale {scale}"),
            ));
        }
        Ok(())
    }

    /// Reads the band's explicit raster value offset (`GDALGetRasterOffset`), resolving the symbol lazily.
    ///
    /// Returns `Ok(None)` when the band has no explicit offset (`pbSuccess == 0`), or `Ok(Some(v))`
    /// when an offset value is stored (`pbSuccess != 0`).
    pub fn offset(&self) -> Result<Option<f64>, GdalNativeError> {
        let get_offset = self.api.get_raster_offset_fn()?;
        let mut has_offset: c_int = 0;
        // SAFETY: `self.raw` is a valid `GDALRasterBandH` and `has_offset` is a valid out-parameter.
        let v = unsafe { get_offset(self.raw.as_ptr(), &mut has_offset) };
        Ok((has_offset != 0).then_some(v))
    }

    /// Sets the band's raster value offset (`GDALSetRasterOffset`), resolving the symbol lazily.
    pub fn set_offset(&mut self, offset: f64) -> Result<(), GdalNativeError> {
        let set_offset = self.api.set_raster_offset_fn()?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALRasterBandH`.
        let rc = unsafe { set_offset(self.raw.as_ptr(), offset) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetRasterOffset",
                format!("failed to set offset {offset}"),
            ));
        }
        Ok(())
    }

    /// Reads the band's declared unit type (`GDALGetRasterUnitType`), resolving the symbol lazily.
    ///
    /// Returns `Ok(None)` when GDAL returns a null pointer or empty string `""`, or `Ok(Some(s))`
    /// for a non-empty unit string. The C string is owned by GDAL and is never freed.
    pub fn unit_type(&self) -> Result<Option<String>, GdalNativeError> {
        let get_unit_type = self.api.get_raster_unit_type_fn()?;
        // SAFETY: `self.raw` is a valid `GDALRasterBandH`; returned `const char*` is owned by GDAL.
        let ptr = unsafe { get_unit_type(self.raw.as_ptr()) };
        if ptr.is_null() {
            return Ok(None);
        }
        let unit = cstr_lossy(ptr);
        Ok((!unit.is_empty()).then_some(unit))
    }

    /// Sets the band's declared unit type (`GDALSetRasterUnitType`), resolving the symbol lazily.
    ///
    /// An empty string `""` is permitted to clear the unit type per GDAL's C API contract.
    pub fn set_unit_type(&mut self, unit_type: &str) -> Result<(), GdalNativeError> {
        let set_unit_type = self.api.set_raster_unit_type_fn()?;
        let unit_c = CString::new(unit_type).map_err(|_| {
            GdalNativeError::InvalidInput("unit_type contains interior NUL byte".into())
        })?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALRasterBandH` and `unit_c` is NUL-terminated.
        let rc = unsafe { set_unit_type(self.raw.as_ptr(), unit_c.as_ptr()) };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALSetRasterUnitType",
                format!("failed to set unit type `{unit_type}`"),
            ));
        }
        Ok(())
    }

    /// Reads a window into an `i16` buffer via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn read_i16(
        &self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        buf_x: i32,
        buf_y: i32,
    ) -> Result<Vec<i16>, GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, buf_x, buf_y)?;
        let mut buf = vec![0_i16; len];
        self.raster_io_raw(
            GF_READ,
            x_off,
            y_off,
            x_size,
            y_size,
            buf.as_mut_ptr().cast::<c_void>(),
            buf_x,
            buf_y,
            GdalDataType::Int16,
        )?;
        Ok(buf)
    }

    /// Writes an `i16` buffer to a raster window via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn write_i16(
        &mut self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        data: &[i16],
    ) -> Result<(), GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, x_size, y_size)?;
        if data.len() != len {
            return Err(GdalNativeError::InvalidInput(format!(
                "write_i16 buffer length {} != expected {len}",
                data.len()
            )));
        }
        self.raster_io_raw(
            GF_WRITE,
            x_off,
            y_off,
            x_size,
            y_size,
            data.as_ptr().cast::<c_void>().cast_mut(),
            x_size,
            y_size,
            GdalDataType::Int16,
        )
    }

    /// Reads a window into an `f32` buffer via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn read_f32(
        &self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        buf_x: i32,
        buf_y: i32,
    ) -> Result<Vec<f32>, GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, buf_x, buf_y)?;
        let mut buf = vec![0.0_f32; len];
        self.raster_io_raw(
            GF_READ,
            x_off,
            y_off,
            x_size,
            y_size,
            buf.as_mut_ptr().cast::<c_void>(),
            buf_x,
            buf_y,
            GdalDataType::Float32,
        )?;
        Ok(buf)
    }

    /// Writes an `f32` buffer to a raster window via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn write_f32(
        &mut self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        data: &[f32],
    ) -> Result<(), GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, x_size, y_size)?;
        if data.len() != len {
            return Err(GdalNativeError::InvalidInput(format!(
                "write_f32 buffer length {} != expected {len}",
                data.len()
            )));
        }
        self.raster_io_raw(
            GF_WRITE,
            x_off,
            y_off,
            x_size,
            y_size,
            data.as_ptr().cast::<c_void>().cast_mut(),
            x_size,
            y_size,
            GdalDataType::Float32,
        )
    }

    /// Reads a window into an `f64` buffer via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn read_f64(
        &self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        buf_x: i32,
        buf_y: i32,
    ) -> Result<Vec<f64>, GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, buf_x, buf_y)?;
        let mut buf = vec![0.0_f64; len];
        self.raster_io_raw(
            GF_READ,
            x_off,
            y_off,
            x_size,
            y_size,
            buf.as_mut_ptr().cast::<c_void>(),
            buf_x,
            buf_y,
            GdalDataType::Float64,
        )?;
        Ok(buf)
    }

    /// Writes an `f64` buffer to a raster window via `GDALRasterIO` (`CPL_STDCALL`).
    pub fn write_f64(
        &mut self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        data: &[f64],
    ) -> Result<(), GdalNativeError> {
        let len = self.validate_window(x_off, y_off, x_size, y_size, x_size, y_size)?;
        if data.len() != len {
            return Err(GdalNativeError::InvalidInput(format!(
                "write_f64 buffer length {} != expected {len}",
                data.len()
            )));
        }
        self.raster_io_raw(
            GF_WRITE,
            x_off,
            y_off,
            x_size,
            y_size,
            data.as_ptr().cast::<c_void>().cast_mut(),
            x_size,
            y_size,
            GdalDataType::Float64,
        )
    }

    /// Generates elevation contours from this raster band into `layer` via `GDALContourGenerate`,
    /// resolving the symbol lazily on first use.
    ///
    /// When `fixed_levels` is empty, `interval` must be finite and strictly positive and `base`
    /// must be finite. When `fixed_levels` is non-empty, all fixed levels must be finite and
    /// `interval` / `base` must be finite (`interval >= 0.0`). `id_field` and `elev_field` are
    /// 0-based OGR field indices on `layer` (`None` passes `-1` to omit writing that attribute).
    #[allow(clippy::too_many_arguments)]
    pub fn generate_contours(
        &self,
        interval: f64,
        base: f64,
        fixed_levels: &[f64],
        nodata: Option<f64>,
        layer: &mut GdalLayer<'_>,
        id_field: Option<i32>,
        elev_field: Option<i32>,
    ) -> Result<(), GdalNativeError> {
        if !base.is_finite() {
            return Err(GdalNativeError::InvalidInput(format!(
                "contour base must be finite, got {base}"
            )));
        }
        if fixed_levels.is_empty() {
            if !interval.is_finite() || interval <= 0.0 {
                return Err(GdalNativeError::InvalidInput(format!(
                    "contour interval must be finite and positive, got {interval}"
                )));
            }
        } else {
            if !interval.is_finite() || interval < 0.0 {
                return Err(GdalNativeError::InvalidInput(format!(
                    "contour interval must be finite and non-negative when fixed_levels is set, got {interval}"
                )));
            }
            for &lvl in fixed_levels {
                if !lvl.is_finite() {
                    return Err(GdalNativeError::InvalidInput(format!(
                        "contour fixed level must be finite, got {lvl}"
                    )));
                }
            }
        }
        let (use_nodata, nodata_val) = match nodata {
            Some(nd) => {
                if !nd.is_finite() {
                    return Err(GdalNativeError::InvalidInput(format!(
                        "contour nodata value must be finite, got {nd}"
                    )));
                }
                (1_i32, nd)
            }
            None => (0_i32, 0.0_f64),
        };
        let id_idx = match id_field {
            Some(idx) if idx < 0 => {
                return Err(GdalNativeError::InvalidInput(format!(
                    "contour id_field index must be non-negative, got {idx}"
                )));
            }
            Some(idx) => idx,
            None => -1,
        };
        let elev_idx = match elev_field {
            Some(idx) if idx < 0 => {
                return Err(GdalNativeError::InvalidInput(format!(
                    "contour elev_field index must be non-negative, got {idx}"
                )));
            }
            Some(idx) => idx,
            None => -1,
        };
        let fixed_count = c_int::try_from(fixed_levels.len()).map_err(|_| {
            GdalNativeError::InvalidInput("contour fixed_levels length exceeds c_int".into())
        })?;
        let mut fixed_buf: Vec<f64> = fixed_levels.to_vec();
        let fixed_ptr = if fixed_buf.is_empty() {
            null_mut()
        } else {
            fixed_buf.as_mut_ptr()
        };

        let contour_generate = self.api.contour_generate_fn()?;
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is a valid `GDALRasterBandH`, `layer.raw` is a valid `OGRLayerH`,
        // `fixed_ptr` is either null (when `fixed_count == 0`) or points to `fixed_count` valid
        // `f64` values, and `pfnProgress` / `pProgressArg` are null.
        let rc = unsafe {
            contour_generate(
                self.raw.as_ptr(),
                interval,
                base,
                fixed_count,
                fixed_ptr,
                use_nodata,
                nodata_val,
                layer.raw.as_ptr(),
                id_idx,
                elev_idx,
                None,
                null_mut(),
            )
        };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALContourGenerate",
                format!("contour generation failed (interval={interval}, base={base})"),
            ));
        }
        Ok(())
    }

    /// Bridges this raster band + `geo_transform` into `gis_core::raster::DemGrid`.
    pub fn to_dem_grid(&self, geo_transform: &[f64; 6]) -> Result<DemGrid, GdalNativeError> {
        let cols_i32 = self.x_size();
        let rows_i32 = self.y_size();
        if cols_i32 <= 0 || rows_i32 <= 0 {
            return Err(GdalNativeError::InvalidInput(format!(
                "raster band must be non-empty (got {cols_i32}x{rows_i32})"
            )));
        }
        if geo_transform[2].abs() > 1e-12 || geo_transform[4].abs() > 1e-12 {
            return Err(GdalNativeError::InvalidInput(
                "rotated geotransforms cannot be represented directly in DemGrid".to_string(),
            ));
        }
        let px_w = geo_transform[1];
        let px_h = geo_transform[5];
        if px_w <= 0.0 || px_h >= 0.0 {
            return Err(GdalNativeError::InvalidInput(format!(
                "DemGrid requires north-up positive pixel width and negative pixel height (got px_w={px_w}, px_h={px_h})"
            )));
        }
        // Allow small sub-percent tolerance from reprojected grids, using average cellsize if square.
        let cellsize = if ((px_w + px_h) / px_w).abs() < 1e-4 {
            px_w
        } else {
            return Err(GdalNativeError::InvalidInput(format!(
                "DemGrid requires square pixels (got px_w={px_w}, px_h={px_h})"
            )));
        };

        let data = self.read_f64(0, 0, cols_i32, rows_i32, cols_i32, rows_i32)?;
        let nodata = self.nodata_value().unwrap_or(-9999.0);
        let ncols = cols_i32 as usize;
        let nrows = rows_i32 as usize;
        let xllcorner = geo_transform[0];
        let yllcorner = geo_transform[3] + (nrows as f64) * px_h;

        Ok(DemGrid {
            ncols,
            nrows,
            xllcorner,
            yllcorner,
            cellsize,
            nodata,
            data,
        })
    }

    fn validate_window(
        &self,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        buf_x: i32,
        buf_y: i32,
    ) -> Result<usize, GdalNativeError> {
        let band_w = self.x_size();
        let band_h = self.y_size();
        if x_off < 0
            || y_off < 0
            || x_size <= 0
            || y_size <= 0
            || buf_x <= 0
            || buf_y <= 0
            || x_off.saturating_add(x_size) > band_w
            || y_off.saturating_add(y_size) > band_h
        {
            return Err(GdalNativeError::InvalidInput(format!(
                "raster IO window ({x_off},{y_off} {x_size}x{y_size}) out of bounds for {band_w}x{band_h}"
            )));
        }
        (buf_x as usize)
            .checked_mul(buf_y as usize)
            .ok_or_else(|| GdalNativeError::InvalidInput("buffer size overflow".into()))
    }

    #[allow(clippy::too_many_arguments)]
    fn raster_io_raw(
        &self,
        rw_flag: c_int,
        x_off: i32,
        y_off: i32,
        x_size: i32,
        y_size: i32,
        buf: *mut c_void,
        buf_x: i32,
        buf_y: i32,
        buf_type: GdalDataType,
    ) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: Window bounds and buffer capacity were validated by `validate_window`.
        let rc = unsafe {
            (self.api.gdal_raster_io)(
                self.raw.as_ptr(),
                rw_flag,
                x_off,
                y_off,
                x_size,
                y_size,
                buf,
                buf_x,
                buf_y,
                buf_type as c_int,
                0,
                0,
            )
        };
        if rc != CE_NONE {
            return Err(take_cpl_error(
                self.api,
                "GDALRasterIO",
                "raster IO failed".to_string(),
            ));
        }
        Ok(())
    }
}

/// Computes GDAL's 6-element north-up geotransform for a `DemGrid`.
pub fn dem_grid_geo_transform(dem: &DemGrid) -> [f64; 6] {
    [
        dem.xllcorner,
        dem.cellsize,
        0.0,
        dem.yllcorner + (dem.nrows as f64) * dem.cellsize,
        0.0,
        -dem.cellsize,
    ]
}

/// Maps a `DemGrid` cell `(col, row)` to `foundation::vec::DVec3(x_center, y_center, elevation_m)`.
pub fn dem_cell_dvec3(dem: &DemGrid, col: usize, row: usize) -> Option<DVec3> {
    let elev_m = dem.elev_at(col, row)?;
    let x = dem.xllcorner + (col as f64 + 0.5) * dem.cellsize;
    let y = dem.yllcorner + ((dem.nrows - 1 - row) as f64 + 0.5) * dem.cellsize;
    Some(DVec3::new(x, y, elev_m))
}

/// Owned RAII wrapper around `OGRSpatialReferenceH` (`!Sync`), normalized to `OAMS_TRADITIONAL_GIS_ORDER`.
pub struct GdalSpatialRef {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _not_sync: PhantomData<*mut ()>,
}

impl GdalSpatialRef {
    /// Exports this spatial reference to WKT (`OSRExportToWkt` + `VSIFree`).
    pub fn to_wkt(&self) -> Result<String, GdalNativeError> {
        let mut out_ptr: *mut c_char = null_mut();
        clear_cpl_errors(self.api);
        // SAFETY: `self.raw` is valid; `out_ptr` is allocated by GDAL and freed via `VSIFree`.
        let rc = unsafe { (self.api.osr_export_to_wkt)(self.raw.as_ptr(), &mut out_ptr) };
        if rc != OGRERR_NONE || out_ptr.is_null() {
            if !out_ptr.is_null() {
                // SAFETY: `out_ptr` was allocated by GDAL's `OSRExportToWkt` and must be freed via `VSIFree`.
                unsafe { (self.api.vsi_free)(out_ptr.cast::<c_void>()) };
            }
            return Err(take_cpl_error(
                self.api,
                "OSRExportToWkt",
                format!("WKT export failed (ogr_err={rc})"),
            ));
        }
        let s = cstr_lossy(out_ptr);
        // SAFETY: `out_ptr` was allocated by GDAL's `OSRExportToWkt`.
        unsafe {
            (self.api.vsi_free)(out_ptr.cast::<c_void>());
        }
        Ok(s)
    }

    /// Returns the authority name (e.g. `"EPSG"`) for `target_key` (or root if `None`).
    pub fn authority_name(&self, target_key: Option<&str>) -> Option<String> {
        let key_c = target_key.and_then(|k| CString::new(k).ok());
        let key_ptr = key_c.as_ref().map_or(null(), |c| c.as_ptr());
        // SAFETY: `self.raw` is valid; returned string is owned by the SRS handle.
        let ptr = unsafe { (self.api.osr_get_authority_name)(self.raw.as_ptr(), key_ptr) };
        if ptr.is_null() {
            None
        } else {
            Some(cstr_lossy(ptr))
        }
    }

    /// Returns the authority code (e.g. `"4326"`, `"32618"`) for `target_key` (or root if `None`).
    pub fn authority_code(&self, target_key: Option<&str>) -> Option<String> {
        let key_c = target_key.and_then(|k| CString::new(k).ok());
        let key_ptr = key_c.as_ref().map_or(null(), |c| c.as_ptr());
        // SAFETY: `self.raw` is valid; returned string is owned by the SRS handle.
        let ptr = unsafe { (self.api.osr_get_authority_code)(self.raw.as_ptr(), key_ptr) };
        if ptr.is_null() {
            None
        } else {
            Some(cstr_lossy(ptr))
        }
    }

    /// Resolves `(authority_name, authority_code)` (e.g. `("EPSG", "32610")`) from root, `PROJCS`, or `GEOGCS`.
    pub fn authority_pair(&self) -> Option<(String, String)> {
        let keys: [Option<&str>; 3] = if self.is_projected() {
            [None, Some("PROJCS"), Some("GEOGCS")]
        } else {
            [None, Some("GEOGCS"), Some("PROJCS")]
        };
        for key in keys {
            if let (Some(auth), Some(code)) = (self.authority_name(key), self.authority_code(key))
                && !auth.is_empty()
                && !code.is_empty()
            {
                return Some((auth, code));
            }
        }
        None
    }

    /// Returns true if this CRS is geographic (`OSRIsGeographic`).
    pub fn is_geographic(&self) -> bool {
        // SAFETY: `self.raw` is a valid `OGRSpatialReferenceH`.
        unsafe { (self.api.osr_is_geographic)(self.raw.as_ptr()) != 0 }
    }

    /// Returns true if this CRS is projected (`OSRIsProjected`).
    pub fn is_projected(&self) -> bool {
        // SAFETY: `self.raw` is a valid `OGRSpatialReferenceH`.
        unsafe { (self.api.osr_is_projected)(self.raw.as_ptr()) != 0 }
    }

    /// Checks whether two spatial references represent the same CRS (`OSRIsSame`).
    pub fn is_same(&self, other: &Self) -> bool {
        // SAFETY: Both `OGRSpatialReferenceH` handles are valid.
        unsafe { (self.api.osr_is_same)(self.raw.as_ptr(), other.raw.as_ptr()) != 0 }
    }
}

impl Drop for GdalSpatialRef {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this `GdalSpatialRef`.
        unsafe {
            (self.api.osr_destroy_spatial_reference)(self.raw.as_ptr());
        }
    }
}

/// Owned RAII wrapper around `OGRCoordinateTransformationH` (`!Sync`).
pub struct GdalCoordTransform {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _not_sync: PhantomData<*mut ()>,
}

impl Drop for GdalCoordTransform {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `OCTNewCoordinateTransformation`.
        unsafe {
            (self.api.oct_destroy_coordinate_transformation)(self.raw.as_ptr());
        }
    }
}

/// Owned RAII wrapper around `OGRGeometryH` (`!Sync`).
pub struct GdalGeometry {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _not_sync: PhantomData<*mut ()>,
}

impl GdalGeometry {
    /// Creates a 2D `wkbPoint` geometry.
    pub fn point_2d(rt: GdalRuntime, x: f64, y: f64) -> Result<Self, GdalNativeError> {
        let mut geom = rt.create_geometry(OgrWkbGeometryType::Point)?;
        geom.add_point_2d(x, y)?;
        Ok(geom)
    }

    /// Creates a 3D `wkbPoint25D` geometry from `DVec3`.
    pub fn point_3d(rt: GdalRuntime, p: DVec3) -> Result<Self, GdalNativeError> {
        let mut geom = rt.create_geometry(OgrWkbGeometryType::Point25D)?;
        geom.add_point_3d(p.x, p.y, p.z)?;
        Ok(geom)
    }

    /// Creates a 2D `wkbLineString` geometry from vertices.
    pub fn linestring_2d(rt: GdalRuntime, pts: &[(f64, f64)]) -> Result<Self, GdalNativeError> {
        let mut geom = rt.create_geometry(OgrWkbGeometryType::LineString)?;
        for &(x, y) in pts {
            geom.add_point_2d(x, y)?;
        }
        Ok(geom)
    }

    /// Creates a 2D `wkbPolygon` geometry from an exterior ring of `(x, y)` coordinates.
    pub fn polygon_2d(rt: GdalRuntime, ring_pts: &[(f64, f64)]) -> Result<Self, GdalNativeError> {
        Self::polygon_2d_with_holes(rt, ring_pts, &[] as &[&[(f64, f64)]])
    }

    /// Creates a 2D `wkbPolygon` geometry from an exterior ring and zero or more interior hole rings.
    pub fn polygon_2d_with_holes<R: AsRef<[(f64, f64)]>>(
        rt: GdalRuntime,
        exterior: &[(f64, f64)],
        interiors: &[R],
    ) -> Result<Self, GdalNativeError> {
        let mut poly = rt.create_geometry(OgrWkbGeometryType::Polygon)?;
        let mut ext_ring = rt.create_geometry(OgrWkbGeometryType::LinearRing)?;
        for &(x, y) in exterior {
            ext_ring.add_point_2d(x, y)?;
        }
        poly.add_geometry(ext_ring)?;
        for hole in interiors {
            let mut hole_ring = rt.create_geometry(OgrWkbGeometryType::LinearRing)?;
            for &(x, y) in hole.as_ref() {
                hole_ring.add_point_2d(x, y)?;
            }
            poly.add_geometry(hole_ring)?;
        }
        Ok(poly)
    }

    /// Creates a 2D `wkbMultiPoint` geometry from `(x, y)` coordinates.
    pub fn multipoint_2d(rt: GdalRuntime, pts: &[(f64, f64)]) -> Result<Self, GdalNativeError> {
        let mut mp = rt.create_geometry(OgrWkbGeometryType::MultiPoint)?;
        for &(x, y) in pts {
            let pt = Self::point_2d(rt, x, y)?;
            mp.add_geometry(pt)?;
        }
        Ok(mp)
    }

    /// Creates a 2D `wkbMultiLineString` geometry from one or more coordinate sequences.
    pub fn multilinestring_2d<L: AsRef<[(f64, f64)]>>(
        rt: GdalRuntime,
        lines: &[L],
    ) -> Result<Self, GdalNativeError> {
        let mut mls = rt.create_geometry(OgrWkbGeometryType::MultiLineString)?;
        for line in lines {
            let ls = Self::linestring_2d(rt, line.as_ref())?;
            mls.add_geometry(ls)?;
        }
        Ok(mls)
    }

    /// Creates a 2D `wkbMultiPolygon` geometry from `(exterior, interiors)` polygon definitions.
    pub fn multipolygon_2d(
        rt: GdalRuntime,
        polygons: &[OgrPolygonRings2D],
    ) -> Result<Self, GdalNativeError> {
        let mut mp = rt.create_geometry(OgrWkbGeometryType::MultiPolygon)?;
        for (exterior, interiors) in polygons {
            let poly = Self::polygon_2d_with_holes(rt, exterior, interiors)?;
            mp.add_geometry(poly)?;
        }
        Ok(mp)
    }

    /// Builds an owned `GdalGeometry` from a structured [`OgrGeometry2D`].
    pub fn from_ogr_2d(rt: GdalRuntime, geom: &OgrGeometry2D) -> Result<Self, GdalNativeError> {
        match geom {
            OgrGeometry2D::Point((x, y)) => Self::point_2d(rt, *x, *y),
            OgrGeometry2D::LineString(pts) => Self::linestring_2d(rt, pts),
            OgrGeometry2D::Polygon {
                exterior,
                interiors,
            } => Self::polygon_2d_with_holes(rt, exterior, interiors),
            OgrGeometry2D::MultiPoint(pts) => Self::multipoint_2d(rt, pts),
            OgrGeometry2D::MultiLineString(lines) => Self::multilinestring_2d(rt, lines),
            OgrGeometry2D::MultiPolygon(polys) => Self::multipolygon_2d(rt, polys),
        }
    }

    /// Transfers ownership of `child` into this container geometry (`OGR_G_AddGeometryDirectly`).
    ///
    /// Suitable for adding `LinearRing`s to a `Polygon` or member geometries to a `MultiPoint`,
    /// `MultiLineString`, `MultiPolygon`, or `GeometryCollection`.
    ///
    /// Incompatible parent/child geometry types are rejected in Rust with
    /// [`GdalNativeError::InvalidInput`] before calling GDAL, allowing Rust to drop `child`
    /// cleanly without leaking. Once `OGR_G_AddGeometryDirectly` is invoked, GDAL takes ownership
    /// of `child` unconditionally (including destroying it on error), so Rust never drops `child`
    /// after the FFI call.
    pub fn add_geometry(&mut self, child: Self) -> Result<(), GdalNativeError> {
        let (parent_flat, parent_name) = self.flat_type_and_name();
        let (child_flat, child_name) = child.flat_type_and_name();
        let child_is_linear_ring = child_name.eq_ignore_ascii_case("LINEARRING");

        let compatible = match parent_flat {
            // Polygon (2D / 25D / Z / M / ZM) accepts only LinearRing children.
            // `OGRLinearRing` inherits `OGRLineString::getGeometryType()` (`wkbLineString`), so
            // `OGRPolygon::isRingCorrectType` distinguishes rings via `OGR_G_GetGeometryName`.
            3 => child_is_linear_ring,
            // MultiPoint accepts only Point children.
            4 => child_flat == 1,
            // MultiLineString accepts only non-ring LineString children.
            5 => child_flat == 2 && !child_is_linear_ring,
            // MultiPolygon accepts only Polygon children.
            6 => child_flat == 3,
            // GeometryCollection accepts standalone geometries (not LinearRing / Unknown / None).
            7 => !child_is_linear_ring && matches!(child_flat, 1..=17),
            // Non-container geometries (Point, LineString, LinearRing, Unknown, None, ...).
            _ => false,
        };

        if !compatible {
            // `child` is still owned by Rust and drops cleanly on return.
            return Err(GdalNativeError::InvalidInput(format!(
                "cannot add child geometry `{child_name}` (flat_type={child_flat}) to `{parent_name}` (flat_type={parent_flat})"
            )));
        }

        let child_owned = ManuallyDrop::new(child);
        clear_cpl_errors(self.api);
        // SAFETY: Both `self.raw` and `child_owned.raw` are distinct valid `OGRGeometryH` handles.
        // GDAL's `OGR_G_AddGeometryDirectly` takes ownership of `child_owned` unconditionally:
        // on success it attaches the child to `self`, and on failure it destroys `child_owned`
        // internally (`delete poNewSubGeom`), so Rust must never drop `child_owned` afterward.
        let rc = unsafe {
            (self.api.ogr_g_add_geometry_directly)(self.raw.as_ptr(), child_owned.raw.as_ptr())
        };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OGR_G_AddGeometryDirectly",
                format!("failed to attach child geometry (ogr_err={rc})"),
            ));
        }
        Ok(())
    }

    fn flat_type_and_name(&self) -> (u32, String) {
        // SAFETY: `self.raw` is a valid owned `OGRGeometryH`; `OGR_G_GetGeometryName` returns a
        // borrowed static C string (or null, handled by `cstr_lossy`).
        unsafe {
            let raw_ty = (self.api.ogr_g_get_geometry_type)(self.raw.as_ptr());
            let name = cstr_lossy((self.api.ogr_g_get_geometry_name)(self.raw.as_ptr()));
            (flatten_wkb_type(raw_ty), name)
        }
    }

    pub fn add_point_2d(&mut self, x: f64, y: f64) -> Result<(), GdalNativeError> {
        // SAFETY: `self.raw` is a valid `OGRGeometryH`.
        let rc = unsafe { (self.api.ogr_g_add_point_2d)(self.raw.as_ptr(), x, y) };
        if rc != OGRERR_NONE {
            return Err(GdalNativeError::GdalCall {
                op: "OGR_G_AddPoint_2D",
                code: rc,
                detail: format!("failed to add 2D point ({x}, {y})"),
            });
        }
        Ok(())
    }

    pub fn add_point_3d(&mut self, x: f64, y: f64, z: f64) -> Result<(), GdalNativeError> {
        // SAFETY: `self.raw` is a valid `OGRGeometryH`.
        let rc = unsafe { (self.api.ogr_g_add_point)(self.raw.as_ptr(), x, y, z) };
        if rc != OGRERR_NONE {
            return Err(GdalNativeError::GdalCall {
                op: "OGR_G_AddPoint",
                code: rc,
                detail: format!("failed to add 3D point ({x}, {y}, {z})"),
            });
        }
        Ok(())
    }

    /// Transforms this geometry in place via `OGR_G_Transform`.
    pub fn transform(&mut self, ct: &GdalCoordTransform) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: Both `self.raw` and `ct.raw` are valid handles.
        let rc = unsafe { (self.api.ogr_g_transform)(self.raw.as_ptr(), ct.raw.as_ptr()) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OGR_G_Transform",
                format!("geometry transformation failed (ogr_err={rc})"),
            ));
        }
        Ok(())
    }

    /// Exports this geometry to WKT (`OGR_G_ExportToWkt` + `VSIFree`).
    pub fn to_wkt(&self) -> Result<String, GdalNativeError> {
        export_geom_wkt(self.api, self.raw.as_ptr())
    }
}

impl Drop for GdalGeometry {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this `GdalGeometry`.
        unsafe {
            (self.api.ogr_g_destroy_geometry)(self.raw.as_ptr());
        }
    }
}

/// Borrowed OGR vector layer (`OGRLayerH`), owned by its `GdalDataset`.
pub struct GdalLayer<'ds> {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _ds: PhantomData<&'ds GdalDataset>,
}

impl<'ds> GdalLayer<'ds> {
    pub fn name(&self) -> String {
        // SAFETY: `self.raw` is a valid borrowed `OGRLayerH` tied to `&'ds GdalDataset`.
        let ptr = unsafe { (self.api.ogr_l_get_name)(self.raw.as_ptr()) };
        cstr_lossy(ptr)
    }

    pub fn geom_type(&self) -> OgrWkbGeometryType {
        // SAFETY: `self.raw` is a valid borrowed `OGRLayerH` tied to `&'ds GdalDataset`.
        OgrWkbGeometryType::from_raw(unsafe { (self.api.ogr_l_get_geom_type)(self.raw.as_ptr()) })
    }

    pub fn feature_count(&self, force: bool) -> i64 {
        // SAFETY: `self.raw` is a valid borrowed `OGRLayerH` tied to `&'ds GdalDataset`.
        unsafe { (self.api.ogr_l_get_feature_count)(self.raw.as_ptr(), i32::from(force)) }
    }

    pub fn spatial_ref(&self) -> Option<GdalSpatialRef> {
        // SAFETY: `OGR_L_GetSpatialRef` returns a borrowed SRS owned by the layer.
        let borrowed = unsafe { (self.api.ogr_l_get_spatial_ref)(self.raw.as_ptr()) };
        clone_srs(self.api, borrowed)
    }

    pub fn reset_reading(&self) {
        // SAFETY: `self.raw` is a valid borrowed `OGRLayerH` tied to `&'ds GdalDataset`.
        unsafe { (self.api.ogr_l_reset_reading)(self.raw.as_ptr()) }
    }

    /// Returns the next feature (`OGR_L_GetNextFeature`), destroyed automatically via `OGR_F_Destroy`.
    pub fn next_feature(&self) -> Option<GdalFeature<'ds>> {
        // SAFETY: `self.raw` is a valid `OGRLayerH`.
        let ptr = unsafe { (self.api.ogr_l_get_next_feature)(self.raw.as_ptr()) };
        NonNull::new(ptr).map(|raw| GdalFeature {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    pub fn create_field(
        &mut self,
        name: &str,
        field_type: OgrFieldType,
    ) -> Result<(), GdalNativeError> {
        let name_c = to_cstring("field_name", name)?;
        clear_cpl_errors(self.api);
        // SAFETY: `name_c` is valid; `fld` is destroyed via `OGR_Fld_Destroy`.
        let fld_ptr = unsafe { (self.api.ogr_fld_create)(name_c.as_ptr(), field_type as c_int) };
        let fld = NonNull::new(fld_ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "OGR_Fld_Create",
                format!("failed to create field `{name}`"),
            )
        })?;
        // SAFETY: `self.raw` and `fld` are valid; `fld` is destroyed unconditionally.
        let rc = unsafe {
            let rc = (self.api.ogr_l_create_field)(self.raw.as_ptr(), fld.as_ptr(), 1);
            (self.api.ogr_fld_destroy)(fld.as_ptr());
            rc
        };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OGR_L_CreateField",
                format!("failed to add field `{name}` (ogr_err={rc})"),
            ));
        }
        Ok(())
    }

    /// Creates a blank feature matching this layer's schema (`OGR_F_Create`).
    pub fn new_feature(&self) -> Result<GdalFeature<'ds>, GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `OGR_L_GetLayerDefn` returns a borrowed defn valid for the layer's lifetime.
        let defn = unsafe { (self.api.ogr_l_get_layer_defn)(self.raw.as_ptr()) };
        if defn.is_null() {
            return Err(take_cpl_error(
                self.api,
                "OGR_L_GetLayerDefn",
                "layer definition is null".to_string(),
            ));
        }
        // SAFETY: `defn` is valid.
        let ptr = unsafe { (self.api.ogr_f_create)(defn) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            take_cpl_error(
                self.api,
                "OGR_F_Create",
                "failed to create feature".to_string(),
            )
        })?;
        Ok(GdalFeature {
            raw,
            api: self.api,
            _ds: PhantomData,
        })
    }

    /// Writes `feature` into this layer (`OGR_L_CreateFeature`).
    pub fn create_feature(&mut self, feature: &GdalFeature<'ds>) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: Both `self.raw` and `feature.raw` are valid.
        let rc =
            unsafe { (self.api.ogr_l_create_feature)(self.raw.as_ptr(), feature.raw.as_ptr()) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OGR_L_CreateFeature",
                format!("failed to write feature (ogr_err={rc})"),
            ));
        }
        Ok(())
    }
}

/// Owned RAII wrapper around `OGRFeatureH` (`OGR_F_Destroy` on drop).
pub struct GdalFeature<'ds> {
    raw: NonNull<c_void>,
    api: &'static GdalApi,
    _ds: PhantomData<&'ds GdalDataset>,
}

impl<'ds> GdalFeature<'ds> {
    pub fn fid(&self) -> i64 {
        // SAFETY: `self.raw` is a valid owned `OGRFeatureH`.
        unsafe { (self.api.ogr_f_get_fid)(self.raw.as_ptr()) }
    }

    pub fn set_geometry(&mut self, geom: &GdalGeometry) -> Result<(), GdalNativeError> {
        clear_cpl_errors(self.api);
        // SAFETY: `OGR_F_SetGeometry` clones `geom`, leaving `GdalGeometry` ownership intact.
        let rc = unsafe { (self.api.ogr_f_set_geometry)(self.raw.as_ptr(), geom.raw.as_ptr()) };
        if rc != OGRERR_NONE {
            return Err(take_cpl_error(
                self.api,
                "OGR_F_SetGeometry",
                format!("failed to set feature geometry (ogr_err={rc})"),
            ));
        }
        Ok(())
    }

    pub fn geometry_type(&self) -> Option<OgrWkbGeometryType> {
        // SAFETY: `self.raw` is a valid `OGRFeatureH`; returned geometry is borrowed from `self`.
        let g = unsafe { (self.api.ogr_f_get_geometry_ref)(self.raw.as_ptr()) };
        if g.is_null() {
            None
        } else {
            // SAFETY: `g` was checked non-null and stays valid while `self` is borrowed.
            Some(OgrWkbGeometryType::from_raw(unsafe {
                (self.api.ogr_g_get_geometry_type)(g)
            }))
        }
    }

    pub fn geometry_wkt(&self) -> Result<Option<String>, GdalNativeError> {
        // SAFETY: `self.raw` is a valid `OGRFeatureH`; returned geometry is borrowed from `self`.
        let g = unsafe { (self.api.ogr_f_get_geometry_ref)(self.raw.as_ptr()) };
        if g.is_null() {
            return Ok(None);
        }
        export_geom_wkt(self.api, g).map(Some)
    }

    /// Reads 2D `(x, y)` coordinates from a point, linestring, or polygon exterior ring.
    pub fn geometry_points_2d(&self) -> Vec<(f64, f64)> {
        // SAFETY: `OGR_F_GetGeometryRef` returns a borrowed geometry owned by `self`.
        let g = unsafe { (self.api.ogr_f_get_geometry_ref)(self.raw.as_ptr()) };
        if g.is_null() {
            return Vec::new();
        }
        // SAFETY: `g` is valid while `self` is alive.
        unsafe { read_geom_points_2d(self.api, g) }
    }

    /// Reads 3D `DVec3(x, y, z)` coordinates from a geometry.
    pub fn geometry_points_3d(&self) -> Vec<DVec3> {
        // SAFETY: `OGR_F_GetGeometryRef` returns a borrowed geometry owned by `self`.
        let g = unsafe { (self.api.ogr_f_get_geometry_ref)(self.raw.as_ptr()) };
        if g.is_null() {
            return Vec::new();
        }
        // SAFETY: `g` is non-null and remains valid while `self` is borrowed.
        unsafe { read_geom_points_3d(self.api, g) }
    }

    pub fn set_field_i32(&mut self, name: &str, value: i32) -> Result<(), GdalNativeError> {
        let idx = self.field_index(name)?;
        // SAFETY: `self.raw` is valid and `idx` was validated by `field_index`.
        unsafe { (self.api.ogr_f_set_field_integer)(self.raw.as_ptr(), idx, value) };
        Ok(())
    }

    pub fn set_field_i64(&mut self, name: &str, value: i64) -> Result<(), GdalNativeError> {
        let idx = self.field_index(name)?;
        // SAFETY: `self.raw` is valid and `idx` was validated by `field_index`.
        unsafe { (self.api.ogr_f_set_field_integer64)(self.raw.as_ptr(), idx, value) };
        Ok(())
    }

    pub fn set_field_f64(&mut self, name: &str, value: f64) -> Result<(), GdalNativeError> {
        let idx = self.field_index(name)?;
        // SAFETY: `self.raw` is valid and `idx` was validated by `field_index`.
        unsafe { (self.api.ogr_f_set_field_double)(self.raw.as_ptr(), idx, value) };
        Ok(())
    }

    pub fn set_field_str(&mut self, name: &str, value: &str) -> Result<(), GdalNativeError> {
        let idx = self.field_index(name)?;
        let val_c = CString::new(value)
            .map_err(|_| GdalNativeError::InvalidInput("field value contains NUL byte".into()))?;
        // SAFETY: `self.raw` is valid, `idx` is in bounds, and `val_c` is NUL-terminated.
        unsafe { (self.api.ogr_f_set_field_string)(self.raw.as_ptr(), idx, val_c.as_ptr()) };
        Ok(())
    }

    pub fn field_i32(&self, name: &str) -> Result<Option<i32>, GdalNativeError> {
        let idx = self.field_index(name)?;
        if !self.is_field_set(idx) {
            return Ok(None);
        }
        // SAFETY: `self.raw` is valid and `idx` is a valid set field index.
        Ok(Some(unsafe {
            (self.api.ogr_f_get_field_as_integer)(self.raw.as_ptr(), idx)
        }))
    }

    pub fn field_i64(&self, name: &str) -> Result<Option<i64>, GdalNativeError> {
        let idx = self.field_index(name)?;
        if !self.is_field_set(idx) {
            return Ok(None);
        }
        // SAFETY: `self.raw` is valid and `idx` is a valid set field index.
        Ok(Some(unsafe {
            (self.api.ogr_f_get_field_as_integer64)(self.raw.as_ptr(), idx)
        }))
    }

    pub fn field_f64(&self, name: &str) -> Result<Option<f64>, GdalNativeError> {
        let idx = self.field_index(name)?;
        if !self.is_field_set(idx) {
            return Ok(None);
        }
        // SAFETY: `self.raw` is valid and `idx` is a valid set field index.
        Ok(Some(unsafe {
            (self.api.ogr_f_get_field_as_double)(self.raw.as_ptr(), idx)
        }))
    }

    pub fn field_str(&self, name: &str) -> Result<Option<String>, GdalNativeError> {
        let idx = self.field_index(name)?;
        if !self.is_field_set(idx) {
            return Ok(None);
        }
        // SAFETY: `self.raw` is valid and `idx` is a valid set field index; returned string is copied immediately.
        let ptr = unsafe { (self.api.ogr_f_get_field_as_string)(self.raw.as_ptr(), idx) };
        Ok(Some(cstr_lossy(ptr)))
    }

    /// Reads all set, non-null attribute fields on this feature as `(name, string_value)` pairs.
    pub fn all_fields_as_strings(&self) -> Vec<(String, String)> {
        // SAFETY: `self.raw` is a valid `OGRFeatureH`.
        let count = unsafe { (self.api.ogr_f_get_field_count)(self.raw.as_ptr()) };
        if count <= 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if !self.is_field_set(idx) {
                continue;
            }
            // SAFETY: `self.raw` is valid and `0 <= idx < count`.
            let defn = unsafe { (self.api.ogr_f_get_field_defn_ref)(self.raw.as_ptr(), idx) };
            if defn.is_null() {
                continue;
            }
            // SAFETY: `defn` is a valid borrowed `OGRFieldDefnH`.
            let name_ptr = unsafe { (self.api.ogr_fld_get_name_ref)(defn) };
            let name = cstr_lossy(name_ptr);
            if name.is_empty() {
                continue;
            }
            // SAFETY: `self.raw` is valid and `idx` is set and non-null.
            let val_ptr = unsafe { (self.api.ogr_f_get_field_as_string)(self.raw.as_ptr(), idx) };
            out.push((name, cstr_lossy(val_ptr)));
        }
        out
    }

    /// Extracts structured 2D geometry preserving rings and multi-part boundaries.
    pub fn structured_geometry_2d(&self) -> Option<OgrGeometry2D> {
        // SAFETY: `OGR_F_GetGeometryRef` returns a borrowed geometry owned by `self`.
        let g = unsafe { (self.api.ogr_f_get_geometry_ref)(self.raw.as_ptr()) };
        if g.is_null() {
            return None;
        }
        // SAFETY: `g` is non-null and valid while `self` is borrowed.
        unsafe { read_structured_geom_2d(self.api, g) }
    }

    fn field_index(&self, name: &str) -> Result<c_int, GdalNativeError> {
        let name_c = to_cstring("field_name", name)?;
        // SAFETY: `self.raw` is valid and `name_c` is NUL-terminated.
        let idx = unsafe { (self.api.ogr_f_get_field_index)(self.raw.as_ptr(), name_c.as_ptr()) };
        if idx < 0 {
            return Err(GdalNativeError::InvalidInput(format!(
                "field `{name}` does not exist on feature"
            )));
        }
        Ok(idx)
    }

    fn is_field_set(&self, idx: c_int) -> bool {
        // SAFETY: `self.raw` is valid and `idx` came from `field_index`.
        unsafe { (self.api.ogr_f_is_field_set_and_not_null)(self.raw.as_ptr(), idx) != 0 }
    }
}

impl Drop for GdalFeature<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `OGR_F_Create` or `OGR_L_GetNextFeature`.
        unsafe {
            (self.api.ogr_f_destroy)(self.raw.as_ptr());
        }
    }
}

unsafe fn read_geom_points_2d(api: &GdalApi, geom: *mut c_void) -> Vec<(f64, f64)> {
    // SAFETY: Caller guarantees `geom` is a valid non-null `OGRGeometryH`.
    let n_pts = unsafe { (api.ogr_g_get_point_count)(geom) };
    if n_pts > 0 {
        let mut pts = Vec::with_capacity(n_pts as usize);
        for i in 0..n_pts {
            // SAFETY: `geom` is valid and `0 <= i < n_pts`.
            let x = unsafe { (api.ogr_g_get_x)(geom, i) };
            // SAFETY: `geom` is valid and `0 <= i < n_pts`.
            let y = unsafe { (api.ogr_g_get_y)(geom, i) };
            pts.push((x, y));
        }
        return pts;
    }
    // SAFETY: `geom` is a valid non-null `OGRGeometryH`.
    let n_sub = unsafe { (api.ogr_g_get_geometry_count)(geom) };
    let mut all = Vec::new();
    for i in 0..n_sub {
        // SAFETY: `OGR_G_GetGeometryRef` returns a borrowed child geometry.
        let sub = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
        if !sub.is_null() {
            // SAFETY: `sub` is a valid non-null borrowed child geometry of `geom`.
            all.extend(unsafe { read_geom_points_2d(api, sub) });
        }
    }
    all
}

unsafe fn read_geom_points_3d(api: &GdalApi, geom: *mut c_void) -> Vec<DVec3> {
    // SAFETY: Caller guarantees `geom` is a valid non-null `OGRGeometryH`.
    let n_pts = unsafe { (api.ogr_g_get_point_count)(geom) };
    if n_pts > 0 {
        let mut pts = Vec::with_capacity(n_pts as usize);
        for i in 0..n_pts {
            // SAFETY: `geom` is valid and `0 <= i < n_pts`.
            let x = unsafe { (api.ogr_g_get_x)(geom, i) };
            // SAFETY: `geom` is valid and `0 <= i < n_pts`.
            let y = unsafe { (api.ogr_g_get_y)(geom, i) };
            // SAFETY: `geom` is valid and `0 <= i < n_pts`.
            let z = unsafe { (api.ogr_g_get_z)(geom, i) };
            pts.push(DVec3::new(x, y, z));
        }
        return pts;
    }
    // SAFETY: `geom` is a valid non-null `OGRGeometryH`.
    let n_sub = unsafe { (api.ogr_g_get_geometry_count)(geom) };
    let mut all = Vec::new();
    for i in 0..n_sub {
        // SAFETY: `OGR_G_GetGeometryRef` returns a borrowed child geometry of `geom`.
        let sub = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
        if !sub.is_null() {
            // SAFETY: `sub` is a valid non-null borrowed child geometry of `geom`.
            all.extend(unsafe { read_geom_points_3d(api, sub) });
        }
    }
    all
}

/// A 2D coordinate ring (`(x, y)` vertices).
pub type OgrRing2D = Vec<(f64, f64)>;

/// Exterior ring plus optional interior hole rings of a 2D polygon.
pub type OgrPolygonRings2D = (OgrRing2D, Vec<OgrRing2D>);

/// Structured 2D OGR geometry extracted from a `GdalFeature`.
#[derive(Debug, Clone, PartialEq)]
pub enum OgrGeometry2D {
    Point((f64, f64)),
    LineString(OgrRing2D),
    Polygon {
        exterior: OgrRing2D,
        interiors: Vec<OgrRing2D>,
    },
    MultiPoint(OgrRing2D),
    MultiLineString(Vec<OgrRing2D>),
    MultiPolygon(Vec<OgrPolygonRings2D>),
}

unsafe fn read_ring_points_2d(api: &GdalApi, geom: *mut c_void) -> OgrRing2D {
    // SAFETY: Caller guarantees `geom` is a valid non-null `OGRGeometryH`.
    let n_pts = unsafe { (api.ogr_g_get_point_count)(geom) };
    if n_pts <= 0 {
        return Vec::new();
    }
    let mut pts = Vec::with_capacity(n_pts as usize);
    for i in 0..n_pts {
        // SAFETY: `geom` is valid and `0 <= i < n_pts`.
        let x = unsafe { (api.ogr_g_get_x)(geom, i) };
        // SAFETY: `geom` is valid and `0 <= i < n_pts`.
        let y = unsafe { (api.ogr_g_get_y)(geom, i) };
        pts.push((x, y));
    }
    pts
}

unsafe fn read_polygon_rings_2d(api: &GdalApi, geom: *mut c_void) -> Option<OgrPolygonRings2D> {
    // SAFETY: Caller guarantees `geom` is a valid non-null polygon `OGRGeometryH`.
    let n_rings = unsafe { (api.ogr_g_get_geometry_count)(geom) };
    if n_rings <= 0 {
        return None;
    }
    let mut exterior = Vec::new();
    let mut interiors = Vec::new();
    for i in 0..n_rings {
        // SAFETY: `0 <= i < n_rings`.
        let ring = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
        if ring.is_null() {
            continue;
        }
        // SAFETY: `ring` is a valid non-null borrowed child geometry.
        let pts = unsafe { read_ring_points_2d(api, ring) };
        if i == 0 {
            exterior = pts;
        } else if !pts.is_empty() {
            interiors.push(pts);
        }
    }
    if exterior.is_empty() {
        None
    } else {
        Some((exterior, interiors))
    }
}

fn flatten_wkb_type(raw: c_int) -> u32 {
    let stripped = (raw as u32) & !0x8000_0000_u32;
    if (1000..4000).contains(&stripped) {
        stripped % 1000
    } else {
        stripped
    }
}

unsafe fn read_structured_geom_2d(api: &GdalApi, geom: *mut c_void) -> Option<OgrGeometry2D> {
    // SAFETY: Caller guarantees `geom` is a valid non-null `OGRGeometryH`.
    let flat_type = flatten_wkb_type(unsafe { (api.ogr_g_get_geometry_type)(geom) });
    match flat_type {
        1 => {
            // Point
            // SAFETY: `geom` is a valid Point geometry.
            let pts = unsafe { read_ring_points_2d(api, geom) };
            pts.into_iter().next().map(OgrGeometry2D::Point)
        }
        2 | 101 => {
            // LineString / LinearRing
            // SAFETY: `geom` is a valid LineString/LinearRing geometry.
            let pts = unsafe { read_ring_points_2d(api, geom) };
            (!pts.is_empty()).then_some(OgrGeometry2D::LineString(pts))
        }
        3 => {
            // Polygon
            // SAFETY: `geom` is a valid Polygon geometry.
            unsafe { read_polygon_rings_2d(api, geom) }.map(|(exterior, interiors)| {
                OgrGeometry2D::Polygon {
                    exterior,
                    interiors,
                }
            })
        }
        4 => {
            // MultiPoint
            // SAFETY: `geom` is a valid MultiPoint geometry.
            let n = unsafe { (api.ogr_g_get_geometry_count)(geom) };
            let mut pts = Vec::new();
            for i in 0..n {
                // SAFETY: `0 <= i < n`.
                let sub = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
                if !sub.is_null() {
                    // SAFETY: `sub` is valid.
                    pts.extend(unsafe { read_ring_points_2d(api, sub) });
                }
            }
            (!pts.is_empty()).then_some(OgrGeometry2D::MultiPoint(pts))
        }
        5 => {
            // MultiLineString
            // SAFETY: `geom` is a valid MultiLineString geometry.
            let n = unsafe { (api.ogr_g_get_geometry_count)(geom) };
            let mut lines = Vec::new();
            for i in 0..n {
                // SAFETY: `0 <= i < n`.
                let sub = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
                if !sub.is_null() {
                    // SAFETY: `sub` is valid.
                    let pts = unsafe { read_ring_points_2d(api, sub) };
                    if !pts.is_empty() {
                        lines.push(pts);
                    }
                }
            }
            (!lines.is_empty()).then_some(OgrGeometry2D::MultiLineString(lines))
        }
        6 => {
            // MultiPolygon
            // SAFETY: `geom` is a valid MultiPolygon geometry.
            let n = unsafe { (api.ogr_g_get_geometry_count)(geom) };
            let mut polys = Vec::new();
            for i in 0..n {
                // SAFETY: `0 <= i < n`.
                let sub = unsafe { (api.ogr_g_get_geometry_ref)(geom, i) };
                if !sub.is_null() {
                    // SAFETY: `sub` is valid.
                    if let Some(poly) = unsafe { read_polygon_rings_2d(api, sub) } {
                        polys.push(poly);
                    }
                }
            }
            (!polys.is_empty()).then_some(OgrGeometry2D::MultiPolygon(polys))
        }
        _ => {
            // GeometryCollection or curve fallback: flatten points if non-empty
            // SAFETY: `geom` is valid.
            let pts = unsafe { read_geom_points_2d(api, geom) };
            match pts.len() {
                0 => None,
                1 => Some(OgrGeometry2D::Point(pts[0])),
                _ => Some(OgrGeometry2D::LineString(pts)),
            }
        }
    }
}

fn new_srs(api: &'static GdalApi) -> Result<GdalSpatialRef, GdalNativeError> {
    clear_cpl_errors(api);
    // SAFETY: `OSRNewSpatialReference(NULL)` creates an empty SRS.
    let ptr = unsafe { (api.osr_new_spatial_reference)(null()) };
    let raw = NonNull::new(ptr).ok_or_else(|| {
        take_cpl_error(
            api,
            "OSRNewSpatialReference",
            "failed to allocate OGRSpatialReference".to_string(),
        )
    })?;
    Ok(GdalSpatialRef {
        raw,
        api,
        _not_sync: PhantomData,
    })
}

fn clone_srs(api: &'static GdalApi, borrowed: *mut c_void) -> Option<GdalSpatialRef> {
    if borrowed.is_null() {
        return None;
    }
    // SAFETY: `borrowed` is a valid non-null `OGRSpatialReferenceH`; `OSRClone` returns an owned handle.
    let cloned = unsafe { (api.osr_clone)(borrowed) };
    let raw = NonNull::new(cloned)?;
    // SAFETY: Normalize cloned SRS to GIS `lon/lat` order.
    unsafe {
        (api.osr_set_axis_mapping_strategy)(raw.as_ptr(), OAMS_TRADITIONAL_GIS_ORDER);
    }
    Some(GdalSpatialRef {
        raw,
        api,
        _not_sync: PhantomData,
    })
}

fn export_geom_wkt(api: &'static GdalApi, geom: *mut c_void) -> Result<String, GdalNativeError> {
    let mut out_ptr: *mut c_char = null_mut();
    clear_cpl_errors(api);
    // SAFETY: `geom` is valid; `out_ptr` is allocated by GDAL and freed via `VSIFree`.
    let rc = unsafe { (api.ogr_g_export_to_wkt)(geom, &mut out_ptr) };
    if rc != OGRERR_NONE || out_ptr.is_null() {
        if !out_ptr.is_null() {
            // SAFETY: `out_ptr` was allocated by GDAL's `OGR_G_ExportToWkt` and must be freed via `VSIFree`.
            unsafe { (api.vsi_free)(out_ptr.cast::<c_void>()) };
        }
        return Err(take_cpl_error(
            api,
            "OGR_G_ExportToWkt",
            format!("geometry WKT export failed (ogr_err={rc})"),
        ));
    }
    let s = cstr_lossy(out_ptr);
    // SAFETY: `out_ptr` was allocated by GDAL's `OGR_G_ExportToWkt` and copied above.
    unsafe {
        (api.vsi_free)(out_ptr.cast::<c_void>());
    }
    Ok(s)
}

fn clear_cpl_errors(api: &GdalApi) {
    // SAFETY: Resets GDAL thread-local error state and our captured handler buffer.
    unsafe {
        (api.cpl_error_reset)();
    }
    CAPTURED_CPL_ERROR.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

fn take_cpl_error(api: &GdalApi, op: &'static str, fallback: String) -> GdalNativeError {
    // SAFETY: Reads GDAL thread-local error code/type/message then resets error state.
    let (err_no, err_type, msg) = unsafe {
        let no = (api.cpl_get_last_error_no)();
        let ty = (api.cpl_get_last_error_type)();
        let msg = cstr_lossy((api.cpl_get_last_error_msg)());
        (api.cpl_error_reset)();
        (no, ty, msg)
    };
    let captured = CAPTURED_CPL_ERROR.with(|slot| slot.borrow_mut().take());
    let detail = if !msg.is_empty() {
        msg
    } else if let Some((cap_class, _cap_no, cap_msg)) = captured
        && cap_class >= CE_FAILURE
        && !cap_msg.is_empty()
    {
        cap_msg
    } else {
        fallback
    };
    let code = if err_no != 0 { err_no } else { err_type };
    GdalNativeError::GdalCall { op, code, detail }
}

struct CStringList {
    _owned: Vec<CString>,
    ptrs: Vec<*mut c_char>,
}

impl CStringList {
    fn from_slice(items: &[&str]) -> Result<Self, GdalNativeError> {
        let mut owned = Vec::with_capacity(items.len());
        let mut ptrs = Vec::with_capacity(items.len() + 1);
        for &s in items {
            let c = CString::new(s).map_err(|_| {
                GdalNativeError::InvalidInput("string list item contains NUL".into())
            })?;
            ptrs.push(c.as_ptr().cast_mut());
            owned.push(c);
        }
        ptrs.push(null_mut());
        Ok(Self {
            _owned: owned,
            ptrs,
        })
    }

    fn as_const_ptr(&self) -> *const *const c_char {
        if self._owned.is_empty() {
            null()
        } else {
            self.ptrs.as_ptr().cast::<*const c_char>()
        }
    }

    fn as_mut_ptr(&self) -> *mut *mut c_char {
        self.ptrs.as_ptr().cast_mut()
    }
}

fn to_cstring(label: &str, value: &str) -> Result<CString, GdalNativeError> {
    if value.is_empty() {
        return Err(GdalNativeError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    CString::new(value)
        .map_err(|_| GdalNativeError::InvalidInput(format!("{label} contains interior NUL byte")))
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
